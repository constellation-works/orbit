//! Completion refusals through the real provider adapter, worker and finalizer.
#![cfg(unix)]

use chrono::{Duration, Utc};
use orbit_core::app::run::JobRunListParams;
use orbit_core::app::run::ReliabilityWindow;
use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{DeliveryRefusal, JobRunState, PipelineState};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

use super::provider_failure_hold::{Fixture, fixture};

#[test]
fn completion_refusals_hold_the_run_and_pass_its_parents() {
    if !super::dispatch_admission::isolated(
        "delivery_holds::completion_refusals_hold_the_run_and_pass_its_parents",
    ) {
        return;
    }
    for (case, patch, refusal, diagnostic) in [
        (
            "head_inprogress",
            json!({"headRefOid":"other-head"}),
            Some(DeliveryRefusal::HeadChanged),
            "reports headRefOid",
        ),
        (
            "head_changed",
            json!({"headRefOid": "other-head"}),
            Some(DeliveryRefusal::HeadChanged),
            "reports headRefOid",
        ),
        (
            "draft",
            json!({"isDraft": true}),
            Some(DeliveryRefusal::PullRequestDraft),
            "still a draft",
        ),
        (
            "closed",
            json!({"state": "CLOSED"}),
            Some(DeliveryRefusal::PullRequestClosed),
            "closed without being merged",
        ),
        (
            "review",
            json!({"mergeStateStatus": "BLOCKED", "reviewDecision": "REVIEW_REQUIRED", "statusCheckRollup": []}),
            Some(DeliveryRefusal::RequirementsUnsatisfied),
            "review is required",
        ),
        (
            "not_promotable",
            json!({}),
            Some(DeliveryRefusal::TaskNotPromotable),
            "not promotable",
        ),
        (
            "no_head",
            json!({"headRefOid": null}),
            Some(DeliveryRefusal::EvidenceStale),
            "did not report headRefOid",
        ),
        // [ORB-19430] Completion reads that stay down hold; the original
        // diagnostic is kept.
        (
            "forge_read",
            json!({}),
            Some(DeliveryRefusal::ForgeObservationUnavailable),
            "error connecting to api.github.com",
        ),
        // Repair provenance rules out the authenticated retry, so this
        // transport failure carries no `completion_observation_unavailable:`.
        (
            "forge_read_untyped",
            json!({}),
            Some(DeliveryRefusal::ForgeObservationUnavailable),
            "private automation VCS PR status failed: Post \"https://api.github.com/graphql\": net/http: TLS handshake timeout",
        ),
        (
            "required_checks_unavailable",
            json!({"mergeStateStatus": "BLOCKED", "reviewDecision": "APPROVED", "statusCheckRollup": [{"name": "test", "status": "IN_PROGRESS", "conclusion": null}]}),
            Some(DeliveryRefusal::ForgeObservationUnavailable),
            "required-check evidence is unavailable",
        ),
        (
            "task_held",
            json!({
                "baseRefName": "main",
                "reviewDecision": "APPROVED",
                "statusCheckRollup": [
                    {"name": "test", "status": "COMPLETED", "conclusion": "SUCCESS"}
                ]
            }),
            Some(DeliveryRefusal::TaskHeld),
            "Wait for the vendor",
        ),
        ("forge_read_denied", json!({}), None, "Bad credentials"),
        (
            "forge_read_after_mutation",
            json!({}),
            None,
            "TLS handshake timeout",
        ),
        (
            "candidate_red",
            json!({"mergeStateStatus": "BLOCKED", "reviewDecision": "APPROVED", "statusCheckRollup": [{"name": "test", "status": "COMPLETED", "conclusion": "FAILURE"}]}),
            None,
            "status check 'test' failed",
        ),
        (
            "candidate_red_review",
            json!({"mergeStateStatus":"BLOCKED", "reviewDecision":"REVIEW_REQUIRED", "statusCheckRollup":[{"name":"test", "status":"COMPLETED", "conclusion":"FAILURE"}]}),
            None,
            "review is required",
        ),
        (
            "contradictory",
            json!({"mergedAt": "2026-10-25T00:00:00Z"}),
            Some(DeliveryRefusal::EvidenceStale),
            "contradictory merge state",
        ),
        (
            "merge_wait",
            json!({"mergeStateStatus": "PENDING", "statusCheckRollup": [{"name": "test", "status": "IN_PROGRESS", "conclusion": null}]}),
            Some(DeliveryRefusal::CompletionBudgetExpired),
            "timed out after",
        ),
        (
            "deadline_parked",
            json!({"mergeStateStatus": "BLOCKED", "reviewDecision": "APPROVED", "statusCheckRollup": [{"name": "test", "status": "IN_PROGRESS", "conclusion": null}]}),
            Some(DeliveryRefusal::CompletionBudgetExpired),
            "completion deadline expired",
        ),
        (
            "deadline_infrastructure",
            json!({"mergeStateStatus": "BLOCKED", "reviewDecision": "APPROVED", "statusCheckRollup": [{"name": "optional-check", "status": "COMPLETED", "conclusion": "FAILURE"}]}),
            Some(DeliveryRefusal::CompletionBudgetExpired),
            "auto_fix_stopped",
        ),
        (
            "required_checks_head_changed",
            json!({"mergeStateStatus": "BLOCKED", "reviewDecision": "APPROVED", "statusCheckRollup": [{"name": "optional-check", "status": "COMPLETED", "conclusion": "FAILURE"}]}),
            Some(DeliveryRefusal::HeadChanged),
            "auto_fix_stopped: pull request #42 cannot be repaired automatically (required checks name another head)",
        ),
        (
            "required_checks_transport_failure",
            json!({"mergeStateStatus": "BLOCKED", "reviewDecision": "APPROVED", "statusCheckRollup": [{"name": "optional-check", "status": "COMPLETED", "conclusion": "FAILURE"}]}),
            None,
            "auto_fix_stopped",
        ),
    ] {
        completion_outcome(case, patch, refusal, diagnostic);
    }
}

