#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! End-to-end coverage for the task surface after ORB-10428: direct audited
//! status classification through `update --status`, and `orbit task lint` —
//! which reports context that needs repair and, with `--restore-pruned`,
//! re-declares what an earlier prune recorded ([ORB-12490]). Lock
//! administration lives under `task locks` (`list`/`release`).

use assert_cmd::cargo::cargo_bin_cmd;
use chrono::Utc;
use orbit_common::test_env;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::tempdir;

use crate::task_workspace::{TaskSeed, TestWorkspace};

impl TestWorkspace {
    fn drive_to_done(&self, id: &str) {
        self.run(&["task", "update", id, "--approve"], "approve");
        self.run(
            &[
                "task",
                "update",
                id,
                "--plan",
                "1) do it",
                "--status",
                "in-progress",
            ],
            "start",
        );
        self.run(
            &[
                "task",
                "update",
                id,
                "--execution-summary",
                "did it",
                "--status",
                "review",
            ],
            "to review",
        );
        self.run(
            &[
                "task",
                "update",
                id,
                "--status",
                "done",
                "--lands-nothing",
                "fixture",
            ],
            "to done",
        );
    }

    /// Selectors the task's latest creation grant names, `null` for none.
    fn creation_grant(&self, id: &str) -> Value {
        let task = self.task_json(&["task", "show", id, "--json"]);
        task["history"]
            .as_array()
            .expect("task history")
            .iter()
            .rev()
            .find(|entry| entry["event"] == json!("context_creation_authorized"))
            .map(|entry| {
                let note: Value = serde_json::from_str(entry["note"].as_str().expect("grant note"))
                    .expect("grant JSON");
                note["selectors"].clone()
            })
            .unwrap_or(Value::Null)
    }

    fn task_json(&self, args: &[&str]) -> Value {
        let output = self.run(args, "task JSON command");
        serde_json::from_slice(&output.stdout).expect("task JSON output")
    }

    fn task_json_as_operator(&self, args: &[&str]) -> Value {
        let output = self.run_as_operator(args, "operator task JSON command");
        serde_json::from_slice(&output.stdout).expect("task JSON output")
    }
}

/// [ORB-12245] `done` and `archived` are terminal on the governed surface.
/// A human on the bare CLI can still override the table with `--force`, and
/// the override is named in the task's history.
fn update_status_reopens_terminal_tasks_only_with_an_explicit_force(workspace: &TestWorkspace) {
    let id = workspace.add_task("Terminal task");
    workspace.drive_to_done(&id);

    let refused = workspace.run_raw(&["task", "update", &id, "--status", "rejected"]);
    assert!(!refused.status.success(), "done must not reopen silently");
    let refusal = String::from_utf8_lossy(&refused.stderr).to_string();
    assert!(
        refusal.contains("cannot move from 'done' to 'rejected'"),
        "the refusal must name the pair: {refusal}"
    );

    if crate::confined_answer::defer_confined_answer(
        "task_trimmed_surface::governed_status_transitions (reopen terminal task)",
    ) {
        return;
    }

    let reopened = workspace.task_json_as_operator(&[
        "task", "update", &id, "--status", "rejected", "--force", "--json",
    ]);
    assert_eq!(reopened["status"], json!("rejected"));
    assert!(!reopened["execution_summary"].as_str().unwrap().is_empty());

    let forced = reopened["history"]
        .as_array()
        .expect("task history")
        .last()
        .expect("forced event")
        .clone();
    assert_eq!(forced["event"], json!("forced"));
    assert_eq!(forced["from_status"], json!("done"));
    assert_eq!(forced["to_status"], json!("rejected"));

    // Reconsidering a rejection needs no override.
    let reconsidered =
        workspace.task_json(&["task", "update", &id, "--status", "backlog", "--json"]);
    assert_eq!(reconsidered["status"], json!("backlog"));
}

/// `orbit task archive` shelves a task from any status; restoring it is the
/// same human override as reopening a completed one.
fn update_status_restores_an_archived_task_with_force(workspace: &TestWorkspace) {
    let id = workspace.add_task("Restore me");
    workspace.run(&["task", "update", &id, "--status", "backlog"], "approve");
    workspace.run(&["task", "archive", &id], "archive");

    let refused = workspace.run_raw(&["task", "update", &id, "--status", "backlog"]);
    assert!(
        !refused.status.success(),
        "archived must not restore silently"
    );

    if crate::confined_answer::defer_confined_answer(
        "task_trimmed_surface::governed_status_transitions (restore archived task)",
    ) {
        return;
    }

    let restored = workspace.task_json_as_operator(&[
        "task", "update", &id, "--status", "backlog", "--force", "--json",
    ]);
    assert_eq!(restored["status"], json!("backlog"));
}

/// A fallback lifecycle refusal helps the caller choose a status that is
/// actually reachable from the task's current status.
fn update_status_fallback_lists_reachable_statuses(workspace: &TestWorkspace) {
    let id = workspace.add_task("Fallback lifecycle guidance");
    workspace.run(&["task", "update", &id, "--status", "backlog"], "approve");

    let refused = workspace.run_raw(&["task", "update", &id, "--status", "review"]);
    assert_eq!(refused.status.code(), Some(1));
    let refusal = String::from_utf8_lossy(&refused.stderr).to_string();
    assert!(
        refusal.contains("invalid input"),
        "wrong error category: {refusal}"
    );
    assert!(
        refusal.contains("in-progress"),
        "the refusal should name a status reachable from backlog: {refusal}"
    );
}

/// Completion evidence is required wherever the status is set: the CLI is no
/// more able to mint a `done` task out of a proposal than an agent is.
fn update_status_refuses_completion_without_review_and_evidence(workspace: &TestWorkspace) {
    let id = workspace.add_task("Fabricated completion");

    let skipped = workspace.run_raw(&["task", "update", &id, "--status", "done"]);
    assert!(!skipped.status.success());
    assert!(
        String::from_utf8_lossy(&skipped.stderr).contains("reachable only from 'review'"),
        "completion must not skip review"
    );

    workspace.run(&["task", "update", &id, "--status", "backlog"], "approve");
    assert_eq!(
        workspace.task_json(&["task", "show", &id, "--json"])["status"],
        json!("backlog")
    );
    let reject = workspace.add_task("Reject via update");
    workspace.run(
        &["task", "update", &reject, "--status", "rejected"],
        "reject",
    );
    assert_eq!(
        workspace.task_json(&["task", "show", &reject, "--json"])["status"],
        json!("rejected")
    );
    workspace.run(
        &[
            "task",
            "update",
            &id,
            "--plan",
            "1) do it",
            "--status",
            "in-progress",
        ],
        "start",
    );
    workspace.run(&["task", "update", &id, "--status", "review"], "to review");

    let unproven = workspace.run_raw(&["task", "update", &id, "--status", "done"]);
    assert!(!unproven.status.success());
    assert!(
        String::from_utf8_lossy(&unproven.stderr).contains("execution summary"),
        "completion must name its missing evidence"
    );

    let done = workspace.task_json(&[
        "task",
        "update",
        &id,
        "--execution-summary",
        "did it",
        "--status",
        "done",
        "--lands-nothing",
        "nothing to deliver",
        "--json",
    ]);
    assert_eq!(done["status"], json!("done"));
}

