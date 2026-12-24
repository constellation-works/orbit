//! An unchanged published candidate continues its native completion prefix.

#[path = "completion/base_wait.rs"]
pub(super) mod base_wait;
#[path = "completion/mutation.rs"]
pub(super) mod mutation;
#[path = "completion/policy.rs"]
pub(super) mod policy;
#[path = "completion/post_sync.rs"]
pub(super) mod post_sync;
#[path = "completion/prerequisite.rs"]
pub(super) mod prerequisite;
#[path = "completion/quota.rs"]
pub(super) mod quota;

use orbit_core::app::task;
use orbit_engine::activity_job::{load_activity_asset, load_job_asset};
use orbit_engine::{FinalRecoveryAdmissionRequest, V2AuditWriter, execute_job_with_resume};
use orbit_engine::{Recovery, ReviewGate, RunLifecycle};

use super::*;

fn fixture() -> (Fixture, PathBuf) {
    fixture_with_auto_fix(true)
}

pub(super) fn fixture_with_auto_fix(auto_fix: bool) -> (Fixture, PathBuf) {
    fixture_with(auto_fix, true, false)
}

/// `failure_handoff` adds the shipped pipeline's terminal hook, which the
/// other scenarios leave out.
fn fixture_with(
    auto_fix: bool,
    required_commands: bool,
    failure_handoff: bool,
) -> (Fixture, PathBuf) {
    fixture_with_timing(auto_fix, required_commands, failure_handoff, None)
}

fn fixture_with_timing(
    auto_fix: bool,
    required_commands: bool,
    failure_handoff: bool,
    timing: Option<&str>,
) -> (Fixture, PathBuf) {
    let mut f = Fixture::new();
    let config = f.repo.join(".orbit/config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap().replace(
        "[workflow]",
        "[workflow]\nfinal_recovery_crews = [\"fixture\"]",
    );
    if !required_commands {
        text = text.replace(
            "required_validation_commands = [\"true\"]",
            "required_validation_commands = []",
        );
    }
    if let Some(timing) = timing {
        text = text.replace(
            "before_pr = false\nbefore_landing = false",
            &format!("timing = {timing:?}"),
        );
    }
    std::fs::write(&config, text).unwrap();
    let global = f._root.path().join("global");
    let path = global.join("resources/jobs/task_pr_pipeline.yaml");
    let mut job: Value = serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let steps = job["spec"]["steps"].as_array_mut().unwrap();
    steps.insert(
        4,
        json!({"id":"validate","target":"activity:candidate_validate"}),
    );
    steps.insert(
        5,
        json!({"id":"review_gate_settle","target":"activity:review_gate_settle"}),
    );
    steps.insert(9, json!({"id":"promote","target":"activity:pr_promote"}));
    let complete = steps.last_mut().unwrap();
    complete["default_input"] = json!({
        "job_run_id":"{{ steps.worktree.output.job_run_id }}", "completed_task_ids":[f.task],
        "workspace_path":"{{ steps.worktree.output.workspace_path }}", "pr_number":"17",
        "completion":"done", "auto_fix":auto_fix, "head":"{{ steps.push.output.branch }}",
        "published_head_sha":"{{ steps.push.output.local_sha }}", "base":"main",
        "max_wait_seconds":60, "poll_interval_seconds":5
    });
    job["spec"]["final_recovery_activity"] = json!("completion_refused");
    if failure_handoff {
        job["spec"]["failure_activity"] = json!("pr_failure_handoff");
    }
    std::fs::write(&path, serde_yaml::to_string(&job).unwrap()).unwrap();
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/activities/pr_promote.yaml"),
        global.join("resources/activities/pr_promote.yaml"),
    )
    .unwrap();
    std::fs::write(global.join("resources/activities/completion_refused.yaml"),
        "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: completion_refused\nspec:\n  type: deterministic\n  description: A refused fast path must stop this fixture\n  action: candidate_validate\n  config: {}\n").unwrap();
    f.runtime = orbit_core::runtime::with_automation_execution_location(
        orbit_core::composition::from_roots(&global, &f.repo.join(".orbit")).unwrap(),
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "hm_fixture".into(),
            machine_name: None,
        }),
    );
    use std::os::unix::fs::PermissionsExt;
    let hook = f._root.path().join("origin.git/hooks/post-receive");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nwhile read -r old new ref; do\n  if [ \"$ref\" != refs/heads/main ]; then printf 'push\\n' >> '{}'; fi\ndone\n",
            f._root.path().join("pushes").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let checkout = published_owner::validated_publication(&mut f, auto_fix);
    (f, checkout)
}

fn admit(f: &Fixture) {
    assert!(matches!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .admit_final_recovery(
                &f.source.run_id,
                &FinalRecoveryAdmissionRequest {
                    task_id: f.task.clone(),
                    failed_step_id: "complete_pr".into(),
                    base_ref: Some("origin/main".into())
                }
            )
            .unwrap(),
        orbit_engine::FinalRecoveryAdmission::Admitted
    ));
}

