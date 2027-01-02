//! How far back the routine breaker reads, through `run_sweep_core`: a few
//! runs on an ordinary pass, and the full page only while skipped fires leave
//! the failure streak undecided.

use chrono::{DateTime, Duration, Utc};
use orbit_automation::routines::breaker::{BREAKER_OPEN_REASON, ObservedFire, ObservedOutcome};
use orbit_automation::routines::loader::LoadedRoutine;
use orbit_automation::routines::sweep::{
    RoutineDispatch, RunOwnerLiveness, SweepOptions, run_sweep_core,
};
use orbit_common::OrbitError;
use orbit_store::Store;
use orbit_types::workflow::JobRunState;
use orbit_types::workflow::automation::AutomationDiagnostic;
use std::cell::RefCell;
use std::path::Path;

use super::routine_sweep::{FakeDispatch, collection, state_routine, ts};

/// A state routine's runs, newest first, and the limit of every read of them.
struct Runs {
    delegate: FakeDispatch,
    outcomes: Vec<ObservedOutcome>,
    limits: RefCell<Vec<usize>>,
}

impl RoutineDispatch for Runs {
    fn evaluate_delivery(
        &self,
        routine: &LoadedRoutine,
        dry_run: bool,
        now: DateTime<Utc>,
    ) -> Result<AutomationDiagnostic, OrbitError> {
        self.delegate.evaluate_delivery(routine, dry_run, now)
    }

    fn submit(&self, dir: &Path, job: &str, actor: &str, slot: &str) -> Result<String, OrbitError> {
        self.delegate.submit(dir, job, actor, slot)
    }

    fn run_state(&self, dir: &Path, run_id: &str) -> Option<JobRunState> {
        self.delegate.run_state(dir, run_id)
    }

    fn run_owner_liveness(&self, dir: &Path, run_id: &str) -> RunOwnerLiveness {
        self.delegate.run_owner_liveness(dir, run_id)
    }

    fn routine_runs(
        &self,
        _: &LoadedRoutine,
        limit: usize,
    ) -> Result<Vec<ObservedFire>, OrbitError> {
        self.limits.borrow_mut().push(limit);
        Ok(self
            .outcomes
            .iter()
            .zip(1..)
            .take(limit)
            .map(|(outcome, age)| ObservedFire {
                created_at: ts(2026, 1, 1, 0, 0, 0) - Duration::hours(age),
                outcome: outcome.clone(),
                run_id: Some(format!("jrun-{age}")),
            })
            .collect())
    }
}

/// The limits one pass read `outcomes` under, and whether it tripped.
fn pass(outcomes: Vec<ObservedOutcome>) -> (Vec<usize>, bool) {
    let dispatch = Runs {
        delegate: FakeDispatch::default(),
        outcomes,
        limits: RefCell::default(),
    };
    let reports = run_sweep_core(
        &Store::open_in_memory().expect("in-memory store"),
        &collection(vec![state_routine("task-pilot", "preparation_eligible")]),
        &dispatch,
        SweepOptions::default(),
        ts(2026, 1, 1, 0, 0, 0),
        super::sweep_deadline(),
    )
    .expect("sweep");
    let tripped = reports[0].reason.as_deref() == Some(BREAKER_OPEN_REASON);
    (dispatch.limits.into_inner(), tripped)
}

#[test]
fn the_breaker_reads_the_full_page_only_when_skipped_fires_leave_the_streak_open() {
    use ObservedOutcome::{Failed, Ignored, InFlight, Succeeded};
    let failed = || Failed(Some("fixture".into()));

    assert_eq!(pass(vec![Succeeded; 30]), (vec![3], false));
    assert_eq!(
        pass(vec![Ignored, Succeeded, failed(), failed(), failed()]),
        (vec![3], false),
        "a success ends the streak whatever lies behind it"
    );
    assert_eq!(
        pass(vec![Ignored, InFlight, failed(), failed(), failed()]),
        (vec![3], false),
        "an unfinished run ends it too"
    );
    assert_eq!(
        pass(vec![failed(), failed()]),
        (vec![3], false),
        "a short history is read whole"
    );
    assert_eq!(
        pass(vec![failed(), failed(), failed(), Succeeded]),
        (vec![3], true)
    );
    assert_eq!(
        pass(vec![failed(), Ignored, failed(), Ignored, failed()]),
        (vec![3, 20], true),
        "skipped fires do not hide the third failure"
    );
}