/// [ORB-13985] `--discard-candidate` records the operator's discard in task
/// history, alongside a requeue, so the next run implements fresh; it is
/// refused while a run is still working on the task.
fn update_discard_candidate_records_the_discard_unless_a_run_is_active(workspace: &TestWorkspace) {
    let id = workspace.add_task("Discard a candidate");
    workspace.run(&["task", "update", &id, "--status", "backlog"], "approve");
    workspace.run(
        &[
            "task",
            "update",
            &id,
            "--plan",
            "1) do it",
            "--status",
            "in-progress",
        ],
        "start",
    );

    if crate::confined_answer::defer_confined_answer(
        "task_trimmed_surface::candidate_and_context_updates (discard candidate)",
    ) {
        return;
    }

    let refused = crate::task_workspace::run_orbit(
        &workspace.work,
        &workspace.home,
        &["task", "update", &id, "--discard-candidate"],
        None,
        true,
    );
    assert!(
        !refused.status.success(),
        "an active run's candidate is not the operator's to discard"
    );
    let refusal = String::from_utf8_lossy(&refused.stderr).to_string();
    assert!(refusal.contains("in-progress"), "{refusal}");
    let discards = |task: &Value| {
        task["history"]
            .as_array()
            .expect("task history")
            .iter()
            .filter(|entry| entry["event"] == json!("candidate_discarded"))
            .count()
    };
    let current = workspace.task_json(&["task", "show", &id, "--json"]);
    assert_eq!(discards(&current), 0, "a refused discard records nothing");

    workspace.run(&["task", "update", &id, "--status", "blocked"], "block");
    let requeued = workspace.task_json_as_operator(&[
        "task",
        "update",
        &id,
        "--status",
        "backlog",
        "--discard-candidate",
        "--json",
    ]);
    assert_eq!(requeued["status"], json!("backlog"));
    assert_eq!(discards(&requeued), 1);
}

/// A manual delivery link is operator authority: a caller nothing identifies
/// as the operator is refused whatever it states. From the operator it names
/// the pull request and the full delivered head together; a partial or
/// abbreviated link is refused before any forge read. No refusal records a
/// link.
fn update_delivery_link_needs_the_pull_request_and_the_full_head(workspace: &TestWorkspace) {
    let id = workspace.add_task("Link a delivery");
    let full_head = "327a2c8671908f8769058e4f31d83b5ea6cad90d";
    let unidentified = workspace.run_raw(&[
        "task",
        "update",
        &id,
        "--delivery-pr",
        "895",
        "--delivery-head",
        full_head,
    ]);
    assert!(
        !unidentified.status.success(),
        "an unidentified caller links nothing"
    );
    let refusal = String::from_utf8_lossy(&unidentified.stderr).to_string();
    assert!(
        refusal.contains("requires the `operator` capability"),
        "{refusal}"
    );
    for (args, want) in [
        (
            &["--delivery-pr", "895"][..],
            "`--delivery-pr <number> --delivery-head <commit>`",
        ),
        (
            &["--delivery-head", full_head][..],
            "`--delivery-pr <number> --delivery-head <commit>`",
        ),
        (
            &["--delivery-pr", "895", "--delivery-head", "327a2c8"][..],
            "full 40-character commit id",
        ),
    ] {
        let refused = crate::task_workspace::run_orbit(
            &workspace.work,
            &workspace.home,
            &[&["task", "update", &id][..], args].concat(),
            None,
            true,
        );
        assert!(!refused.status.success(), "{args:?} links nothing");
        let refusal = String::from_utf8_lossy(&refused.stderr).to_string();
        assert!(refusal.contains(want), "{args:?}: {refusal}");
    }
    let current = workspace.task_json(&["task", "show", &id, "--json"]);
    let linked = current["history"]
        .as_array()
        .expect("task history")
        .iter()
        .any(|entry| entry["event"] == json!("manual_delivery_linked"));
    assert!(!linked, "a refused link records nothing");
}

fn task_update_repeats_dependencies_and_clears_context(workspace: &TestWorkspace) {
    let [dependency_a, dependency_b, id] =
        workspace.add_tasks(["First dependency", "Second dependency", "List update"]);
    fs::write(workspace.work.join("one.rs"), "// one\n").expect("write one file");

    workspace.run(
        &[
            "task",
            "update",
            &id,
            "--dependencies",
            &dependency_a,
            "--dependencies",
            &dependency_b,
            "--context",
            "file:one.rs",
        ],
        "update repeated dependencies and context",
    );

    let dependencies =
        workspace.task_json(&["task", "show", &id, "--fields", "dependencies", "--json"]);
    assert_eq!(dependencies, json!([dependency_a, dependency_b]));

    workspace.run(&["task", "update", &id, "--context", ""], "clear context");
    let context =
        workspace.task_json(&["task", "show", &id, "--fields", "context_files", "--json"]);
    assert_eq!(context, json!([]));
}