fn tail_forge(f: &Fixture, mode: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let calls = f._root.path().join("tail-calls");
    let once = f._root.path().join("lost-read");
    let merged = f._root.path().join("merged");
    let gh = f._root.path().join("bin/gh");
    let head = &f.head;
    std::fs::write(&gh, format!(r#"#!/bin/sh
printf '%s\n' "$*" >> '{}'
case "$1 $2" in
 'pr view')
    if [ ! -f '{}' ]; then touch '{}'; echo 'TLS handshake timeout' >&2; exit 1; fi
    if [ -f '{}' ]; then cat '{}'; else cat '{}'; fi;;
 'repo view') echo '{{"nameWithOwner":"owner/repository"}}';;
 'api graphql')
    case "$*" in
     *isRequired*) echo '{{"data":{{"repository":{{"pullRequest":{{"headRefOid":"{head}","baseRefName":"main","baseRef":{{"target":{{"oid":"base-tip"}}}},"commits":{{"nodes":[{{"commit":{{"oid":"{head}","statusCheckRollup":{{"contexts":{{"pageInfo":{{"hasNextPage":false}},"nodes":[{{"__typename":"CheckRun","name":"native","status":"COMPLETED","conclusion":"SUCCESS","isRequired":false}}]}}}}}}}}]}}}}}}}}}}';;
     *) echo '{{"data":{{"repository":{{"autoMergeAllowed":false,"mergeCommitAllowed":true,"rebaseMergeAllowed":false,"squashMergeAllowed":false,"pullRequest":{{"baseRefName":"main","baseRef":{{"branchProtectionRule":null}}}}}}}}}}';;
    esac;;
 'api repos/'*'/protection'*) echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1;;
 'api repos/'*'/rules/branches/'*) echo '[]';;
 'api repos/'*'/pulls/'*'/merge') touch '{}'; printf '{{"merged":true,"sha":"{}"}}';;
 *) exit 99;;
esac
"#, calls.display(), once.display(), once.display(), merged.display(), merged.with_extension("json").display(), f.answer.display(), merged.display(), f.head)).unwrap();
    if mode == "repeated_lost_read" {
        // Only the host's identity read, between the two completion
        // attempts, reaches the forge.
        let script = std::fs::read_to_string(&gh).unwrap().replace(
            &format!(
                "if [ ! -f '{}' ]; then touch '{}';",
                once.display(),
                once.display()
            ),
            &format!(
                "if [ \"$(grep -c '^pr view' '{}')\" -ne 2 ]; then",
                calls.display()
            ),
        );
        std::fs::write(&gh, script).unwrap();
    }
    if mode == "lost_merge_reply" {
        std::fs::write(&once, "read succeeds").unwrap();
        let script = std::fs::read_to_string(&gh).unwrap();
        let script = script.replace(
            "printf '{\"merged\":true,",
            "echo 'TLS handshake timeout' >&2; exit 1; printf '{\"merged\":true,",
        );
        std::fs::write(&gh, script).unwrap();
    }
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["mergeStateStatus"] = json!("CLEAN");
    answer["isDraft"] = json!(false);
    answer["statusCheckRollup"] =
        json!([{"name":"native","status":"COMPLETED","conclusion":"SUCCESS"}]);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    answer["state"] = json!("MERGED");
    answer["mergeCommit"] = json!({"oid":f.head});
    answer["mergedAt"] = json!("2026-10-15T12:00:00Z");
    std::fs::write(merged.with_extension("json"), answer.to_string()).unwrap();
    calls
}

fn is_merge_request(line: &str) -> bool {
    line.starts_with("api repos/") && line.contains("/pulls/17/merge")
}

fn run_tail(
    f: &Fixture,
) -> (
    Result<orbit_engine::JobOutcome, orbit_engine::DispatchError>,
    Vec<String>,
) {
    run_tail_expect(f, 2)
}

fn run_tail_expect(
    f: &Fixture,
    attempts: usize,
) -> (
    Result<orbit_engine::JobOutcome, orbit_engine::DispatchError>,
    Vec<String>,
) {
    let path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let mut job = load_job_asset(&std::fs::read_to_string(path).unwrap())
        .unwrap()
        .spec;
    orbit_engine::resolve_job_catalog_refs_for_execution(
        &mut job,
        &f.runtime.host().v2_activity_catalog().unwrap(),
    )
    .unwrap();
    // The recovery activity must never run: the host authenticates the prefix.
    job.resolved_final_recovery_activity = Some(
        load_activity_asset(
            &std::fs::read_to_string(
                f._root
                    .path()
                    .join("global/resources/activities/completion_refused.yaml"),
            )
            .unwrap(),
        )
        .unwrap()
        .spec,
    );
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    let audit = V2AuditWriter::with_disk_sinks(
        &f.repo.join(".orbit/tmp/tail-audit"),
        orbit_store::Store::open_in_memory().unwrap(),
        "ws_fixture",
        &f.source.run_id,
        "fixture",
        Some(&f.repo),
    )
    .unwrap();
    let outcome = orbit_engine::test_support::with_vcs_retry_wait(
        |_| {},
        || {
            execute_job_with_resume(
                &job,
                f.source.input.clone().unwrap(),
                &f.source.run_id,
                audit.clone(),
                &orbit_core::test_support::EngineHost::new(&f.runtime)
                    .with_run_id(&f.source.run_id),
                Some(&state),
            )
        },
    );
    let started = audit
        .events_snapshot()
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.kind {
            orbit_types::workflow::V2AuditEventKind::StepStarted { step_id } => Some(step_id),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        started.len() <= attempts && started.iter().all(|step_id| step_id == "complete_pr"),
        "completion must not restart earlier steps: {started:?}"
    );
    if matches!(&outcome, Ok(outcome) if outcome.success) {
        assert_eq!(
            started.len(),
            attempts,
            "a successful completion uses the expected number of attempts"
        );
    }
    (outcome, started)
}

