use chrono::Utc;
use orbit_common::OrbitError;
use orbit_store::contract::FrictionAddParams;
use orbit_types::desktop::*;
use orbit_types::record::FrictionStatus;
use orbit_types::task::{ExternalRef, TaskRelation, TaskRelationType, TaskStatus};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::desktop::session;
#[cfg(unix)]
use crate::adapter::tool_execution::run_tool;
use crate::app::task;
#[cfg(unix)]
use crate::app::task::FAIL_HISTORY_READ;
#[cfg(unix)]
use crate::app::task::desktop::write::FAIL_SIDE_EFFECT_READ;
use crate::app::task::tests::task::{enter_isolated_child, test_runtime};
use crate::app::task::{TaskAddParams, TaskUpdateParams};
use crate::runtime::stored::friction::WorkspaceFrictions as FrictionStore;
use crate::runtime::task_pr_forge::{ForgePullRequest, TaskPrForge};

const PR_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

#[derive(Default)]
struct ReplayForge {
    open: Mutex<Vec<ForgePullRequest>>,
    closed: Mutex<Vec<u64>>,
}

impl TaskPrForge for ReplayForge {
    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(self.open.lock().unwrap().clone())
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".to_string())
    }

    fn close_pull_request(&self, _: &Path, number: u64, _: &str) -> Result<(), OrbitError> {
        self.open.lock().unwrap().retain(|pr| pr.number != number);
        self.closed.lock().unwrap().push(number);
        Ok(())
    }
}

/// A stand-in `gh`, first on `PATH` while the guard lives, that reports pull
/// request #17 open at [`PR_HEAD`].
#[cfg(unix)]
fn provider_reports_pr_17() -> orbit_common::test_env::ScopedEnv {
    let bin = PathBuf::from(std::env::var("HOME").unwrap()).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    let answer = json!({
        "number": 17,
        "state": "OPEN",
        "headRefName": "orbit/fixture",
        "headRefOid": PR_HEAD,
        "baseRefName": "main",
        "url": "https://github.com/owner/repository/pull/17",
        "statusCheckRollup": [],
    });
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\n[ \"$1 $2 $3\" = \"pr view 17\" ] || {{ echo \"unexpected: gh $*\" >&2; exit 1; }}\n\
             printf '%s' '{answer}'\n"
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    orbit_common::test_env::scoped([("PATH", Some(path.to_str().unwrap()))])
}

fn rewrite_receipt_notes(runtime: &crate::runtime::Run, id: &str, legacy: bool) {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    let registry =
        TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root())).unwrap();
    let path = registry
        .find_task_binding(id)
        .unwrap()
        .unwrap()
        .canonical_path
        .join(orbit_types::task::TASK_EVENTS_FILE_NAME);
    let rows: String = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut row: serde_json::Value = serde_json::from_str(line).unwrap();
            if let Some("desktop_mutation" | "desktop_pr_closure") = row["type"].as_str() {
                if legacy {
                    let request_id = row["decision"]["request_id"].as_str().unwrap();
                    row["note"] = if row["type"] == "desktop_mutation" {
                        json!(format!(
                            "desktop_request={request_id} digest={}",
                            row["decision"]["payload_digest"].as_str().unwrap()
                        ))
                    } else {
                        json!(format!("desktop_request={request_id}"))
                    };
                    row.as_object_mut().unwrap().remove("decision");
                } else {
                    row["note"] = json!("Unrelated diagnostic prose.");
                }
            }
            format!("{row}\n")
        })
        .collect();
    std::fs::write(path, rows).unwrap();
}