fn task_update_rejects_missing_context_file_and_leaves_task_unchanged(workspace: &TestWorkspace) {
    let id = workspace.add_task("Target task");
    let before = workspace.task_json(&["task", "show", &id, "--json"]);

    let output = workspace.run_raw(&["task", "update", &id, "--context", "file:does/not/exist.rs"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("file:does/not/exist.rs"),
        "stderr must name selector: {stderr}"
    );

    let after = workspace.task_json(&["task", "show", &id, "--json"]);
    assert_eq!(
        before, after,
        "task must be unchanged after rejected context update"
    );
}

fn task_update_and_add_accept_valid_context_selectors(workspace: &TestWorkspace) {
    fs::write(
        workspace.work.join("existing.rs"),
        "pub fn my_symbol() {}\n",
    )
    .expect("write existing file");
    fs::create_dir_all(workspace.work.join("existing_dir")).expect("create existing dir");

    let added = workspace.task_json(&[
        "task",
        "add",
        "--title",
        "Add with valid context",
        "--complexity",
        "low",
        "--context",
        "file:existing.rs,dir:existing_dir,symbol:existing.rs#my_symbol:function",
        "--json",
    ]);
    assert_eq!(
        added["context_files"],
        json!([
            "file:existing.rs",
            "dir:existing_dir",
            "symbol:existing.rs#my_symbol:function"
        ])
    );

    let id = added["id"].as_str().unwrap();
    let updated = workspace.task_json(&[
        "task",
        "update",
        id,
        "--context",
        "file:existing.rs",
        "--json",
    ]);
    assert_eq!(updated["context_files"], json!(["file:existing.rs"]));
}

/// [ORB-12490] A restoration reports the surface it leaves behind. A task whose
/// pruned selectors were just re-declared must not still read as declaring no
/// usable context, while a task with nothing to restore stays actionable.
fn lint_sweep_reports_the_surface_a_restoration_leaves(workspace: &TestWorkspace) {
    let pruned_history = || {
        vec![TaskHistoryEntry {
            actor: None,
            at: Utc::now(),
            by: "system".into(),
            event: "context_files_pruned".into(),
            note: Some("dropped: file:pruned.rs (selector anchor not found in workspace)".into()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        }]
    };
    let mut proposed = workspace.task_seed("Pruned while proposed");
    proposed.history = pruned_history();
    let mut backlog = workspace.task_seed("Pruned while backlog");
    backlog.status = TaskStatus::Backlog;
    backlog.history = pruned_history();
    let mut empty = workspace.task_seed("Declares nothing");
    empty.status = TaskStatus::Backlog;
    let seeded = workspace.seed_tasks(&[proposed, backlog, empty]);
    let proposed_id = seeded[0]["id"].as_str().expect("proposed id");
    let backlog_id = seeded[1]["id"].as_str().expect("backlog id");
    let empty_id = seeded[2]["id"].as_str().expect("empty id");
    let restores_recorded = |id: &str| {
        workspace.task_json(&["task", "show", id, "--json"])["history"]
            .as_array()
            .expect("task history")
            .iter()
            .filter(|entry| entry["event"] == json!("context_files_restored"))
            .count()
    };

    // A dry run plans the restoration and leaves the declaration alone.
    let planned = workspace.task_json(&["task", "lint", "--json"]);
    let planned_entry = sweep_entry(&planned, proposed_id);
    assert_eq!(planned_entry["empty_surface"], json!(true));
    assert_eq!(planned_entry["restorable"], json!(["file:pruned.rs"]));
    assert_eq!(planned_entry["written"], json!(false));
    assert_eq!(
        workspace.task_json(&["task", "show", proposed_id, "--json"])["context_files"],
        json!([])
    );

    // The report for a restored task must describe the declaration it now has.
    let restored = workspace.task_json(&[
        "task",
        "lint",
        "--status",
        "proposed",
        "--restore-pruned",
        "--json",
    ]);
    let restored_entry = sweep_entry(&restored, proposed_id);
    assert_eq!(restored_entry["written"], json!(true));
    assert_eq!(
        restored_entry["empty_surface"],
        json!(false),
        "a restored selector is a usable declaration"
    );
    assert_eq!(restored_entry["restorable"], json!(["file:pruned.rs"]));
    assert_eq!(
        workspace.task_json(&["task", "show", proposed_id, "--json"])["context_files"],
        json!(["file:pruned.rs"])
    );

    let output = workspace.run(
        &["task", "lint", "--status", "backlog", "--restore-pruned"],
        "restore backlog pruned selectors",
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let line_for = |id: &str| {
        text.lines()
            .find(|line| line.starts_with(&format!("{id}:")))
            .unwrap_or_default()
            .to_owned()
    };
    let restored_line = line_for(backlog_id);
    assert!(
        restored_line.contains("restored: file:pruned.rs"),
        "{restored_line}"
    );
    assert!(
        !restored_line.contains("declares no usable context"),
        "{restored_line}"
    );
    assert!(
        line_for(empty_id).contains("declares no usable context"),
        "a task with nothing to restore stays actionable"
    );
    assert_eq!(
        workspace.task_json(&["task", "show", backlog_id, "--json"])["context_files"],
        json!(["file:pruned.rs"])
    );

    // A zero-restorable dry run has no action to recommend, while its JSON
    // report and the apply-mode result keep their existing shape and counts.
    let zero_restorable = workspace.task_json(&["task", "lint", "--json"]);
    assert_eq!(zero_restorable["total_restorable"], json!(0));
    assert_eq!(zero_restorable["tasks_written"], json!(0));
    assert_eq!(
        sweep_entry(&zero_restorable, empty_id)["restorable"],
        json!([])
    );
    let zero_restorable_text = String::from_utf8_lossy(
        &workspace
            .run(&["task", "lint"], "zero-restorable dry run")
            .stdout,
    )
    .into_owned();
    assert!(
        !zero_restorable_text.contains("Re-run with --restore-pruned to apply."),
        "a dry run with no restorable entries must not recommend a no-op: {zero_restorable_text}"
    );

    // Repeating the repair finds nothing left to write.
    let repeat = workspace.task_json(&["task", "lint", "--restore-pruned", "--json"]);
    assert_eq!(repeat["total_restorable"], json!(0));
    assert_eq!(repeat["tasks_written"], json!(0));
    assert!(sweep_entry(&repeat, proposed_id).is_null());
    assert!(sweep_entry(&repeat, backlog_id).is_null());
    assert_eq!(sweep_entry(&repeat, empty_id)["empty_surface"], json!(true));
    let repeat_task_count = repeat["tasks"].as_array().expect("sweep tasks").len();
    let repeat_text = String::from_utf8_lossy(
        &workspace
            .run(
                &["task", "lint", "--restore-pruned"],
                "zero-restorable apply",
            )
            .stdout,
    )
    .into_owned();
    let expected_repeat_summary =
        format!("restored 0 recorded entries across {repeat_task_count} task(s).");
    assert!(
        repeat_text.contains(&expected_repeat_summary),
        "apply-mode output should keep its existing zero-restoration summary: {repeat_text}"
    );
    assert_eq!(restores_recorded(proposed_id), 1);
    assert_eq!(restores_recorded(backlog_id), 1);
}

/// The context repair sweep's entry for one task, or `Value::Null` when the
/// sweep reports nothing for it.
fn sweep_entry(sweep: &Value, id: &str) -> Value {
    sweep["tasks"]
        .as_array()
        .expect("sweep tasks")
        .iter()
        .find(|entry| entry["id"] == json!(id))
        .cloned()
        .unwrap_or(Value::Null)
}

/// [ORB-13753] Scope extensions must send the full union: a tool update with
/// only additions previously dropped the task's original selectors.
fn tool_task_update_context_preserves_omissions_replaces_lists_and_clears(
    workspace: &TestWorkspace,
) {
    let routing = workspace.task_json(&["workspace", "show", "--format", "json"]);
    let work = fs::canonicalize(&workspace.work).expect("canonical fixture work");
    assert_eq!(routing["registered"], json!(true));
    assert_eq!(
        routing["checkout"]["repo_root"],
        json!(work.to_string_lossy())
    );
    assert_eq!(
        routing["checkout"]["orbit_dir"],
        json!(work.join(".orbit").to_string_lossy())
    );

    for name in ["existing.rs", "replacement.rs", "[]"] {
        fs::write(workspace.work.join(name), "pub fn fixture() {}\n").expect("fixture file");
    }
    fs::create_dir(workspace.work.join("existing_dir")).expect("fixture directory");
    let id = workspace.add_task("Context replacement semantics");
    let original = json!(["file:existing.rs", "dir:existing_dir"]);

    for (field, replacement, empty) in [
        ("context_files", json!(["file:replacement.rs"]), json!([])),
        ("context_files", json!("file:replacement.rs"), json!(",")),
    ] {
        workspace.run(
            &[
                "task",
                "update",
                &id,
                "--context",
                "file:existing.rs,dir:existing_dir",
            ],
            "seed context",
        );
        let omitted =
            json!({"id": id, "model": "codex", "comment": "Preserve context"}).to_string();
        let updated =
            workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &omitted]);
        assert_eq!(updated["context_files"], original);
        assert_eq!(
            workspace.task_json(&["task", "show", &id, "--json"])["context_files"],
            original,
            "omitting both context fields must preserve the durable list"
        );

        let invalid = json!({"id": id, "model": "codex", field: ""}).to_string();
        let refused = workspace.run_raw(&["tool", "run", "orbit.task.update", "--input", &invalid]);
        assert!(
            !refused.status.success(),
            "empty {field} string must be rejected"
        );
        assert_eq!(
            workspace.task_json(&["task", "show", &id, "--json"])["context_files"],
            original,
            "rejection must leave the durable context unchanged"
        );

        for (value, expected) in [
            (replacement, json!(["file:replacement.rs"])),
            (json!("[]"), json!(["file:[]"])),
            (empty, json!([])),
        ] {
            let input = json!({"id": id, "model": "codex", field: value}).to_string();
            let updated =
                workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &input]);
            assert_eq!(
                updated["context_files"], expected,
                "replacement via {field}"
            );
            assert_eq!(
                workspace.task_json(&["task", "show", &id, "--json"])["context_files"],
                expected,
                "supplied {field} must replace the whole durable list, including clearing"
            );
        }
    }
}