/// Execute `run`, which no claim protects, and let an agent hold `task` the
/// ordinary way while the run reads its pull request: the forge answers that
/// read only once the hold is set.
fn hold_mid_run(fx: &Fixture, task: &str, run: &str) {
    let pipe = std::process::Command::new("mkfifo")
        .arg(fx.repo.join("held"))
        .status()
        .unwrap();
    assert!(pipe.success());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let read = fx.repo.join("deadline-hit");
            let gives_up = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while !read.exists() {
                assert!(std::time::Instant::now() < gives_up, "the run read nothing");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let started = orbit_core::app::run::show_job_run(&fx.runtime, run);
            let written = orbit_core::adapter::tool_execution::run_tool(
                &fx.runtime,
                "orbit.task.update",
                json!({"id": task, "model": "claude-opus-5-6",
                    "hold": {"reason": "Wait for the vendor", "until": "Release is confirmed"}}),
            );
            // Let the forge answer before judging, so a failure ends the run.
            std::fs::write(fx.repo.join("held"), "set\n").unwrap();
            assert_eq!(started.unwrap().state, JobRunState::Running);
            written.expect("an agent holds an unclaimed task");
        });
        let _ = orbit_core::app::run::execute_pipeline_run_worker(
            &orbit_core::test_support::with_runtime_env(
                fx.runtime.clone(),
                orbit_common::Env::capture(),
            ),
            run,
        );
    });
    let hold = task::get_task(fx.runtime.stored(), task)
        .unwrap()
        .hold
        .expect("the hold was set while the run was executing");
    assert_eq!(hold.set_by, "claude", "an agent set it");
}