fn insert_refreshed_preparation(f: &Fixture) {
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    let initial = state.rebase_recovery_checkpoints["prepare_branch"].clone();
    state.rebase_recovery_checkpoints.insert(
        "sync_base_preparation".into(),
        json!({
            "kind": "delivery_preparation_refresh",
            "step_id": "sync_base_preparation",
            "run_id": f.source.run_id,
            "task_ids": initial["task_ids"],
            "workspace_path": initial["workspace_path"],
            "head": initial["head"],
            "head_sha": initial["head_sha"],
            "head_sha_before": initial["head_sha"],
            "base_ref": initial["base_ref"],
            "base_sha": initial["base_sha"],
            "previous_base_sha": initial["base_sha"],
            "source_preparation": initial,
            "recovery_attempt": 1,
        }),
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
}

fn insert_managed_sync_recovery(f: &Fixture) {
    use orbit_core::runtime::recovery_authority::RecoveryAuthority;
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.pipeline["sync_base"]["decision"] = json!("reused_recovery");
    let sync_index = 3;
    state
        .step_outputs
        .insert(sync_index, state.pipeline["sync_base"].clone());
    let sync = &state.pipeline["sync_base"];
    let workspace = state.pipeline["worktree"]["workspace_path"]
        .as_str()
        .unwrap();
    let before = sync["head_sha_before"].as_str().unwrap();
    let base = sync["base_sha"].as_str().unwrap();
    let authority = RecoveryAuthority::open(&f.runtime.base().global_root()).unwrap();
    let attempt = authority
        .begin_attempt(
            &f.source.run_id,
            "sync_base",
            &orbit_engine::RebaseRecoveryAttemptScope {
                workspace_path: workspace.into(),
                head_sha_before: before.into(),
                target_base_sha: base.into(),
            },
        )
        .unwrap();
    let checkpoint = json!({"run_id":f.source.run_id,"step_id":"sync_base", "task_ids":[f.task],
        "workspace_path":workspace,"head":sync["head"],"head_sha_before":before,
        "original_base_sha":f.base,"base_ref":sync["base_ref"],"target_base_sha":base,
        "base_sha":base,"remote_sha_before":null,"head_sha":sync["head_sha"],
        "companion_paths":[],"regenerated_paths":[],"rewritten":true,"recovery_attempt":attempt});
    authority
        .issue(&f.source.run_id, "sync_base", &checkpoint)
        .unwrap();
    state
        .rebase_recovery_checkpoints
        .insert("sync_base".into(), checkpoint);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
}

pub(super) fn recovered_prepared_base_requires_certified_sync() {
    use orbit_core::runtime::recovery_authority::RecoveryAuthority;
    let (mut f, _) = fixture();
    admit(&f);
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    let prepared_base = state.pipeline["worktree"]["base_sha"].clone();
    assert_ne!(prepared_base, state.pipeline["sync_base"]["base_sha"]);
    state.pipeline["prepare_branch"]["base_sha"] = prepared_base.clone();
    state
        .step_outputs
        .insert(2, state.pipeline["prepare_branch"].clone());
    state.pipeline["sync_base"]["decision"] = json!("reused_recovery");
    state
        .step_outputs
        .insert(3, state.pipeline["sync_base"].clone());
    let sync = &state.pipeline["sync_base"];
    let workspace = state.pipeline["worktree"]["workspace_path"]
        .as_str()
        .unwrap();
    let authority = RecoveryAuthority::open(&f.runtime.base().global_root()).unwrap();
    let attempt = authority
        .begin_attempt(
            &f.source.run_id,
            "sync_base",
            &orbit_engine::RebaseRecoveryAttemptScope {
                workspace_path: workspace.into(),
                head_sha_before: sync["head_sha_before"].as_str().unwrap().into(),
                target_base_sha: prepared_base.as_str().unwrap().into(),
            },
        )
        .unwrap();
    let recovery = json!({"run_id":f.source.run_id,"step_id":"sync_base","task_ids":[f.task],
        "workspace_path":workspace,"head":sync["head"],"head_sha_before":sync["head_sha_before"],
        "original_base_sha":prepared_base,"base_ref":sync["base_ref"],
        "target_base_sha":prepared_base,
        "base_sha":sync["base_sha"],"remote_sha_before":null,"head_sha":sync["head_sha"],
        "companion_paths":[],"regenerated_paths":[],"rewritten":true,"recovery_attempt":attempt});
    authority
        .issue(&f.source.run_id, "sync_base", &recovery)
        .unwrap();
    let check = |state: &orbit_types::workflow::PipelineState| {
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, state).unwrap();
        orbit_core::test_support::EngineHost::new(&f.runtime).authenticate_completion_tail(
            &f.source.run_id,
            &f.task,
            "complete_pr",
        )
    };
    assert!(check(&state).is_err(), "missing recovery must refuse");
    state
        .rebase_recovery_checkpoints
        .insert("sync_base".into(), recovery.clone());
    assert!(
        check(&state).unwrap(),
        "certified recovered base must authenticate"
    );
    for (key, value) in [
        ("run_id", json!("other")),
        ("step_id", json!("other")),
        ("task_ids", json!(["other"])),
        ("workspace_path", json!("other")),
        ("target_base_sha", json!(f.head)),
        ("head_sha", json!(f.base)),
        ("base_sha", json!(f.head)),
        ("head_sha_before", json!(f.head)),
        ("absorbed", json!(true)),
        ("rewritten", json!(false)),
        ("recovery_attempt", json!(0)),
        ("companion_paths", json!(["unverified"])),
    ] {
        let mut changed = state.clone();
        changed
            .rebase_recovery_checkpoints
            .get_mut("sync_base")
            .unwrap()[key] = value;
        assert!(check(&changed).is_err(), "changed {key} must refuse");
    }
    let mut changed = state.clone();
    changed.pipeline["pr_open"]["base"] = json!("foreign");
    changed
        .step_outputs
        .insert(7, changed.pipeline["pr_open"].clone());
    assert!(check(&changed).is_err(), "foreign PR base must refuse");
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    published_owner::requeue(&mut f);
    let (run, setup) = published_owner::next(&f);
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id":run.run_id,
        "task_ids":[f.task],"workspace_path":setup["workspace_path"],
        "base_sha":setup["base_sha"],"prior_job_run_id":setup["prior_job_run_id"]}),
    );
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
}

pub(super) fn managed_sync_recovery_refuses_unproven_or_changed_evidence() {
    let (f, _) = fixture();
    insert_managed_sync_recovery(&f);
    admit(&f);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .unwrap()
    );
    let original = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    for key in [
        "head_sha",
        "head_sha_before",
        "base_sha",
        "target_base_sha",
        "run_id",
        "task_ids",
        "workspace_path",
        "recovery_attempt",
    ] {
        let mut changed = original.clone();
        changed
            .rebase_recovery_checkpoints
            .get_mut("sync_base")
            .unwrap()[key] = if key == "target_base_sha" {
            json!(f.head)
        } else {
            json!("foreign")
        };
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &changed)
            .unwrap();
        assert!(
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
                .is_err(),
            "{key}"
        );
    }
    let mut changed = original.clone();
    let checkpoint = changed
        .rebase_recovery_checkpoints
        .remove("sync_base")
        .unwrap();
    changed
        .rebase_recovery_checkpoints
        .insert("complete_pr".into(), checkpoint);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &changed).unwrap();
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .is_err()
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &original).unwrap();
}