/// A proposed or backlog task's readiness gaps reach whoever files or edits
/// it — the `orbit.task.add` / `orbit.task.update` responses — and
/// `orbit task show` prints them as a `Readiness:` line.
fn task_show_and_write_tools_report_readiness_gaps(workspace: &TestWorkspace) {
    fs::write(workspace.work.join("existing.rs"), "pub fn fixture() {}\n").expect("fixture file");
    let codes = |readiness: &Value| -> Vec<(String, String)> {
        readiness["gaps"]
            .as_array()
            .expect("readiness gaps")
            .iter()
            .map(|gap| {
                (
                    gap["code"].as_str().expect("code").to_string(),
                    gap["severity"].as_str().expect("severity").to_string(),
                )
            })
            .collect()
    };

    let add = json!({
        "title": "Readiness over the tool surface",
        "description": "Filed without context selectors.",
        "complexity": "low",
        "workspace": "trimmed-surface-test",
        "model": "codex",
    })
    .to_string();
    let added = workspace.task_json(&["tool", "run", "orbit.task.add", "--input", &add]);
    let id = added["id"].as_str().expect("task id").to_string();
    assert_eq!(added["readiness"]["ready"], json!(false));
    assert_eq!(
        codes(&added["readiness"]),
        [("missing_context_files".to_string(), "blocking".to_string())]
    );

    let shown = workspace.run(&["task", "show", &id], "show unready task");
    let text = String::from_utf8_lossy(&shown.stdout);
    assert!(
        text.contains("Readiness: not ready") && text.contains("missing_context_files [blocking]"),
        "show names the gap:\n{text}"
    );
    assert_eq!(
        workspace.task_json(&["task", "show", &id, "--json"])["readiness"],
        added["readiness"]
    );

    let update =
        json!({"id": id, "model": "codex", "context_files": ["file:existing.rs"]}).to_string();
    let updated = workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &update]);
    assert_eq!(updated["readiness"], json!({"ready": true, "gaps": []}));
    let shown = workspace.run(&["task", "show", &id], "show ready task");
    assert!(String::from_utf8_lossy(&shown.stdout).contains("Readiness: ready"));

    // Readiness describes only work waiting to be approved or admitted.
    workspace.drive_to_done(&id);
    let done = workspace.task_json(&["task", "show", &id, "--json"]);
    assert!(done.get("readiness").is_none(), "{done}");
    let shown = workspace.run(&["task", "show", &id], "show done task");
    assert!(!String::from_utf8_lossy(&shown.stdout).contains("Readiness:"));
}

/// A creation or readiness-field write that leaves a task in the backlog with
/// no `context_files` warns that it holds no file lock, on the CLI and MCP
/// surfaces alike. Metadata writes do not repeat it.
/// The warning is the task's own advisory backlog readiness
/// gap with its fix, so the assertion pins that consistency rather than the
/// wording. A task with selectors or tagged `no-diff-expected` gets none.
fn backlog_writes_without_context_warn_about_the_missing_file_lock(workspace: &TestWorkspace) {
    fs::write(workspace.work.join("existing.rs"), "pub fn fixture() {}\n").expect("fixture file");
    let expected = |task: &Value| -> Value {
        let gaps = task["readiness"]["gaps"]
            .as_array()
            .expect("readiness gaps");
        assert_eq!(gaps.len(), 1, "{task}");
        let gap = &gaps[0];
        assert_eq!(gap["code"], json!("missing_context_files"), "{task}");
        assert_eq!(gap["severity"], json!("advisory"), "{task}");
        json!([format!(
            "{} Fix: {}.",
            gap["message"].as_str().expect("gap message"),
            gap["fix"].as_str().expect("gap fix")
        )])
    };
    let add = |extra: &[&str]| -> Value {
        let mut args = vec![
            "task",
            "add",
            "--title",
            "Backlog work",
            "--complexity",
            "low",
            "--status",
            "backlog",
            "--json",
        ];
        args.extend_from_slice(extra);
        workspace.task_json(&args)
    };

    let cold = add(&[]);
    assert_eq!(cold["status"], json!("backlog"), "{cold}");
    assert_eq!(cold["warnings"], expected(&cold), "{cold}");
    for extra in [
        ["--context", "file:existing.rs"],
        ["--tag", "no-diff-expected"],
    ] {
        let added = add(&extra);
        assert!(added.get("warnings").is_none(), "{extra:?}: {added}");
    }

    let id = cold["id"].as_str().expect("task id");
    let updated = workspace.task_json(&["task", "update", id, "--priority", "high", "--json"]);
    assert!(updated.get("warnings").is_none(), "{updated}");
    assert_eq!(updated["readiness"], cold["readiness"], "{updated}");
    let input = json!({"id": id, "model": "codex", "priority": "low"}).to_string();
    let tool = workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &input]);
    assert!(tool.get("warnings").is_none(), "{tool}");
    assert_eq!(tool["readiness"], cold["readiness"], "{tool}");
    let input =
        json!({"id": id, "model": "codex", "context_files": ["file:existing.rs"]}).to_string();
    let prepared = workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &input]);
    assert!(prepared.get("warnings").is_none(), "{prepared}");

    // Removing the footprint still warns; unrelated writes must not hide a
    // subsequent readiness edit that reintroduces the missing-context gap.
    let input = json!({"id": id, "context_files": []}).to_string();
    let cleared = workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &input]);
    assert_eq!(cleared["warnings"], expected(&cleared), "{cleared}");
}

/// The existence guard is an operator-surface default, not a wall: work that
/// creates a file records its selector with the explicit escape, and that
/// declaration is durable creation intent for exactly the selectors it named.
/// Re-sending a declared target needs no new escape; a typo, a revoked
/// target, a traversal and a wrong-kind target are refused.
fn allow_missing_context_records_durable_exact_creation_intent(workspace: &TestWorkspace) {
    fs::write(workspace.work.join("existing.rs"), "pub fn fixture() {}\n").expect("fixture file");

    let added = workspace.task_json(&[
        "task",
        "add",
        "--title",
        "Create a new module",
        "--complexity",
        "low",
        "--context",
        "file:existing.rs,file:src/future.rs",
        "--allow-missing-context",
        "--json",
    ]);
    assert_eq!(
        added["context_files"],
        json!(["file:existing.rs", "file:src/future.rs"])
    );
    let id = added["id"].as_str().expect("task id").to_string();
    assert_eq!(workspace.creation_grant(&id), json!(["file:src/future.rs"]));

    // An ordinary write keeps the declared target without the escape.
    workspace.run(
        &[
            "task",
            "update",
            &id,
            "--context",
            "file:src/future.rs,file:existing.rs",
        ],
        "strict re-send",
    );
    assert_eq!(workspace.creation_grant(&id), json!(["file:src/future.rs"]));
    let typo = workspace.run_raw(&[
        "task",
        "update",
        &id,
        "--context",
        "file:existing.rs,file:src/futur.rs",
    ]);
    assert!(
        !typo.status.success(),
        "an undeclared missing selector stays refused"
    );

    // The agent tool surface: dropping the target revokes it, and a revoked
    // target is not accepted back without a new declaration.
    let revoke =
        json!({"id": id, "model": "codex", "context_files": ["file:existing.rs"]}).to_string();
    workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &revoke]);
    assert_eq!(workspace.creation_grant(&id), json!([]));
    let revived = json!({
        "id": id, "model": "codex",
        "context_files": ["file:existing.rs", "file:src/future.rs"],
    })
    .to_string();
    let refused = workspace.run_raw(&["tool", "run", "orbit.task.update", "--input", &revived]);
    assert!(!refused.status.success(), "a revoked grant must not revive");

    let reauthorize = json!({
        "id": id, "model": "codex",
        "context_files": ["file:existing.rs", "file:src/future.rs"],
        "allow_missing_context": true,
    })
    .to_string();
    workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &reauthorize]);
    assert_eq!(workspace.creation_grant(&id), json!(["file:src/future.rs"]));

    for (selector, case) in [
        ("file:../outside.rs", "traversal"),
        ("dir:existing.rs", "an existing target of the other kind"),
    ] {
        let refused = workspace.run_raw(&[
            "task",
            "update",
            &id,
            "--context",
            selector,
            "--allow-missing-context",
        ]);
        assert!(!refused.status.success(), "{case} must stay refused");
    }
    assert_eq!(workspace.creation_grant(&id), json!(["file:src/future.rs"]));

    let tool_add = json!({
        "title": "Tool-declared module",
        "description": "orbit.task.add records the same intent",
        "complexity": "low",
        "context_files": ["file:src/tool_future.rs"],
        "allow_missing_context": true,
    })
    .to_string();
    let added = workspace.task_json(&["tool", "run", "orbit.task.add", "--input", &tool_add]);
    let tool_id = added["id"].as_str().expect("tool task id");
    assert_eq!(
        workspace.creation_grant(tool_id),
        json!(["file:src/tool_future.rs"])
    );
}

