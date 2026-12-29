//! Closing a task in review as done asks what landed: a landing record, a
//! merged linked pull request or a commit on the landing branch that names it.
//! Without one, the CLI and MCP writes need a stated reason, and an unreadable
//! forge or branch is reported as not known. The fixture's fake forge and a
//! scratch repository supply every answer.

use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use serde_json::{Value, json};

use super::*;

crate::scenario_table!(
    close_without_landing,
    an_unlanded_task_closes_only_with_a_reason_that_history_keeps,
    a_landed_task_closes_without_a_reason,
    an_unreadable_forge_or_branch_is_not_known,
    records_that_deliver_no_change_close_without_a_reason
);

/// A fixture whose repository has its landing branch with one unrelated commit.
pub(super) fn repository() -> Fixture {
    let fx = Fixture::new();
    let repo = fx.runtime.base().paths().repo_root.clone();
    settlement_git(&repo, &["init", "-q"]);
    settlement_git(&repo, &["add", "shared.txt"]);
    commit_on_landing_branch(&fx, "chore: unrelated work");
    fx
}

fn commit_on_landing_branch(fx: &Fixture, message: &str) {
    let repo = fx.runtime.base().paths().repo_root.clone();
    let tree = settlement_git(&repo, &["write-tree"]);
    let commit = commit_tree(&repo, &tree, &[], message);
    update_ref(&repo, &format!("refs/heads/{}", fx.base), &commit);
}

fn mcp_done(fx: &Fixture, id: &str, reason: Option<&str>) -> Result<(), String> {
    let mut input = json!({
        "id": id,
        "status": "done",
        "execution_summary": "Checked the outcome.",
    });
    if let Some(reason) = reason {
        input["lands_nothing"] = json!(reason);
    }
    dispatch_tool(
        &fx.runtime,
        "orbit.task.update",
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Agent].into_iter().collect(),
            ..Default::default()
        },
    )
    .map(drop)
    .map_err(|error| error.to_string())
}

fn cli(fx: &Fixture, id: &str, fields: Value) -> Result<(), String> {
    cli_upd(fx, id, fields).map_err(|error| error.to_string())
}

/// The operator's forced status change.
fn force(fx: &Fixture, id: &str, status: TaskStatus) -> Result<(), String> {
    let params = TaskUpdateParams {
        status: Some(status),
        ..Default::default()
    };
    task::force_update_task_with_identity(&fx.runtime, id, params, None, None)
        .map(drop)
        .map_err(|error| error.to_string())
}

fn done_fields() -> Value {
    json!({"status": "done", "execution_summary": "Checked the outcome."})
}

/// Every write that closes from review, without a reason.
fn refusals(fx: &Fixture, id: &str) -> [String; 4] {
    [
        mcp_done(fx, id, None).unwrap_err(),
        cli(fx, id, done_fields()).unwrap_err(),
        force(fx, id, Done).unwrap_err(),
        cli(fx, id, json!({TASK_CLI_OPTIONS_PARAM: {"approve": true}})).unwrap_err(),
    ]
}

fn reason_note(fx: &Fixture, id: &str) -> Option<String> {
    task::get_task_history(fx.runtime.stored(), id)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == "closed_without_landing")
        .and_then(|entry| entry.note)
}