/// A published candidate whose only preparation history is the host's
/// refreshed preparation, and whose `pr_complete` then loses its VCS read
/// (TLS/SIGPIPE), is re-admitted by final recovery on the unchanged
/// candidate, policy and validation receipts. A changed candidate or a
/// changed policy is still refused.
pub(super) fn refreshed_preparation_retry_admits_unchanged_and_refuses_drift() {
    // Re-admission: the tail runs only `complete_pr`, twice, and completes.
    let (f, checkout) = fixture_with_auto_fix(true);
    insert_refreshed_preparation(&f);
    tail_forge(&f, "lost_read");
    let (outcome, _) = run_tail(&f);
    let outcome = outcome.unwrap_or_else(|error| {
        panic!(
            "{error}; recovery: {:?}",
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
                .unwrap()
                .unwrap()
                .final_recovery
        )
    });
    assert!(outcome.success, "{outcome:?}");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), f.head);
    drop(f);

    // Changed candidate: a dirty checkout refuses completion reuse.
    let (f, checkout) = fixture_with_auto_fix(true);
    insert_refreshed_preparation(&f);
    admit(&f);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .unwrap(),
        "control: refreshed preparation alone does not refuse reuse"
    );
    std::fs::write(checkout.join("source.txt"), "changed").unwrap();
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .is_err(),
        "a changed candidate is still refused"
    );
    drop(f);

    // Changed policy: different required validation commands refuse reuse.
    let (mut f, _) = fixture_with_auto_fix(true);
    insert_refreshed_preparation(&f);
    admit(&f);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .unwrap(),
        "control"
    );
    let path = f.repo.join(".orbit/config.toml");
    let config = std::fs::read_to_string(&path).unwrap().replace(
        "required_validation_commands = [\"true\"]",
        "required_validation_commands = [\"false\"]",
    );
    std::fs::write(path, config).unwrap();
    f.runtime = orbit_core::runtime::with_automation_execution_location(
        orbit_core::composition::from_roots(&f._root.path().join("global"), &f.repo.join(".orbit"))
            .unwrap(),
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "hm_fixture".into(),
            machine_name: None,
        }),
    );
    let refusal = orbit_core::test_support::EngineHost::new(&f.runtime)
        .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
        .unwrap_err();
    assert!(
        refusal.to_string().contains("effective policy changed"),
        "{refusal}"
    );
}

pub(super) fn unchanged_publication_retries_only_completion() {
    for auto_fix in [false, true] {
        unchanged_publication_tail(auto_fix, false);
        if auto_fix {
            unchanged_publication_tail(auto_fix, true);
        }
    }
}

fn unchanged_publication_tail(auto_fix: bool, review: bool) {
    let (mut f, checkout) = fixture_with_auto_fix(auto_fix);
    if review {
        configure_review(&mut f, &checkout);
    }
    let calls = tail_forge(&f, "lost_read");
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    let preparation = &state.rebase_recovery_checkpoints["prepare_branch"];
    assert_eq!(preparation["kind"], "delivery_preparation");
    assert_eq!(preparation["decision"], "rebase_required");
    assert_eq!(preparation["commits_behind"], 1);
    assert_ne!(state.pipeline["sync_base"]["head_sha_before"], f.head);
    let prefix = state.step_outputs.clone();
    let artifacts = task::get_task_artifact_manifest(f.runtime.stored(), &f.task).unwrap();
    let (outcome, _) = run_tail(&f);
    let outcome = outcome.unwrap_or_else(|error| {
        panic!(
            "{error}; recovery: {:?}",
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
                .unwrap()
                .unwrap()
                .final_recovery
        )
    });
    assert!(outcome.success, "{outcome:?}");
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), f.head);
    assert_eq!(
        git(
            &checkout,
            &["ls-remote", "origin", &format!("refs/heads/{}", f.branch)]
        )
        .split_whitespace()
        .next(),
        Some(f.head.as_str())
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    let after = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    for (index, output) in prefix {
        assert_eq!(
            after.step_output(index),
            Some(&output),
            "immutable successful prefix"
        );
    }
    for artifact in artifacts.iter().filter(|a| {
        a.path.starts_with("validation/") || a.path == orbit_types::workflow::REVIEW_GATE_ARTIFACT
    }) {
        assert!(
            task::get_task_artifact_manifest(f.runtime.stored(), &f.task)
                .unwrap()
                .iter()
                .any(|a| a.path == artifact.path && a.sha256 == artifact.sha256)
        );
    }
    assert_eq!(
        std::fs::read_to_string(f._root.path().join("pushes"))
            .unwrap()
            .lines()
            .count(),
        1,
        "completion must not push or restart CI"
    );
    assert_eq!(
        after.rebase_recovery_checkpoints,
        state.rebase_recovery_checkpoints
    );
    let recovery = after.final_recovery.unwrap();
    assert!(matches!(
        recovery.decision,
        Some(orbit_types::workflow::FinalRecoveryDecision::Resume { .. })
    ));
    assert!(recovery.repair_commit.is_none());
    assert_eq!(after.completion_deadlines.len(), 1);
    let requests = std::fs::read_to_string(calls).unwrap();
    assert_eq!(requests.lines().filter(|l| is_merge_request(l)).count(), 1);
    assert_eq!(
        requests
            .lines()
            .filter(|l| l.starts_with("pr view"))
            .count(),
        4,
        "failed lookup, authenticated identity, fresh completion read, merged readback"
    );
    assert!(
        !requests.lines().any(|l| l.starts_with("pr create")),
        "no replacement PR or publication"
    );
}