fn completion_outcome(
    case: &str,
    patch: Value,
    refusal: Option<DeliveryRefusal>,
    diagnostic: &str,
) {
    let fx = fixture(
        "[workflow]\ndefault_crew = \"fixture\"\n\n[crews.fixture]\nprovider = \"codex\"\nmodel = \"fixture\"\n",
    );
    let task = fx.task("fixture");
    let bin = std::path::PathBuf::from(std::env::var("HOME").unwrap()).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    // This fixture runs alone in an isolated child.
    unsafe {
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    }
    let status = fx.repo.join("status.json");
    let mut observation =
        json!({"state": "OPEN", "mergeStateStatus": "CLEAN", "headRefOid": "published-head"});
    observation
        .as_object_mut()
        .unwrap()
        .extend(patch.as_object().unwrap().clone());
    std::fs::write(&status, observation.to_string()).unwrap();
    let gh = bin.join("gh");
    let calls = fx.repo.join("gh-calls");
    let required_checks_head = if case == "required_checks_head_changed" {
        "moved-head"
    } else {
        "published-head"
    };
    let required_checks = json!({"data":{"repository":{"pullRequest":{"headRefOid":required_checks_head,"commits":{"nodes":[{"commit":{"oid":required_checks_head,"statusCheckRollup":null}}]}}}}});
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\nset -eu\nprintf '%s %s\\n' \"$1\" \"${{2:-}}\" >> '{}'\ncase \"$1 ${{2:-}}\" in\n'pr view') touch '{}'; cat '{}' ;;\n'api graphql') printf '%s\\n' '{}' ;;\n*) echo \"unexpected forge call: $*\" >&2; exit 1 ;;\nesac\n",
            calls.display(),
            fx.repo.join("deadline-hit").display(),
            status.display(),
            required_checks,
        ),
    )
    .unwrap();
    if case == "task_held" {
        // Everything a merge needs, so only the hold keeps it back.
        let capabilities = json!({"data": {"repository": {
            "autoMergeAllowed": false,
            "mergeCommitAllowed": true,
            "rebaseMergeAllowed": false,
            "squashMergeAllowed": false,
            "pullRequest": {"baseRefName": "main", "baseRef": {"branchProtectionRule": null}},
        }}});
        let script = std::fs::read_to_string(&gh).unwrap().replace(
            "'api graphql')",
            &format!(
                "'repo view') echo '{{\"nameWithOwner\":\"owner/repository\"}}' ;;\n'api graphql') case \"$*\" in *isRequired*) ;; *) echo '{capabilities}'; exit 0 ;; esac;"
            ),
        ).replace(
            "*) echo \"unexpected",
            "'api repos/'*'/protection'*) echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1 ;;\n'api repos/'*'/rules/branches/'*) echo '[]' ;;\n*) echo \"unexpected",
        );
        let green = json!({"data": {"repository": {"pullRequest": {
            "headRefOid": "published-head",
            "baseRefName": "main",
            "baseRef": {"target": {"oid": "base-tip"}},
            "commits": {"nodes": [{"commit": {
                "oid": "published-head",
                "statusCheckRollup": {"contexts": {
                    "pageInfo": {"hasNextPage": false},
                    "nodes": [{
                        "__typename": "CheckRun",
                        "name": "test",
                        "status": "COMPLETED",
                        "conclusion": "SUCCESS",
                        "isRequired": true,
                    }],
                }},
            }}]},
        }}}});
        let script = script
            .replace(&required_checks.to_string(), &green.to_string())
            .replace(
                "; cat '",
                &format!(
                    "; if [ -p '{0}' ]; then read -r _ < '{0}'; rm '{0}'; fi; cat '",
                    fx.repo.join("held").display()
                ),
            );
        std::fs::write(&gh, script).unwrap();
    }
    let working_gh = std::fs::read_to_string(&gh).unwrap();
    let forge_failure = match case {
        "forge_read" => Some("error connecting to api.github.com"),
        "forge_read_untyped" | "forge_read_after_mutation" => {
            Some("Post \"https://api.github.com/graphql\": net/http: TLS handshake timeout")
        }
        "forge_read_denied" => Some("HTTP 401: Bad credentials (https://api.github.com/graphql)"),
        _ => None,
    };
    if let Some(failure) = forge_failure {
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\nprintf '%s %s\\n' \"$1\" \"${{2:-}}\" >> '{}'\necho '{failure}' >&2\nexit 1\n",
                calls.display()
            ),
        )
        .unwrap();
    }
    if case == "required_checks_unavailable" {
        std::fs::write(
            &gh,
            working_gh.replace(
                &format!("'api graphql') printf '%s\\n' '{required_checks}' ;;"),
                "'api graphql') echo 'HTTP 503: Service Unavailable (https://api.github.com/graphql)' >&2; exit 1 ;;",
            ),
        )
        .unwrap();
    }
    if matches!(
        case,
        "required_checks_head_changed" | "required_checks_transport_failure"
    ) {
        let matching_checks = json!({"data":{"repository":{"pullRequest":{"headRefOid":"published-head","commits":{"nodes":[{"commit":{"oid":"published-head","statusCheckRollup":null}}]}}}}});
        let after_first_read = if case == "required_checks_head_changed" {
            format!("printf '%s\\n' '{}'", required_checks)
        } else {
            "echo 'connect: connection refused (https://api.github.com/graphql)' >&2; exit 1".into()
        };
        let api_graphql_branch = format!(
            "'api graphql') if [ \"$(grep -c '^api graphql$' '{}')\" -eq 1 ]; then printf '%s\\n' '{}' ; else {}; fi ;;",
            calls.display(),
            matching_checks,
            after_first_read
        );
        std::fs::write(
            &gh,
            working_gh.replace(
                &format!("'api graphql') printf '%s\\n' '{required_checks}' ;;"),
                &api_graphql_branch,
            ),
        )
        .unwrap();
    }
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let jobs = fx.runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let job = jobs.join("delivery_hold_fixture.yaml");
    std::fs::write(&job, json!({
        "schemaVersion": 2, "kind": "Job", "metadata": {"name": "delivery_hold_fixture"},
        "spec": {"state": "enabled", "steps": [{
            "id": "complete", "spec": {"type": "deterministic", "action": "pr_complete", "config": {}},
            "default_input": {
                "workspace_path": "{{ input.workspace_path }}",
                "completed_task_ids": "{{ input.task_ids }}", "pr_number": "42",
                "published_head_sha": "published-head",
                "max_wait_seconds": if matches!(case, "deadline_parked" | "deadline_infrastructure" | "required_checks_unavailable" | "required_checks_head_changed" | "required_checks_transport_failure") { 600 } else { 0 },
            },
        }]},
    }).to_string()).unwrap();
    if matches!(
        case,
        "deadline_infrastructure"
            | "required_checks_unavailable"
            | "required_checks_head_changed"
            | "required_checks_transport_failure"
    ) {
        let job_config = std::fs::read_to_string(&job).unwrap();
        let mut job_json: Value = serde_json::from_str(&job_config).unwrap();
        job_json["spec"]["steps"][0]["default_input"]["auto_fix"] = json!(true);
        job_json["spec"]["steps"][0]["default_input"]["completion"] = json!("review");
        std::fs::write(&job, job_json.to_string()).unwrap();
    }
    let task_status = match case {
        "not_promotable" => TaskStatus::Blocked,
        "head_inprogress" => TaskStatus::InProgress,
        _ => TaskStatus::Review,
    };
    // Durable provenance an earlier round left: a repair reservation rules
    // out the authenticated retry; a merge request is a completion mutation.
    let provenance = match case {
        "forge_read_untyped" | "required_checks_unavailable" => {
            Some(orbit_types::workflow::PR_INFRASTRUCTURE_RESERVED_EVENT)
        }
        "forge_read_after_mutation" => {
            Some(orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT)
        }
        _ => None,
    };
    if let Some(event) = provenance {
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    append_history: vec![orbit_types::task::TaskHistoryEntry {
                        actor: None,
                        at: Utc::now(),
                        by: "system".into(),
                        event: event.into(),
                        note: Some(json!({"pr_number": "42"}).to_string()),
                        from_status: None,
                        to_status: None,
                        operation_id: None,
                        decision: None,
                        surface: None,
                        caller: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let input = json!({"workspace_path": fx.repo, "task_ids": [task]});
    let run = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .insert_job_run(
            "delivery_hold_fixture",
            1,
            Utc::now(),
            Some(input.clone()),
            None,
        )
        .unwrap();
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                status: Some(task_status),
                job_run_id: Some(run.run_id.clone()),
                execution_summary: Some(
                    "Outcome: success\nCandidate validated and published.".into(),
                ),
                ..Default::default()
            },
        )
        .unwrap();
    orbit_core::app::run::write_run_state(
        fx.runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, input),
    )
    .unwrap();
    if case == "task_held" {
        hold_mid_run(&fx, &task, &run.run_id);
    } else if case == "deadline_parked" {
        let hit = fx.repo.join("deadline-hit");
        let _ = orbit_engine::test_support::with_prerequisite_clock(
            move || {
                let now = u64::try_from(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_millis(),
                )
                .unwrap();
                if hit.exists() { now + 601_000 } else { now }
            },
            |_, _| {},
            || {
                orbit_core::app::run::execute_pipeline_run_worker(
                    &orbit_core::test_support::with_runtime_env(
                        fx.runtime.clone(),
                        orbit_common::Env::capture(),
                    ),
                    &run.run_id,
                )
            },
        );
    } else if case == "deadline_infrastructure" {
        let now = std::rc::Rc::new(std::cell::Cell::new(1_000_000_u64));
        let clock = std::rc::Rc::clone(&now);
        let reads = std::rc::Rc::new(std::cell::Cell::new(0));
        let observed = std::rc::Rc::clone(&reads);
        let _ = orbit_engine::test_support::with_prerequisite_clock(
            move || clock.get(),
            move |label, _| {
                if label == "PR required checks" {
                    observed.set(observed.get() + 1);
                    if observed.get() == 2 {
                        now.set(1_600_001);
                    }
                }
            },
            || {
                orbit_core::app::run::execute_pipeline_run_worker(
                    &orbit_core::test_support::with_runtime_env(
                        fx.runtime.clone(),
                        orbit_common::Env::capture(),
                    ),
                    &run.run_id,
                )
            },
        );
    } else {
        let _ = orbit_core::app::run::execute_pipeline_run_worker(
            &orbit_core::test_support::with_runtime_env(
                fx.runtime.clone(),
                orbit_common::Env::capture(),
            ),
            &run.run_id,
        );
    }
    let stored = orbit_core::app::run::show_job_run(&fx.runtime, &run.run_id).unwrap();
    let expected = if refusal.is_some() {
        JobRunState::Held
    } else {
        JobRunState::Failed
    };
    assert_eq!(stored.state, expected, "{case}: {:?}", stored.steps);
    assert!(
        stored
            .steps
            .last()
            .unwrap()
            .error_message
            .as_deref()
            .unwrap()
            .contains(diagnostic),
        "{case}: {:?}",
        stored.steps
    );
    assert_eq!(
        stored.steps.last().unwrap().error_code.as_deref(),
        refusal.map(DeliveryRefusal::error_code)
    );
    if matches!(case, "forge_read_untyped" | "required_checks_unavailable") {
        let message = stored
            .steps
            .last()
            .unwrap()
            .error_message
            .as_deref()
            .unwrap();
        assert!(
            !message.contains("completion_observation_unavailable:")
                && (case == "forge_read_untyped" || message.contains("auto_fix_stopped")),
            "{case}: the untyped carry holds: {message}"
        );
    }
    if case == "deadline_infrastructure" {
        let calls = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(
            calls.lines().filter(|line| *line == "api graphql").count(),
            2,
            "the successful infrastructure required-check read expires before another provider operation"
        );
        assert!(
            !calls.contains("merge"),
            "a held completion never merges the PR"
        );
        assert!(
            !calls.contains("rerun"),
            "a deadline hold never dispatches a repair"
        );
        let runs =
            orbit_core::app::run::list_job_runs(&fx.runtime, JobRunListParams::default()).unwrap();
        assert_eq!(
            runs.iter()
                .map(|row| row.run_id.as_str())
                .collect::<Vec<_>>(),
            vec![run.run_id.as_str()],
            "the held worker does not dispatch final recovery"
        );
    }
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task).unwrap().status,
        task_status,
        "{case}: refusal preserves the task state"
    );
    if refusal.is_some() {
        let waited = orbit_core::app::run::wait_pipeline_runs(
            &fx.runtime,
            std::slice::from_ref(&run.run_id),
            1,
            1,
            None,
        )
        .unwrap();
        let parent = jobs.join("delivery_hold_parent.yaml");
        std::fs::write(&parent, json!({
        "schemaVersion": 2, "kind": "Job", "metadata": {"name": "delivery_hold_parent"},
        "spec": {"state": "enabled", "steps": [{
            "id": "require_child_success", "spec": {"type": "deterministic", "action": "pipeline_success_guard", "config": {}},
            "default_input": {"result": "{{ input.result }}"},
        }]},
    }).to_string()).unwrap();
        let mut child = serde_json::to_value(&waited.results[0]).unwrap();
        for _ in 0..2 {
            let result = orbit_core::app::run::run_job_v2_from_yaml(
                &fx.runtime,
                &parent,
                json!({"result": child}),
            )
            .unwrap();
            assert!(result.success, "{:?}", result.message);
            assert_eq!(
                orbit_core::app::run::show_job_run(&fx.runtime, &result.run_id)
                    .unwrap()
                    .state,
                JobRunState::Success
            );
            child = json!({"status": "success", "run_id": result.run_id});
        }
    }
    assert!(
        orbit_core::app::run::list_job_runs(
            &fx.runtime,
            JobRunListParams {
                state: Some(expected),
                ..Default::default()
            }
        )
        .unwrap()
        .iter()
        .any(|row| row.run_id == run.run_id)
    );
    let metrics = orbit_core::app::run::pipeline_reliability(
        fx.runtime.host(),
        &ReliabilityWindow::ending_at(
            "fixture",
            Utc::now() + Duration::seconds(1),
            Duration::minutes(10),
        ),
    )
    .unwrap();
    assert_eq!(
        metrics.job_runs.overall.held,
        u64::from(refusal.is_some()),
        "{case}"
    );
    assert_eq!(
        metrics.job_runs.overall.failed,
        u64::from(refusal.is_none()),
        "{case}"
    );
    if case == "task_held" {
        let shown = orbit_core::app::run::job_run_to_json(&stored, None);
        let sentence = shown["error_sentence"].as_str().unwrap_or_default();
        assert!(
            sentence.contains("waits until the task's hold is released")
                && !sentence.contains("could not be read"),
            "ORB-45662: a recorded hold stays actionable and is not described as unread: {sentence}"
        );
        assert_eq!(
            shown["error_code"],
            json!(DeliveryRefusal::TaskHeld.error_code()),
            "ORB-45662: the shared refusal code stays in force"
        );
        assert!(
            !std::fs::read_to_string(&calls).unwrap().contains("merge"),
            "a held delivery sends no merge"
        );
        // Neither the hold nor its release lets a resume finish the delivery.
        for released in [false, true] {
            if released {
                crate::task_hold_fixture::release(&fx.runtime, &task);
            }
            let refused = orbit_core::app::run::submit_resume_run(
                &fx.runtime,
                &run.run_id,
                Some("operator"),
                None,
            )
            .expect_err("a delivery stopped at a hold is not resumed")
            .to_string();
            assert!(
                refused.contains("cannot be resumed") && refused.contains("--approve"),
                "released: {released}: {refused}"
            );
        }
    }
    if case == "forge_read" {
        // The forge answers again, and the PR merged meanwhile: resuming the
        // held run reads it and completes the delivery.
        std::fs::write(&gh, &working_gh).unwrap();
        std::fs::write(
            &status,
            json!({"state": "MERGED", "mergeStateStatus": "CLEAN", "headRefOid": "published-head",
                "mergedAt": "2026-10-28T00:00:00Z", "mergeCommit": {"oid": "landed"}})
            .to_string(),
        )
        .unwrap();
        // The detached substitute stays owned until this test has executed the
        // resumed run in process, and is released and reaped before the root drops.
        let released = fx.repo.join("resumed-worker-released");
        let mut owned = crate::worker_fixture::install_owned_workers(
            &released,
            fx.runtime.base().paths().repo_root.clone(),
        );
        owned.retain_workspace(fx._root.clone());
        let resumed = orbit_core::app::run::submit_resume_run(
            &fx.runtime,
            &run.run_id,
            Some("operator"),
            None,
        )
        .expect("a run whose hold cleared is resumable");
        // This one-step job binds its task to the executing run; a pipeline's
        // batch id comes from its worktree checkpoint instead.
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    job_run_id: Some(resumed.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let executed = orbit_core::app::run::execute_pipeline_run_worker(
            &orbit_core::test_support::with_runtime_env(
                fx.runtime.clone(),
                orbit_common::Env::capture(),
            ),
            &resumed.run_id,
        );
        owned.release_and_wait(std::slice::from_ref(&resumed.run_id));
        executed.unwrap();
        let after = orbit_core::app::run::show_job_run(&fx.runtime, &resumed.run_id).unwrap();
        assert_eq!(after.state, JobRunState::Success, "{:?}", after.steps);
        assert_eq!(
            task::get_task(fx.runtime.stored(), &task).unwrap().status,
            TaskStatus::Done
        );
        let calls = std::fs::read_to_string(&calls).unwrap();
        assert!(
            calls
                .lines()
                .all(|line| line == "pr view" || line == "api graphql"),
            "the resumed completion only reads the forge: {calls}"
        );
    }
}

