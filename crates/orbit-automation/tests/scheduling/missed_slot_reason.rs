//! A missed slot's skip row says why it was missed, read from what the passes
//! around it saw [ORB-40840]. The cron is every ten minutes and passes run a
//! minute apart, as on a host clock.

use chrono::{DateTime, Utc};
use orbit_automation::routines::sweep::{RunOwnerLiveness, SweepOptions, run_sweep_core};
use orbit_store::{RoutineFireState, Store};
use orbit_types::workflow::JobRunState;

use super::routine_sweep::{FakeDispatch, claim, collection, fires, routine_spec, ts};

const NAME: &str = "ten";

/// What one pass finds of the routine.
#[derive(Clone, Copy)]
enum Found {
    On,
    Disabled,
    Paused,
    WorkspaceNotLoaded,
}

fn pass(store: &Store, dispatch: &FakeDispatch, found: Found, at: DateTime<Utc>) {
    let mut routine = routine_spec(NAME, "*/10 * * * *", "skip", "forbid", "noop", (0, 1), 120);
    store
        .write(|tx| match found {
            Found::Paused => tx.routine().insert_pause(NAME, "human"),
            _ => tx.routine().delete_pause(NAME),
        })
        .unwrap();
    routine.definition.enabled = !matches!(found, Found::Disabled);
    let collection = match found {
        Found::WorkspaceNotLoaded => {
            let mut empty = collection(Vec::new());
            empty.unloaded_workspaces.insert(routine.source_workspace);
            empty
        }
        _ => collection(vec![routine]),
    };
    run_sweep_core(
        store,
        &collection,
        dispatch,
        SweepOptions::default(),
        at,
        super::sweep_deadline(),
    )
    .unwrap();
}

/// A pass thirty seconds into each minute of `00:from` to `00:to`, inclusive.
fn passes(store: &Store, dispatch: &FakeDispatch, found: Found, from: u32, to: u32) {
    for minute in from..=to {
        pass(store, dispatch, found, ts(2026, 1, 1, 0, minute, 30));
    }
}

/// The skip rows, oldest slot first, as `(slot minute, detail)`.
fn skips(store: &Store) -> Vec<(String, String)> {
    let mut rows: Vec<_> = fires(store, NAME)
        .into_iter()
        .filter(|fire| fire.state == RoutineFireState::Skipped)
        .map(|fire| (fire.slot[14..16].to_string(), fire.detail.unwrap()))
        .collect();
    rows.sort();
    rows
}

fn all_read(minutes: &[&str], reason: &str) -> Vec<(String, String)> {
    minutes
        .iter()
        .map(|minute| (minute.to_string(), format!("missed_run: skip ({reason})")))
        .collect()
}

#[test]
fn a_slot_missed_while_the_routine_was_off_says_so() {
    if super::isolated("missed_slot_reason::a_slot_missed_while_the_routine_was_off_says_so") {
        return;
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let dispatch = FakeDispatch::default();
    passes(&store, &dispatch, Found::On, 0, 0);
    // Disabled, then paused, with no pass at all from 00:14 to 00:24: the
    // passes on both sides of that gap saw it off.
    passes(&store, &dispatch, Found::Disabled, 1, 13);
    passes(&store, &dispatch, Found::Paused, 25, 34);
    passes(&store, &dispatch, Found::On, 35, 35);

    assert_eq!(skips(&store), all_read(&["10", "20", "30"], "routine off"));
}

#[test]
fn a_slot_missed_while_the_workspace_was_not_loaded_says_so() {
    if super::isolated(
        "missed_slot_reason::a_slot_missed_while_the_workspace_was_not_loaded_says_so",
    ) {
        return;
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let dispatch = FakeDispatch::default();
    passes(&store, &dispatch, Found::On, 0, 0);
    passes(&store, &dispatch, Found::WorkspaceNotLoaded, 1, 34);
    passes(&store, &dispatch, Found::On, 35, 35);

    assert_eq!(
        skips(&store),
        all_read(&["10", "20", "30"], "workspace not loaded")
    );
}

#[test]
fn a_slot_no_pass_started_in_time_for_says_so() {
    if super::isolated("missed_slot_reason::a_slot_no_pass_started_in_time_for_says_so") {
        return;
    }
    let store = Store::open_in_memory().expect("in-memory store");
    let dispatch = FakeDispatch::default();
    // A long pass leaves no pass between 00:08:30 and 00:13:30.
    passes(&store, &dispatch, Found::On, 0, 8);
    passes(&store, &dispatch, Found::On, 13, 13);

    assert_eq!(skips(&store), all_read(&["10"], "no pass in time"));
}

#[test]
fn a_slot_the_history_cannot_explain_reads_reason_not_known() {
    if super::isolated(
        "missed_slot_reason::a_slot_the_history_cannot_explain_reads_reason_not_known",
    ) {
        return;
    }
    let dispatch = FakeDispatch::default();

    // A host upgraded with a cursor already there: no pass is on record
    // before the slots.
    let store = Store::open_in_memory().expect("in-memory store");
    store
        .write(|tx| {
            tx.routine()
                .insert_cursor(NAME, &ts(2026, 1, 1, 0, 0, 0).to_rfc3339())
        })
        .unwrap();
    passes(&store, &dispatch, Found::On, 25, 25);
    assert_eq!(skips(&store), all_read(&["10", "20"], "reason not known"));

    // Off before a gap and on after it: nothing says when it came back.
    let store = Store::open_in_memory().expect("in-memory store");
    passes(&store, &dispatch, Found::On, 0, 0);
    passes(&store, &dispatch, Found::Disabled, 1, 5);
    passes(&store, &dispatch, Found::On, 25, 25);
    assert_eq!(skips(&store), all_read(&["10", "20"], "reason not known"));

    // Passes ran in time and the routine was on: an unfinished fire held the
    // slot, which is none of the three.
    let store = Store::open_in_memory().expect("in-memory store");
    passes(&store, &dispatch, Found::On, 0, 0);
    claim(
        &store,
        NAME,
        ts(2026, 1, 1, 0, 0, 0),
        RoutineFireState::Dispatched,
        None,
    );
    dispatch
        .states
        .borrow_mut()
        .insert("live".into(), JobRunState::Running);
    dispatch
        .liveness
        .borrow_mut()
        .insert("live".into(), RunOwnerLiveness::Alive);
    passes(&store, &dispatch, Found::On, 1, 14);
    dispatch
        .states
        .borrow_mut()
        .insert("live".into(), JobRunState::Success);
    passes(&store, &dispatch, Found::On, 15, 15);
    assert_eq!(skips(&store), all_read(&["10"], "reason not known"));
}