/// [ORB-17140] A running drain advances the base every few minutes, and a
/// workspace may require no validation command. Neither turns a lost status
/// read of an unchanged publication into an escalation; the resumed
/// completion still merges only the published head.
pub(super) fn moved_base_and_empty_requirements_retry_unchanged_completion() {
    for required_commands in [true, false] {
        let (f, checkout) = fixture_with(true, required_commands, false);
        let calls = tail_forge(&f, "lost_read");
        std::fs::write(f.repo.join("drain-base.txt"), "advance").unwrap();
        git(&f.repo, &["add", "drain-base.txt"]);
        git(&f.repo, &["commit", "-qm", "another delivery lands"]);
        git(&f.repo, &["push", "origin", "HEAD:main"]);
        let (outcome, _) = run_tail(&f);
        let outcome = outcome.unwrap_or_else(|error| {
            panic!(
                "required commands {required_commands}: {error}; recovery: {:?}",
                orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
                    .unwrap()
                    .unwrap()
                    .final_recovery
            )
        });
        assert!(outcome.success, "{outcome:?}");
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Done
        );
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), f.head);
        let requests = std::fs::read_to_string(calls).unwrap();
        let merges = requests
            .lines()
            .filter(|l| is_merge_request(l))
            .collect::<Vec<_>>();
        assert_eq!(merges.len(), 1, "{requests}");
        assert!(
            merges[0].contains(&format!("sha={}", f.head)),
            "the resumed completion merges only the published head: {}",
            merges[0]
        );
        assert_eq!(
            std::fs::read_to_string(f._root.path().join("pushes"))
                .unwrap()
                .lines()
                .count(),
            1,
            "the retry neither republishes nor restarts CI"
        );
    }
}

/// With no required command there is no receipt to check, so the captured
/// completion policy is what refuses a changed configuration.
pub(super) fn empty_requirements_still_bind_completion_policy() {
    let (mut f, _) = fixture_with(true, false, false);
    admit(&f);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .unwrap(),
        "control"
    );
    let path = f.repo.join(".orbit/config.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        format!("{config}[crews.added]\nprovider = \"codex\"\nmodel = \"other-model\"\nbackend = \"cli\"\n"),
    )
    .unwrap();
    f.runtime = orbit_core::runtime::with_automation_execution_location(
        orbit_core::composition::from_roots(&f._root.path().join("global"), &f.repo.join(".orbit"))
            .unwrap(),
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "hm_fixture".into(),
            machine_name: None,
        }),
    );
    let refusal = orbit_core::test_support::EngineHost::new(&f.runtime)
        .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
        .unwrap_err();
    assert!(
        refusal.to_string().contains("effective policy changed"),
        "{refusal}"
    );
}

/// [ORB-19430] A second lost read after the retry spends no further budget:
/// the run holds before any merge, without the failure handoff, and the task
/// stays in review.
pub(super) fn repeated_observation_failure_holds_after_one_retry() {
    let (f, checkout) = fixture_with(true, true, true);
    let calls = tail_forge(&f, "repeated_lost_read");
    let (outcome, _started) = run_tail(&f);
    assert!(
        matches!(
            &outcome,
            Err(orbit_engine::DispatchError::DeliveryRefused {
                refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                message,
                ..
            }) if message.contains("completion_observation_unavailable:")
                && message.contains("TLS handshake timeout")
        ),
        "{outcome:?}"
    );
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            state.final_recovery.as_ref().unwrap().decision,
            Some(orbit_types::workflow::FinalRecoveryDecision::Resume { .. })
        ),
        "one authenticated retry: {:?}",
        state.final_recovery
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    assert!(
        !task::get_task_comments(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|c| c.message.starts_with("Pull request completion stopped")),
        "a held completion does not run the failure handoff"
    );
    let requests = std::fs::read_to_string(calls).unwrap();
    assert!(
        !requests.lines().any(is_merge_request),
        "no merge after the retry budget: {requests}"
    );
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), f.head);
}