fn an_unlanded_task_closes_only_with_a_reason_that_history_keeps() {
    let fx = repository();
    let by_tool = fx.add_task("Closed by tool", Review, &[731]);
    for refusal in refusals(&fx, &by_tool) {
        has_all(
            &refusal,
            &[
                "Nothing landed",
                "#731 is not merged",
                "--lands-nothing",
                "`lands_nothing` on orbit.task.update",
            ],
            "unlanded close",
        );
    }
    fx.assert_status(&by_tool, Review, "a refused close writes nothing");

    mcp_done(&fx, &by_tool, Some("Superseded by a later task")).unwrap();
    let approved = fx.add_task("Closed by approval", Review, &[]);
    cli(
        &fx,
        &approved,
        json!({
            "lands_nothing": "Superseded by a later task",
            TASK_CLI_OPTIONS_PARAM: {"approve": true},
        }),
    )
    .unwrap();
    for id in [&by_tool, &approved] {
        fx.assert_done(id, "closed with a reason");
        has_all(
            &reason_note(&fx, id).expect("the reason is in history"),
            &["Nothing landed", "Reason: Superseded by a later task"],
            "history entry",
        );
    }

    let open = fx.add_task("Not closing", InProgress, &[]);
    let misplaced = cli(&fx, &open, json!({"lands_nothing": "why", "comment": "x"})).unwrap_err();
    assert!(misplaced.contains("lands_nothing"), "{misplaced}");
}

fn a_landed_task_closes_without_a_reason() {
    let fx = repository();
    let merged = fx.add_task("Merged pull request", Review, &[732]);
    fx.merge(732, &merged, "orbit-bot", &fx.base);
    let committed = fx.add_task("Commit names it", Review, &[]);
    commit_on_landing_branch(&fx, &format!("fix: deliver it [{committed}] (#9)"));
    let refused = mcp_done(&fx, &committed, Some("nothing")).unwrap_err();
    assert!(refused.contains("does not apply"), "{refused}");
    // Done from a verified merge, then reopened for review.
    let recorded = fx.add_task("Recorded landing", Review, &[733]);
    fx.merge(733, &recorded, "orbit-bot", &fx.base);
    fx.settle_one(&recorded);
    force(&fx, &recorded, Review).unwrap();
    fx.set_forge_down(true);
    mcp_done(&fx, &recorded, None).unwrap();
    fx.set_forge_down(false);
    for id in [&merged, &committed] {
        mcp_done(&fx, id, None).unwrap();
    }
    for id in [&merged, &committed, &recorded] {
        fx.assert_done(id, "landed");
        assert_eq!(reason_note(&fx, id), None);
    }

    let elsewhere = fx.add_task("Merged elsewhere", Review, &[734]);
    fx.merge(734, &elsewhere, "orbit-bot", "another-branch");
    let refused = mcp_done(&fx, &elsewhere, None).unwrap_err();
    has_all(
        &refused,
        &["Nothing landed", "merged into another-branch"],
        "merge into another branch",
    );
}

fn an_unreadable_forge_or_branch_is_not_known() {
    let fx = repository();
    let id = fx.add_task("Forge down", Review, &[735]);
    fx.set_forge_down(true);
    for refusal in refusals(&fx, &id) {
        has_all(
            &refusal,
            &[
                "not known whether anything landed",
                "#735 could not be read",
            ],
            "forge down",
        );
        has_none(&refusal, &["Nothing landed"], "forge down");
    }
    fx.set_forge_down(false);

    let repo = fx.runtime.base().paths().repo_root.clone();
    let branch = format!("refs/heads/{}", fx.base);
    settlement_git(&repo, &["update-ref", "-d", &branch]);
    let refusal = mcp_done(&fx, &id, None).unwrap_err();
    has_all(
        &refusal,
        &["not known whether anything landed", "could not be read"],
        "branch missing",
    );
    mcp_done(&fx, &id, Some("The work was dropped")).unwrap();
    let note = reason_note(&fx, &id).unwrap();
    has_all(&note, &["not known", "The work was dropped"], "history");
}

fn records_that_deliver_no_change_close_without_a_reason() {
    let fx = repository();
    for tag in ["no-diff-expected", "orchestration", "act-request"] {
        let id = task::add_task(
            &fx.runtime,
            TaskAddParams {
                title: format!("Record tagged {tag}"),
                description: "Closes on its answer or report.".into(),
                tags: vec![tag.into()],
                status: Some(Review),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        mcp_done(&fx, &id, None).unwrap_or_else(|error| panic!("{tag}: {error}"));
        fx.assert_done(&id, tag);
    }
}
