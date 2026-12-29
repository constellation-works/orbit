//! An unreadable run record must not be reported as this checkout's HEAD.

use chrono::Utc;
use orbit_types::workflow::PipelineState;
use std::process::Command;

use super::task::{enter_isolated_child, test_runtime};
use crate::adapter::tool_execution::run_tool;
use crate::app::task;

fn git(repo: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Orbit Test")
        .env("GIT_AUTHOR_EMAIL", "orbit@example.com")
        .env("GIT_COMMITTER_NAME", "Orbit Test")
        .env("GIT_COMMITTER_EMAIL", "orbit@example.com")
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

#[test]
fn unreadable_run_state_does_not_pin_the_base_to_head() {
    if !enter_isolated_child(
        module_path!(),
        "unreadable_run_state_does_not_pin_the_base_to_head",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    let repo = root.path().join("repo");
    git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("README"), "base\n").expect("seed");
    git(&repo, &["add", "README"]);
    git(&repo, &["commit", "-m", "base"]);

    let head = task::run_base_revision(&runtime, "run-with-no-state")
        .expect("a run with no recorded state still resolves checkout HEAD");
    assert_eq!(head.len(), 40, "{head}");

    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .expect("insert run");
    let state = PipelineState::new(
        run.run_id.clone(),
        run.job_id.clone(),
        serde_json::json!({}),
    );
    runtime
        .stored()
        .stores()
        .jobs()
        .write_run_state(&run.run_id, &state)
        .expect("write state");
    let database = runtime.base().global_root().join("orbit.db");
    let connection = rusqlite::Connection::open(&database).expect("open store");
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .expect("busy timeout");
    let updated = connection
        .execute(
            "UPDATE job_run_states SET pipeline_state_json = '{' WHERE run_id = ?1",
            [&run.run_id],
        )
        .expect("corrupt state");
    assert_eq!(updated, 1, "the run's state row is the one made unreadable");

    let error = task::run_base_revision(&runtime, &run.run_id)
        .expect_err("an unreadable run state is not this checkout");
    assert!(
        error.contains("unreadable"),
        "the error names the failed read, not a HEAD substitution: {error}"
    );
    assert!(
        !error.contains(&head),
        "the unreadable record must not be answered with HEAD {head}: {error}"
    );
}

#[test]
fn decision_precedent_ignores_symlink_blobs_in_the_committed_tree() {
    if !enter_isolated_child(
        module_path!(),
        "decision_precedent_ignores_symlink_blobs_in_the_committed_tree",
    ) {
        return;
    }
    let (root, runtime) = test_runtime();
    drop(runtime);
    let workspace = root.path().join("repo/.orbit");
    let config = workspace.join("config.toml");
    let mut contents = std::fs::read_to_string(&config).unwrap();
    contents.push_str("\n[crews.operator]\nkind = \"human\"\ndescription = \"Operator\"\n");
    std::fs::write(config, contents).unwrap();
    let runtime = crate::composition::from_roots(&root.path().join("global"), &workspace).unwrap();
    let repo = git2::Repository::init(root.path().join("repo")).unwrap();
    let document = r#"---
type: decision
status: active
---
# Pricing
## Rules
```yaml
id: "sign-off"
question: "Which price?"
answer: "Keep"
why: "Approved."
citations: []
depends_on: []
status: "current"
review_by: "2099-01-01"
auto: true
auto_set_by: "operator"
```
"#;
    let blob = repo.blob(document.as_bytes()).unwrap();
    let mut decisions = repo.treebuilder(None).unwrap();
    decisions.insert("regular.md", blob, 0o100644).unwrap();
    decisions.insert("executable.md", blob, 0o100755).unwrap();
    decisions.insert("linked.md", blob, 0o120000).unwrap();
    let mut child = decisions.write().unwrap();
    for name in ["decisions", "corpus", "agents", "docs"] {
        let mut tree = repo.treebuilder(None).unwrap();
        tree.insert(name, child, 0o040000).unwrap();
        child = tree.write().unwrap();
    }
    let tree = repo.find_tree(child).unwrap();
    let signature = git2::Signature::now("Test", "test@example.com").unwrap();
    repo.commit(Some("HEAD"), &signature, &signature, "fixture", &tree, &[])
        .unwrap();
    for (slug, expected) in [
        ("linked", "open"),
        ("regular", "answered"),
        ("executable", "answered"),
    ] {
        let task = task::add_task(
            &runtime,
            task::TaskAddParams {
                title: format!("Precedent for {slug}"),
                acceptance_criteria: vec!["Done".into()],
                status: Some(orbit_types::task::TaskStatus::Backlog),
                crew: Some("operator".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let result = run_tool(
            &runtime,
            "orbit.decision.raise",
            serde_json::json!({
                "task_id": task.id, "question": "Which price?", "topic": format!("{slug}/sign-off"),
                "model": "claude", "options": [
                    {"label": "Keep", "consequence": "Keep it", "recommended": true},
                    {"label": "Change", "consequence": "Change it"}
                ]
            }),
        )
        .unwrap();
        assert_eq!(result["state"], expected, "{slug}: {result}");
    }
}