pub(super) fn completion_reuse_refuses_drift() {
    for case in [
        "meaning",
        "policy",
        "head",
        "same_tree",
        "lease",
        "missing_log",
        "failed_log",
        "checkpoint",
        "reviewer",
        "foreign",
        "other_worker",
        "retry_ancestor",
        "prior_recovery",
        "invalid_preparation",
        "unknown_preparation",
        "failure_activity",
        "rebound",
        "pr",
        "merge_intent",
    ] {
        let (mut f, checkout) = fixture();
        admit(&f);
        assert!(
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
                .unwrap(),
            "control"
        );
        let before = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
            .unwrap()
            .unwrap();
        match case {
            "meaning" => {
                task::update_task_with_identity(
                    &f.runtime,
                    &f.task,
                    orbit_core::app::task::TaskUpdateParams {
                        description: Some("changed mandate".into()),
                        ..Default::default()
                    },
                    None,
                    Some("codex".into()),
                )
                .unwrap();
            }
            "policy" => {
                let path = f.repo.join(".orbit/config.toml");
                let config = std::fs::read_to_string(&path).unwrap().replace(
                    "required_validation_commands = [\"true\"]",
                    "required_validation_commands = [\"false\"]",
                );
                std::fs::write(path, config).unwrap();
                f.runtime = orbit_core::runtime::with_automation_execution_location(
                    orbit_core::composition::from_roots(
                        &f._root.path().join("global"),
                        &f.repo.join(".orbit"),
                    )
                    .unwrap(),
                    Some(orbit_types::task::ExecutionLocation {
                        machine_id: "hm_fixture".into(),
                        machine_name: None,
                    }),
                );
            }
            "head" => {
                std::fs::write(checkout.join("source.txt"), "changed").unwrap();
            }
            "same_tree" => {
                git(
                    &checkout,
                    &["commit", "--amend", "-m", "same tree, different candidate"],
                );
            }
            "lease" => {
                git(
                    &f.repo,
                    &[
                        "push",
                        "origin",
                        &format!("{}:refs/heads/{}", f.base, f.branch),
                        "--force",
                    ],
                );
            }
            "missing_log" | "failed_log" => {
                let reference = &before.pipeline["validate"]["validation"][0];
                let path = reference["path"].as_str().unwrap();
                orbit_core::test_support::EngineHost::new(&f.runtime)
                    .attach_task_validation_log(
                        &f.task,
                        &f.source.run_id,
                        path,
                        if case == "missing_log" {
                            Vec::new()
                        } else {
                            b"{\"exit_code\":1}".to_vec()
                        },
                    )
                    .unwrap();
            }
            "checkpoint" | "reviewer" => {
                let mut state = before.clone();
                if case == "checkpoint" {
                    state.step_states.insert(4, JobRunState::Failed);
                } else {
                    state.pipeline["review_gate_settle"]["reviewer_fixed"] = json!(true);
                }
                orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state)
                    .unwrap();
            }
            "prior_recovery" | "invalid_preparation" | "unknown_preparation" => {
                let mut state = before.clone();
                let (step, kind) = match case {
                    // A preparation label cannot exempt a post-publication step.
                    "prior_recovery" => ("complete_pr", "delivery_preparation"),
                    "invalid_preparation" => ("prepare_branch", "rebase_recovery"),
                    _ => ("unknown_step", "delivery_preparation"),
                };
                state
                    .rebase_recovery_checkpoints
                    .insert(step.into(), json!({"kind":kind,"head_sha":f.head}));
                orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state)
                    .unwrap();
            }
            "failure_activity" => {
                let mut state = before.clone();
                state.failure_activity_checkpoint =
                    Some(orbit_types::workflow::FailureActivityCheckpoint {
                        activity_name: "pr_failure_handoff".into(),
                        failed_step_id: "complete_pr".into(),
                        output: json!({}),
                    });
                orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state)
                    .unwrap();
            }
            "retry_ancestor" => {
                f.source.retry_source_run_id = Some("prior-attempt".into());
                published_owner::save_run(&f, &f.source);
            }
            "other_worker" => {
                f.source.pid = Some(u32::MAX);
                published_owner::save_run(&f, &f.source);
            }
            "foreign" => {
                f.runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .with_transaction(|tx| {
                        tx.connection()
                            .execute(
                                "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2",
                                [
                                    json!({"machine_id":"foreign","machine_name":null}).to_string(),
                                    f.source.run_id.clone(),
                                ],
                            )
                            .unwrap();
                        Ok(())
                    })
                    .unwrap();
            }
            "rebound" => {
                orbit_core::test_support::EngineHost::new(&f.runtime)
                    .apply_task_automation_update(
                        &f.task,
                        TaskAutomationUpdate {
                            job_run_id: Some("other-run".into()),
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            "pr" | "merge_intent" => {
                let mut answer: Value =
                    serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
                if case == "pr" {
                    answer["number"] = json!(18);
                } else {
                    answer["autoMergeRequest"] = json!({"enabledAt":"now"});
                }
                std::fs::write(&f.answer, answer.to_string()).unwrap();
            }
            _ => unreachable!(),
        }
        let expected = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
            .unwrap()
            .unwrap();
        let refusal = orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .unwrap_err();
        let condition = match case {
            "prior_recovery" => Some("rebase recovery checkpoint at `complete_pr`"),
            "invalid_preparation" => Some("rebase recovery checkpoint at `prepare_branch`"),
            "unknown_preparation" => Some("rebase recovery checkpoint at `unknown_step`"),
            "failure_activity" => Some("failure_activity_checkpoint"),
            "reviewer" => Some("reviewer repair"),
            _ => None,
        };
        if let Some(condition) = condition {
            assert!(refusal.to_string().contains(condition), "{case}: {refusal}");
        }
        assert_eq!(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
                .unwrap()
                .unwrap(),
            expected,
            "refusal does not rewrite receipts: {case}"
        );
    }
}

/// A terminal record is requeued only when its recorded worker is conclusively
/// gone. Persisted terminal state alone does not settle a live owner.
pub(super) fn completion_observation_requires_a_stopped_owner() {
    let (mut f, _) = fixture();
    admit(&f);
    f.source.state = JobRunState::Failed;
    f.source.finished_at = Some(Utc::now());
    f.source.pid = None;
    super::published_owner::save_run(&f, &f.source);

    assert!(matches!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .completion_observation_admission(&f.source.run_id, &f.task, "complete_pr")
            .unwrap(),
        orbit_engine::CompletionObservationAdmission::Stopped { .. }
    ));
    drop(f);

    let (mut f, _) = fixture();
    admit(&f);
    f.source.state = JobRunState::Failed;
    f.source.finished_at = Some(Utc::now());
    f.source.pid = Some(std::process::id());
    super::published_owner::save_run(&f, &f.source);

    let refusal = orbit_core::test_support::EngineHost::new(&f.runtime)
        .completion_observation_admission(&f.source.run_id, &f.task, "complete_pr")
        .unwrap_err();
    assert!(
        refusal.to_string().contains("active owner"),
        "terminal record with a live owner remains refused: {refusal}"
    );
}

pub(super) fn changed_base_gets_fresh_native_validation() {
    let (f, checkout) = fixture();
    admit(&f);
    let old = f.head.clone();
    git(&f.repo, &["checkout", "main"]);
    std::fs::write(f.repo.join("new-base.txt"), "advance").unwrap();
    git(&f.repo, &["add", "new-base.txt"]);
    git(&f.repo, &["commit", "-qm", "new base"]);
    git(&f.repo, &["push", "origin", "HEAD:main"]);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .unwrap(),
        "a moved base alone leaves the published candidate unchanged"
    );
    git(&checkout, &["fetch", "origin", "main"]);
    git(&checkout, &["rebase", "origin/main"]);
    let head = git(&checkout, &["rev-parse", "HEAD"]);
    assert_ne!(head, old);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .is_err(),
        "a rebased candidate is not the published head"
    );
    let validated = f.action("candidate_validate", json!({"job_run_id":f.source.run_id,"completed_task_ids":[f.task],"workspace_path":checkout,"base_sha":git(&checkout, &["rev-parse","origin/main"])}));
    assert_eq!(validated["decision"], "passed");
    assert_eq!(validated["tested_head"], head);
    assert!(
        task::get_task_artifact_manifest(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|a| a.path.contains("/attempts/")),
        "fresh validation preserves the earlier immutable log"
    );
}