/// An unread stop and a recorded hold share `delivery_task_held`. The public
/// run sentence and the review-waiting reason tell them apart, and a hold that
/// no longer stands is not described as still waiting. [ORB-45662]
#[test]
fn unread_and_held_stops_read_differently() {
    const HOLD_CONFIG: &str = concat!(
        "[workflow]\n",
        "default_crew = \"fixture\"\n\n",
        "[crews.fixture]\n",
        "provider = \"codex\"\n",
        "model = \"fixture\"\n",
    );
    if !super::dispatch_admission::isolated(
        "delivery_holds::unread_and_held_stops_read_differently",
    ) {
        return;
    }
    let unread = orbit_engine::unread_task_refusal(
        "not-a-task",
        &orbit_common::OrbitError::Execution("the task bundle could not be read".into()),
    );
    let held_fx = fixture(HOLD_CONFIG);
    let held_task = held_fx.task("fixture");
    orbit_core::test_support::EngineHost::new(&held_fx.runtime)
        .apply_task_automation_update(
            &held_task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    orbit_core::adapter::tool_execution::run_tool(
        &held_fx.runtime,
        "orbit.task.update",
        json!({
            "id": held_task,
            "hold": {"reason": "Wait for the vendor", "until": "the vendor replies"}
        }),
    )
    .expect("record a hold");
    let held = task::get_task(held_fx.runtime.stored(), &held_task).unwrap();
    let held_message = orbit_engine::held_merge_refusal(&held)
        .expect("a recorded hold refuses the merge")
        .to_string();
    record_held_delivery(&held_fx, &held_task, &held_message);
    assert_stop(
        &held_fx,
        &held_task,
        "waits until the task's hold is released",
        "Wait for the vendor",
        false,
    );

    let unread_fx = fixture(HOLD_CONFIG);
    let unread_task = unread_fx.task("fixture");
    orbit_core::test_support::EngineHost::new(&unread_fx.runtime)
        .apply_task_automation_update(
            &unread_task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    record_held_delivery(&unread_fx, &unread_task, &unread.to_string());
    assert_stop(
        &unread_fx,
        &unread_task,
        "could not be read, so nothing was merged",
        "could not be read",
        true,
    );
}

fn record_held_delivery(fx: &Fixture, task: &str, message: &str) {
    let jobs = fx.runtime.stored().stores().jobs();
    let now = Utc::now();
    let run = jobs
        .insert_job_run(
            orbit_types::workflow::TASK_PR_PIPELINE_JOB,
            1,
            now,
            Some(json!({"task_id": task, "task_ids": [task]})),
            None,
        )
        .unwrap();
    // Hold is legal only after Start. A pending run rejects it.
    jobs.mark_job_run_running(&run.run_id, now, std::process::id())
        .unwrap();
    jobs.complete_job_run_step(
        &run.run_id,
        &orbit_store::contract::JobRunStepParams {
            lock_wait_ms: None,
            step_index: 0,
            target_type: orbit_types::workflow::JobTargetType::Activity,
            target_id: "complete".into(),
            started_at: now,
            finished_at: now,
            duration_ms: Some(1),
            exit_code: None,
            agent_response_json: None,
            state: JobRunState::Held,
            error_code: Some(DeliveryRefusal::TaskHeld.error_code().into()),
            error_message: Some(message.to_string()),
        },
    )
    .unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Held, now, None)
        .unwrap();
}

fn assert_stop(fx: &Fixture, task: &str, sentence_part: &str, reason_part: &str, unread: bool) {
    let runs =
        orbit_core::app::run::list_job_runs(&fx.runtime, JobRunListParams::default()).unwrap();
    let run = runs
        .iter()
        .find(|run| run.job_id == "task_pr_pipeline")
        .unwrap();
    let stored = orbit_core::app::run::show_job_run(&fx.runtime, &run.run_id).unwrap();
    let shown = orbit_core::app::run::job_run_to_json(&stored, None);
    let sentence = shown["error_sentence"].as_str().unwrap_or_default();
    assert!(
        sentence.contains(sentence_part),
        "ORB-45662: run sentence for {task}: {sentence}"
    );
    assert_eq!(shown["error_code"], json!("delivery_task_held"), "{shown}");
    if unread {
        assert!(
            !sentence.contains("hold is released") && !sentence.contains("waits until"),
            "ORB-45662: an unread stop must not claim a hold exists: {sentence}"
        );
    }
    let attention =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &fx.runtime,
            "orbit.attention",
            json!({"kind": "review_waiting", "task": task}),
            None,
            None,
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            orbit_types::tool::ToolSessionContext {
                effective_capabilities: [orbit_types::tool::McpCapability::Operator].into(),
                ..Default::default()
            },
        )
        .expect("attention")
        .value;
    let items = attention["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{attention}");
    let reason = items[0]["reason_full"]
        .as_str()
        .or_else(|| items[0]["reason"].as_str())
        .unwrap_or_default();
    assert!(
        reason.contains(reason_part),
        "ORB-45662: readiness reason: {reason}"
    );
    if unread {
        assert!(
            !reason.contains("hold is released") && !reason.contains("waits until"),
            "ORB-45662: readiness must not claim a hold exists: {reason}"
        );
    }
}
