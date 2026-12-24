//! Which GitHub Actions runs on a merge commit count as the base branch's own
//! CI: a pull request's, another branch's or a fork's run is never shown as
//! one, and a listing cut short is an error rather than a shorter answer.

use orbit_core::runtime::task_pr_forge::{BaseCiRun, GhTaskPrForge, TaskPrForge};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

crate::scenario_table!(
    base_ci_run,
    only_own_push_and_manual_runs_are_base_ci,
    an_incomplete_listing_is_an_error
);

const MERGE: &str = "0dbd8e2000000000000000000000000000000000";

/// The base CI runs `GhTaskPrForge` reads for `MERGE`, landed on `agent-main`,
/// when GitHub answers the listing with `runs` of a claimed `total`.
fn read(runs: &[Value], total: usize) -> Result<Option<Vec<BaseCiRun>>, orbit_common::OrbitError> {
    let scratch = TempDir::new().unwrap();
    let answer = scratch.path().join("runs.json");
    std::fs::write(
        &answer,
        json!({"total_count": total, "workflow_runs": runs}).to_string(),
    )
    .unwrap();
    let gh = scratch.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n*'actions/runs?head_sha={MERGE}'*) cat '{}' ;;\n\
             *) exit 99 ;;\nesac\n",
            answer.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = orbit_common::EnvSnapshot::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.path().display()),
        ),
        ("HOME".to_string(), scratch.path().display().to_string()),
    ]);
    GhTaskPrForge::new(&env).base_ci_runs(scratch.path(), MERGE, "agent-main")
}

fn run(id: u64, event: &str, branch: &str, head_repository: &str) -> Value {
    json!({
        "id": id, "run_attempt": 2, "name": "CI", "head_sha": MERGE,
        "event": event, "head_branch": branch,
        "status": "completed", "conclusion": "cancelled",
        "repository": {"full_name": "owner/repo"},
        "head_repository": {"full_name": head_repository},
    })
}

fn only_own_push_and_manual_runs_are_base_ci() {
    let runs = [
        run(1, "push", "agent-main", "owner/repo"),
        run(2, "workflow_dispatch", "check-merge", "owner/repo"),
        run(3, "push", "main", "owner/repo"),
        run(4, "pull_request", "agent-main", "owner/repo"),
        run(5, "push", "agent-main", "fork/repo"),
    ];
    let shown = |run_id, event: &str| BaseCiRun {
        workflow: "CI".to_string(),
        run_id,
        attempt: Some(2),
        event: event.to_string(),
        result: "cancelled".to_string(),
    };
    assert_eq!(
        read(&runs, runs.len()).unwrap(),
        Some(vec![shown(1, "push"), shown(2, "workflow_dispatch")])
    );
}

fn an_incomplete_listing_is_an_error() {
    let runs = [run(1, "push", "agent-main", "owner/repo")];
    assert!(read(&runs, 2).is_err());
}
