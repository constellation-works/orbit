//! Routine sweep dispatch through `run_sweep_core` against an in-memory store,
//! a hand-built collection, a scriptable dispatch and an explicit `now`: the
//! tick deadline and `overlap: forbid` with an interrupted source run
//! [ORB-10597].

use chrono::{DateTime, Duration, TimeZone, Timelike, Utc};
use orbit_automation::routines::loader::{LoadedRoutine, RoutineCollection, RoutineOrigin};
use orbit_automation::routines::sweep::{
    RoutineDispatch, RunOwnerLiveness, SweepOptions, run_sweep_core,
};
use orbit_common::OrbitError;
use orbit_common::protocol::yaml::parse_routine_yaml;
use orbit_store::{RoutineFireIntentParams, RoutineFireRecord, RoutineFireState, Store};
use orbit_types::workflow::JobRunState;
use orbit_types::workflow::automation::AutomationDiagnostic;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const SOURCE_DIR: &str = "/ws/.orbit";

/// A scriptable dispatch double: records submissions, hands back deterministic
/// run ids, and answers `run_state` from a table the test primes.
#[derive(Default)]
pub(super) struct FakeDispatch {
    counter: Cell<u32>,
    submits: RefCell<Vec<(PathBuf, String)>>,
    pub(super) states: RefCell<HashMap<String, JobRunState>>,
    /// Owner liveness per run id. Absent means `Stopped`, the historical
    /// assumption that a terminal run has finished working.
    pub(super) liveness: RefCell<HashMap<String, RunOwnerLiveness>>,
}

impl FakeDispatch {
    fn submit_count(&self) -> usize {
        self.submits.borrow().len()
    }
}

impl RoutineDispatch for FakeDispatch {
    fn submit(
        &self,
        dir: &Path,
        job: &str,
        _actor: &str,
        _slot: &str,
    ) -> Result<String, OrbitError> {
        let n = self.counter.get() + 1;
        self.counter.set(n);
        self.submits
            .borrow_mut()
            .push((dir.to_path_buf(), job.to_string()));
        Ok(format!("run-{n}"))
    }

    fn run_state(&self, _dir: &Path, run_id: &str) -> Option<JobRunState> {
        self.states.borrow().get(run_id).cloned()
    }

    fn run_owner_liveness(&self, _dir: &Path, run_id: &str) -> RunOwnerLiveness {
        self.liveness
            .borrow()
            .get(run_id)
            .copied()
            .unwrap_or(RunOwnerLiveness::Stopped)
    }

    fn evaluate_delivery(
        &self,
        _routine: &LoadedRoutine,
        _dry_run: bool,
        _now: DateTime<Utc>,
    ) -> Result<AutomationDiagnostic, OrbitError> {
        Ok(AutomationDiagnostic {
            reason: "debouncing".into(),
            state: None,
            receipts: Vec::new(),
            waivers: Vec::new(),
            ownership: None,
            batch: Vec::new(),
            refusals: Vec::new(),
        })
    }
}

/// A dispatch whose submissions fail until told otherwise, on a host whose
/// Orbit build the test can change [ORB-25103].
#[derive(Default)]
struct FlakyDispatch {
    delegate: FakeDispatch,
    failing: Cell<bool>,
    build: RefCell<String>,
    attempts: Cell<u32>,
}

impl RoutineDispatch for FlakyDispatch {
    fn submit(&self, dir: &Path, job: &str, actor: &str, slot: &str) -> Result<String, OrbitError> {
        self.attempts.set(self.attempts.get() + 1);
        if self.failing.get() {
            return Err(OrbitError::Execution("worktree mismatch".into()));
        }
        self.delegate.submit(dir, job, actor, slot)
    }

    fn run_state(&self, dir: &Path, run_id: &str) -> Option<JobRunState> {
        self.delegate.run_state(dir, run_id)
    }

    fn run_owner_liveness(&self, dir: &Path, run_id: &str) -> RunOwnerLiveness {
        self.delegate.run_owner_liveness(dir, run_id)
    }

    fn host_orbit_build(&self) -> Option<String> {
        Some(self.build.borrow().clone())
    }
}

/// Operator action a sweep pass must not overwrite, committed from inside
/// `host_orbit_build` — which the gate calls after `run_sweep_core` has
/// taken its breaker snapshot and before it writes its transition. That
/// call is the deterministic interleave point between snapshot and write.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InterleavedOperatorAction {
    Reset,
    Bypass,
}

struct InterleavingDispatch {
    delegate: FakeDispatch,
    store: std::rc::Rc<Store>,
    action: InterleavedOperatorAction,
    done: Cell<bool>,
}

impl RoutineDispatch for InterleavingDispatch {
    fn submit(&self, dir: &Path, job: &str, actor: &str, slot: &str) -> Result<String, OrbitError> {
        self.delegate.submit(dir, job, actor, slot)
    }

    fn run_state(&self, dir: &Path, run_id: &str) -> Option<JobRunState> {
        self.delegate.run_state(dir, run_id)
    }

    fn run_owner_liveness(&self, dir: &Path, run_id: &str) -> RunOwnerLiveness {
        self.delegate.run_owner_liveness(dir, run_id)
    }

    fn host_orbit_build(&self) -> Option<String> {
        if !self.done.get() {
            self.done.set(true);
            let acted = match self.action {
                InterleavedOperatorAction::Reset => {
                    orbit_automation::routines::breaker::reset_breaker(
                        &self.store,
                        "hourly",
                        "human:test",
                    )
                    .expect("operator reset")
                }
                InterleavedOperatorAction::Bypass => {
                    orbit_automation::routines::breaker::request_breaker_bypass(
                        &self.store,
                        "hourly",
                        "human:test",
                    )
                    .expect("operator bypass")
                }
            };
            assert!(acted, "operator action applies to the open breaker");
        }
        Some("1.0.0".into())
    }
}

/// Build a validated routine with the common knobs the tests vary.
fn routine(name: &str, overlap: &str) -> LoadedRoutine {
    let yaml = format!(
        "schemaVersion: 1\n\
         name: {name}\n\
         enabled: true\n\
         trigger:\n  cron: \"* * * * *\"\n\
         target: job:noop\n\
         policy:\n  timeout_minutes: 10\n  overlap: {overlap}\n  \
         retries: {{ max: 0, backoff_minutes: 1 }}\n"
    );
    LoadedRoutine {
        definition: parse_routine_yaml(&yaml).expect("valid routine yaml"),
        origin: RoutineOrigin::Workspace,
        source_workspace: "polaris".to_string(),
        source_orbit_dir: PathBuf::from(SOURCE_DIR),
        path: PathBuf::from(format!("{SOURCE_DIR}/routines/{name}.yaml")),
    }
}

pub(super) fn collection(routines: Vec<LoadedRoutine>) -> RoutineCollection {
    RoutineCollection {
        routines,
        ..RoutineCollection::default()
    }
}

pub(super) fn ts(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, s)
        .single()
        .expect("valid ts")
}

pub(super) fn fires(store: &Store, name: &str) -> Vec<RoutineFireRecord> {
    store
        .read()
        .unwrap()
        .routine()
        .recent_fires(name, 32)
        .expect("recent fires")
}

