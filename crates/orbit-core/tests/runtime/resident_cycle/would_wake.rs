//! Standing residents slices 1 and 2: the would-wake log (`resident.wake.would`)
//! and condition wakes with the 10-minute hold.
//!
//! Live due checks compute qualifying attention items for each active
//! mandate's covered workspaces and rights, recording `resident.wake.would`
//! whenever the set of item fingerprints changes (without calling providers).
//! Qualifying items that have stood for the 10-minute hold become
//! `attention:<kind>:<subject>` wake items in the grant and brief, bounded by
//! the cadence floor and capped at 50 most severe items.

use orbit_common::OrbitError;
use orbit_core::app::resident;
use orbit_core::app::task::{self, FinalRecoveryCompletion, FinalRecoveryRequest};
use orbit_core::runtime::workspace::catalog::{
    FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
};
use orbit_store::contract::{ExecutionClaimPhase, LeafObservation};
use orbit_types::workflow::{JobRunState, RESIDENT_CYCLE_GRANTED_EVENT, ResidentCycleGrant};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::attention_observation::{expire_claim, seed_bound_claim};

struct FreshWorkspaces {
    targets: Vec<FederatedWorkspaceTarget>,
    global: PathBuf,
}

impl WorkspaceCatalog for FreshWorkspaces {
    fn resolve_scope(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
        Ok(self
            .targets
            .iter()
            .filter(|target| match scope {
                WorkspaceScope::Selectors(selectors) => selectors
                    .iter()
                    .any(|s| s == &target.workspace_id || s == &target.name),
                _ => true,
            })
            .cloned()
            .collect())
    }

    fn open(&self, target: &FederatedWorkspaceTarget) -> Result<orbit_runtime::Stored, OrbitError> {
        Ok(
            orbit_core::composition::from_roots(&self.global, &target.repo_root.join(".orbit"))?
                .stored()
                .clone(),
        )
    }
}

pub(super) struct TwoWorkspaces {
    pub(super) targets: Vec<FederatedWorkspaceTarget>,
    pub(super) runtimes: Vec<Run>,
}

impl WorkspaceCatalog for TwoWorkspaces {
    fn resolve_scope(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
        Ok(match scope {
            WorkspaceScope::Selectors(selectors) => self
                .targets
                .iter()
                .filter(|target| {
                    selectors.iter().any(|selector| {
                        selector == &target.workspace_id || selector == &target.name
                    })
                })
                .cloned()
                .collect(),
            _ => self.targets.clone(),
        })
    }

    fn open(&self, target: &FederatedWorkspaceTarget) -> Result<orbit_runtime::Stored, OrbitError> {
        let index = self
            .targets
            .iter()
            .position(|known| known.workspace_id == target.workspace_id)
            .expect("the catalog opens only workspaces it resolved");
        Ok(self.runtimes[index].stored().clone())
    }
}

pub(super) fn block_with_final_recovery(
    runtime: &Run,
    repo: &Path,
    task_id: &str,
    decision: Option<&Value>,
) {
    block_with_final_recovery_run(
        runtime,
        repo,
        task_id,
        &format!("jrun-would-wake-{task_id}"),
        decision,
    );
}

fn block_with_final_recovery_run(
    runtime: &Run,
    repo: &Path,
    task_id: &str,
    run_id: &str,
    decision: Option<&Value>,
) {
    task::update_task_with_identity(
        runtime,
        task_id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            plan: Some("Resolve the block.".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let observed = task::final_recovery_revision(
        runtime.stored(),
        &task::get_task(runtime.stored(), task_id).unwrap(),
    )
    .unwrap();
    task::apply_final_recovery(
        runtime,
        &FinalRecoveryRequest {
            task_id: task_id.to_string(),
            run_id: run_id.to_string(),
            observed,
            repo_root: repo.to_path_buf(),
            base_ref: "main".to_string(),
            completion: FinalRecoveryCompletion::Review,
            requeue_bound: Default::default(),
        },
        decision,
    )
    .unwrap();
    assert_eq!(
        task::get_task(runtime.stored(), task_id).unwrap().status,
        TaskStatus::Blocked
    );
}

fn triage_decision() -> Value {
    json!({
        "decision": "decide",
        "summary": "Pick how to proceed after final recovery.",
        "options": [
            {
                "summary": "Requeue for another pass",
                "consequence": "Task moves back to backlog.",
                "action": {"kind": "requeue"}
            },
            {
                "summary": "Re-pilot requirements",
                "consequence": "Pilot re-evaluates the task.",
                "action": {"kind": "re_pilot"}
            }
        ],
        "recommended": 1
    })
}

pub(super) fn escalate_without_options() -> Value {
    json!({
        "decision": "escalate",
        "summary": "Blocked with no automatic recovery option."
    })
}

fn git(repo: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn would_wake_records_qualifying_items_without_waking_and_reports_via_show() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::would_wake_records_qualifying_items_without_waking_and_reports_via_show",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched baseline task");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["dispatch"]);

    let now = Utc::now();
    // Complete one cycle so the mandate is neither first_cycle nor heartbeat-due.
    fx.complete_cycle_at(&mandate, "would-wake-cycle-1", now);

    // Initially no qualifying items: live tick records nothing and mandate is not due.
    let tick_1 = now + Duration::minutes(2);
    evaluate_routine(&fx.automation_runtime(), &routine(), false, tick_1).unwrap();
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(shown["would_wake"]["count"], 0, "{shown}");
    assert_eq!(shown["would_wake"]["recent"], json!([]), "{shown}");
    assert!(fx.due_mandates(tick_1).is_empty());

    // Create a qualifying `blocked` attention item.
    let blocked_task = fx.task("Blocked delivery task");
    block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &blocked_task,
        Some(&escalate_without_options()),
    );

    let tick_2 = now + Duration::minutes(5);
    // Preview mode must not record anything.
    evaluate_routine(&fx.automation_runtime(), &routine(), true, tick_2).unwrap();
    let shown_after_preview = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(
        shown_after_preview["would_wake"]["count"], 0,
        "{shown_after_preview}"
    );

    // Live due check inside the 10-minute hold records one `resident.wake.would`
    // event without waking the mandate (`due_mandates` remains empty).
    evaluate_routine(&fx.automation_runtime(), &routine(), false, tick_2).unwrap();
    assert!(fx.due_mandates(tick_2).is_empty());
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(shown["live_cycle"], Value::Null, "{shown}");
    assert_eq!(shown["would_wake"]["count"], 1, "{shown}");
    let recent = shown["would_wake"]["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 1, "{shown}");
    assert_eq!(recent[0]["would_wake"], true, "{shown}");
    assert_eq!(recent[0]["item_count"], 1, "{shown}");
    let items = recent[0]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{shown}");
    assert_eq!(items[0]["kind"], "blocked", "{shown}");
    assert_eq!(items[0]["refs"]["task_id"], blocked_task, "{shown}");

    // Unchanged fingerprints on the next live tick record no duplicate event.
    let tick_3 = now + Duration::minutes(7);
    evaluate_routine(&fx.automation_runtime(), &routine(), false, tick_3).unwrap();
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(shown["would_wake"]["count"], 1, "{shown}");

    // When a second qualifying item appears (another blocked task), a second event is recorded.
    let blocked_two = fx.task("Second blocked task");
    block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &blocked_two,
        Some(&escalate_without_options()),
    );
    let tick_4 = now + Duration::minutes(9);
    evaluate_routine(&fx.automation_runtime(), &routine(), false, tick_4).unwrap();
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(shown["would_wake"]["count"], 2, "{shown}");
    assert_eq!(shown["would_wake"]["recent"][0]["item_count"], 2, "{shown}");

    // Once the hold and floor elapse, a cycle carries the held condition items
    // in both its grant (`attention:<kind>:<subject>`) and its brief.
    let run = fx.cycle_run(&mandate, "would-wake-cycle-2");
    let brief = fx.begin_cycle(&run, now + Duration::minutes(30));
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let reasons = brief["wake"]["reasons"].as_array().unwrap();
    assert!(reasons.contains(&json!("digest_changed")), "{brief}");
    assert_eq!(brief["condition_items_total"], 2, "{brief}");
    assert_eq!(brief["condition_items_omitted"], 0, "{brief}");
    let ws_id = fx.runtime.base().workspace_id().unwrap();
    let history = task::get_task_history(fx.runtime.stored(), &mandate).unwrap();
    let grant = history
        .iter()
        .rev()
        .filter(|entry| entry.event == RESIDENT_CYCLE_GRANTED_EVENT)
        .find_map(|entry| serde_json::from_str::<ResidentCycleGrant>(entry.note.as_deref()?).ok())
        .unwrap();
    let wake_items = grant.wake_items.unwrap_or_default();
    assert!(
        wake_items.contains_key(&format!("attention:blocked:{ws_id}:{blocked_task}")),
        "held condition item must be recorded in grant wake_items: {wake_items:?}"
    );
    assert!(
        wake_items.contains_key(&format!("attention:blocked:{ws_id}:{blocked_two}")),
        "second held condition item must be recorded in grant wake_items: {wake_items:?}"
    );
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    fx.stop_run(&run, JobRunState::Success);
}