fn locks_list_projects_files_held_by_active_tasks(workspace: &TestWorkspace) {
    fs::write(workspace.work.join("held.rs"), "// held\n").expect("write held file");

    let id = workspace.add_task("Holds a lock");
    workspace.run(&["task", "update", &id, "--status", "backlog"], "approve");
    workspace.run(
        &[
            "task",
            "update",
            &id,
            "--plan",
            "1) hold the file",
            "--context",
            "file:held.rs",
            "--status",
            "in-progress",
        ],
        "start with context",
    );

    let output = workspace.run(&["task", "locks", "list", "--json"], "task locks list");
    let value: Value = serde_json::from_slice(&output.stdout).expect("locked JSON");
    assert_eq!(value["total_tasks"], json!(1));
    assert_eq!(value["locked_files"], json!(["file:held.rs"]));
    assert_eq!(value["by_task"][0]["id"], json!(id));
    // ORB-10651: the CLI must project the same `by_reservation` /
    // `total_reservations` fields the underlying `orbit.task.locks` tool
    // returns, not a hand-built projection that omits them.
    assert_eq!(value["by_reservation"], json!([]));
    assert_eq!(value["total_reservations"], json!(0));

    let text = workspace.run(&["task", "locks", "list"], "task locks list text");
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("file:held.rs"), "{stdout}");
}

#[test]
fn task_add_attributes_from_model_flag_and_managed_identity_env() {
    const TEST: &str =
        "task_trimmed_surface::task_add_attributes_from_model_flag_and_managed_identity_env";
    const CHILD: &str = "ORBIT_TASK_ATTRIBUTES_MANAGED_IDENTITY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let home = tempdir().expect("isolated child home");
        let output_dir = tempdir().expect("child output directory");
        let mut command = Command::new(std::env::current_exe().expect("test binary"));
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .current_dir(home.path());
        let output = test_env::run_child_test(&mut command, TEST, output_dir.path());
        test_env::assert_child_test_passed(TEST, output.status, &output.stdout, &output.stderr);
        return;
    }

    let ambient = workspace();
    let workspace = workspace();

    let explicit = workspace.task_json(&[
        "task",
        "add",
        "--title",
        "Explicit model",
        "--description",
        "Model flag attribution",
        "--complexity",
        "low",
        "--model",
        "gpt-6-sol",
        "--json",
    ]);
    assert_eq!(explicit["created_by"], json!("codex"));

    let ambient_registry = ambient.home.join(".orbit");
    let ambient_registry = ambient_registry
        .to_str()
        .expect("ambient registry path is UTF-8");
    let before = ambient.task_json(&["task", "list", "--json"]);
    let _ambient_env = test_env::scoped([
        ("ORBIT_ROOT", Some("/sentinel/orbit-root")),
        ("ORBIT_SESSION_ID", Some("sentinel-session")),
        ("ORBIT_TASK_ID", Some("sentinel-task")),
        ("ORBIT_RUN_ID", Some("sentinel-run")),
        ("ORBIT_ACTIVITY_ID", Some("sentinel-activity")),
        ("ORBIT_STEP_INDEX", Some("sentinel-step")),
        ("ORBIT_AGENT_NAME", Some("sentinel-agent")),
        ("ORBIT_AGENT_MODEL", Some("sentinel-model")),
        ("ORBIT_OPERATOR", Some("1")),
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_TASK_ACTOR_KIND", Some("sentinel-actor")),
        ("ORBIT_REGISTRY_ROOT", Some(ambient_registry)),
        ("ORBIT_WORKSPACE", Some("trimmed-surface-test")),
    ]);

    for _ in 0..2 {
        let output = run_orbit_with_identity(
            &workspace.work,
            &workspace.home,
            &[
                "task",
                "add",
                "--title",
                "Managed identity",
                "--description",
                "Environment attribution",
                "--complexity",
                "low",
                "--json",
            ],
            "codex",
            "gpt-5.6-terra",
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let managed: Value = serde_json::from_slice(&output.stdout).expect("managed task JSON");
        assert_eq!(managed["created_by"], json!("codex"));
        assert_eq!(managed["created_by_model"], json!("gpt-5.6-terra"));
    }

    let after = ambient.task_json(&["task", "list", "--json"]);
    assert_eq!(after, before, "ambient sentinel workspace was modified");

    let fixture_tasks = workspace.task_json(&["task", "list", "--json"]);
    let fixture_tasks = fixture_tasks.as_array().expect("fixture task list");
    assert_eq!(fixture_tasks.len(), 3);
    assert!(
        fixture_tasks
            .iter()
            .all(|task| task["created_by"] == json!("codex")),
        "full model strings normalize to the canonical family"
    );
}

/// [ORB-19636] A create that names a full model keeps it as
/// `created_by_model` beside the family `created_by`; a family-only create
/// records none, and no update rewrites it.
fn task_add_records_a_full_creator_model_once(workspace: &TestWorkspace) {
    let add = json!({
        "title": "Full creator model",
        "description": "Filed with a full model string.",
        "complexity": "low",
        "workspace": "trimmed-surface-test",
        "model": "claude-opus-5-5",
    })
    .to_string();
    let added = workspace.task_json(&["tool", "run", "orbit.task.add", "--input", &add]);
    let id = added["id"].as_str().expect("task id").to_string();
    assert_eq!(added["created_by"], json!("claude"));
    assert_eq!(added["created_by_model"], json!("claude-opus-5-5"));

    let family = workspace.task_json(&[
        "task",
        "add",
        "--title",
        "Family creator",
        "--description",
        "Filed with a bare family",
        "--complexity",
        "low",
        "--model",
        "claude",
        "--json",
    ]);
    assert_eq!(family["created_by"], json!("claude"));
    assert_eq!(family["created_by_model"], Value::Null);

    let rewrite = json!({"id": id, "model": "codex", "created_by_model": "gpt-6-sol"}).to_string();
    let refused = workspace.run_raw(&["tool", "run", "orbit.task.update", "--input", &rewrite]);
    assert!(
        !refused.status.success(),
        "task.update must not accept created_by_model"
    );
    let retitle = json!({"id": id, "model": "gpt-6-sol", "title": "Retitled"}).to_string();
    workspace.task_json(&["tool", "run", "orbit.task.update", "--input", &retitle]);
    let shown = workspace.task_json(&["task", "show", &id, "--json"]);
    assert_eq!(shown["title"], json!("Retitled"));
    assert_eq!(shown["created_by_model"], json!("claude-opus-5-5"));
}