/// A dispatch that overruns the tick deadline: finish the in-flight fire, then
/// leave the next workspace's cursor and history untouched for the next tick.
#[test]
fn a_dispatch_that_exhausts_the_deadline_defers_the_following_workspace() {
    struct BlockingDispatch {
        delegate: FakeDispatch,
        deadline: std::time::Instant,
    }
    impl RoutineDispatch for BlockingDispatch {
        fn submit(
            &self,
            dir: &Path,
            job: &str,
            actor: &str,
            slot: &str,
        ) -> Result<String, OrbitError> {
            std::thread::sleep(
                self.deadline
                    .saturating_duration_since(std::time::Instant::now())
                    + std::time::Duration::from_millis(20),
            );
            self.delegate.submit(dir, job, actor, slot)
        }
        fn run_state(&self, _: &Path, _: &str) -> Option<JobRunState> {
            None
        }
        fn run_owner_liveness(&self, _: &Path, _: &str) -> RunOwnerLiveness {
            RunOwnerLiveness::Unknown
        }
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let first = routine("first", "forbid");
    let mut next = routine("next", "forbid");
    next.source_workspace = "following".into();
    next.source_orbit_dir = "/following/.orbit".into();
    let baseline = ts(2026, 1, 1, 0, 0, 0).to_rfc3339();
    for name in ["first", "next"] {
        store
            .write(|tx| tx.routine().insert_cursor(name, &baseline))
            .unwrap();
    }
    let next_cursor = store.read().unwrap().routine().cursor("next").unwrap();
    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_millis(100);
    let dispatch = BlockingDispatch {
        delegate: FakeDispatch::default(),
        deadline,
    };
    let reports = run_sweep_core(
        &store,
        &collection(vec![first, next]),
        &dispatch,
        SweepOptions::default(),
        ts(2026, 1, 1, 0, 1, 0),
        deadline,
    )
    .unwrap();
    assert_eq!(
        reports[0].action, "fired",
        "in-flight dispatch finishes and is recorded"
    );
    assert_eq!(reports[1].source, "following");
    assert_eq!(reports[1].reason.as_deref(), Some("tick_deadline"));
    assert_eq!(dispatch.delegate.submit_count(), 1);
    assert_eq!(
        store.read().unwrap().routine().cursor("next").unwrap(),
        next_cursor
    );
    assert!(fires(&store, "next").is_empty());
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

/// Seed an `overlap: forbid` routine with one dispatched fire whose run is
/// marked `interrupted`, and return the store, dispatch, collection, and the
/// seeded slot. The fire is created at its slot, so a sweep shortly after it is
/// inside the policy timeout.
fn interrupted_forbid_fixture(
    liveness: RunOwnerLiveness,
) -> (Store, FakeDispatch, RoutineCollection, String) {
    let store = Store::open_in_memory().expect("in-memory store");
    let dispatch = FakeDispatch::default();
    let coll = collection(vec![routine("job", "forbid")]);

    store
        .write(|tx| {
            tx.routine()
                .insert_cursor("job", &ts(2026, 1, 1, 0, 0, 0).to_rfc3339())
        })
        .unwrap();
    let slot = ts(2026, 1, 1, 0, 5, 0).to_rfc3339();
    orbit_automation::routines::sweep::record_fire_intent(
        &store,
        &RoutineFireIntentParams {
            routine_name: "job".to_string(),
            slot: slot.clone(),
            attempt: 1,
            source_workspace: "polaris".to_string(),
        },
        true,
        ts(2026, 1, 1, 0, 5, 0),
    )
    .unwrap();
    store
        .write(|tx| {
            tx.routine().update_fire(
                ("job", &slot, 1),
                RoutineFireState::Dispatched,
                Some("condemned"),
                None,
            )
        })
        .unwrap();

    // Condemned to `interrupted`. Marking a run interrupted attaches no
    // teardown, so this says nothing about whether the worker stopped.
    dispatch
        .states
        .borrow_mut()
        .insert("condemned".into(), JobRunState::Interrupted);
    dispatch
        .liveness
        .borrow_mut()
        .insert("condemned".into(), liveness);
    (store, dispatch, coll, slot)
}

/// The defect: a false interrupt used to resolve the fire, which released the
/// `overlap: forbid` slot and admitted a second instance against the same
/// surface while the first was still executing.
#[test]
fn interrupted_run_still_executing_keeps_the_forbid_slot_held() {
    let (store, dispatch, coll, slot) = interrupted_forbid_fixture(RunOwnerLiveness::Alive);

    let reports = run_sweep_core(
        &store,
        &coll,
        &dispatch,
        SweepOptions::default(),
        ts(2026, 1, 1, 0, 6, 20),
        super::sweep_deadline(),
    )
    .unwrap();

    assert_eq!(reports[0].action, "skipped");
    assert_eq!(reports[0].reason.as_deref(), Some("overlap_in_flight"));
    assert_eq!(
        dispatch.submit_count(),
        0,
        "no second instance while the condemned run's worker is still alive"
    );
    let seeded = fires(&store, "job")
        .into_iter()
        .find(|fire| fire.slot == slot)
        .unwrap();
    assert_eq!(
        seeded.state,
        RoutineFireState::Dispatched,
        "the fire holding the slot must stay unresolved"
    );
}

/// The counterpart the fix must not break: a genuinely stopped run still
/// releases its slot, exactly as before.
#[test]
fn interrupted_run_that_genuinely_stopped_releases_the_forbid_slot() {
    let (store, dispatch, coll, slot) = interrupted_forbid_fixture(RunOwnerLiveness::Stopped);

    let reports = run_sweep_core(
        &store,
        &coll,
        &dispatch,
        SweepOptions::default(),
        ts(2026, 1, 1, 0, 6, 20),
        super::sweep_deadline(),
    )
    .unwrap();

    assert_eq!(reports[0].action, "fired");
    assert_eq!(dispatch.submit_count(), 1);
    let seeded = fires(&store, "job")
        .into_iter()
        .find(|fire| fire.slot == slot)
        .unwrap();
    assert_eq!(seeded.state, RoutineFireState::Failed);
    assert_eq!(seeded.detail.as_deref(), Some("run interrupted"));
}

/// Holding the slot is bounded, not permanent: an owner that never becomes
/// conclusively stopped is still reclaimed by the policy timeout, the same
/// bound every genuinely in-flight run already lives under.
#[test]
fn interrupted_run_with_unprobeable_owner_is_reclaimed_at_the_policy_timeout() {
    if super::isolated(
        "routine_sweep::interrupted_run_with_unprobeable_owner_is_reclaimed_at_the_policy_timeout",
    ) {
        return;
    }
    let (store, dispatch, coll, slot) = interrupted_forbid_fixture(RunOwnerLiveness::Unknown);

    // Past the routine's 10-minute policy timeout, measured from the fire's
    // real-clock `created_at`. The seeded slot is months behind that clock.
    // A `missed_run: skip` gap that long is recorded in bounded batches before
    // the next dispatch, so move the cursor next to `now` and let this pass
    // show the timeout release itself.
    let now = Utc::now() + Duration::minutes(20);
    let recent = now
        - Duration::seconds(i64::from(now.second()))
        - Duration::nanoseconds(i64::from(now.nanosecond()))
        - Duration::minutes(1);
    store
        .connection()
        .lock()
        .expect("store")
        .execute(
            "UPDATE routine_cursors SET last_slot = ?1 WHERE routine_name = 'job'",
            [recent.to_rfc3339()],
        )
        .expect("move cursor near now");
    let reports = run_sweep_core(
        &store,
        &coll,
        &dispatch,
        SweepOptions::default(),
        now,
        super::sweep_deadline(),
    )
    .unwrap();

    assert_eq!(reports[0].action, "fired");
    let seeded = fires(&store, "job")
        .into_iter()
        .find(|fire| fire.slot == slot)
        .unwrap();
    assert_eq!(seeded.state, RoutineFireState::TimedOut);
}

pub(super) fn routine_spec(
    name: &str,
    cron: &str,
    missed_run: &str,
    overlap: &str,
    job: &str,
    retries: (u32, u32),
    timeout_minutes: u32,
) -> LoadedRoutine {
    let (retries_max, backoff_minutes) = retries;
    let yaml = format!(
        "schemaVersion: 1\n\
         name: {name}\n\
         enabled: true\n\
         trigger:\n  cron: \"{cron}\"\n  missed_run: {missed_run}\n\
         target: job:{job}\n\
         policy:\n  timeout_minutes: {timeout_minutes}\n  overlap: {overlap}\n  \
         retries: {{ max: {retries_max}, backoff_minutes: {backoff_minutes} }}\n"
    );
    LoadedRoutine {
        definition: parse_routine_yaml(&yaml).expect("valid routine yaml"),
        origin: RoutineOrigin::Workspace,
        source_workspace: "polaris".to_string(),
        source_orbit_dir: PathBuf::from(SOURCE_DIR),
        path: PathBuf::from(format!("{SOURCE_DIR}/routines/{name}.yaml")),
    }
}

pub(super) fn claim(
    store: &Store,
    name: &str,
    slot: DateTime<Utc>,
    state: RoutineFireState,
    detail: Option<&str>,
) {
    let created_at = slot;
    let slot = slot.to_rfc3339();
    orbit_automation::routines::sweep::record_fire_intent(
        store,
        &RoutineFireIntentParams {
            routine_name: name.to_string(),
            slot: slot.clone(),
            attempt: 1,
            source_workspace: "polaris".to_string(),
        },
        true,
        created_at,
    )
    .expect("claim slot");
    if state == RoutineFireState::Dispatched {
        store
            .write(|tx| {
                tx.routine().update_fire(
                    (name, &slot, 1),
                    RoutineFireState::Dispatched,
                    Some("live"),
                    None,
                )
            })
            .expect("dispatch");
        return;
    }
    store
        .write(|tx| {
            tx.routine()
                .update_fire((name, &slot, 1), state, None, detail)
        })
        .expect("outcome");
}

/// A catch-up routine dispatches the latest missed slot once. A sibling that
/// kept `missed_run: skip`, even on the same job, records each missed slot
/// and does not dispatch.
#[test]
fn catch_up_once_fires_one_makeup_and_skip_records_each_missed_slot() {
    // Cron is host-local. The child pins UTC so the asserted slots stay stable.
    if super::isolated(
        "routine_sweep::catch_up_once_fires_one_makeup_and_skip_records_each_missed_slot",
    ) {
        return;
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let catch_up = routine_spec(
        "worktree-gc",
        "0 * * * *",
        "catch_up_once",
        "forbid",
        "worktree_gc_pipeline",
        (0, 1),
        30,
    );
    let skip = routine_spec(
        "operator-skip",
        "0 * * * *",
        "skip",
        "forbid",
        "worktree_gc_pipeline",
        (0, 1),
        30,
    );
    let baseline = ts(2026, 10, 14, 20, 0, 0).to_rfc3339();
    for name in ["worktree-gc", "operator-skip"] {
        store
            .write(|tx| tx.routine().insert_cursor(name, &baseline))
            .expect("baseline");
    }
    let dispatch = FakeDispatch::default();
    let now = ts(2026, 10, 15, 18, 30, 0);
    let reports = run_sweep_core(
        &store,
        &collection(vec![catch_up, skip]),
        &dispatch,
        SweepOptions::default(),
        now,
        super::sweep_deadline(),
    )
    .unwrap();
    assert_eq!(
        dispatch.submit_count(),
        1,
        "one make-up, not one per missed hour"
    );
    let gc = reports
        .iter()
        .find(|report| report.routine == "worktree-gc")
        .unwrap();
    assert_eq!(gc.action, "fired");
    assert_eq!(
        gc.slot.as_deref(),
        Some(ts(2026, 10, 15, 18, 0, 0).to_rfc3339().as_str())
    );
    let skipped = reports
        .iter()
        .find(|report| report.routine == "operator-skip")
        .unwrap();
    assert_eq!(skipped.action, "skipped");
    assert_eq!(
        skipped.reason.as_deref(),
        Some("missed_run: skip (reason not known)")
    );
    let gc_fires = fires(&store, "worktree-gc");
    assert_eq!(gc_fires.len(), 1);
    assert!(
        gc_fires
            .iter()
            .all(|fire| fire.state != RoutineFireState::Skipped)
    );
    let skip_fires = fires(&store, "operator-skip");
    assert_eq!(
        skip_fires.len(),
        22,
        "every missed hour from 21:00 through 18:00"
    );
    assert!(skip_fires.iter().all(|fire| {
        fire.state == RoutineFireState::Skipped
            && fire.detail.as_deref() == Some("missed_run: skip (reason not known)")
    }));

    let catch_up = routine_spec(
        "worktree-gc",
        "0 * * * *",
        "catch_up_once",
        "forbid",
        "worktree_gc_pipeline",
        (0, 1),
        30,
    );
    let skip = routine_spec(
        "operator-skip",
        "0 * * * *",
        "skip",
        "forbid",
        "worktree_gc_pipeline",
        (0, 1),
        30,
    );
    let again = run_sweep_core(
        &store,
        &collection(vec![catch_up, skip]),
        &dispatch,
        SweepOptions::default(),
        now,
        super::sweep_deadline(),
    )
    .unwrap();
    assert_eq!(dispatch.submit_count(), 1);
    assert!(again.iter().all(|report| report.action != "fired"));
    assert_eq!(fires(&store, "operator-skip").len(), 22);
}

/// A forbid routine whose fire is still running does not start another one
/// when newer skipped rows, or several later slots, would otherwise look due.
#[test]
fn overlap_forbid_holds_across_newer_skipped_slots() {
    if super::isolated("routine_sweep::overlap_forbid_holds_across_newer_skipped_slots") {
        return;
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let job = routine_spec("ship", "* * * * *", "skip", "forbid", "noop", (0, 1), 120);
    store
        .write(|tx| {
            tx.routine()
                .insert_cursor("ship", &ts(2026, 1, 1, 0, 0, 0).to_rfc3339())
        })
        .unwrap();
    claim(
        &store,
        "ship",
        ts(2026, 1, 1, 0, 5, 0),
        RoutineFireState::Dispatched,
        None,
    );
    for minute in [6, 7] {
        claim(
            &store,
            "ship",
            ts(2026, 1, 1, 0, minute, 0),
            RoutineFireState::Skipped,
            Some("missed_run: skip"),
        );
    }
    let dispatch = FakeDispatch::default();
    dispatch
        .states
        .borrow_mut()
        .insert("live".into(), JobRunState::Running);
    dispatch
        .liveness
        .borrow_mut()
        .insert("live".into(), RunOwnerLiveness::Alive);
    let before = fires(&store, "ship").len();
    let reports = run_sweep_core(
        &store,
        &collection(vec![job]),
        &dispatch,
        SweepOptions::default(),
        ts(2026, 1, 1, 0, 20, 0),
        super::sweep_deadline(),
    )
    .unwrap();
    assert_eq!(dispatch.submit_count(), 0);
    assert_eq!(reports[0].reason.as_deref(), Some("overlap_in_flight"));
    assert_eq!(fires(&store, "ship").len(), before);
    assert_eq!(
        fires(&store, "ship")
            .into_iter()
            .filter(|fire| !fire.state.is_terminal())
            .count(),
        1
    );
}

/// Skip rows newer than a failed fire must not consume the retry budget's view
/// of that fire, and a later gap must not record more skips while the retry
/// is still owed.
#[test]
fn failed_fire_with_retry_budget_survives_skipped_slots() {
    if super::isolated("routine_sweep::failed_fire_with_retry_budget_survives_skipped_slots") {
        return;
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let job = routine_spec("hourly", "0 * * * *", "skip", "forbid", "noop", (2, 1), 30);
    store
        .write(|tx| {
            tx.routine()
                .insert_cursor("hourly", &ts(2026, 1, 1, 0, 0, 0).to_rfc3339())
        })
        .unwrap();
    let failed_slot = ts(2026, 1, 1, 0, 0, 0);
    claim(
        &store,
        "hourly",
        failed_slot,
        RoutineFireState::Failed,
        Some("dispatch failed"),
    );
    for hour in [1, 2, 3] {
        claim(
            &store,
            "hourly",
            ts(2026, 1, 1, hour, 0, 0),
            RoutineFireState::Skipped,
            Some("missed_run: skip"),
        );
    }
    store
        .connection()
        .lock()
        .expect("store")
        .execute(
            "UPDATE routine_fires SET updated_at = '2026-01-01T00:10:00+00:00' \
             WHERE routine_name = 'hourly' AND state = 'failed'",
            [],
        )
        .expect("backdate failure");
    let dispatch = FakeDispatch::default();
    let reports = run_sweep_core(
        &store,
        &collection(vec![job]),
        &dispatch,
        SweepOptions::default(),
        ts(2026, 1, 1, 3, 30, 0),
        super::sweep_deadline(),
    )
    .unwrap();
    assert_eq!(reports[0].action, "retry_fired");
    assert_eq!(dispatch.submit_count(), 1);
    assert_eq!(
        store
            .read()
            .unwrap()
            .routine()
            .cursor("hourly")
            .unwrap()
            .unwrap()
            .last_slot
            .as_deref(),
        Some(ts(2026, 1, 1, 3, 0, 0).to_rfc3339().as_str()),
        "retrying an older slot must not rewind the cursor"
    );
    let retry = fires(&store, "hourly")
        .into_iter()
        .find(|fire| fire.slot == failed_slot.to_rfc3339() && fire.attempt == 2)
        .unwrap();
    assert_eq!(retry.state, RoutineFireState::Dispatched);

    let store = Store::open_in_memory().expect("in-memory store");
    let job = routine_spec("hourly", "0 * * * *", "skip", "forbid", "noop", (2, 30), 30);
    store
        .write(|tx| {
            tx.routine()
                .insert_cursor("hourly", &ts(2026, 1, 1, 0, 0, 0).to_rfc3339())
        })
        .unwrap();
    claim(
        &store,
        "hourly",
        ts(2026, 1, 1, 0, 0, 0),
        RoutineFireState::Failed,
        Some("dispatch failed"),
    );
    store
        .connection()
        .lock()
        .expect("store")
        .execute(
            "UPDATE routine_fires SET updated_at = '2026-01-01T03:20:00+00:00' \
             WHERE routine_name = 'hourly' AND state = 'failed'",
            [],
        )
        .expect("keep the failure inside its backoff");
    let dispatch = FakeDispatch::default();
    let reports = run_sweep_core(
        &store,
        &collection(vec![job]),
        &dispatch,
        SweepOptions::default(),
        ts(2026, 1, 1, 3, 30, 0),
        super::sweep_deadline(),
    )
    .unwrap();
    assert_eq!(dispatch.submit_count(), 0);
    assert_eq!(reports[0].action, "skipped");
    assert_eq!(reports[0].reason.as_deref(), Some("not_due"));
    assert_eq!(
        fires(&store, "hourly").len(),
        1,
        "no skip row while a retry is owed"
    );
}

/// A long gap is recorded oldest-first in a bounded batch. The natural slot
/// waits until that batch has caught the cursor up.
#[test]
fn skip_records_a_bounded_batch_before_the_next_natural_fire() {
    if super::isolated("routine_sweep::skip_records_a_bounded_batch_before_the_next_natural_fire") {
        return;
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let first = routine_spec("minute", "* * * * *", "skip", "allow", "noop", (0, 1), 30);
    store
        .write(|tx| {
            tx.routine()
                .insert_cursor("minute", &ts(2026, 1, 1, 0, 0, 0).to_rfc3339())
        })
        .unwrap();
    let dispatch = FakeDispatch::default();
    let now = ts(2026, 1, 1, 2, 0, 30);
    let reports = run_sweep_core(
        &store,
        &collection(vec![first]),
        &dispatch,
        SweepOptions::default(),
        now,
        super::sweep_deadline(),
    )
    .unwrap();
    assert_eq!(dispatch.submit_count(), 0);
    assert_eq!(
        reports[0].reason.as_deref(),
        Some("missed_run: skip (reason not known)")
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .routine()
            .recent_fires("minute", 80)
            .unwrap()
            .len(),
        64
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .routine()
            .cursor("minute")
            .unwrap()
            .unwrap()
            .last_slot
            .as_deref(),
        Some(ts(2026, 1, 1, 1, 4, 0).to_rfc3339().as_str())
    );

    let second = routine_spec("minute", "* * * * *", "skip", "allow", "noop", (0, 1), 30);
    let reports = run_sweep_core(
        &store,
        &collection(vec![second]),
        &dispatch,
        SweepOptions::default(),
        now,
        super::sweep_deadline(),
    )
    .unwrap();
    assert_eq!(dispatch.submit_count(), 1);
    assert_eq!(reports[0].action, "fired");
    assert_eq!(
        reports[0].slot.as_deref(),
        Some(ts(2026, 1, 1, 2, 0, 0).to_rfc3339().as_str())
    );
}

/// A state-triggered routine shaped like the seeded task-pilot definition.
pub(super) fn state_routine(name: &str, kind: &str) -> LoadedRoutine {
    let yaml = format!(
        r#"schemaVersion: 1
name: {name}
enabled: true
trigger:
  state:
    kind: {kind}
    owner_machine: hm_test
    branch: agent-main
    debounce_minutes: 2
    max_wait_minutes: 10
    max_items: 50
    batch_size: 5
    retries: 1
    deadline_minutes: 90
target: job:task_pilot_pipeline
policy:
  timeout_minutes: 90
  overlap: forbid
  retries: {{ max: 1, backoff_minutes: 5 }}
"#
    );
    LoadedRoutine {
        definition: parse_routine_yaml(&yaml).expect("valid state routine yaml"),
        origin: RoutineOrigin::Workspace,
        source_workspace: "polaris".to_string(),
        source_orbit_dir: PathBuf::from(SOURCE_DIR),
        path: PathBuf::from(format!("{SOURCE_DIR}/routines/{name}.yaml")),
    }
}

/// The migration guard keeps the cases it was written for: a temporal routine
/// and a state routine on one target, or two state routines of one kind, still
/// skip each other as duplicate owners. [ORB-11331]
#[test]
fn temporal_and_same_kind_state_routines_on_one_target_still_skip_as_duplicates() {
    let store = Store::open_in_memory().expect("in-memory store");
    let temporal_and_state = collection(vec![
        routine_spec(
            "temporal-pilot",
            "0 * * * *",
            "skip",
            "allow",
            "task_pilot_pipeline",
            (0, 1),
            30,
        ),
        state_routine("task-pilot", "preparation_eligible"),
    ]);
    let same_kind = collection(vec![
        state_routine("task-pilot", "preparation_eligible"),
        state_routine("task-pilot-copy", "preparation_eligible"),
    ]);

    for coll in [temporal_and_state, same_kind] {
        let reports = run_sweep_core(
            &store,
            &coll,
            &FakeDispatch::default(),
            SweepOptions::default(),
            ts(2026, 1, 1, 0, 0, 0),
            super::sweep_deadline(),
        )
        .unwrap();

        for report in &reports {
            assert_eq!(report.action, "skipped", "{}", report.routine);
            assert_eq!(
                report.reason.as_deref(),
                Some("duplicate_routine_ownership"),
                "{}",
                report.routine
            );
        }
    }
}

/// [ORB-25103] resident-cycle-orbit failed at launch on every fire for days
/// because nothing stopped the sweep. Three identical failures trip the
/// breaker; it holds through its backoff, a failed trial re-opens it with a
/// longer backoff, a new Orbit build admits a trial at once, and a
/// successful trial closes it.
#[test]
fn repeated_identical_failures_open_the_routine_breaker_until_a_trial_succeeds() {
    use orbit_automation::routines::breaker::BREAKER_OPEN_REASON;
    use orbit_store::contract::RoutineBreakerState;

    let store = Store::open_in_memory().expect("in-memory store");
    let coll = collection(vec![routine("job", "forbid")]);
    let dispatch = FlakyDispatch::default();
    dispatch.failing.set(true);
    *dispatch.build.borrow_mut() = "1.0.0".into();
    // Fire rows are stamped with the real clock; a sweep `now` in their past
    // keeps a dispatched trial inside its policy timeout.
    let base = (Utc::now() - Duration::hours(1))
        .with_second(0)
        .and_then(|at| at.with_nanosecond(0))
        .expect("minute boundary");
    store
        .write(|tx| tx.routine().insert_cursor("job", &base.to_rfc3339()))
        .unwrap();
    let at = |minutes: i64| base + Duration::minutes(minutes);
    let sweep = |minutes: i64| {
        let reports = run_sweep_core(
            &store,
            &coll,
            &dispatch,
            SweepOptions::default(),
            at(minutes),
            super::sweep_deadline(),
        )
        .expect("sweep");
        reports.into_iter().next().expect("one routine row")
    };
    let breaker = || {
        store
            .read()
            .unwrap()
            .routine()
            .breakers()
            .unwrap()
            .remove("job")
    };

    for minute in 1..=3 {
        assert_eq!(
            sweep(minute).action,
            "error",
            "minute {minute} fires and fails"
        );
    }
    let held = sweep(4);
    assert_eq!(held.reason.as_deref(), Some(BREAKER_OPEN_REASON));
    let tripped = breaker().expect("trip recorded");
    assert_eq!(tripped.state, RoutineBreakerState::Open);
    assert_eq!(tripped.error_class.as_deref(), Some("dispatch_failed"));
    assert_eq!(tripped.trips, 1);
    assert_eq!(sweep(10).reason.as_deref(), Some(BREAKER_OPEN_REASON));
    assert_eq!(dispatch.attempts.get(), 3, "an open breaker fires nothing");

    // The 15-minute backoff admits one trial; it fails and re-opens longer.
    assert_eq!(sweep(19).action, "error", "trial fire");
    assert_eq!(sweep(20).reason.as_deref(), Some(BREAKER_OPEN_REASON));
    let reopened = breaker().expect("re-open recorded");
    assert_eq!(reopened.trips, 2);
    assert_eq!(
        reopened.next_trial_at.as_deref(),
        Some(at(50).to_rfc3339().as_str()),
        "the second backoff doubles to 30 minutes"
    );
    assert_eq!(sweep(21).reason.as_deref(), Some(BREAKER_OPEN_REASON));
    assert_eq!(dispatch.attempts.get(), 4);

    // A deploy admits a trial before the backoff; its success closes it.
    *dispatch.build.borrow_mut() = "1.0.1".into();
    dispatch.failing.set(false);
    let trial = sweep(22);
    assert_eq!(trial.action, "fired", "version-change trial");
    let run_id = trial.run_id.expect("trial run");
    assert_eq!(sweep(23).reason.as_deref(), Some("breaker_trial_in_flight"));
    dispatch
        .delegate
        .states
        .borrow_mut()
        .insert(run_id, JobRunState::Success);
    assert_eq!(sweep(24).action, "fired", "closed breaker fires as usual");
    assert_eq!(
        breaker().expect("row kept").state,
        RoutineBreakerState::Closed
    );
    let events: Vec<String> = store
        .read()
        .unwrap()
        .routine()
        .breaker_events("job", 10)
        .unwrap()
        .into_iter()
        .rev()
        .map(|event| event.event)
        .collect();
    assert_eq!(
        events,
        ["tripped", "trial", "reopened", "trial", "closed"],
        "one recorded event per transition, not one per fire"
    );
}

/// A pending newer fire has not failed yet and must stop the failure streak
/// from tripping a breaker on older failures.
#[test]
fn in_flight_fire_prevents_trip_until_its_outcome_is_known() {
    let store = Store::open_in_memory().expect("in-memory store");
    let coll = collection(vec![routine("job", "allow")]);
    let dispatch = FakeDispatch::default();
    let now = Utc::now();
    store
        .write(|tx| {
            tx.routine()
                .insert_cursor("job", &(now - Duration::hours(1)).to_rfc3339())
        })
        .expect("baseline");

    for minute in 1..=3 {
        let slot = (now - Duration::minutes(10 - minute)).to_rfc3339();
        orbit_automation::routines::sweep::record_fire_intent(
            &store,
            &RoutineFireIntentParams {
                routine_name: "job".into(),
                slot: slot.clone(),
                attempt: 1,
                source_workspace: "polaris".into(),
            },
            true,
            now - Duration::minutes(10 - minute),
        )
        .expect("failure intent");
        store
            .write(|tx| {
                tx.routine().update_fire(
                    ("job", &slot, 1),
                    RoutineFireState::Failed,
                    None,
                    Some("dispatch failed"),
                )
            })
            .expect("failure outcome");
    }

    let in_flight_slot = (now - Duration::minutes(1)).to_rfc3339();
    orbit_automation::routines::sweep::record_fire_intent(
        &store,
        &RoutineFireIntentParams {
            routine_name: "job".into(),
            slot: in_flight_slot.clone(),
            attempt: 1,
            source_workspace: "polaris".into(),
        },
        true,
        now - Duration::minutes(1),
    )
    .expect("in-flight intent");
    store
        .write(|tx| {
            tx.routine().update_fire(
                ("job", &in_flight_slot, 1),
                RoutineFireState::Dispatched,
                Some("in-flight"),
                None,
            )
        })
        .expect("in-flight dispatch");
    dispatch
        .states
        .borrow_mut()
        .insert("in-flight".into(), JobRunState::Running);
    dispatch
        .liveness
        .borrow_mut()
        .insert("in-flight".into(), RunOwnerLiveness::Alive);

    run_sweep_core(
        &store,
        &coll,
        &dispatch,
        SweepOptions::default(),
        now,
        super::sweep_deadline(),
    )
    .expect("sweep");

    assert!(
        store
            .read()
            .unwrap()
            .routine()
            .breakers()
            .expect("breaker rows")
            .is_empty(),
        "a newer unresolved fire prevents older failures from counting as consecutive"
    );
}

/// [ORB-25103] review F2: a bypass only armed the trial, so an hourly routine
/// bypassed between slots waited for its next slot. The next sweep must fire
/// it once now, and leave its cursor and scheduled slots to fire as usual.
#[test]
fn bypass_fires_an_hourly_routine_between_slots_without_consuming_a_slot() {
    use orbit_automation::routines::breaker::BREAKER_OPEN_REASON;
    use orbit_store::contract::{RoutineBreakerEvent, RoutineBreakerRecord, RoutineBreakerState};

    let store = Store::open_in_memory().expect("in-memory store");
    let coll = collection(vec![routine_spec(
        "hourly",
        "0 * * * *",
        "skip",
        "forbid",
        "noop",
        (0, 1),
        120,
    )]);
    let dispatch = FakeDispatch::default();
    let base = (Utc::now() - Duration::hours(3))
        .with_minute(0)
        .and_then(|at| at.with_second(0))
        .and_then(|at| at.with_nanosecond(0))
        .expect("hour boundary");
    let at = |minutes: i64| base + Duration::minutes(minutes);
    store
        .write(|tx| tx.routine().insert_cursor("hourly", &base.to_rfc3339()))
        .expect("baseline");
    store
        .write(|tx| {
            tx.routine().put_breaker(&RoutineBreakerRecord {
                routine_name: "hourly".into(),
                source_workspace: "polaris".into(),
                state: RoutineBreakerState::Open,
                error_class: Some("dispatch_failed".into()),
                last_run_id: None,
                tripped_at: Some(base.to_rfc3339()),
                trips: 1,
                next_trial_at: Some((base + Duration::days(1)).to_rfc3339()),
                orbit_build: None,
                trial_started_at: None,
                trial_reason: None,
                bypass_requested_at: None,
                floor_at: None,
                updated_at: base.to_rfc3339(),
            })?;
            tx.routine().insert_breaker_event(&RoutineBreakerEvent {
                routine_name: "hourly".into(),
                event: "tripped".into(),
                actor: "sweep".into(),
                detail: Some("dispatch_failed".into()),
                run_id: None,
                at: base.to_rfc3339(),
            })
        })
        .expect("seed open breaker");
    let sweep = |minutes: i64| {
        run_sweep_core(
            &store,
            &coll,
            &dispatch,
            SweepOptions::default(),
            at(minutes),
            super::sweep_deadline(),
        )
        .expect("sweep")
        .into_iter()
        .next()
        .expect("one routine row")
    };

    assert_eq!(sweep(30).reason.as_deref(), Some(BREAKER_OPEN_REASON));
    assert!(
        orbit_automation::routines::breaker::request_breaker_bypass(&store, "hourly", "human:test")
            .expect("bypass")
    );

    let bypass = sweep(31);
    assert_eq!(bypass.action, "fired", "bypass fires between hourly slots");
    assert_eq!(bypass.reason.as_deref(), Some("breaker_bypass"));
    let run_id = bypass.run_id.expect("bypass run");
    assert_eq!(dispatch.submit_count(), 1);
    assert_eq!(
        store
            .read()
            .unwrap()
            .routine()
            .cursor("hourly")
            .expect("cursor")
            .expect("cursor row")
            .last_slot,
        None,
        "the bypass fire consumes no scheduled slot"
    );
    let fires = store
        .read()
        .unwrap()
        .routine()
        .recent_fires("hourly", 10)
        .expect("fires");
    assert_eq!(fires.len(), 1, "no slot is recorded as skipped: {fires:?}");

    dispatch
        .states
        .borrow_mut()
        .insert(run_id, JobRunState::Success);
    assert_eq!(sweep(32).reason.as_deref(), Some("not_due"));
    assert_eq!(
        store.read().unwrap().routine().breakers().unwrap()["hourly"].state,
        RoutineBreakerState::Closed,
        "the successful bypass trial closes the breaker"
    );
    assert_eq!(dispatch.submit_count(), 1, "no second fire before the slot");

    let scheduled = sweep(60);
    assert_eq!(
        scheduled.action, "fired",
        "the next hourly slot still fires"
    );
    assert_eq!(
        scheduled.slot.as_deref(),
        Some(at(60).to_rfc3339().as_str())
    );
}

fn interleaving_fixture(
    action: InterleavedOperatorAction,
) -> (
    std::rc::Rc<Store>,
    RoutineCollection,
    InterleavingDispatch,
    DateTime<Utc>,
) {
    use orbit_store::contract::{RoutineBreakerEvent, RoutineBreakerRecord, RoutineBreakerState};

    let store = std::rc::Rc::new(Store::open_in_memory().expect("in-memory store"));
    let coll = collection(vec![routine_spec(
        "hourly",
        "0 * * * *",
        "skip",
        "forbid",
        "noop",
        (0, 1),
        120,
    )]);
    let base = (Utc::now() - Duration::hours(3))
        .with_minute(0)
        .and_then(|at| at.with_second(0))
        .and_then(|at| at.with_nanosecond(0))
        .expect("hour boundary");
    store
        .write(|tx| tx.routine().insert_cursor("hourly", &base.to_rfc3339()))
        .expect("baseline");
    store
        .write(|tx| {
            tx.routine().put_breaker(&RoutineBreakerRecord {
                routine_name: "hourly".into(),
                source_workspace: "polaris".into(),
                state: RoutineBreakerState::Open,
                error_class: Some("dispatch_failed".into()),
                last_run_id: None,
                tripped_at: Some(base.to_rfc3339()),
                trips: 1,
                next_trial_at: Some((base + Duration::minutes(15)).to_rfc3339()),
                orbit_build: Some("1.0.0".into()),
                trial_started_at: None,
                trial_reason: None,
                bypass_requested_at: None,
                floor_at: None,
                updated_at: base.to_rfc3339(),
            })?;
            tx.routine().insert_breaker_event(&RoutineBreakerEvent {
                routine_name: "hourly".into(),
                event: "tripped".into(),
                actor: "sweep".into(),
                detail: Some("dispatch_failed".into()),
                run_id: None,
                at: base.to_rfc3339(),
            })
        })
        .expect("seed open breaker");
    let dispatch = InterleavingDispatch {
        delegate: FakeDispatch::default(),
        store: store.clone(),
        action,
        done: Cell::new(false),
    };
    (store, coll, dispatch, base)
}

fn breaker_events(store: &Store) -> Vec<String> {
    store
        .read()
        .unwrap()
        .routine()
        .breaker_events("hourly", 10)
        .expect("breaker events")
        .into_iter()
        .rev()
        .map(|event| event.event)
        .collect()
}

/// A reset committed after the sweep snapshot but before its backoff-trial
/// transition must survive: the stale pass must not re-open the breaker or
/// lose the reset floor.
#[test]
fn operator_reset_committed_mid_sweep_is_not_undone_by_the_stale_pass() {
    use orbit_store::contract::RoutineBreakerState;

    let (store, coll, dispatch, base) = interleaving_fixture(InterleavedOperatorAction::Reset);
    let reports = run_sweep_core(
        &store,
        &coll,
        &dispatch,
        SweepOptions::default(),
        base + Duration::minutes(31),
        super::sweep_deadline(),
    )
    .expect("sweep");
    assert!(dispatch.done.get(), "the interleave actually happened");
    assert_eq!(reports[0].reason.as_deref(), Some("not_due"));
    assert_eq!(dispatch.delegate.submit_count(), 0);
    let breaker = &store
        .read()
        .unwrap()
        .routine()
        .breakers()
        .expect("breakers")["hourly"];
    assert_eq!(
        breaker.state,
        RoutineBreakerState::Closed,
        "the reset stays closed instead of being re-opened from the stale snapshot"
    );
    assert_eq!(breaker.trips, 0);
    assert!(
        breaker.floor_at.is_some(),
        "the reset floor survives: {breaker:?}"
    );
    assert_eq!(breaker.trial_started_at, None);
    assert_eq!(breaker_events(&store), ["tripped", "reset"]);
}

/// A bypass committed after the sweep snapshot but before its backoff-trial
/// transition must survive: the pass must fire the cron routine once now as
/// a bypass trial instead of arming a backoff trial and erasing the request.
#[test]
fn operator_bypass_committed_mid_sweep_still_fires_once_now() {
    let (store, coll, dispatch, base) = interleaving_fixture(InterleavedOperatorAction::Bypass);
    let reports = run_sweep_core(
        &store,
        &coll,
        &dispatch,
        SweepOptions::default(),
        base + Duration::minutes(31),
        super::sweep_deadline(),
    )
    .expect("sweep");
    assert!(dispatch.done.get(), "the interleave actually happened");
    assert_eq!(reports[0].action, "fired");
    assert_eq!(reports[0].reason.as_deref(), Some("breaker_bypass"));
    assert_eq!(dispatch.delegate.submit_count(), 1);
    assert_eq!(
        store
            .read()
            .unwrap()
            .routine()
            .cursor("hourly")
            .expect("cursor")
            .expect("cursor row")
            .last_slot,
        None,
        "the bypass fire consumes no scheduled slot"
    );
    let breaker = &store
        .read()
        .unwrap()
        .routine()
        .breakers()
        .expect("breakers")["hourly"];
    assert_eq!(breaker.trial_reason.as_deref(), Some("bypass"));
    assert!(breaker.trial_started_at.is_some(), "{breaker:?}");
    assert_eq!(breaker_events(&store), ["tripped", "bypass", "trial"]);
}

/// A routine that names a run binding fires through `submit_bound`. A
/// dispatcher that cannot issue bindings refuses the fire; it never falls
/// back to an unbound `submit`.
#[test]
fn a_routine_naming_a_binding_is_never_submitted_unbound() {
    let store = Store::open_in_memory().expect("in-memory store");
    let mut bound = routine("office", "allow");
    bound.definition.binding = Some("governor".to_string());
    bound
        .definition
        .validate()
        .expect("a cron routine may name a binding");
    store
        .write(|tx| {
            tx.routine()
                .insert_cursor("office", &ts(2026, 1, 1, 0, 0, 0).to_rfc3339())
        })
        .unwrap();
    let dispatch = FakeDispatch::default();
    let reports = run_sweep_core(
        &store,
        &collection(vec![bound]),
        &dispatch,
        SweepOptions::default(),
        ts(2026, 1, 1, 0, 1, 0),
        std::time::Instant::now() + std::time::Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(dispatch.submit_count(), 0, "{reports:?}");
    let recorded = fires(&store, "office");
    assert!(
        recorded
            .iter()
            .all(|fire| fire.state != RoutineFireState::Dispatched),
        "{recorded:?}"
    );
    assert!(
        recorded.iter().any(|fire| fire
            .detail
            .as_deref()
            .is_some_and(|error| error.contains("run_binding_dispatch_unauthorized"))),
        "{recorded:?}"
    );

    // Only a cron routine may name one.
    let mut state = state_routine("office-state", "preparation_eligible").definition;
    state.binding = Some("governor".to_string());
    assert!(state.validate().is_err());
}

/// A run that ends `skipped` or `held` used to hold the fire until the policy
/// timeout and then count against the breaker, and a dry run reported an open
/// breaker with a failed trial as ready to proceed.
#[test]
fn skipped_and_held_runs_settle_at_once_and_a_dry_run_reports_a_failed_trial_open() {
    use orbit_automation::routines::breaker::BREAKER_OPEN_REASON;
    use orbit_store::contract::{RoutineBreakerRecord, RoutineBreakerState};

    let coll = collection(vec![routine("job", "forbid")]);
    let slot = ts(2026, 1, 1, 0, 5, 0);
    let sweep = |store: &Store, dispatch: &FakeDispatch, options: SweepOptions| {
        run_sweep_core(
            store,
            &coll,
            dispatch,
            options,
            slot + Duration::seconds(20),
            super::sweep_deadline(),
        )
        .expect("sweep")
    };
    let seeded = |state: RoutineFireState| {
        let store = Store::open_in_memory().expect("in-memory store");
        store
            .write(|tx| tx.routine().insert_cursor("job", &slot.to_rfc3339()))
            .expect("baseline");
        claim(&store, "job", slot, state, None);
        store
    };

    for (run_state, detail) in [
        (JobRunState::Skipped, "run skipped"),
        (JobRunState::Held, "run held"),
    ] {
        let store = seeded(RoutineFireState::Dispatched);
        let dispatch = FakeDispatch::default();
        dispatch
            .states
            .borrow_mut()
            .insert("live".into(), run_state);

        sweep(&store, &dispatch, SweepOptions::default());

        let fire = &fires(&store, "job")[0];
        assert_eq!(fire.state, RoutineFireState::Skipped, "{run_state:?}");
        assert_eq!(fire.detail.as_deref(), Some(detail));
    }

    let store = seeded(RoutineFireState::Failed);
    store
        .write(|tx| {
            tx.routine().put_breaker(&RoutineBreakerRecord {
                routine_name: "job".into(),
                source_workspace: "polaris".into(),
                state: RoutineBreakerState::Open,
                error_class: Some("dispatch_failed".into()),
                last_run_id: None,
                tripped_at: Some(slot.to_rfc3339()),
                trips: 1,
                next_trial_at: Some(slot.to_rfc3339()),
                orbit_build: None,
                trial_started_at: Some(slot.to_rfc3339()),
                trial_reason: Some("backoff".into()),
                bypass_requested_at: None,
                floor_at: None,
                updated_at: slot.to_rfc3339(),
            })
        })
        .expect("seed failed trial");

    let reports = sweep(
        &store,
        &FakeDispatch::default(),
        SweepOptions {
            dry_run: true,
            ..SweepOptions::default()
        },
    );

    assert_eq!(reports[0].reason.as_deref(), Some(BREAKER_OPEN_REASON));
}

/// With `retries.max: 1`, a retry run that ends `held` or `skipped` keeps its
/// `run_id` and spends that retry attempt, so later sweep passes never dispatch
/// the slot again.
#[test]
fn retry_ending_held_or_skipped_is_not_retried_again() {
    if super::isolated("routine_sweep::retry_ending_held_or_skipped_is_not_retried_again") {
        return;
    }
    for (run_state, detail) in [
        (JobRunState::Held, "run held"),
        (JobRunState::Skipped, "run skipped"),
    ] {
        let store = Store::open_in_memory().expect("in-memory store");
        let coll = collection(vec![routine_spec(
            "hourly",
            "0 * * * *",
            "skip",
            "forbid",
            "noop",
            (1, 1),
            30,
        )]);
        let baseline = ts(2025, 12, 31, 23, 0, 0);
        let slot = ts(2026, 1, 1, 0, 0, 0);
        store
            .write(|tx| tx.routine().insert_cursor("hourly", &baseline.to_rfc3339()))
            .expect("baseline");
        let dispatch = FakeDispatch::default();
        let sweep = |minutes: i64| {
            run_sweep_core(
                &store,
                &coll,
                &dispatch,
                SweepOptions::default(),
                slot + Duration::minutes(minutes),
                super::sweep_deadline(),
            )
            .expect("sweep")
            .into_iter()
            .next()
            .expect("one routine row")
        };

        let first = sweep(0);
        assert_eq!(first.action, "fired", "{run_state:?}");
        let first_run = first.run_id.expect("first run");
        dispatch
            .states
            .borrow_mut()
            .insert(first_run, JobRunState::Failed);

        // Settle the failure and push its updated_at past the 1-minute backoff.
        assert_eq!(sweep(1).reason.as_deref(), Some("not_due"));
        store
            .connection()
            .lock()
            .expect("store")
            .execute(
                "UPDATE routine_fires SET updated_at = '2026-01-01T00:00:30+00:00' \
                 WHERE routine_name = 'hourly' AND attempt = 1",
                [],
            )
            .expect("backdate failure");

        let retry = sweep(2);
        assert_eq!(retry.action, "retry_fired", "{run_state:?}");
        let retry_run = retry.run_id.expect("retry run");
        dispatch
            .states
            .borrow_mut()
            .insert(retry_run.clone(), run_state);

        for minute in 3..=14 {
            let report = sweep(minute);
            assert_eq!(report.action, "skipped", "{run_state:?} minute {minute}");
            assert_eq!(
                report.reason.as_deref(),
                Some("not_due"),
                "{run_state:?} minute {minute}"
            );
        }
        assert_eq!(
            dispatch.submit_count(),
            2,
            "{run_state:?}: initial run plus one retry only"
        );
        let attempt_2 = fires(&store, "hourly")
            .into_iter()
            .find(|fire| fire.slot == slot.to_rfc3339() && fire.attempt == 2)
            .expect("attempt 2 row");
        assert_eq!(attempt_2.state, RoutineFireState::Skipped, "{run_state:?}");
        assert_eq!(
            attempt_2.run_id.as_deref(),
            Some(retry_run.as_str()),
            "{run_state:?}"
        );
        assert_eq!(attempt_2.detail.as_deref(), Some(detail), "{run_state:?}");
        let attempts = store
            .read()
            .unwrap()
            .routine()
            .slot_attempts("hourly", &slot.to_rfc3339())
            .expect("slot attempts")
            .expect("slot exists");
        assert_eq!(attempts.highest, 2, "{run_state:?}");
        assert_eq!(attempts.non_skipped, 2, "{run_state:?}");
    }
}

/// A slot consumed without dispatch (`state = 'skipped'`, `run_id = None`)
/// occupies its attempt number without spending `retries.max`.
#[test]
fn no_dispatch_skip_still_spends_no_retry_budget() {
    if super::isolated("routine_sweep::no_dispatch_skip_still_spends_no_retry_budget") {
        return;
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let coll = collection(vec![routine_spec(
        "hourly",
        "0 * * * *",
        "skip",
        "forbid",
        "noop",
        (1, 1),
        30,
    )]);
    let slot = ts(2026, 1, 1, 0, 0, 0);
    store
        .write(|tx| tx.routine().insert_cursor("hourly", &slot.to_rfc3339()))
        .expect("baseline");
    claim(&store, "hourly", slot, RoutineFireState::Dispatched, None);
    store
        .write(|tx| {
            tx.routine().update_fire(
                ("hourly", &slot.to_rfc3339(), 1),
                RoutineFireState::Failed,
                None,
                Some("failed"),
            )
        })
        .expect("fail attempt 1");
    orbit_automation::routines::sweep::record_fire_intent(
        &store,
        &RoutineFireIntentParams {
            routine_name: "hourly".into(),
            slot: slot.to_rfc3339(),
            attempt: 2,
            source_workspace: "polaris".into(),
        },
        true,
        slot + Duration::seconds(30),
    )
    .expect("attempt 2 intent");
    store
        .write(|tx| {
            tx.routine().update_fire(
                ("hourly", &slot.to_rfc3339(), 2),
                RoutineFireState::Skipped,
                None,
                Some("drain yielded"),
            )
        })
        .expect("mark attempt 2 skipped without dispatch");
    store
        .connection()
        .lock()
        .expect("store")
        .execute(
            "UPDATE routine_fires SET updated_at = '2026-01-01T00:00:30+00:00' \
             WHERE routine_name = 'hourly' AND attempt = 1",
            [],
        )
        .expect("backdate failure");

    let attempts = store
        .read()
        .unwrap()
        .routine()
        .slot_attempts("hourly", &slot.to_rfc3339())
        .expect("slot attempts")
        .expect("slot exists");
    assert_eq!(attempts.highest, 2);
    assert_eq!(attempts.non_skipped, 1);

    let dispatch = FakeDispatch::default();
    let reports = run_sweep_core(
        &store,
        &coll,
        &dispatch,
        SweepOptions::default(),
        slot + Duration::minutes(2),
        super::sweep_deadline(),
    )
    .expect("sweep");
    assert_eq!(reports[0].action, "retry_fired");
    assert_eq!(dispatch.submit_count(), 1);
    let retry = fires(&store, "hourly")
        .into_iter()
        .find(|fire| fire.slot == slot.to_rfc3339() && fire.attempt == 3)
        .expect("attempt 3 row");
    assert_eq!(retry.state, RoutineFireState::Dispatched);
}

/// Runs that end `held` or `skipped` still release their `overlap: forbid` slot
/// on the next pass and never count toward tripping the circuit breaker.
#[test]
fn held_and_skipped_runs_release_overlap_slot_and_do_not_trip_breaker() {
    let store = Store::open_in_memory().expect("in-memory store");
    let coll = collection(vec![routine("job", "forbid")]);
    let base = ts(2026, 1, 1, 0, 0, 0);
    store
        .write(|tx| tx.routine().insert_cursor("job", &base.to_rfc3339()))
        .expect("baseline");
    let dispatch = FakeDispatch::default();

    for minute in 1..=4 {
        let report = run_sweep_core(
            &store,
            &coll,
            &dispatch,
            SweepOptions::default(),
            base + Duration::minutes(minute),
            super::sweep_deadline(),
        )
        .expect("sweep")
        .into_iter()
        .next()
        .expect("one routine row");
        assert_eq!(report.action, "fired", "minute {minute}");
        let run_id = report.run_id.expect("dispatched run");
        let state = if minute % 2 == 1 {
            JobRunState::Held
        } else {
            JobRunState::Skipped
        };
        dispatch.states.borrow_mut().insert(run_id, state);
    }

    let fifth = run_sweep_core(
        &store,
        &coll,
        &dispatch,
        SweepOptions::default(),
        base + Duration::minutes(5),
        super::sweep_deadline(),
    )
    .expect("sweep")
    .into_iter()
    .next()
    .expect("one routine row");
    assert_eq!(fifth.action, "fired");
    assert_eq!(dispatch.submit_count(), 5);
    assert!(
        store
            .read()
            .unwrap()
            .routine()
            .breakers()
            .expect("breakers")
            .is_empty(),
        "held and skipped runs must not trip the breaker"
    );
}

/// One `breaker bypass` dispatches at most one run even when that run ends
/// `held` or `skipped`; later passes report `breaker_open` until a new bypass
/// is requested.
#[test]
fn bypass_ending_held_or_skipped_fires_once_until_new_bypass_requested() {
    use orbit_automation::routines::breaker::{
        BREAKER_OPEN_REASON, BreakerTrialPhase, breaker_trial_status, request_breaker_bypass,
    };
    use orbit_store::contract::{RoutineBreakerEvent, RoutineBreakerRecord, RoutineBreakerState};

    for (run_state, detail) in [
        (JobRunState::Held, "run held"),
        (JobRunState::Skipped, "run skipped"),
    ] {
        let store = Store::open_in_memory().expect("in-memory store");
        let loaded = routine("job", "forbid");
        let coll = collection(vec![loaded.clone()]);
        let base = ts(2026, 1, 1, 0, 0, 0);
        store
            .write(|tx| tx.routine().insert_cursor("job", &base.to_rfc3339()))
            .expect("baseline");
        store
            .write(|tx| {
                tx.routine().put_breaker(&RoutineBreakerRecord {
                    routine_name: "job".into(),
                    source_workspace: "polaris".into(),
                    state: RoutineBreakerState::Open,
                    error_class: Some("failed".into()),
                    last_run_id: None,
                    tripped_at: Some(base.to_rfc3339()),
                    trips: 1,
                    next_trial_at: Some((base + Duration::days(1)).to_rfc3339()),
                    orbit_build: None,
                    trial_started_at: None,
                    trial_reason: None,
                    bypass_requested_at: None,
                    floor_at: None,
                    updated_at: base.to_rfc3339(),
                })?;
                tx.routine().insert_breaker_event(&RoutineBreakerEvent {
                    routine_name: "job".into(),
                    event: "tripped".into(),
                    actor: "sweep".into(),
                    detail: Some("failed".into()),
                    run_id: None,
                    at: base.to_rfc3339(),
                })
            })
            .expect("seed open breaker");
        let dispatch = FakeDispatch::default();
        let sweep = |minutes: i64, dry_run: bool| {
            run_sweep_core(
                &store,
                &coll,
                &dispatch,
                SweepOptions {
                    dry_run,
                    ..SweepOptions::default()
                },
                base + Duration::minutes(minutes),
                super::sweep_deadline(),
            )
            .expect("sweep")
            .into_iter()
            .next()
            .expect("one routine row")
        };

        assert!(request_breaker_bypass(&store, "job", "human:test").expect("bypass"));
        let bypass = sweep(1, false);
        assert_eq!(bypass.action, "fired", "{run_state:?}");
        assert_eq!(bypass.reason.as_deref(), Some("breaker_bypass"));
        let run_1 = bypass.run_id.expect("bypass run");
        dispatch
            .states
            .borrow_mut()
            .insert(run_1.clone(), run_state);

        for minute in 2..=12 {
            let report = sweep(minute, false);
            assert_eq!(report.action, "skipped", "{run_state:?} minute {minute}");
            assert_eq!(
                report.reason.as_deref(),
                Some(BREAKER_OPEN_REASON),
                "{run_state:?} minute {minute}"
            );
        }
        assert_eq!(dispatch.submit_count(), 1, "{run_state:?}");
        assert_eq!(
            sweep(12, true).reason.as_deref(),
            Some(BREAKER_OPEN_REASON),
            "{run_state:?}: dry run reports open"
        );
        let fire_1 = fires(&store, "job")
            .into_iter()
            .find(|fire| fire.run_id.as_deref() == Some(run_1.as_str()))
            .expect("bypass fire row");
        assert_eq!(fire_1.state, RoutineFireState::Skipped, "{run_state:?}");
        assert_eq!(fire_1.detail.as_deref(), Some(detail), "{run_state:?}");
        let breaker = store.read().unwrap().routine().breakers().unwrap()["job"].clone();
        assert_eq!(breaker.state, RoutineBreakerState::Open, "{run_state:?}");
        assert_eq!(breaker.trips, 1, "{run_state:?}: not reopened");
        let cron_fires = fires(&store, "job");
        assert_eq!(
            breaker_trial_status(
                Some(&breaker),
                &loaded,
                &cron_fires,
                &[],
                None,
                base + Duration::minutes(12),
            ),
            (BreakerTrialPhase::None, None),
            "{run_state:?}"
        );

        // A new bypass request fires once more and again stops after settling.
        assert!(request_breaker_bypass(&store, "job", "human:test").expect("second bypass"));
        let breaker = store.read().unwrap().routine().breakers().unwrap()["job"].clone();
        assert_eq!(
            breaker_trial_status(
                Some(&breaker),
                &loaded,
                &cron_fires,
                &[],
                None,
                base + Duration::minutes(13),
            )
            .0,
            BreakerTrialPhase::Armed,
            "{run_state:?}"
        );
        assert_eq!(sweep(13, true).action, "would_fire", "{run_state:?}");
        let second = sweep(13, false);
        assert_eq!(second.action, "fired", "{run_state:?}");
        assert_eq!(second.reason.as_deref(), Some("breaker_bypass"));
        let run_2 = second.run_id.expect("second bypass run");
        dispatch.states.borrow_mut().insert(run_2, run_state);
        assert_eq!(dispatch.submit_count(), 2, "{run_state:?}");
        for minute in 14..=16 {
            let report = sweep(minute, false);
            assert_eq!(report.reason.as_deref(), Some(BREAKER_OPEN_REASON));
        }
        assert_eq!(dispatch.submit_count(), 2, "{run_state:?}");
    }
}

/// A persisted pre-upgrade bypass trial can contain a first dispatched run that
/// settled `skipped` or `held` (`run_id` set) and a replacement already
/// dispatched under the same `trial_started_at` marker. After upgrade, the
/// selector honors the replacement's in-flight and success outcomes without
/// issuing an extra bypass.
#[test]
fn pre_upgrade_skipped_bypass_honors_dispatched_replacement() {
    use orbit_automation::routines::breaker::{
        BREAKER_TRIAL_IN_FLIGHT_REASON, BreakerTrialPhase, breaker_trial_status,
    };
    use orbit_store::contract::{RoutineBreakerEvent, RoutineBreakerRecord, RoutineBreakerState};

    if super::isolated("routine_sweep::pre_upgrade_skipped_bypass_honors_dispatched_replacement") {
        return;
    }

    for detail in ["run skipped", "run held"] {
        let store = Store::open_in_memory().expect("in-memory store");
        let loaded = routine_spec("hourly", "0 * * * *", "skip", "forbid", "noop", (0, 1), 30);
        let coll = collection(vec![loaded.clone()]);
        let base = ts(2026, 1, 1, 0, 0, 0);
        let trial_at = base + Duration::minutes(1);
        let replacement_at = base + Duration::minutes(2);
        store
            .write(|tx| tx.routine().insert_cursor("hourly", &base.to_rfc3339()))
            .expect("baseline");
        store
            .write(|tx| {
                tx.routine().put_breaker(&RoutineBreakerRecord {
                    routine_name: "hourly".into(),
                    source_workspace: "polaris".into(),
                    state: RoutineBreakerState::Open,
                    error_class: Some("failed".into()),
                    last_run_id: None,
                    tripped_at: Some(base.to_rfc3339()),
                    trips: 1,
                    next_trial_at: Some((base + Duration::days(1)).to_rfc3339()),
                    orbit_build: None,
                    trial_started_at: Some(trial_at.to_rfc3339()),
                    trial_reason: Some("bypass".into()),
                    bypass_requested_at: None,
                    floor_at: None,
                    updated_at: trial_at.to_rfc3339(),
                })?;
                tx.routine().insert_breaker_event(&RoutineBreakerEvent {
                    routine_name: "hourly".into(),
                    event: "trial".into(),
                    actor: "sweep".into(),
                    detail: Some("bypass".into()),
                    run_id: None,
                    at: trial_at.to_rfc3339(),
                })
            })
            .expect("seed open breaker with admitted bypass");

        let first_slot = trial_at.to_rfc3339();
        orbit_automation::routines::sweep::record_fire_intent(
            &store,
            &RoutineFireIntentParams {
                routine_name: "hourly".into(),
                slot: first_slot.clone(),
                attempt: 1,
                source_workspace: "polaris".into(),
            },
            true,
            trial_at,
        )
        .expect("first bypass fire");
        store
            .write(|tx| {
                tx.routine().update_fire(
                    ("hourly", &first_slot, 1),
                    RoutineFireState::Skipped,
                    Some("old-skipped"),
                    Some(detail),
                )
            })
            .expect("settle first bypass fire skipped");

        let replacement_slot = replacement_at.to_rfc3339();
        orbit_automation::routines::sweep::record_fire_intent(
            &store,
            &RoutineFireIntentParams {
                routine_name: "hourly".into(),
                slot: replacement_slot.clone(),
                attempt: 1,
                source_workspace: "polaris".into(),
            },
            true,
            replacement_at,
        )
        .expect("replacement bypass fire");
        store
            .write(|tx| {
                tx.routine().update_fire(
                    ("hourly", &replacement_slot, 1),
                    RoutineFireState::Dispatched,
                    Some("replacement"),
                    None,
                )
            })
            .expect("mark replacement dispatched");

        let dispatch = FakeDispatch::default();
        dispatch
            .states
            .borrow_mut()
            .insert("replacement".into(), JobRunState::Running);
        dispatch
            .liveness
            .borrow_mut()
            .insert("replacement".into(), RunOwnerLiveness::Alive);
        let sweep = |minutes: i64, dry_run: bool| {
            run_sweep_core(
                &store,
                &coll,
                &dispatch,
                SweepOptions {
                    dry_run,
                    ..SweepOptions::default()
                },
                base + Duration::minutes(minutes),
                super::sweep_deadline(),
            )
            .expect("sweep")
            .into_iter()
            .next()
            .expect("one routine row")
        };

        // While the replacement is still running, honor its in-flight state.
        let in_flight = sweep(3, false);
        assert_eq!(in_flight.action, "skipped", "{detail}");
        assert_eq!(
            in_flight.reason.as_deref(),
            Some(BREAKER_TRIAL_IN_FLIGHT_REASON),
            "{detail}"
        );
        assert_eq!(
            sweep(3, true).reason.as_deref(),
            Some(BREAKER_TRIAL_IN_FLIGHT_REASON),
            "{detail}: dry run reports in-flight"
        );
        let breaker = store.read().unwrap().routine().breakers().unwrap()["hourly"].clone();
        assert_eq!(breaker.state, RoutineBreakerState::Open, "{detail}");
        assert_eq!(
            breaker_trial_status(
                Some(&breaker),
                &loaded,
                &fires(&store, "hourly"),
                &[],
                None,
                base + Duration::minutes(3),
            ),
            (BreakerTrialPhase::InFlight, None),
            "{detail}"
        );
        assert_eq!(dispatch.submit_count(), 0, "{detail}: no extra bypass");

        // Once the replacement succeeds, close the breaker without extra bypass.
        dispatch
            .states
            .borrow_mut()
            .insert("replacement".into(), JobRunState::Success);
        let settled = sweep(4, false);
        assert_eq!(settled.action, "skipped", "{detail}");
        assert_eq!(
            settled.reason.as_deref(),
            Some("not_due"),
            "{detail}: breaker closed and no extra bypass or cron slot fired"
        );
        assert_eq!(dispatch.submit_count(), 0, "{detail}: no extra bypass");
        let breaker = store.read().unwrap().routine().breakers().unwrap()["hourly"].clone();
        assert_eq!(breaker.state, RoutineBreakerState::Closed, "{detail}");
        assert_eq!(breaker.trips, 0, "{detail}");
        assert_eq!(breaker.trial_started_at, None, "{detail}");
        let events = store
            .read()
            .unwrap()
            .routine()
            .breaker_events("hourly", 10)
            .expect("breaker events");
        assert!(
            events.iter().any(|event| {
                event.event == "closed" && event.run_id.as_deref() == Some("replacement")
            }),
            "{detail}: expected closed event for replacement, got {events:?}"
        );
    }
}
