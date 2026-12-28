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