#[test]
fn consumed_event_bypass_stays_spent_after_run_history_rolls_forward() {
    use orbit_automation::routines::breaker::{
        BreakerTrialPhase, breaker_trial_status, request_breaker_bypass,
    };
    use orbit_store::contract::{RoutineBreakerEvent, RoutineBreakerRecord, RoutineBreakerState};
    use std::cell::Cell;

    struct EventTrialDispatch {
        windowed_runs: RefCell<Vec<ObservedFire>>,
        since_runs: RefCell<Vec<ObservedFire>>,
        since_calls: RefCell<Vec<(DateTime<Utc>, usize)>>,
        evaluate_calls: Cell<usize>,
    }

    impl RoutineDispatch for EventTrialDispatch {
        fn evaluate_delivery(
            &self,
            _: &LoadedRoutine,
            _: bool,
            _: DateTime<Utc>,
        ) -> Result<AutomationDiagnostic, OrbitError> {
            self.evaluate_calls.set(self.evaluate_calls.get() + 1);
            Ok(AutomationDiagnostic {
                reason: "eligible".into(),
                state: None,
                receipts: Vec::new(),
                waivers: Vec::new(),
                ownership: None,
                batch: Vec::new(),
                refusals: Vec::new(),
            })
        }

        fn submit(&self, _: &Path, _: &str, _: &str, _: &str) -> Result<String, OrbitError> {
            panic!("state routine does not submit via cron")
        }

        fn run_state(&self, _: &Path, _: &str) -> Option<JobRunState> {
            None
        }

        fn run_owner_liveness(&self, _: &Path, _: &str) -> RunOwnerLiveness {
            RunOwnerLiveness::Unknown
        }

        fn routine_runs(
            &self,
            _: &LoadedRoutine,
            limit: usize,
        ) -> Result<Vec<ObservedFire>, OrbitError> {
            Ok(self
                .windowed_runs
                .borrow()
                .iter()
                .take(limit)
                .cloned()
                .collect())
        }

        fn routine_runs_since(
            &self,
            _: &LoadedRoutine,
            since: DateTime<Utc>,
            limit: usize,
        ) -> Result<Vec<ObservedFire>, OrbitError> {
            self.since_calls.borrow_mut().push((since, limit));
            Ok(self
                .since_runs
                .borrow()
                .iter()
                .filter(|fire| fire.created_at >= since)
                .take(limit)
                .cloned()
                .collect())
        }
    }

    let store = Store::open_in_memory().expect("in-memory store");
    let loaded = state_routine("task-pilot", "preparation_eligible");
    let coll = collection(vec![loaded.clone()]);
    let t0 = ts(2026, 1, 1, 0, 0, 0);
    store
        .write(|tx| {
            tx.routine().put_breaker(&RoutineBreakerRecord {
                routine_name: "task-pilot".into(),
                source_workspace: "polaris".into(),
                state: RoutineBreakerState::Open,
                error_class: Some("failed".into()),
                last_run_id: Some("jrun-prev".into()),
                tripped_at: Some((t0 - Duration::minutes(20)).to_rfc3339()),
                trips: 1,
                // Even with backoff already elapsed, a consumed bypass stays open.
                next_trial_at: Some((t0 - Duration::minutes(1)).to_rfc3339()),
                orbit_build: None,
                trial_started_at: Some(t0.to_rfc3339()),
                trial_reason: Some("bypass".into()),
                bypass_requested_at: None,
                floor_at: None,
                updated_at: t0.to_rfc3339(),
            })?;
            tx.routine().insert_breaker_event(&RoutineBreakerEvent {
                routine_name: "task-pilot".into(),
                event: "trial".into(),
                actor: "sweep".into(),
                detail: Some("bypass".into()),
                run_id: None,
                at: t0.to_rfc3339(),
            })
        })
        .expect("seed open bypass breaker");

    // The spent run is absent from the ordinary job-wide window, visible only
    // via `routine_runs_since`.
    let dispatch = EventTrialDispatch {
        windowed_runs: RefCell::new(Vec::new()),
        since_runs: RefCell::new(vec![ObservedFire {
            created_at: t0 + Duration::seconds(10),
            outcome: ObservedOutcome::Ignored,
            run_id: Some("jrun-spent".into()),
        }]),
        since_calls: RefCell::default(),
        evaluate_calls: Cell::new(0),
    };
    let sweep = |minutes: i64, dry_run: bool| {
        run_sweep_core(
            &store,
            &coll,
            &dispatch,
            SweepOptions {
                dry_run,
                ..SweepOptions::default()
            },
            t0 + Duration::minutes(minutes),
            super::sweep_deadline(),
        )
        .expect("sweep")
        .into_iter()
        .next()
        .expect("one row")
    };

    let dry = sweep(1, true);
    assert_eq!(dry.action, "skipped");
    assert_eq!(dry.reason.as_deref(), Some(BREAKER_OPEN_REASON));
    assert_eq!(dispatch.evaluate_calls.get(), 0);
    assert_eq!(dispatch.since_calls.borrow().len(), 1);
    assert_eq!(dispatch.since_calls.borrow()[0].0, t0);

    let live = sweep(2, false);
    assert_eq!(live.action, "skipped");
    assert_eq!(live.reason.as_deref(), Some(BREAKER_OPEN_REASON));
    assert_eq!(dispatch.evaluate_calls.get(), 0);
    let after_consumed = store.read().unwrap().routine().breakers().unwrap()["task-pilot"].clone();
    assert_eq!(after_consumed.state, RoutineBreakerState::Open);
    assert_eq!(after_consumed.trial_started_at, Some(t0.to_rfc3339()));
    assert_eq!(after_consumed.trial_reason.as_deref(), Some("consumed"));
    assert!(after_consumed.bypass_requested_at.is_none());
    let events = store
        .read()
        .unwrap()
        .routine()
        .breaker_events("task-pilot", 10)
        .unwrap();
    assert_eq!(events[0].event, "trial_consumed");
    assert_eq!(events[0].detail.as_deref(), Some("bypass"));
    assert_eq!(events[0].run_id.as_deref(), Some("jrun-spent"));

    // Once consumed, even empty run history keeps the bypass spent without
    // scanning `routine_runs_since` again.
    dispatch.since_runs.borrow_mut().clear();
    let since_count = dispatch.since_calls.borrow().len();
    for dry_run in [true, false] {
        let report = sweep(3, dry_run);
        assert_eq!(report.action, "skipped");
        assert_eq!(report.reason.as_deref(), Some(BREAKER_OPEN_REASON));
    }
    assert_eq!(dispatch.evaluate_calls.get(), 0);
    assert_eq!(dispatch.since_calls.borrow().len(), since_count);
    assert_eq!(
        breaker_trial_status(
            Some(&after_consumed),
            &loaded,
            &[],
            &[],
            None,
            t0 + Duration::minutes(3),
        ),
        (BreakerTrialPhase::None, None)
    );

    // A new operator bypass request arms again in both status and sweep.
    assert!(request_breaker_bypass(&store, "task-pilot", "human:test").unwrap());
    let pending = store.read().unwrap().routine().breakers().unwrap()["task-pilot"].clone();
    assert_eq!(
        breaker_trial_status(
            Some(&pending),
            &loaded,
            &[],
            &[],
            None,
            t0 + Duration::minutes(4),
        ),
        (BreakerTrialPhase::Armed, None)
    );
    let dry_rearm = sweep(4, true);
    assert_eq!(dry_rearm.action, "state");
    assert_eq!(dry_rearm.reason.as_deref(), Some("eligible"));
    assert_eq!(dispatch.evaluate_calls.get(), 1);
    let rearm = sweep(4, false);
    assert_eq!(rearm.action, "state");
    assert_eq!(rearm.reason.as_deref(), Some("eligible"));
    assert_eq!(dispatch.evaluate_calls.get(), 2);
    let rearmed = store.read().unwrap().routine().breakers().unwrap()["task-pilot"].clone();
    assert_eq!(
        rearmed.trial_started_at,
        Some((t0 + Duration::minutes(4)).to_rfc3339())
    );
    assert_eq!(rearmed.trial_reason.as_deref(), Some("bypass"));
    assert!(rearmed.bypass_requested_at.is_none());
}