pub(super) fn concurrent_and_lost_admission_keep_one_completion_budget() {
    let (f, _) = fixture();
    let barrier = std::sync::Barrier::new(2);
    let request = FinalRecoveryAdmissionRequest {
        task_id: f.task.clone(),
        failed_step_id: "complete_pr".into(),
        base_ref: Some("origin/main".into()),
    };
    let results = std::thread::scope(|scope| {
        let apply = || {
            barrier.wait();
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .admit_final_recovery(&f.source.run_id, &request)
                .unwrap()
        };
        let first = scope.spawn(apply);
        let second = scope.spawn(apply);
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, orbit_engine::FinalRecoveryAdmission::Admitted))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, orbit_engine::FinalRecoveryAdmission::Skipped { .. }))
            .count(),
        1
    );
    let deadline = orbit_core::test_support::EngineHost::new(&f.runtime)
        .completion_deadline(&f.source.run_id, "17", 1000)
        .unwrap();
    assert_eq!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .completion_deadline(&f.source.run_id, "17", 2000)
            .unwrap(),
        deadline,
        "lost replies never renew the deadline"
    );
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .unwrap()
    );
    let application = orbit_engine::FinalRecoveryApplication {
        fault: Default::default(),
        task_id: f.task.clone(),
        failed_step_id: "complete_pr".into(),
        decision: orbit_types::workflow::FinalRecoveryDecision::Resume {
            step_id: "complete_pr".into(),
            rationale: "authenticated observation retry".into(),
        },
        resume_step_index: Some(10),
        preserved_steps: Vec::new(),
        repair_commit: None,
        resume_context: None,
        workspace_path: f.repo.clone(),
        completion_done: true,
        infrastructure: None,
        completion_observation: false,
    };
    for _ in 0..2 {
        assert!(matches!(
            Recovery::apply_final_recovery(
                &orbit_core::test_support::EngineHost::new(&f.runtime),
                &f.source.run_id,
                &application
            )
            .unwrap(),
            orbit_engine::FinalRecoveryApplied::Resume
        ));
    }
    let after = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(after.completion_deadlines, state.completion_deadlines);
    assert_eq!(
        after.step_outputs, state.step_outputs,
        "lost application reply preserves every successful receipt"
    );
    assert!(
        matches!(
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .admit_final_recovery(&f.source.run_id, &request)
                .unwrap(),
            orbit_engine::FinalRecoveryAdmission::Skipped { .. }
        ),
        "replayed application cannot replenish final recovery"
    );
}

pub(super) fn unknown_merge_reply_is_reconciled_without_republication() {
    let (f, checkout) = fixture();
    let calls = tail_forge(&f, "lost_merge_reply");
    let input = json!({"job_run_id":f.source.run_id,"run_id":f.source.run_id,
        "completed_task_ids":[f.task],"workspace_path":checkout,"pr_number":"17",
        "completion":"done","auto_fix":true,"head":f.branch,"published_head_sha":f.head,
        "base":"main","max_wait_seconds":60});
    let failed = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime).with_run_id(&f.source.run_id),
        "pr_complete",
        &json!({}),
        &input,
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    assert!(
        failed.to_string().contains("TLS handshake timeout"),
        "{failed}"
    );
    assert!(
        !failed
            .to_string()
            .contains("completion_observation_unavailable:"),
        "a lost mutation reply is never read-only authority"
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert!(
        history
            .iter()
            .any(|row| row.event == orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT),
        "the unknown reply has durable write-ahead provenance"
    );
    // A later failed lookup cannot become read-only just because local flags reset.
    std::fs::rename(
        f._root.path().join("lost-read"),
        f._root.path().join("lost-read-again"),
    )
    .unwrap();
    let retry = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime).with_run_id(&f.source.run_id),
        "pr_complete",
        &json!({}),
        &input,
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    assert!(
        !retry
            .to_string()
            .contains("completion_observation_unavailable:"),
        "{retry}"
    );
    admit(&f);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .is_err()
    );
    let result = f.action("pr_complete", input);
    assert_eq!(result["phase"], "complete");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(
        std::fs::read_to_string(calls)
            .unwrap()
            .lines()
            .filter(|line| is_merge_request(line))
            .count(),
        1,
        "re-observe the accepted mutation before asking again"
    );
    assert_eq!(
        std::fs::read_to_string(f._root.path().join("pushes"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), f.head);
}

pub(super) fn configured_review_requires_unchanged_host_certificate() {
    use orbit_types::workflow::REVIEW_GATE_ARTIFACT;
    let (mut f, checkout) = fixture();
    let source = configure_review(&mut f, &checkout);
    admit(&f);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .unwrap()
    );
    // A caller's replacement artifact cannot stand in for the host certificate.
    std::fs::write(&source, "{}").unwrap();
    let refused = orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.artifact.put",
        json!({"id":f.task,"model":"codex","path":REVIEW_GATE_ARTIFACT,"source_path":source}),
    )
    .unwrap_err();
    assert!(refused.to_string().contains("reserved"));
    let mut changed = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap()
        .pipeline["review_gate_settle"]
        .clone();
    changed["reviewed_head_sha"] = json!(f.base);
    published_owner::checkpoint(&f, &f.source.run_id, 5, "review_gate_settle", changed);
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
            .is_err()
    );
}