#[test]
fn would_wake_right_to_kind_mapping_and_covered_workspace_scope() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::would_wake_right_to_kind_mapping_and_covered_workspace_scope",
    ) {
        return;
    }
    let mut fx = fixture();
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let other_global = root.path().join("other-global");
    let other_repo = root.path().join("other-repo");
    std::fs::create_dir_all(&other_global).unwrap();
    std::fs::create_dir_all(other_repo.join(".orbit")).unwrap();
    std::fs::write(other_repo.join(".orbit/config.toml"), CONFIG).unwrap();
    let other_raw =
        orbit_core::composition::from_roots(&other_global, &other_repo.join(".orbit")).unwrap();
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let other_id = other_raw.base().workspace_id().unwrap();
    assert_ne!(home_id, other_id);
    let targets = vec![
        FederatedWorkspaceTarget {
            workspace_id: home_id.clone(),
            name: fx.runtime.base().workspace_label(),
            repo_root: fx.repo.clone(),
        },
        FederatedWorkspaceTarget {
            workspace_id: other_id.clone(),
            name: "other".into(),
            repo_root: other_repo.clone(),
        },
    ];
    let catalog = Arc::new(TwoWorkspaces {
        targets,
        runtimes: vec![fx.runtime.clone(), other_raw.clone()],
    });
    fx.runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), catalog.clone()),
        Some("fixture-machine".into()),
    );
    let other_runtime = orbit_core::runtime::with_workspace_catalog(other_raw, catalog);

    // Seed a block_triage decision + blocked task in home, a non-triage
    // agent_request decision in home, and a blocked task in `other`.
    let home_triage = fx.task("Home triage block");
    block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &home_triage,
        Some(&triage_decision()),
    );

    let home_agent_req = fx.add_task(TaskAddParams {
        title: "Home agent request".into(),
        crew: Some("dk".into()),
        ..Default::default()
    });
    fx.update_task(
        &home_agent_req,
        TaskUpdateParams {
            plan: Some("1. Answer decision".into()),
            ..Default::default()
        },
    );
    fx.update_task(
        &home_agent_req,
        TaskUpdateParams {
            status: Some(orbit_types::task::TaskStatus::Backlog),
            ..Default::default()
        },
    );
    orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.raise",
        json!({
            "task_id": home_agent_req,
            "model": "codex",
            "question": "Non-triage decision?",
            "options": [
                {"label": "Yes", "consequence": "Proceed", "recommended": true},
                {"label": "No", "consequence": "Wait"}
            ]
        }),
    )
    .unwrap();

    let other_blocked_id = task::add_task(
        &other_runtime,
        TaskAddParams {
            title: "Other workspace blocked task".into(),
            description: "Blocked in other workspace.".into(),
            acceptance_criteria: vec!["Resolved".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    block_with_final_recovery(
        &other_runtime,
        &other_repo,
        &other_blocked_id,
        Some(&escalate_without_options()),
    );

    // Failed non-delivery run must NOT wake `recover` or `dispatch`.
    let failed_pilot = fx.cycle_run(&home_triage, "failed-non-delivery");
    fx.stop_run(&failed_pilot, JobRunState::Failed);

    let watched = fx.task("Watched");
    // Mandate 1: only `answer_triage` in `home`: wakes ONLY on `decision_open`
    // for `block_triage` (not `blocked`, not `agent_request`, not `other`).
    let triage_mandate = fx.mandate(&watched);
    fx.grant(&triage_mandate, &["answer_triage"]);

    // Mandate 2: `promote` only -> no attention kind qualifies.
    let promoter = fx.mandate(&watched);
    fx.grant(&promoter, &["promote"]);

    // Mandate 3: `recover` covering BOTH `home` and `other`.
    let multi_ws_mandate = fx.add_task(TaskAddParams {
        title: "[orchestration]: multi-ws recover - sol".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Recover across both workspaces",
        "exit_criteria": ["Done"],
        "workspaces": [home_id, other_id],
        "watch": {"tasks": [watched], "tags": []},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    fx.update_task(
        &multi_ws_mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
    );
    fx.operator_call(
        "orbit.resident.grant",
        json!({
            "task_id": multi_ws_mandate,
            "add": ["recover"],
            "workspaces": [home_id, other_id],
        }),
    );

    let now = Utc::now();
    for id in [&triage_mandate, &promoter, &multi_ws_mandate] {
        fx.complete_cycle_at(id, &format!("init-{id}"), now);
    }

    let check_at = now + Duration::minutes(5);
    let auto_rt = orbit_core::runtime::with_automation_machine_identity(
        fx.runtime.clone(),
        Some("fixture-machine".into()),
    );
    evaluate_routine(&auto_rt, &routine(), false, check_at).unwrap();

    // Triage mandate recorded only `home_triage` (folded `block_triage` inside
    // `blocked` carrying `refs.decision_id`), ignoring `home_agent_req` and
    // `other_blocked_id`.
    let triage_shown = resident::show_resident_mandate(&fx.runtime, &triage_mandate).unwrap();
    assert_eq!(triage_shown["would_wake"]["count"], 1, "{triage_shown}");
    let triage_items = triage_shown["would_wake"]["recent"][0]["items"]
        .as_array()
        .unwrap();
    assert_eq!(triage_items.len(), 1, "{triage_shown}");
    assert_eq!(triage_items[0]["kind"], "blocked", "{triage_shown}");
    assert_eq!(
        triage_items[0]["refs"]["task_id"], home_triage,
        "{triage_shown}"
    );
    assert!(
        triage_items[0]["refs"]["decision_id"].is_string(),
        "{triage_shown}"
    );

    // Promote mandate recorded nothing.
    let promoter_shown = resident::show_resident_mandate(&fx.runtime, &promoter).unwrap();
    assert_eq!(promoter_shown["would_wake"]["count"], 0, "{promoter_shown}");

    // Multi-workspace `recover` mandate recorded `blocked` from BOTH `home` and `other`,
    // and did NOT record `run_failed` or `decision_open`.
    let multi_shown = resident::show_resident_mandate(&fx.runtime, &multi_ws_mandate).unwrap();
    assert_eq!(multi_shown["would_wake"]["count"], 1, "{multi_shown}");
    let multi_items = multi_shown["would_wake"]["recent"][0]["items"]
        .as_array()
        .unwrap();
    let mut kinds_and_tasks: Vec<(String, String, String)> = multi_items
        .iter()
        .map(|item| {
            (
                item["workspace"].as_str().unwrap().to_string(),
                item["kind"].as_str().unwrap().to_string(),
                item["refs"]["task_id"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    kinds_and_tasks.sort();
    let mut expected = vec![
        (home_id, "blocked".to_string(), home_triage),
        (other_id, "blocked".to_string(), other_blocked_id),
    ];
    expected.sort();
    assert_eq!(kinds_and_tasks, expected, "{multi_shown}");
}

#[test]
fn would_wake_skips_a_stale_claim_whose_run_is_alive() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::would_wake_skips_a_stale_claim_whose_run_is_alive",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["recover"]);
    let now = Utc::now();
    fx.complete_cycle_at(&mandate, "claim-wake-cycle-1", now);

    // Two expired claims on another host; only one of them was just reported.
    let [live, silent] = ["jrun-live-leaf", "jrun-silent-leaf"].map(|run_id| {
        let task = fx.task(run_id);
        seed_bound_claim(
            &fx.runtime,
            &task,
            run_id,
            ExecutionClaimPhase::Running,
            "other-host",
        );
        expire_claim(&fx.runtime, &format!("claim-{run_id}"));
        format!("claim-{run_id}")
    });
    fx.runtime
        .stored()
        .stores()
        .tasks()
        .record_leaf_observation(
            &live,
            &LeafObservation {
                machine_id: "other-host".into(),
                run_id: "jrun-live-leaf".into(),
                received_at: now,
                memory_stalled_since: None,
            },
        )
        .unwrap();

    evaluate_routine(
        &fx.automation_runtime(),
        &routine(),
        false,
        now + Duration::minutes(5),
    )
    .unwrap();
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    let woken: Vec<&Value> = shown["would_wake"]["recent"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "claim_stale")
        .map(|item| &item["refs"]["claim_id"])
        .collect();
    assert_eq!(woken, [&json!(silent)], "{shown}");
}

#[test]
fn would_wake_wakes_only_claimed_and_running_stale_claims() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::would_wake_wakes_only_claimed_and_running_stale_claims",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["recover"]);
    let now = Utc::now();
    fx.complete_cycle_at(&mandate, "claim-phase-wake-cycle-1", now);

    // Seed expired claims without a live run for every unsettled phase. None
    // has a review hold, so all four remain visible to an operator.
    for (run_id, phase) in [
        ("jrun-phase-claimed", ExecutionClaimPhase::Claimed),
        ("jrun-phase-running", ExecutionClaimPhase::Running),
        ("jrun-phase-handed-off", ExecutionClaimPhase::HandedOff),
        (
            "jrun-phase-repair-pending",
            ExecutionClaimPhase::RepairPending,
        ),
    ] {
        let task = fx.task(run_id);
        seed_bound_claim(&fx.runtime, &task, run_id, phase, "other-host");
        expire_claim(&fx.runtime, &format!("claim-{run_id}"));
    }

    let operator = call(
        &fx.runtime,
        "orbit.attention",
        json!({"kind": "claim_stale"}),
        McpCapability::Operator,
    )
    .unwrap();
    let mut visible: Vec<&str> = operator["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["refs"]["claim_id"].as_str())
        .collect();
    visible.sort_unstable();
    assert_eq!(
        visible,
        [
            "claim-jrun-phase-claimed",
            "claim-jrun-phase-handed-off",
            "claim-jrun-phase-repair-pending",
            "claim-jrun-phase-running",
        ],
        "{operator}"
    );

    evaluate_routine(
        &fx.automation_runtime(),
        &routine(),
        false,
        now + Duration::minutes(5),
    )
    .unwrap();
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    let mut woken: Vec<&str> = shown["would_wake"]["recent"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "claim_stale")
        .filter_map(|item| item["refs"]["claim_id"].as_str())
        .collect();
    woken.sort_unstable();
    assert_eq!(
        woken,
        ["claim-jrun-phase-claimed", "claim-jrun-phase-running"],
        "{shown}"
    );
}

#[test]
fn would_wake_reads_cached_ci_red_without_provider_calls() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::would_wake_reads_cached_ci_red_without_provider_calls",
    ) {
        return;
    }
    let fx = fixture();
    git(&fx.repo, &["config", "user.email", "test@example.test"]);
    git(&fx.repo, &["config", "user.name", "Test"]);
    git(
        &fx.repo,
        &["remote", "add", "origin", "git@github.com:acme/orbit.git"],
    );
    let head = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&fx.repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(&fx.repo, &["update-ref", "refs/remotes/origin/main", &head]);

    let state = fx._root.path().join("gh-state");
    let bin = fx._root.path().join("bin");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\nstate='{state_dir}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac\n",
        state_dir = state.display()
    );
    let gh = bin.join("gh");
    std::fs::write(&gh, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let joined_path = std::env::join_paths(paths).unwrap();
    drop(fx.env.borrow_mut().take());
    let mut env_pairs: Vec<(&str, Option<&str>)> = TOOL_ENV.iter().map(|&k| (k, None)).collect();
    env_pairs.push(("PATH", Some(joined_path.to_str().unwrap())));
    *fx.env.borrow_mut() = Some(orbit_common::test_env::scoped(env_pairs));
    std::fs::write(state.join("calls"), "").unwrap();
    let run_ts = Utc::now().to_rfc3339();
    std::fs::write(
        state.join("runs.json"),
        json!([{
            "databaseId": 9001,
            "number": 1,
            "workflowName": "CI",
            "displayTitle": "CI failed on main",
            "status": "completed",
            "conclusion": "failure",
            "event": "push",
            "headBranch": "main",
            "headSha": head,
            "createdAt": run_ts,
            "startedAt": run_ts,
            "updatedAt": run_ts,
            "url": "https://example.test/runs/9001"
        }])
        .to_string(),
    )
    .unwrap();

    let watched = fx.task("Watched CI");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["refresh", "dispatch"]);
    let now = Utc::now();
    fx.complete_cycle_at(&mandate, "ci-cycle-1", now);

    let covered = BTreeSet::from([fx.runtime.base().workspace_id().unwrap()]);

    // Before attention caches anything, due check and cache-only attention make no provider call.
    let uncached = orbit_core::app::attention::ResidentDueAttention(&fx.runtime)
        .query(json!({"kind": ["ci_red"]}), &covered)
        .unwrap()
        .items;
    assert!(uncached.is_empty(), "{uncached:?}");
    evaluate_routine(
        &fx.automation_runtime(),
        &routine(),
        false,
        now + Duration::minutes(15),
    )
    .unwrap();
    assert!(
        std::fs::read_to_string(state.join("calls"))
            .unwrap()
            .is_empty(),
        "due check must make no provider call when cache is empty"
    );

    // Populate the attention projection's CI cache once via `orbit.attention`.
    let populated = call(
        &fx.runtime,
        "orbit.attention",
        json!({"kind": "ci_red"}),
        McpCapability::Operator,
    )
    .unwrap();
    assert_eq!(
        populated["items"].as_array().unwrap().len(),
        1,
        "{populated}"
    );
    assert!(
        !std::fs::read_to_string(state.join("calls"))
            .unwrap()
            .is_empty()
    );

    // Clear provider call log; cache-only due attention reads the cached `ci_red`
    // item and the live due check still makes zero provider calls.
    std::fs::write(state.join("calls"), "").unwrap();
    let cached = orbit_core::app::attention::ResidentDueAttention(&fx.runtime)
        .query(json!({"kind": ["ci_red"]}), &covered)
        .unwrap()
        .items;
    assert_eq!(cached.len(), 1, "{cached:?}");
    assert_eq!(cached[0].kind, orbit_types::tool::AttentionKind::CiRed);
    evaluate_routine(
        &fx.automation_runtime(),
        &routine(),
        false,
        now + Duration::minutes(20),
    )
    .unwrap();
    assert!(
        std::fs::read_to_string(state.join("calls"))
            .unwrap()
            .is_empty(),
        "due check must read only cached CI state and make no provider call"
    );
}

/// An open pull request whose required check failed at `completed_at`.
pub(super) fn failed_review_pull(head: &str, completed_at: &str) -> Value {
    json!({
        "data": {
            "repository": {
                "pullRequest": {
                    "state": "OPEN",
                    "headRefOid": head,
                    "headRefName": "agent/review-delivery",
                    "headRepository": {"nameWithOwner": "acme/orbit"},
                    "mergeable": "MERGEABLE",
                    "baseRef": {
                        "branchProtectionRule": null,
                        "target": {"statusCheckRollup": null}
                    },
                    "commits": {
                        "nodes": [{
                            "commit": {
                                "oid": head,
                                "statusCheckRollup": {
                                    "contexts": {
                                        "pageInfo": {"hasNextPage": false},
                                        "nodes": [{
                                            "__typename": "CheckRun",
                                            "name": "CI",
                                            "status": "COMPLETED",
                                            "conclusion": "FAILURE",
                                            "completedAt": completed_at,
                                            "isRequired": true
                                        }]
                                    }
                                }
                            }
                        }]
                    }
                }
            }
        }
    })
}

#[test]
fn would_wake_reads_cached_review_delivery_without_calls() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::would_wake_reads_cached_review_delivery_without_calls",
    ) {
        return;
    }
    let fx = fixture();
    git(&fx.repo, &["config", "user.email", "test@example.test"]);
    git(&fx.repo, &["config", "user.name", "Test"]);
    git(
        &fx.repo,
        &["remote", "add", "origin", "git@github.com:acme/orbit.git"],
    );

    let state = fx._root.path().join("gh-state");
    let bin = fx._root.path().join("bin");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        "#!/bin/sh\nstate='{state_dir}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") exit 0 ;;\n  \"api graphql\") cat \"$state/pull.json\" ;;\n  \"api repos/acme/orbit/activity\") cat \"$state/activity.json\" ;;\n  *) exit 2 ;;\nesac\n",
        state_dir = state.display()
    );
    let gh = bin.join("gh");
    std::fs::write(&gh, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let joined_path = std::env::join_paths(paths).unwrap();
    drop(fx.env.borrow_mut().take());
    let mut env_pairs: Vec<(&str, Option<&str>)> = TOOL_ENV.iter().map(|&k| (k, None)).collect();
    env_pairs.push(("PATH", Some(joined_path.to_str().unwrap())));
    *fx.env.borrow_mut() = Some(orbit_common::test_env::scoped(env_pairs));

    let head = "a".repeat(40);
    let idle = (Utc::now() - Duration::minutes(45)).to_rfc3339();
    std::fs::write(state.join("calls"), "").unwrap();
    std::fs::write(
        state.join("pull.json"),
        failed_review_pull(&head, &idle).to_string(),
    )
    .unwrap();
    std::fs::write(
        state.join("activity.json"),
        json!([{
            "after": head,
            "ref": "refs/heads/agent/review-delivery",
            "timestamp": idle
        }])
        .to_string(),
    )
    .unwrap();

    let watched = fx.task("Watched review delivery");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["recover", "refresh", "merge"]);
    fx.add_task(TaskAddParams {
        title: "Stalled review delivery".into(),
        description: "A review task with a recorded pull request.".into(),
        acceptance_criteria: vec!["The due check does not call the forge.".into()],
        status: Some(TaskStatus::Review),
        external_refs: vec![orbit_types::task::ExternalRef::github_pr("42").unwrap()],
        ..Default::default()
    });
    let now = Utc::now();
    fx.complete_cycle_at(&mandate, "review-cycle-1", now);
    let covered = BTreeSet::from([fx.runtime.base().workspace_id().unwrap()]);
    let calls = state.join("calls");

    let uncached = orbit_core::app::attention::ResidentDueAttention(&fx.runtime)
        .query(json!({"kind": ["review_delivery_stalled"]}), &covered)
        .unwrap()
        .items;
    assert!(uncached.is_empty(), "{uncached:?}");
    evaluate_routine(
        &fx.automation_runtime(),
        &routine(),
        false,
        now + Duration::minutes(15),
    )
    .unwrap();
    let uncached_calls = std::fs::read_to_string(&calls).unwrap();
    assert!(
        uncached_calls.is_empty(),
        "due check must make no provider call when review delivery is uncached: {uncached_calls}"
    );

    let populated = call(
        &fx.runtime,
        "orbit.attention",
        json!({"kind": "review_delivery_stalled"}),
        McpCapability::Operator,
    )
    .unwrap();
    assert_eq!(
        populated["items"].as_array().unwrap().len(),
        1,
        "{populated}\ncalls: {}",
        std::fs::read_to_string(&calls).unwrap()
    );
    assert!(
        !std::fs::read_to_string(&calls).unwrap().is_empty(),
        "a live attention read fills the review-delivery cache through the forge"
    );

    std::fs::write(&calls, "").unwrap();
    let cached = orbit_core::app::attention::ResidentDueAttention(&fx.runtime)
        .query(json!({"kind": ["review_delivery_stalled"]}), &covered)
        .unwrap()
        .items;
    assert_eq!(cached.len(), 1, "{cached:?}");
    assert_eq!(
        cached[0].kind,
        orbit_types::tool::AttentionKind::ReviewDeliveryStalled
    );
    assert_eq!(cached[0].detail["blocker"], "failed_checks");
    assert_eq!(cached[0].refs["pr_number"], "42");
    evaluate_routine(
        &fx.automation_runtime(),
        &routine(),
        false,
        now + Duration::minutes(5),
    )
    .unwrap();
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(shown["would_wake"]["count"], 1, "{shown}");
    assert_eq!(
        shown["would_wake"]["recent"][0]["items"][0]["refs"]["pr_number"], "42",
        "{shown}"
    );
    let cached_calls = std::fs::read_to_string(&calls).unwrap();
    assert!(
        cached_calls.is_empty(),
        "due check must read only cached review delivery and make no provider call: {cached_calls}"
    );

    let other_repo = fx._root.path().join("other-repo");
    std::fs::create_dir_all(other_repo.join(".orbit")).unwrap();
    std::fs::write(other_repo.join(".orbit/config.toml"), CONFIG).unwrap();
    git(&other_repo, &["init"]);
    git(
        &other_repo,
        &["remote", "add", "origin", "git@github.com:acme/orbit.git"],
    );
    let other =
        orbit_core::composition::from_roots(&fx.global, &other_repo.join(".orbit")).unwrap();
    let other_id = other.base().workspace_id().unwrap();
    task::add_task(
        &other,
        TaskAddParams {
            title: "Other stalled review".into(),
            description: "Review delivery in another workspace".into(),
            acceptance_criteria: vec!["Delivery progresses".into()],
            status: Some(TaskStatus::Review),
            external_refs: vec![orbit_types::task::ExternalRef::github_pr("43").unwrap()],
            ..Default::default()
        },
    )
    .unwrap();
    let catalog = Arc::new(FreshWorkspaces {
        targets: vec![FederatedWorkspaceTarget {
            workspace_id: other_id.clone(),
            name: "other".into(),
            repo_root: other_repo,
        }],
        global: fx.global.clone(),
    });
    let scoped = orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), catalog.clone());
    let populated_other = call(
        &scoped,
        "orbit.attention",
        json!({"kind": "review_delivery_stalled", "workspace": ["other"]}),
        McpCapability::Operator,
    )
    .unwrap();
    assert_eq!(
        populated_other["items"].as_array().unwrap().len(),
        1,
        "{populated_other}"
    );
    std::fs::write(&calls, "").unwrap();
    let separate = orbit_core::runtime::with_workspace_catalog(fx.automation_runtime(), catalog);
    let cached_other = orbit_core::app::attention::ResidentDueAttention(&separate)
        .query(
            json!({"kind": ["review_delivery_stalled"]}),
            &BTreeSet::from([other_id]),
        )
        .unwrap()
        .items;
    assert_eq!(cached_other.len(), 1, "{cached_other:?}");
    assert_eq!(cached_other[0].refs["pr_number"], "43");
    assert!(std::fs::read_to_string(&calls).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn out_of_order_review_delivery_reads_keep_the_newer_observation() {
    use std::os::unix::fs::OpenOptionsExt;

    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::out_of_order_review_delivery_reads_keep_the_newer_observation",
    ) {
        return;
    }
    let fx = fixture();
    git(&fx.repo, &["config", "user.email", "test@example.test"]);
    git(&fx.repo, &["config", "user.name", "Test"]);
    git(
        &fx.repo,
        &["remote", "add", "origin", "git@github.com:acme/orbit.git"],
    );

    let state = fx._root.path().join("gh-state");
    let bin = fx._root.path().join("bin");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let fifo = state.join("release");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let started = state.join("first.started");
    // The first graphql read parks on the fifo until the test releases it,
    // then reports the open pull request; every later read reports it closed.
    let script = format!(
        "#!/bin/sh\nstate='{state_dir}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") exit 0 ;;\n  \"api graphql\")\n    if mkdir \"$state/first\" 2>/dev/null; then\n      : > \"$state/first.started\"\n      cat \"$state/release\" > /dev/null\n      cat \"$state/pull.json\"\n    else\n      cat \"$state/closed.json\"\n    fi ;;\n  \"api repos/acme/orbit/activity\") cat \"$state/activity.json\" ;;\n  *) exit 2 ;;\nesac\n",
        state_dir = state.display()
    );
    let gh = bin.join("gh");
    std::fs::write(&gh, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let joined_path = std::env::join_paths(paths).unwrap();
    drop(fx.env.borrow_mut().take());
    let mut env_pairs: Vec<(&str, Option<&str>)> = TOOL_ENV.iter().map(|&k| (k, None)).collect();
    env_pairs.push(("PATH", Some(joined_path.to_str().unwrap())));
    *fx.env.borrow_mut() = Some(orbit_common::test_env::scoped(env_pairs));

    let head = "a".repeat(40);
    let idle = (Utc::now() - Duration::minutes(45)).to_rfc3339();
    std::fs::write(state.join("calls"), "").unwrap();
    std::fs::write(
        state.join("pull.json"),
        failed_review_pull(&head, &idle).to_string(),
    )
    .unwrap();
    std::fs::write(
        state.join("closed.json"),
        json!({"data": {"repository": {"pullRequest": {"state": "CLOSED"}}}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        state.join("activity.json"),
        json!([{
            "after": head,
            "ref": "refs/heads/agent/review-delivery",
            "timestamp": idle
        }])
        .to_string(),
    )
    .unwrap();

    let watched = fx.task("Watched review delivery");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["recover", "refresh", "merge"]);
    fx.add_task(TaskAddParams {
        title: "Stalled review delivery".into(),
        description: "A review task with a recorded pull request.".into(),
        acceptance_criteria: vec!["A closed observation is not replaced.".into()],
        status: Some(TaskStatus::Review),
        external_refs: vec![orbit_types::task::ExternalRef::github_pr("42").unwrap()],
        ..Default::default()
    });
    let covered = BTreeSet::from([fx.runtime.base().workspace_id().unwrap()]);
    let query = json!({"kind": "review_delivery_stalled"});

    // Two runtimes in one process: the first read parks inside the provider
    // while the second reads the pull request as closed and caches that.
    let older = fx.runtime.clone();
    let second = fx.automation_runtime();
    let (older_items, newer_items) = std::thread::scope(|scope| {
        let older = scope.spawn(|| {
            call(
                &older,
                "orbit.attention",
                query.clone(),
                McpCapability::Operator,
            )
        });
        // Wait for the first read to park inside the provider, failing at this
        // step if it already returned or never gets there.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !started.exists() {
            if older.is_finished() {
                let early = older.join();
                panic!("the first read returned before it reached the provider: {early:?}");
            }
            if std::time::Instant::now() >= deadline {
                panic!("the first read did not reach the provider within 30 seconds");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let newer = call(
            &second,
            "orbit.attention",
            query.clone(),
            McpCapability::Operator,
        );
        // Closing a writer on the fifo releases the parked read. A non-blocking
        // open fails with ENXIO until the script's `cat` is reading, so retry
        // under the deadline and stop if the read ended without being released.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let released = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo);
            match released {
                Ok(_) => break,
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    if older.is_finished() {
                        let early = older.join();
                        panic!("the first read ended before it was released: {early:?}");
                    }
                    if std::time::Instant::now() >= deadline {
                        panic!(
                            "the parked provider read did not open the release fifo within 30 seconds"
                        );
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("open the release fifo: {error}"),
            }
        }
        (older.join().unwrap(), newer)
    });
    let newer_items = newer_items.unwrap();
    assert!(
        newer_items["items"].as_array().unwrap().is_empty(),
        "{newer_items}"
    );
    let older_items = older_items.unwrap();
    assert!(
        older_items["items"].as_array().unwrap().is_empty(),
        "the earlier observation must not replace the newer one: {older_items}"
    );

    // Cache-only reads from either runtime see the closed pull request and
    // make no provider call.
    std::fs::write(state.join("calls"), "").unwrap();
    for runtime in [&fx.runtime, &second] {
        let cached = orbit_core::app::attention::ResidentDueAttention(runtime)
            .query(json!({"kind": ["review_delivery_stalled"]}), &covered)
            .unwrap()
            .items;
        assert!(cached.is_empty(), "{cached:?}");
    }
    assert!(
        std::fs::read_to_string(state.join("calls"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn would_wake_qualifies_eligible_partial_shortfall_holds_only_for_accept_shortfall() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::would_wake_qualifies_eligible_partial_shortfall_holds_only_for_accept_shortfall",
    ) {
        return;
    }
    use orbit_types::workflow::{UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT};

    let fx = fixture();
    let watched = fx.task("Watched baseline");
    let shortfall_mandate = fx.mandate(&watched);
    fx.grant(&shortfall_mandate, &["accept_shortfall"]);
    let merge_mandate = fx.mandate(&watched);
    fx.grant(&merge_mandate, &["merge"]);

    let now = Utc::now();
    fx.complete_cycle_at(&shortfall_mandate, "shortfall-cycle-1", now);
    fx.complete_cycle_at(&merge_mandate, "merge-cycle-1", now);

    // Seed a landed partial-criteria hold, plus an unlanded one (ineligible).
    let seed_hold = |title: &str, status_kind: &str, landed: bool| -> String {
        let id = fx.add_task(TaskAddParams {
            title: title.into(),
            status: Some(TaskStatus::Review),
            ..Default::default()
        });
        let report = json!({
            "run_id": "jrun-held-1",
            "criteria": [{"criterion": 1, "status": status_kind, "reason": "Manual QA skipped"}],
        });
        fx.append_history(&id, UNMET_CRITERIA_REPORTED_EVENT, report.to_string());
        fx.append_history(&id, UNMET_CRITERIA_HELD_EVENT, "held for review".into());
        if landed {
            let landing = json!({
                "delivery": {
                    "merge_commit": "03f7af7d6a1b2c3d4e5f60718293a4b5c6d7e8f9",
                    "base_ref": "main"
                }
            });
            fx.append_history(&id, "landing_completed", landing.to_string());
        }
        id
    };

    let eligible = seed_hold("Landed partial hold", "partial", true);
    let _unlanded = seed_hold("Unlanded partial hold", "partial", false);
    let _unmet = seed_hold("Landed unmet hold", "unmet", true);

    let tick = now + Duration::minutes(5);
    evaluate_routine(&fx.automation_runtime(), &routine(), false, tick).unwrap();

    // `accept_shortfall` qualifies only the landed partial hold.
    let shortfall_shown = resident::show_resident_mandate(&fx.runtime, &shortfall_mandate).unwrap();
    assert_eq!(
        shortfall_shown["would_wake"]["count"], 1,
        "{shortfall_shown}"
    );
    let items = shortfall_shown["would_wake"]["recent"][0]["items"]
        .as_array()
        .unwrap();
    assert_eq!(items.len(), 1, "{shortfall_shown}");
    assert_eq!(items[0]["kind"], "review_waiting", "{shortfall_shown}");
    assert_eq!(items[0]["refs"]["task_id"], eligible, "{shortfall_shown}");

    // `merge` without `accept_shortfall` does not qualify unmet-criteria holds.
    let merge_shown = resident::show_resident_mandate(&fx.runtime, &merge_mandate).unwrap();
    assert_eq!(merge_shown["would_wake"]["count"], 0, "{merge_shown}");
}

#[test]
fn condition_wakes_enforce_hold_cursor_rights_floor_and_fifty_item_cap() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::would_wake::condition_wakes_enforce_hold_cursor_rights_floor_and_fifty_item_cap",
    ) {
        return;
    }
    use orbit_types::workflow::{UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT};

    let mut fx = fixture();
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let other_global = root.path().join("other-global");
    let other_repo = root.path().join("other-repo");
    std::fs::create_dir_all(&other_global).unwrap();
    std::fs::create_dir_all(other_repo.join(".orbit")).unwrap();
    std::fs::write(other_repo.join(".orbit/config.toml"), CONFIG).unwrap();
    let other_raw =
        orbit_core::composition::from_roots(&other_global, &other_repo.join(".orbit")).unwrap();
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let other_id = other_raw.base().workspace_id().unwrap();
    assert_ne!(home_id, other_id);
    let catalog = Arc::new(TwoWorkspaces {
        targets: vec![
            FederatedWorkspaceTarget {
                workspace_id: home_id.clone(),
                name: fx.runtime.base().workspace_label(),
                repo_root: fx.repo.clone(),
            },
            FederatedWorkspaceTarget {
                workspace_id: other_id.clone(),
                name: "other".into(),
                repo_root: other_repo.clone(),
            },
        ],
        runtimes: vec![fx.runtime.clone(), other_raw.clone()],
    });
    fx.runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), catalog.clone()),
        Some("fixture-machine".into()),
    );
    let other_runtime = orbit_core::runtime::with_workspace_catalog(other_raw, catalog.clone());

    let due_mandates = |rt: &Run, at: DateTime<Utc>| -> Vec<String> {
        let auto_rt = orbit_core::runtime::with_automation_machine_identity(
            rt.clone(),
            Some("fixture-machine".into()),
        );
        let preview = evaluate_routine(&auto_rt, &routine(), true, at).unwrap();
        preview
            .state
            .and_then(|state| state.members)
            .map(|members| members.pending.into_keys().collect())
            .unwrap_or_default()
    };

    let new_mandate = |fx: &Fixture, title: &str, floor_minutes: u32, rights: &[&str]| -> String {
        let id = fx.add_task(TaskAddParams {
            title: title.into(),
            tags: vec!["resident".into()],
            ..Default::default()
        });
        let body = json!({
            "schema": "resident.mandate/v1",
            "goal": "Keep home workspace delivering",
            "exit_criteria": ["Done"],
            "workspaces": [home_id],
            "crew": "sol",
            "cadence": {"floor_minutes": floor_minutes, "heartbeat_minutes": 180}
        });
        fx.update_task(
            &id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "resident/mandate.json",
                    body.to_string(),
                )],
                ..Default::default()
            },
        );
        fx.grant(&id, rights);
        id
    };

    let dispatch_mandate = new_mandate(&fx, "[orchestration]: dispatch - sol", 10, &["dispatch"]);
    let merge_mandate = new_mandate(&fx, "[orchestration]: merge - sol", 10, &["merge"]);
    let now = Utc::now();
    fx.complete_cycle_at(&dispatch_mandate, "cond-init-dispatch", now);
    fx.complete_cycle_at(&merge_mandate, "cond-init-merge", now);

    // 1. A condition that clears inside the 10-minute hold starts no cycle.
    let transient = fx.task("Transient blocked task");
    block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &transient,
        Some(&escalate_without_options()),
    );
    assert!(
        !due_mandates(&fx.runtime, now + Duration::minutes(9)).contains(&dispatch_mandate),
        "condition inside 10-minute hold must not make mandate due"
    );
    fx.update_task(
        &transient,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    );
    assert!(
        !due_mandates(&fx.runtime, now + Duration::minutes(15)).contains(&dispatch_mandate),
        "condition that cleared inside the hold must start no cycle"
    );

    // 2. An uncovered-workspace condition does not wake; a covered-workspace
    //    qualifying condition wakes only mandates holding a mapped right once
    //    it has stood for the hold, naming the item in the brief and grant.
    let other_blocked = task::add_task(
        &other_runtime,
        TaskAddParams {
            title: "Other workspace blocked task".into(),
            description: "Blocked outside home mandate scope.".into(),
            acceptance_criteria: vec!["Resolved".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    block_with_final_recovery(
        &other_runtime,
        &other_repo,
        &other_blocked,
        Some(&escalate_without_options()),
    );
    assert!(
        !due_mandates(&fx.runtime, now + Duration::minutes(15)).contains(&dispatch_mandate),
        "uncovered workspace condition must not wake mandate"
    );

    let persistent = fx.task("Persistent blocked task");
    block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &persistent,
        Some(&escalate_without_options()),
    );
    assert!(
        !due_mandates(&fx.runtime, now + Duration::minutes(9)).contains(&dispatch_mandate),
        "condition has not stood for the 10-minute hold yet"
    );
    let after_hold = now + Duration::minutes(11);
    let due_after_hold = due_mandates(&fx.runtime, after_hold);
    assert!(
        due_after_hold.contains(&dispatch_mandate),
        "held condition must wake mandate with dispatch right: {due_after_hold:?}"
    );
    assert!(
        !due_after_hold.contains(&merge_mandate),
        "mandate without right for blocked must not be woken: {due_after_hold:?}"
    );

    let cycle_2 = fx.cycle_run(&dispatch_mandate, "cond-cycle-2");
    let brief_2 = fx.begin_cycle(&cycle_2, after_hold);
    assert_eq!(brief_2["cycle_count"], 1, "{brief_2}");
    assert!(
        brief_2["wake"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("digest_changed")),
        "{brief_2}"
    );
    let expected_key = format!("attention:blocked:{home_id}:{persistent}");
    assert_eq!(brief_2["condition_items_total"], 1, "{brief_2}");
    assert_eq!(brief_2["condition_items_omitted"], 0, "{brief_2}");
    let cond_items = brief_2["condition_items"].as_array().unwrap();
    assert_eq!(cond_items.len(), 1, "{brief_2}");
    assert_eq!(cond_items[0]["wake_item"], expected_key, "{brief_2}");
    assert_eq!(cond_items[0]["kind"], "blocked", "{brief_2}");
    assert_eq!(cond_items[0]["refs"]["task_id"], persistent, "{brief_2}");
    let first_fp = cond_items[0]["fingerprint"].as_str().unwrap().to_string();
    assert_eq!(
        brief_2["authority"]["wake_items"][&expected_key],
        json!(first_fp),
        "{brief_2}"
    );
    fx.checkpoint(&brief_2, &cycle_2);
    fx.finish_cycle(&cycle_2);

    // 3. Cursor rule: the item already in the last checkpoint's baseline starts
    //    no further cycle until its fingerprint changes.
    let later = now + Duration::minutes(25);
    assert!(
        !due_mandates(&fx.runtime, later).contains(&dispatch_mandate),
        "unchanged baseline condition must not start another cycle"
    );
    let skipped_run = fx.cycle_run(&dispatch_mandate, "cond-cycle-skip");
    let skipped = fx.begin_cycle(&skipped_run, later);
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "not_due", "{skipped}");
    fx.stop_run(&skipped_run, JobRunState::Success);

    // Change `persistent`'s fingerprint by re-blocking it with a triage decision.
    fx.update_task(
        &persistent,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    );
    block_with_final_recovery_run(
        &fx.runtime,
        &fx.repo,
        &persistent,
        &format!("jrun-would-wake-{persistent}-2"),
        Some(&triage_decision()),
    );
    assert!(
        due_mandates(&fx.runtime, later).contains(&dispatch_mandate),
        "changed fingerprint must make mandate due again"
    );
    let cycle_3 = fx.cycle_run(&dispatch_mandate, "cond-cycle-3");
    let brief_3 = fx.begin_cycle(&cycle_3, later);
    assert_eq!(brief_3["cycle_count"], 1, "{brief_3}");
    let changed_fp = brief_3["condition_items"][0]["fingerprint"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(changed_fp, first_fp, "fingerprint must have changed");
    fx.checkpoint(&brief_3, &cycle_3);
    fx.finish_cycle(&cycle_3);

    // 4. Cadence floor coalesces several qualifying changes inside one floor
    //    interval into one cycle that sees all of them.
    let floored_mandate = new_mandate(&fx, "[orchestration]: floored - sol", 20, &["dispatch"]);
    fx.complete_cycle_at(&floored_mandate, "floor-init", now);
    let batch_one = fx.task("Batch blocked one");
    let batch_two = fx.task("Batch blocked two");
    block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &batch_one,
        Some(&escalate_without_options()),
    );
    block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &batch_two,
        Some(&escalate_without_options()),
    );
    // Past the 10-minute hold, still inside the 20-minute floor: withheld.
    let mid_floor = now + Duration::minutes(15);
    assert!(
        !due_mandates(&fx.runtime, mid_floor).contains(&floored_mandate),
        "cadence floor must withhold cycle start"
    );
    let held_run = fx.cycle_run(&floored_mandate, "floor-withheld");
    let held = fx.begin_cycle(&held_run, mid_floor);
    assert_eq!(held["cycle_count"], 0, "{held}");
    assert_eq!(held["skip_reason"], "cadence_floor", "{held}");
    fx.stop_run(&held_run, JobRunState::Success);

    // Once the 20-minute floor elapses, one cycle sees both new conditions
    // (plus `persistent` which was not in `floored_mandate`'s baseline).
    let after_floor = now + Duration::minutes(21);
    let floor_run = fx.cycle_run(&floored_mandate, "floor-coalesced");
    let floor_brief = fx.begin_cycle(&floor_run, after_floor);
    assert_eq!(floor_brief["cycle_count"], 1, "{floor_brief}");
    let seen_tasks: BTreeSet<String> = floor_brief["condition_items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["refs"]["task_id"].as_str().map(str::to_owned))
        .collect();
    assert!(
        seen_tasks.contains(&batch_one) && seen_tasks.contains(&batch_two),
        "one cycle after floor must see all coalesced changes: {floor_brief}"
    );
    fx.checkpoint(&floor_brief, &floor_run);
    fx.finish_cycle(&floor_run);

    // 5. Brief carries at most 50 condition items, most severe first, and the
    //    count of the rest (48 low-severity shortfall holds + 7 high-severity
    //    blocked tasks = 55 total -> 7 high first, 43 low, 5 omitted).
    let capped_mandate = new_mandate(
        &fx,
        "[orchestration]: capped - sol",
        10,
        &["dispatch", "accept_shortfall"],
    );
    // Complete cycle 1 while still inside the 10-minute hold (0 held items in
    // baseline), then seed 4 more high-severity blocked tasks (7 total) and 48
    // low-severity shortfall holds (55 total).
    fx.complete_cycle_at(&capped_mandate, "cap-init", now);
    for i in 0..4 {
        let extra = fx.task(&format!("High severity blocked {i:02}"));
        block_with_final_recovery(
            &fx.runtime,
            &fx.repo,
            &extra,
            Some(&escalate_without_options()),
        );
    }
    let mut shortfall_ids = Vec::new();
    for i in 0..48 {
        let id = fx.add_task(TaskAddParams {
            title: format!("Low severity shortfall hold {i:02}"),
            status: Some(TaskStatus::Review),
            ..Default::default()
        });
        let report = json!({
            "run_id": format!("jrun-cap-{i:02}"),
            "criteria": [{"criterion": 1, "status": "partial", "reason": "Manual QA skipped"}],
        });
        fx.append_history(&id, UNMET_CRITERIA_REPORTED_EVENT, report.to_string());
        fx.append_history(&id, UNMET_CRITERIA_HELD_EVENT, "held for review".into());
        let landing = json!({
            "delivery": {
                "merge_commit": "03f7af7d6a1b2c3d4e5f60718293a4b5c6d7e8f9",
                "base_ref": "main"
            }
        });
        fx.append_history(&id, "landing_completed", landing.to_string());
        shortfall_ids.push(id);
    }

    let cap_at = now + Duration::minutes(15);
    let cap_run = fx.cycle_run(&capped_mandate, "cap-cycle-2");
    let cap_brief = fx.begin_cycle(&cap_run, cap_at);
    assert_eq!(cap_brief["cycle_count"], 1, "{cap_brief}");
    assert_eq!(cap_brief["condition_items_total"], 55, "{cap_brief}");
    assert_eq!(cap_brief["condition_items_omitted"], 5, "{cap_brief}");
    let cap_items = cap_brief["condition_items"].as_array().unwrap();
    assert_eq!(cap_items.len(), 50, "{cap_brief}");
    // All 7 high-severity `blocked` items must come before the 43 low-severity
    // `review_waiting` items.
    for (idx, item) in cap_items.iter().enumerate() {
        let expected_severity = if idx < 7 { "high" } else { "low" };
        assert_eq!(
            item["severity"], expected_severity,
            "item {idx} severity out of order: {item}"
        );
    }
    let grant_attention_count = cap_brief["authority"]["wake_items"]
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| key.starts_with("attention:"))
        .count();
    assert_eq!(
        grant_attention_count, 50,
        "grant wake_items must cap condition items at 50"
    );
    let key_prefix = cap_brief["action_key_prefix"].as_str().unwrap();
    let deferrals: Vec<Value> = shortfall_ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            json!({
                "key": format!("{key_prefix}{}", i + 1),
                "kind": orbit_types::workflow::SHORTFALL_DEFERRAL_ACTION_KIND,
                "subject": id,
                "result": "ok",
                "ref": "awaiting operator follow-up"
            })
        })
        .collect();
    fx.write_checkpoint(&cap_brief, &cap_run, json!({"actions": deferrals}));
    fx.finish_cycle(&cap_run);
    assert!(
        !due_mandates(&fx.runtime, now + Duration::minutes(30)).contains(&capped_mandate),
        "omitted items past the 50-item cap must not cause a wake loop"
    );

    // Clearing a high condition promotes an unchanged omitted condition into
    // the grant. Change another omitted condition without promoting it.
    let granted: BTreeSet<_> = cap_items
        .iter()
        .filter_map(|item| item["refs"]["task_id"].as_str())
        .collect();
    let omitted: Vec<_> = shortfall_ids
        .iter()
        .filter(|id| !granted.contains(id.as_str()))
        .collect();
    assert_eq!(omitted.len(), 5);
    let changed_overflow = omitted[4];
    for item in &cap_items[..2] {
        fx.update_task(
            item["refs"]["task_id"].as_str().unwrap(),
            TaskUpdateParams {
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        );
    }
    fx.append_history(
        changed_overflow,
        UNMET_CRITERIA_REPORTED_EVENT,
        json!({
            "run_id": "jrun-cap-changed",
            "criteria": [{"criterion": 2, "status": "partial", "reason": "Manual QA skipped"}],
        })
        .to_string(),
    );
    fx.append_history(
        changed_overflow,
        UNMET_CRITERIA_HELD_EVENT,
        "held for review".into(),
    );

    // An unrelated new high condition starts another cycle. Only it and the
    // changed overflow condition should appear, including after promotion.
    let new_blocked = fx.task("New condition after capped checkpoint");
    block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &new_blocked,
        Some(&escalate_without_options()),
    );
    let next_run = fx.cycle_run(&capped_mandate, "cap-cycle-3");
    let next_brief = fx.begin_cycle(&next_run, now + Duration::minutes(31));
    assert_eq!(next_brief["cycle_count"], 1, "{next_brief}");
    assert_eq!(next_brief["condition_items_total"], 2, "{next_brief}");
    assert_eq!(next_brief["condition_items_omitted"], 0, "{next_brief}");
    let next_items = next_brief["condition_items"].as_array().unwrap();
    assert_eq!(next_items.len(), 2, "{next_brief}");
    assert_eq!(
        next_items[0]["refs"]["task_id"], new_blocked,
        "{next_brief}"
    );
    assert_eq!(
        next_items[1]["refs"]["task_id"], *changed_overflow,
        "{next_brief}"
    );
    assert!(
        omitted
            .iter()
            .any(|id| next_brief["authority"]["wake_items"]
                .as_object()
                .unwrap()
                .keys()
                .any(|key| key.starts_with("attention:") && key.ends_with(id.as_str()))),
        "an unchanged overflow item must be promoted: {next_brief}"
    );
    assert!(
        !next_brief["authority"]["wake_items"]
            .as_object()
            .unwrap()
            .keys()
            .any(|key| key.starts_with("attention:") && key.ends_with(changed_overflow)),
        "changed item must remain outside the grant cap: {next_brief}"
    );
    fx.stop_run(&next_run, JobRunState::Success);
}