fn locks_release_reaches_the_admin_tool_only_with_the_operator_capability(
    workspace: &TestWorkspace,
) {
    // ORB-10651: reservation ids must have the `reservation-<id>` form or
    // `release` now rejects them before reaching the "no matching row" path
    // this test otherwise exercises.
    const RELEASE: &[&str] = &[
        "task",
        "locks",
        "release",
        "reservation-no-such-reservation",
        "--confirm",
    ];

    let refused = workspace.run_raw(&[
        "task",
        "locks",
        "release",
        "reservation-no-such-reservation",
    ]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("--confirm"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    // ORB-10453: `orbit task locks release` reaches an MCP-inactive tool
    // through the admin `runtime.run_tool` path — the bypass this task closed.
    // The tool chokepoint governs that path too, so an unidentified caller is
    // refused there rather than silently executing.
    let ungoverned = workspace.run_raw(RELEASE);
    assert!(!ungoverned.status.success());
    let denial = String::from_utf8_lossy(&ungoverned.stderr);
    assert!(denial.contains("capability denied"), "{denial}");
    assert!(denial.contains("operator or runner"), "{denial}");

    // With the capability claimed, the tool runs its own business logic: an
    // unknown reservation yields a structured `released: false`, NOT the
    // `ensure_tool_agent_facing` rejection.
    let output = workspace.run_as_operator(RELEASE, "task locks release");
    let value: Value = serde_json::from_slice(&output.stdout).expect("release JSON");
    assert_eq!(value["released"], json!(false));

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("inactive on the agent tool surface"),
        "locks-release must bypass the agent-surface gate:\n{stderr}"
    );
}

fn audit_prune_refuses_unconfirmed_then_deletes_when_confirmed(workspace: &TestWorkspace) {
    workspace.add_task("Create an audit event");
    let before = workspace.task_json(&["audit", "list", "--limit", "100", "--json"]);
    assert!(!before.as_array().expect("audit rows").is_empty());

    let refused = workspace.run_raw(&["audit", "prune", "--older-than", "0s"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--confirm"));
    let after_refusal = workspace.task_json(&["audit", "list", "--limit", "100", "--json"]);
    assert_eq!(after_refusal, before);

    let confirmed = workspace.run_as_operator(
        &["audit", "prune", "--older-than", "0s", "--confirm"],
        "confirmed audit prune",
    );
    assert!(String::from_utf8_lossy(&confirmed.stdout).contains("Pruned"));
    let after = workspace.task_json(&["audit", "list", "--limit", "100", "--json"]);
    assert!(after.as_array().expect("audit rows").is_empty());
}

/// `--fields` on `orbit tool run` keeps what it names: a task write is asked for
/// the `comments` and `history` it omits by default, and `orbit.task.show`'s
/// bare `field` answer is keyed again. Calls outside those rules are only
/// filtered.
fn tool_run_fields_keeps_omitted_write_fields_and_bare_show_values(workspace: &TestWorkspace) {
    let run = |tool: &str, input: Value, fields: &str| {
        let input = input.to_string();
        let mut args = vec!["tool", "run", tool, "--input", &input];
        if !fields.is_empty() {
            args.extend(["--fields", fields]);
        }
        workspace.task_json(&args)
    };
    let keys = |value: &Value| -> Vec<String> {
        let object = value.as_object().expect("object output");
        let mut keys: Vec<String> = object.keys().cloned().collect();
        keys.sort();
        keys
    };
    let add = |title: &str| {
        json!({
            "title": title, "description": "Selected from the output.",
            "complexity": "low", "model": "codex",
        })
    };

    let added = run("orbit.task.add", add("Selected add"), "id,comments,history");
    assert_eq!(keys(&added), ["comments", "history", "id"], "{added}");
    assert_eq!(added["comments"], json!([]));
    let id = added["id"].as_str().expect("task id").to_string();

    let comment = |text: &str| json!({"id": id, "model": "codex", "comment": text});
    let default = run("orbit.task.update", comment("first"), "");
    assert!(
        default.get("comments").is_none() && default.get("history").is_none(),
        "a write omits both by default: {default}"
    );
    let updated = run("orbit.task.update", comment("second"), "comments");
    assert_eq!(keys(&updated), ["comments"], "{updated}");
    let messages = |value: &Value| -> Vec<Value> {
        let comments = value["comments"].as_array().expect("comments");
        comments.iter().map(|row| row["message"].clone()).collect()
    };
    assert_eq!(messages(&updated), ["first", "second"]);
    // The `field` alias in the input joins the selection.
    let mut aliased = comment("third");
    aliased["field"] = json!("status");
    let updated = run("orbit.task.update", aliased, "status,comments");
    assert_eq!(keys(&updated), ["comments", "status"], "{updated}");
    assert_eq!(updated["status"], json!("proposed"));

    let show = |field: &str| run("orbit.task.show", json!({"id": id, "field": field}), field);
    assert_eq!(messages(&show("comments")), ["first", "second", "third"]);
    assert_eq!(show("title"), json!({"title": "Selected add"}));
    assert!(show("readiness")["readiness"]["ready"].is_boolean());
    assert_eq!(show("terminal"), json!({"terminal": false}));

    // A list projects its rows, and another tool's output is only filtered.
    let listed = run("orbit.task.list", json!({}), "history");
    assert!(listed["total"].is_u64(), "{listed}");
    for row in listed["tasks"].as_array().expect("task rows") {
        assert_eq!(row, &json!({}), "{listed}");
    }
    let searched = run(
        "orbit.search",
        json!({"query": "Selected"}),
        "results,history",
    );
    assert_eq!(keys(&searched), ["results"], "{searched}");
}

fn workspace() -> TestWorkspace {
    let mut template = TaskSeed::new("");
    template.description = "Created by the trimmed-surface integration test.".into();
    template.acceptance_criteria = vec!["status lands where the update says".into()];
    template.complexity = orbit_types::task::TaskComplexity::Medium;
    TestWorkspace::new("trimmed-surface-test", template)
}

fn run_orbit_with_identity(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    agent: &str,
    model: &str,
) -> Output {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        // A managed identity this fixture synthesizes itself, on top of a
        // cleared environment — never the host run's (ORB-11300).
        .env("ORBIT_AGENT_NAME", agent)
        .env("ORBIT_AGENT_MODEL", model)
        .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
        .env("ORBIT_RUN_ID", "task-trimmed-surface-managed")
        .args(args);
    command.output().expect("run orbit with managed identity")
}

#[test]
fn governed_status_transitions() {
    let workspace = workspace();
    for (name, check) in [
        (
            "update_status_reopens_terminal_tasks_only_with_an_explicit_force",
            update_status_reopens_terminal_tasks_only_with_an_explicit_force as fn(&TestWorkspace),
        ),
        (
            "update_status_restores_an_archived_task_with_force",
            update_status_restores_an_archived_task_with_force as fn(&TestWorkspace),
        ),
        (
            "update_status_fallback_lists_reachable_statuses",
            update_status_fallback_lists_reachable_statuses as fn(&TestWorkspace),
        ),
        (
            "update_status_refuses_completion_without_review_and_evidence",
            update_status_refuses_completion_without_review_and_evidence as fn(&TestWorkspace),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check(&workspace);
    }
}

#[test]
fn candidate_and_context_updates() {
    let workspace = workspace();
    for (name, check) in [
        (
            "update_discard_candidate_records_the_discard_unless_a_run_is_active",
            update_discard_candidate_records_the_discard_unless_a_run_is_active
                as fn(&TestWorkspace),
        ),
        (
            "update_delivery_link_needs_the_pull_request_and_the_full_head",
            update_delivery_link_needs_the_pull_request_and_the_full_head as fn(&TestWorkspace),
        ),
        (
            "task_update_repeats_dependencies_and_clears_context",
            task_update_repeats_dependencies_and_clears_context as fn(&TestWorkspace),
        ),
        (
            "task_update_rejects_missing_context_file_and_leaves_task_unchanged",
            task_update_rejects_missing_context_file_and_leaves_task_unchanged
                as fn(&TestWorkspace),
        ),
        (
            "task_update_and_add_accept_valid_context_selectors",
            task_update_and_add_accept_valid_context_selectors as fn(&TestWorkspace),
        ),
        (
            "lint_sweep_reports_the_surface_a_restoration_leaves",
            lint_sweep_reports_the_surface_a_restoration_leaves as fn(&TestWorkspace),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check(&workspace);
    }
}

#[test]
fn scope_readiness_and_creation_grants() {
    let workspace = workspace();
    for (name, check) in [
        (
            "tool_task_update_context_preserves_omissions_replaces_lists_and_clears",
            tool_task_update_context_preserves_omissions_replaces_lists_and_clears
                as fn(&TestWorkspace),
        ),
        (
            "task_show_and_write_tools_report_readiness_gaps",
            task_show_and_write_tools_report_readiness_gaps as fn(&TestWorkspace),
        ),
        (
            "backlog_writes_without_context_warn_about_the_missing_file_lock",
            backlog_writes_without_context_warn_about_the_missing_file_lock as fn(&TestWorkspace),
        ),
        (
            "allow_missing_context_records_durable_exact_creation_intent",
            allow_missing_context_records_durable_exact_creation_intent as fn(&TestWorkspace),
        ),
        (
            "task_add_records_a_full_creator_model_once",
            task_add_records_a_full_creator_model_once as fn(&TestWorkspace),
        ),
        (
            "tool_run_fields_keeps_omitted_write_fields_and_bare_show_values",
            tool_run_fields_keeps_omitted_write_fields_and_bare_show_values as fn(&TestWorkspace),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check(&workspace);
    }
}

#[test]
fn lock_and_audit_administration() {
    let workspace = workspace();
    for (name, check) in [
        (
            "locks_list_projects_files_held_by_active_tasks",
            locks_list_projects_files_held_by_active_tasks as fn(&TestWorkspace),
        ),
        (
            "locks_release_reaches_the_admin_tool_only_with_the_operator_capability",
            locks_release_reaches_the_admin_tool_only_with_the_operator_capability
                as fn(&TestWorkspace),
        ),
        (
            "audit_prune_refuses_unconfirmed_then_deletes_when_confirmed",
            audit_prune_refuses_unconfirmed_then_deletes_when_confirmed as fn(&TestWorkspace),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check(&workspace);
    }
}

#[cfg(unix)]
#[test]
fn requeue_discard_candidate_shares_operator_admission() {
    use orbit_core::app::{run as core_run, task as core_task};
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::ExternalRef;
    use orbit_types::workflow::{JobRunState, PipelineState};
    use std::os::unix::fs::PermissionsExt;

    let workspace = workspace();
    let runtime =
        orbit_cmd::test_support::open_resolved_roots(orbit_core::runtime::OrbitRuntimeRoots {
            global_root: workspace.home.join(".orbit"),
            shared_root: workspace.work.join(".orbit"),
            local_root: workspace.work.join(".orbit"),
        })
        .and_then(orbit_core::composition::Opening::into_run)
        .expect("open CLI fixture runtime");

    let add_with_status = |title: &str, status: TaskStatus| -> String {
        let initial = if status == TaskStatus::Archived {
            TaskStatus::Backlog
        } else {
            status
        };
        let id = core_task::add_task(
            &runtime,
            core_task::TaskAddParams {
                title: title.into(),
                description: "CLI requeue parity fixture".into(),
                status: Some(initial),
                ..Default::default()
            },
        )
        .expect("seed task")
        .id;
        if status == TaskStatus::Archived {
            core_task::archive_task_as_operator(&runtime, &id, false).expect("archive task");
        }
        id
    };
    let seed_published_candidate = |id: &str, state: JobRunState, pr_number: Option<&str>| {
        let run = runtime
            .stored()
            .stores()
            .jobs()
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_id": id, "task_ids": [id]})),
                None,
            )
            .expect("insert run");
        if state == JobRunState::Running {
            runtime
                .stored()
                .stores()
                .jobs()
                .mark_job_run_running(
                    &run.run_id,
                    Utc::now() - chrono::Duration::seconds(60),
                    std::process::id(),
                )
                .expect("mark running run");
        } else {
            runtime
                .stored()
                .stores()
                .jobs()
                .finalize_job_run(&run.run_id, state, Utc::now(), Some(1))
                .expect("finalize run");
        }
        let mut pipeline = PipelineState::new(
            run.run_id.clone(),
            run.job_id.clone(),
            json!({"task_id": id, "task_ids": [id]}),
        );
        pipeline.pipeline["push"] = json!({
            "branch": format!("orbit/{id}-aaaa1111"),
            "head_sha": "abc",
        });
        core_run::write_run_state(runtime.stored(), &run.run_id, &pipeline)
            .expect("write pipeline state");
        if let Some(pr) = pr_number {
            orbit_core::test_support::EngineHost::new(&runtime)
                .apply_task_automation_update(
                    id,
                    TaskAutomationUpdate {
                        job_run_id: Some(run.run_id),
                        external_refs: vec![ExternalRef::github_pr(pr.to_string()).unwrap()],
                        ..Default::default()
                    },
                )
                .expect("record PR ref");
        }
    };

    let review_id = add_with_status("Stopped review candidate", TaskStatus::Review);
    seed_published_candidate(&review_id, JobRunState::Interrupted, Some("17"));

    let live_owner_id = add_with_status("Live owner review candidate", TaskStatus::Review);
    seed_published_candidate(&live_owner_id, JobRunState::Running, None);

    let live_parent_id = add_with_status("Live parent review candidate", TaskStatus::Review);
    seed_published_candidate(&live_parent_id, JobRunState::Interrupted, None);
    let parent = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(
            "task_auto_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [live_parent_id]})),
            None,
        )
        .expect("insert parent");
    runtime
        .stored()
        .stores()
        .jobs()
        .mark_job_run_running(
            &parent.run_id,
            Utc::now() - chrono::Duration::seconds(60),
            std::process::id(),
        )
        .expect("mark live parent");

    let done_id = add_with_status("Done candidate", TaskStatus::Done);
    seed_published_candidate(&done_id, JobRunState::Interrupted, None);
    let archived_id = add_with_status("Archived candidate", TaskStatus::Archived);
    seed_published_candidate(&archived_id, JobRunState::Interrupted, None);
    let empty_review_id = add_with_status("Review without candidate", TaskStatus::Review);
    let blocked_id = add_with_status("Blocked plain requeue", TaskStatus::Blocked);

    let bin = workspace.home.join("stub-bin");
    fs::create_dir_all(&bin).expect("create stub bin");
    let closed_pr = workspace.home.join("closed-pr");
    let script = format!(
        r##"#!/bin/sh
case "$1 $2" in
 'pr list') printf '%s\n' '[{{"number":17,"headRefName":"orbit/{review_id}-aaaa1111","body":"Delivers {review_id}.","author":{{"login":"orbit-bot"}}}}]' ;;
 'api user') echo orbit-bot ;;
 'pr close') printf '%s\n' "$3" > '{closed}' ;;
 'pr view') echo '{{"number":17,"state":"OPEN"}}' ;;
 *) exit 1 ;;
esac
"##,
        closed = closed_pr.display()
    );
    fs::write(bin.join("gh"), script).expect("write gh stub");
    fs::set_permissions(bin.join("gh"), fs::Permissions::from_mode(0o755)).expect("chmod gh");

    let run_cli_env = |args: &[&str], extra_env: &[(&str, &str)]| -> Output {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin.clone()];
        paths.extend(std::env::split_paths(&path));
        command
            .current_dir(&workspace.work)
            .env("HOME", &workspace.home)
            .env("USERPROFILE", &workspace.home)
            .env("PATH", std::env::join_paths(paths).expect("join PATH"))
            .args(args);
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.output().expect("run local CLI requeue")
    };
    let run_cli = |args: &[&str]| -> Output { run_cli_env(args, &[("ORBIT_OPERATOR", "1")]) };

    // A non-operator caller stays refused before changing history.
    let review_history_before = core_task::get_task_history(runtime.stored(), &review_id).unwrap();
    let unauth = run_cli_env(
        &[
            "task",
            "requeue",
            &review_id,
            "--discard-candidate",
            "--reason",
            "unauth attempt",
        ],
        &[],
    );
    assert!(!unauth.status.success());
    assert!(
        String::from_utf8_lossy(&unauth.stderr).contains("capability denied"),
        "{}",
        String::from_utf8_lossy(&unauth.stderr)
    );
    assert_eq!(
        core_task::get_task_history(runtime.stored(), &review_id)
            .unwrap()
            .len(),
        review_history_before.len()
    );

    // Blank reason hits the shared core reason invariant without mutating history.
    let blank = run_cli(&[
        "task",
        "requeue",
        &review_id,
        "--discard-candidate",
        "--reason",
        "   ",
    ]);
    assert!(!blank.status.success());
    assert!(
        String::from_utf8_lossy(&blank.stderr)
            .contains(orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE),
        "{}",
        String::from_utf8_lossy(&blank.stderr)
    );
    assert_eq!(
        core_task::get_task_history(runtime.stored(), &review_id)
            .unwrap()
            .len(),
        review_history_before.len()
    );

    // Non-discard requeue stays blocked-only on a review task with a candidate.
    let no_discard = run_cli(&["task", "requeue", &review_id, "--reason", "resume review"]);
    assert!(!no_discard.status.success());
    assert!(
        String::from_utf8_lossy(&no_discard.stderr).contains("only a blocked task can be requeued"),
        "{}",
        String::from_utf8_lossy(&no_discard.stderr)
    );
    assert_eq!(
        core_task::get_task(runtime.stored(), &review_id)
            .unwrap()
            .status,
        TaskStatus::Review
    );
    assert_eq!(
        core_task::get_task_history(runtime.stored(), &review_id)
            .unwrap()
            .len(),
        review_history_before.len()
    );

    // Explicit discard on the stopped review candidate returns to backlog,
    // records the reason, and closes PR #17.
    let discarded = run_cli(&[
        "task",
        "requeue",
        &review_id,
        "--discard-candidate",
        "--reason",
        "discard stale review from CLI",
        "--json",
    ]);
    assert!(
        discarded.status.success(),
        "{}{}",
        String::from_utf8_lossy(&discarded.stdout),
        String::from_utf8_lossy(&discarded.stderr)
    );
    let body: Value = serde_json::from_slice(&discarded.stdout).expect("requeue JSON");
    assert_eq!(body["id"], json!(review_id));
    assert_eq!(body["status"], json!("backlog"));
    assert_eq!(body["candidate_discarded"], json!(true));
    assert_eq!(body["discard_closure"], json!("settled"));
    assert!(body["resumes"].is_null(), "{body}");
    assert!(
        body["next_step"]
            .as_str()
            .unwrap_or_default()
            .contains("implements fresh"),
        "{body}"
    );
    assert_eq!(fs::read_to_string(&closed_pr).unwrap().trim(), "17");
    let task_after = core_task::get_task(runtime.stored(), &review_id).unwrap();
    assert_eq!(task_after.status, TaskStatus::Backlog);
    assert!(!core_task::task_has_discardable_candidate(&runtime, &task_after).unwrap());
    let history_after = core_task::get_task_history(runtime.stored(), &review_id).unwrap();
    assert!(
        history_after
            .iter()
            .any(|e| e.event == "candidate_discarded")
    );
    assert!(history_after.iter().any(|e| {
        e.event == "operator_requeued"
            && e.note
                .as_deref()
                .unwrap_or_default()
                .contains("discard stale review from CLI")
    }));
    assert!(
        history_after
            .iter()
            .any(|e| e.event == "pull_request_closed")
    );
    assert!(
        core_task::get_task_comments(runtime.stored(), &review_id)
            .unwrap()
            .iter()
            .any(|c| c.message.contains("discard stale review from CLI"))
    );

    // Live owners, terminal tasks, and non-blocked tasks with no candidate are
    // refused without changing history.
    for (id, expected_status, expected_phrase) in [
        (&live_owner_id, TaskStatus::Review, "cannot be requeued yet"),
        (
            &live_parent_id,
            TaskStatus::Review,
            "cannot be requeued yet",
        ),
        (&done_id, TaskStatus::Done, "only a blocked task"),
        (&archived_id, TaskStatus::Archived, "only a blocked task"),
        (
            &empty_review_id,
            TaskStatus::Review,
            "no candidate to discard",
        ),
        (&review_id, TaskStatus::Backlog, "no candidate to discard"),
    ] {
        let before_history = core_task::get_task_history(runtime.stored(), id).unwrap();
        let refused = run_cli(&[
            "task",
            "requeue",
            id,
            "--discard-candidate",
            "--reason",
            "should refuse",
        ]);
        assert!(!refused.status.success(), "{id} must be refused");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains(expected_phrase), "{id}: {stderr}");
        assert_eq!(
            core_task::get_task(runtime.stored(), id).unwrap().status,
            expected_status
        );
        assert_eq!(
            core_task::get_task_history(runtime.stored(), id)
                .unwrap()
                .len(),
            before_history.len()
        );
    }

    // Blocked requeue without discard keeps its existing behavior.
    let blocked_out = run_cli(&[
        "task",
        "requeue",
        &blocked_id,
        "--reason",
        "retry blocked from CLI",
        "--json",
    ]);
    assert!(
        blocked_out.status.success(),
        "{}",
        String::from_utf8_lossy(&blocked_out.stderr)
    );
    let blocked_body: Value = serde_json::from_slice(&blocked_out.stdout).expect("blocked JSON");
    assert_eq!(blocked_body["status"], json!("backlog"));
    assert_eq!(blocked_body["candidate_discarded"], json!(false));
    assert!(blocked_body["discard_closure"].is_null());
}