/// Fault injection is necessary to stop exactly after the receipt commits,
/// before its first post-lock read, without relying on process timing.
#[test]
#[cfg(unix)]
fn completion_replay_finishes_side_effects_after_a_post_lock_read_failure() {
    if !enter_isolated_child(
        module_path!(),
        "completion_replay_finishes_side_effects_after_a_post_lock_read_failure",
    ) {
        return;
    }
    let _gh = provider_reports_pr_17();
    let (_root, runtime) = test_runtime();
    let forge = Arc::new(ReplayForge::default());
    let runtime = crate::runtime::with_task_pr_forge(runtime, forge.clone());
    let frictions = FrictionStore::open(
        runtime.stored().sqlite_store().expect("store"),
        runtime.base().workspace_id().expect("workspace id"),
        crate::runtime::data_root(runtime.base()).join("frictions"),
    )
    .expect("friction store");
    let friction = frictions
        .add(FrictionAddParams {
            actor: None,
            model: "codex".to_string(),
            title: None,
            body: "Desktop completion resolves this target".to_string(),
            tags: vec!["tooling".to_string()],
            status: FrictionStatus::Open,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: Utc::now(),
        })
        .expect("add friction")
        .record
        .id;
    let text_friction = frictions
        .add(FrictionAddParams {
            actor: None,
            model: "codex".to_string(),
            title: None,
            body: "Named only in the task text".to_string(),
            tags: vec!["tooling".to_string()],
            status: FrictionStatus::Open,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: Utc::now(),
        })
        .expect("add text friction")
        .record
        .id;
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Complete through desktop".to_string(),
            description: format!("Exercise desktop completion replay; cites {text_friction}."),
            acceptance_criteria: vec!["Side effects finish once.".to_string()],
            relations: vec![TaskRelation {
                relation_type: TaskRelationType::Resolves,
                target: friction.clone(),
                regression: None,
            }],
            plan: "1) implement 2) validate".to_string(),
            external_refs: vec![ExternalRef::github_pr("17").expect("PR reference")],
            ..Default::default()
        },
    )
    .expect("add task");
    for status in [TaskStatus::InProgress, TaskStatus::Review] {
        task::update_task(
            &runtime,
            &task.id,
            TaskUpdateParams {
                execution_summary: Some("Delivered.".to_string()),
                status: Some(status),
                ..Default::default()
            },
        )
        .expect("advance task");
    }
    // #17 is the reviewed landing, kept open; #12 is an earlier stale one.
    let open_prs = [17, 12].map(|number| ForgePullRequest {
        number,
        head_branch: format!("orbit/{}-{number:08x}", task.id),
        body: format!("Task {}", task.id),
        author: "orbit-bot".to_string(),
    });
    *forge.open.lock().unwrap() = open_prs.to_vec();
    let operator = session(true);
    let revision = task::desktop_task_snapshot(&runtime, &task.id, &operator)
        .expect("snapshot")
        .revision;
    let criterion = DesktopCriterionOutcome {
        criterion: "Side effects finish once.".into(),
        met: true,
        evidence: vec!["execution_summary".into()],
    };
    let request = DesktopTaskRequest {
        request_id: "complete".into(),
        operation: DesktopTaskOperation::Review {
            id: task.id.clone(),
            expected_revision: revision,
            verdict: DesktopReviewVerdict {
                decision: DesktopReviewDecision::Accept,
                rationale: "Delivered.".into(),
                criteria: vec![criterion],
                evidence: vec!["execution_summary".into()],
                expected_run_id: None,
                expected_head: Some(PR_HEAD.into()),
            },
            complete: true,
        },
    };
    let friction_status = || frictions.show(&friction).unwrap().unwrap().record.status;
    let text_friction_status = || {
        frictions
            .show(&text_friction)
            .unwrap()
            .unwrap()
            .record
            .status
    };

    FAIL_SIDE_EFFECT_READ.with(|fail| fail.set(true));
    let error = task::desktop_task_write(&runtime, request.clone(), None, None, &operator)
        .expect_err("post-lock read fails once");
    assert!(
        matches!(&error, OrbitError::DesktopWriteAccepted { reason, .. }
            if reason.contains("injected post-lock task read failure")),
        "{error}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id).unwrap().status,
        TaskStatus::Done
    );
    assert!(forge.closed.lock().unwrap().is_empty());
    assert_eq!(friction_status(), FrictionStatus::Open);

    // A history read that fails on the replay drops nothing: the target stays
    // owed until a replay can read the completion's record.
    rewrite_receipt_notes(&runtime, &task.id, false);
    FAIL_HISTORY_READ.with(|fail| fail.set(true));
    assert!(
        task::desktop_task_write(&runtime, request.clone(), None, None, &operator)
            .expect("replay survives the failed read")
            .replayed
    );
    assert_eq!(friction_status(), FrictionStatus::Open);

    rewrite_receipt_notes(&runtime, &task.id, false);
    let replay = task::desktop_task_write(&runtime, request.clone(), None, None, &operator)
        .expect("replay finishes the side effects");
    assert!(replay.replayed);
    assert_eq!(*forge.closed.lock().unwrap(), vec![12]);
    assert_eq!(friction_status(), FrictionStatus::Resolved);
    // A desktop completion retains no delivered commit, so a target named
    // only in text is settled on the record instead of staying owed.
    assert_eq!(
        text_friction_status(),
        FrictionStatus::Open,
        "no landing evidence authorizes the text target"
    );
    let settled = format!("target={text_friction}");
    assert!(
        task::get_task_history(runtime.stored(), &task.id)
            .unwrap()
            .iter()
            .any(|entry| {
                entry.event == "resolves_side_effect_recovered"
                    && entry
                        .note
                        .as_deref()
                        .is_some_and(|note| note.starts_with(&settled))
            })
    );

    // A human reopens the target and the forge lists #12 again; neither
    // successful effect is repeated on another replay.
    run_tool(
        &runtime,
        "orbit.friction.update",
        json!({"id": friction, "status": "open"}),
    )
    .expect("human reopens target");
    *forge.open.lock().unwrap() = open_prs.to_vec();
    rewrite_receipt_notes(&runtime, &task.id, false);
    let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    let revision = task::desktop_task_snapshot(&runtime, &task.id, &operator)
        .unwrap()
        .revision;
    let again = task::desktop_task_write(&runtime, request.clone(), None, None, &operator)
        .expect("second replay");
    assert!(again.replayed);
    assert_eq!(again.snapshot.revision, revision);
    assert_eq!(
        task::get_task_history(runtime.stored(), &task.id).unwrap(),
        history,
        "successful effects are not repeated"
    );
    assert_eq!(
        *forge.closed.lock().unwrap(),
        vec![12],
        "the recorded PR closure is not run again"
    );
    assert_eq!(
        friction_status(),
        FrictionStatus::Open,
        "a successful resolve must not override a later human reopening"
    );
    rewrite_receipt_notes(&runtime, &task.id, true);
    let legacy_history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    assert!(
        task::desktop_task_write(&runtime, request, None, None, &operator)
            .unwrap()
            .replayed
    );
    assert_eq!(
        task::get_task_history(runtime.stored(), &task.id).unwrap(),
        legacy_history
    );
    assert_eq!(
        *forge.closed.lock().unwrap(),
        vec![12],
        "legacy closure marker must prevent a repeated closure"
    );
}
