//! A decision whose run changes between the applier's read and its write.
//!
//! The other change is made from a hook that runs once, just before the
//! applier's first write takes the store's lock. The applier has then already
//! read the run and passed its early check, so only the check inside the
//! write can refuse the decision.

use orbit_common::OrbitError;
use orbit_engine::FinalRecoveryApplied;
use orbit_store::test_support::with_change_before_next_write;
use orbit_types::workflow::{
    FinalRecoveryCheckpointOutcome, FinalRecoveryDecision, JobRunState, PipelineState,
};
use rusqlite::{Connection, params};
use std::cell::OnceCell;
use std::rc::Rc;

use super::{Fixture, archive, fixture};

type OtherChange = fn(&Connection, &str, &mut PipelineState);

fn resume() -> FinalRecoveryDecision {
    FinalRecoveryDecision::Resume {
        step_id: "implement".to_string(),
        rationale: "retry the failed step".to_string(),
    }
}

/// Admit `task`'s recovery, then apply `decision` with `other` changing the
/// run between the applier's read and its write. Returns the run, what `other`
/// left stored, and the answer.
fn overtaken(
    fixture: &Fixture,
    task: &str,
    decision: FinalRecoveryDecision,
    other: OtherChange,
) -> (String, String, Result<FinalRecoveryApplied, OrbitError>) {
    let run = fixture.running_run(task);
    fixture.admit(&run, task);
    let step = matches!(decision, FinalRecoveryDecision::Resume { .. }).then_some(1);
    let left = Rc::new(OnceCell::new());
    let change = {
        let (left, run, path) = (left.clone(), run.clone(), fixture.store_path());
        move || {
            let connection = Connection::open(path).unwrap();
            let mut state: PipelineState =
                serde_json::from_str(&stored(&connection, &run)).unwrap();
            other(&connection, &run, &mut state);
            connection
                .execute(
                    "UPDATE job_run_states SET pipeline_state_json = ?1 WHERE run_id = ?2",
                    params![serde_json::to_string(&state).unwrap(), run],
                )
                .unwrap();
            left.set(stored(&connection, &run)).unwrap();
        }
    };
    let answer =
        with_change_before_next_write(change, || fixture.apply_result(&run, task, decision, step));
    let left = left.get().expect("the applier reached its write").clone();
    (run, left, answer)
}

fn stored(connection: &Connection, run: &str) -> String {
    connection
        .query_row(
            "SELECT pipeline_state_json FROM job_run_states WHERE run_id = ?1",
            [run],
            |row| row.get(0),
        )
        .unwrap()
}

fn a_decision_overtaken_by_another_change_is_refused_and_stores_nothing() {
    let rows: [(&str, FinalRecoveryDecision, OtherChange, &str); 5] = [
        (
            "resume after archive",
            resume(),
            |_, _, state| state.final_recovery.as_mut().unwrap().decision = Some(archive()),
            "already recorded final recovery decision `archive`; refusing `resume`",
        ),
        (
            "archive after resume",
            archive(),
            |_, _, state| state.final_recovery.as_mut().unwrap().decision = Some(resume()),
            "already recorded final recovery decision `resume`; refusing `archive`",
        ),
        (
            "another admission",
            resume(),
            |_, _, state| state.final_recovery.as_mut().unwrap().key.attempt += 1,
            "replaced the final recovery admission",
        ),
        (
            "another task",
            resume(),
            |_, _, state| state.final_recovery.as_mut().unwrap().task_id = "T-OTHER".into(),
            "no final recovery admitted for task",
        ),
        (
            "finished run",
            resume(),
            |connection, run, _| {
                connection
                    .execute(
                        "UPDATE job_runs SET state = ?1 WHERE run_id = ?2",
                        params![JobRunState::Cancelled.to_string(), run],
                    )
                    .unwrap();
            },
            "cancelled",
        ),
    ];
    for (case, decision, other, reason) in rows {
        let fixture = fixture("[\"sol\"]");
        let task = fixture.task();
        let status = fixture.status(&task);

        let (run, left, answer) = overtaken(&fixture, &task, decision, other);

        let error = answer.expect_err(case).to_string();
        assert!(error.contains(reason), "{case}: {error}");
        let connection = Connection::open(fixture.store_path()).unwrap();
        assert_eq!(stored(&connection, &run), left, "{case}: state unchanged");
        assert_eq!(fixture.status(&task), status, "{case}: task untouched");
        assert_eq!(fixture.decision_comments(&task), 0, "{case}");
    }
}

fn the_same_decision_arriving_twice_keeps_the_recorded_outcome() {
    let fixture = fixture("[\"sol\"]");
    let task = fixture.task();
    let run = fixture.running_run(&task);
    fixture.admit(&run, &task);

    let answers = std::thread::scope(|scope| {
        [(); 2]
            .map(|()| scope.spawn(|| fixture.apply(&run, &task, archive(), None)))
            .map(|applied| applied.join().unwrap())
    });

    assert_eq!(answers[0], answers[1]);
    assert_eq!(fixture.decision_comments(&task), 1, "one effect");
    assert!(matches!(
        fixture.state(&run).final_recovery.unwrap().outcome,
        Some(FinalRecoveryCheckpointOutcome::Settled { .. })
    ));
}

crate::scenario_table!(
    a_decision_is_checked_in_the_write_that_records_it,
    a_decision_overtaken_by_another_change_is_refused_and_stores_nothing,
    the_same_decision_arriving_twice_keeps_the_recorded_outcome,
);