pub(super) fn refused_receipts_stop_before_agent_or_republication() {
    let (f, _) = fixture();
    tail_forge(&f, "lost_read");
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .attach_task_validation_log(
            &f.task,
            &f.source.run_id,
            &format!("validation/{}/0.json", f.source.run_id),
            b"{}".to_vec(),
        )
        .unwrap();
    let (outcome, started) = run_tail(&f);
    assert!(outcome.is_err());
    assert!(
        started.iter().all(|step_id| step_id == "complete_pr"),
        "a refused receipt must not start an agent, commit, validation, or publication step: {started:?}"
    );
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    assert!(
        matches!(state.final_recovery.unwrap().decision,
        Some(orbit_types::workflow::FinalRecoveryDecision::Escalate { diagnosis, .. })
        if diagnosis.starts_with("unchanged completion reuse refused:")),
        "a stale prefix is refused by the host before the agent can request it again"
    );
    assert_eq!(
        std::fs::read_to_string(f._root.path().join("pushes"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

fn configure_review(f: &mut Fixture, checkout: &std::path::Path) -> PathBuf {
    use orbit_types::workflow::{
        REVIEW_CONTRACT_VERSION, REVIEW_REPORT_ARTIFACT, ReviewAdmission, ReviewTiming,
    };
    let config = f.repo.join(".orbit/config.toml");
    std::fs::write(
        &config,
        std::fs::read_to_string(&config)
            .unwrap()
            .replace("before_pr = false", "before_pr = true"),
    )
    .unwrap();
    f.runtime = orbit_core::runtime::with_automation_execution_location(
        orbit_core::composition::from_roots(&f._root.path().join("global"), &f.repo.join(".orbit"))
            .unwrap(),
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "hm_fixture".into(),
            machine_name: None,
        }),
    );
    let policy = f.runtime.base().operation_policy();
    let admission = ReviewAdmission {
        contract_version: REVIEW_CONTRACT_VERSION,
        policy_version: policy.version,
        timing: ReviewTiming::BeforePr,
        timing_source: policy.review_before_pr.source.label().into(),
        crew: Some(policy.review_crew.value[0].clone()),
        crew_pool: Vec::new(),
        crew_source: policy.review_crew.source.label().into(),
        budget: policy.review_budget(),
        required_validation_commands: Some(
            f.runtime
                .base()
                .workflow_required_validation_commands()
                .to_vec(),
        ),
        baseline_commands: orbit_core::runtime::review_baseline_commands(f.runtime.base()).to_vec(),
        host_evidence: policy.review_host_evidence.value.clone(),
        selective_before_landing: None,
        captured_at: Utc::now(),
    };
    f.source.input.as_mut().unwrap()["review"] = json!(admission);
    published_owner::save_run(f, &f.source);
    let input = json!({"job_run_id":f.source.run_id,"completed_task_ids":[f.task],"workspace_path":checkout,"base":"main","base_sync":"remote","mode":"pr","base_sha":f.state.pipeline["sync_base"]["base_sha"]});
    let validation = f.action("candidate_validate", input.clone());
    published_owner::checkpoint(f, &f.source.run_id, 4, "validate", validation);
    let review = f.action("review_gate_admit", input.clone());
    assert_eq!(review["applies"], true);
    let report = json!({"schema_version":REVIEW_CONTRACT_VERSION,"attempt_id":review["attempt_id"],"verdict":"accept","summary":"Checked unchanged publication","findings":[],"validation":[{"id":"V1","command":"true","outcome":"passed","role":"required"}],"escalation":null});
    let source = f.repo.join(".orbit/tmp/completion-review.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, report.to_string()).unwrap();
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.artifact.put",
        json!({"id":f.task,"model":"codex","path":REVIEW_REPORT_ARTIFACT,"source_path":source}),
    )
    .unwrap();
    let mut settle_input = input;
    settle_input["admission"] = review;
    let settled = f.action("review_gate_settle", settle_input);
    assert_eq!(settled["gate"], "passed");
    assert_eq!(settled["reviewer_fixed"], false);
    published_owner::checkpoint(f, &f.source.run_id, 5, "review_gate_settle", settled);
    source
}

/// Published completion receipts bind the effective policy, including its
/// source, rather than an enum spelling or a doctor's equivalent rewrite.
pub(super) fn timing_alias_rewrites_preserve_published_completion_authentication() {
    let (mut f, _) = fixture_with_timing(true, true, false, Some("none"));
    admit(&f);
    let original = f.runtime.base().operation_policy().clone();
    let config = f.repo.join(".orbit/config.toml");
    for spelling in ["after_landing", "after-landing", "none", "off"] {
        let mut document: toml::Value =
            toml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        document["review"]["timing"] = toml::Value::String(spelling.into());
        std::fs::write(&config, toml::to_string(&document).unwrap()).unwrap();
        // Authenticate both the historical spelling and its canonical save.
        for save in [false, true] {
            if save {
                let mut store = orbit_config::ConfigStore::open(
                    &orbit_common::EnvSnapshot::capture(),
                    orbit_config::ConfigScope::Workspace,
                    &config,
                )
                .unwrap();
                store.validate().unwrap();
                store.save().unwrap();
            }
            f.runtime = orbit_core::runtime::with_automation_execution_location(
                orbit_core::composition::from_roots(
                    &f._root.path().join("global"),
                    &f.repo.join(".orbit"),
                )
                .unwrap(),
                Some(orbit_types::task::ExecutionLocation {
                    machine_id: "hm_fixture".into(),
                    machine_name: None,
                }),
            );
            assert_eq!(
                f.runtime.base().operation_policy(),
                &original,
                "{spelling}, saved={save}"
            );
            assert!(
                orbit_core::test_support::EngineHost::new(&f.runtime)
                    .authenticate_completion_tail(&f.source.run_id, &f.task, "complete_pr")
                    .unwrap(),
                "published receipt survives {spelling}, saved={save}"
            );
        }
    }
}
