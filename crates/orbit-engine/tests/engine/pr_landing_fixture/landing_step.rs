//! Action calls, step inputs and fixture constructors shared by the PR landing scenarios.

use super::*;

/// The known-red coverage rows' base failures: the candidate fails exactly these too.
pub(super) const KNOWN_RED_BASE: [&str; 2] = ["suite::broken", "suite::flaky"];

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    orbit_common::security::release::sha256_hex(bytes)
}

pub(super) fn baseline_red(message: &str) -> bool {
    is_baseline_red_failure(None, Some(message))
}

pub(super) fn env_failure(message: &str) -> bool {
    is_validation_environment_failure(None, Some(message))
}

/// `old` for `old_reads` reads, then `new`.
pub(super) fn scripted_heads(old: &str, new: &str, old_reads: usize) -> Vec<String> {
    let mut heads = vec![old.to_string(); old_reads];
    heads.push(new.to_string());
    heads
}

pub(super) fn squash(head: &str) -> Vec<String> {
    vec![format!("sha={head} merge_method=squash")]
}

pub(super) fn rm_key(val: &mut Value, key: &str) {
    val.as_object_mut().unwrap().remove(key);
}

pub(super) fn last_comment(host: &DeliveryHost) -> String {
    host.comments(TASK_ID).last().unwrap().message.clone()
}

pub(super) fn last_status_event(
    host: &DeliveryHost,
) -> (Option<String>, Option<String>, Option<TaskDecision>) {
    let (_, event, note, decision) = locked(&host.status_events).last().cloned().unwrap();
    (event, note, decision)
}

pub(super) fn log0(host: &DeliveryHost) -> Value {
    host.run_log("0.json")
}

pub(super) fn host_in_progress(fx: &Fixture) -> DeliveryHost {
    DeliveryHost::new(&fx.repo, TaskStatus::InProgress)
}

pub(super) fn fx_open_review(sandbox: &Path) -> (Fixture, DeliveryHost) {
    let (fx, host) = fx_host(sandbox);
    open_review(&fx, &host);
    (fx, host)
}

pub(super) fn fx_approved_batch(sandbox: &Path) -> (Fixture, DeliveryHost) {
    let (fx, host) = fx_host(sandbox);
    approve_batch(&fx, &host);
    (fx, host)
}

pub(super) fn fx_republished(sandbox: &Path) -> (Fixture, DeliveryHost, Value, String) {
    let (fx, host) = fx_open_review(sandbox);
    let input = fx.republished_completion_input(&host);
    let candidate = input["published_head_sha"].as_str().unwrap().to_string();
    (fx, host, input, candidate)
}

pub(super) fn fx_red_lint(sandbox: &Path, runs: &Path) -> (Fixture, DeliveryHost) {
    let fx = Fixture::with_red_lint(sandbox, runs);
    let host = host_in_progress(&fx);
    host.require_commands(&[RED_LINT]);
    (fx, host)
}

pub(super) fn fx_red_tests(
    sandbox: &Path,
    base: &[&str],
    cand: Option<&[&str]>,
) -> (Fixture, DeliveryHost) {
    let fx = Fixture::with_red_tests(sandbox, base, cand);
    let host = host_in_progress(&fx);
    host.require_commands(&[RED_TESTS]);
    (fx, host)
}

pub(super) fn open_in(fx: &Fixture) -> Value {
    fx.open_input(&fx.candidate, &fx.base_sha)
}

pub(super) fn complete_in(fx: &Fixture, reviewed: bool) -> Value {
    if reviewed {
        fx.complete_input()
    } else {
        fx.complete_ungated_input()
    }
}

pub(super) fn pr_open_ok(host: &DeliveryHost, input: &Value) -> Value {
    action_ok(host, "pr_open", input)
}

pub(super) fn pr_open_err(host: &DeliveryHost, input: &Value) -> String {
    action_err(host, "pr_open", input).to_string()
}

pub(super) fn open_err(fx: &Fixture, host: &DeliveryHost) -> OrbitError {
    action_err(host, "pr_open", &open_in(fx))
}

pub(super) fn complete_ok(host: &DeliveryHost, input: &Value) -> Value {
    action_ok(host, "pr_complete", input)
}

pub(super) fn complete_err(host: &DeliveryHost, input: &Value) -> String {
    action_err(host, "pr_complete", input).to_string()
}

pub(super) fn claim_ok(host: &DeliveryHost, input: &Value) -> Value {
    action_ok(host, "claim_validate", input)
}

pub(super) fn claim_err(host: &DeliveryHost, input: &Value) -> String {
    action_err(host, "claim_validate", input).to_string()
}

pub(super) fn handoff_ok(host: &DeliveryHost, input: &Value) -> Value {
    action_ok(host, "pr_failure_handoff", input)
}

pub(super) fn handoff_err(host: &DeliveryHost, input: &Value) -> String {
    action_err(host, "pr_failure_handoff", input).to_string()
}

pub(super) fn push_ok(host: &DeliveryHost, input: &Value) -> Value {
    action_ok(host, "git_push", input)
}

pub(super) fn push_err(host: &DeliveryHost, input: &Value) -> String {
    action_err(host, "git_push", input).to_string()
}

pub(super) fn merge_ok(fx: &Fixture, host: &DeliveryHost) -> Value {
    action_ok(host, "git_merge", &batch_merge_input(fx))
}

pub(super) fn merge_err(fx: &Fixture, host: &DeliveryHost) -> OrbitError {
    action_err(host, "git_merge", &batch_merge_input(fx))
}

pub(super) fn claim_class(msg: &str) -> Option<ClaimFailureClass> {
    ClaimFailureClass::of_step_failure(None, Some(msg))
}

pub(super) fn claim_code_class(msg: &str) -> Option<ClaimFailureClass> {
    ClaimFailureClass::of_step_failure_code(None, Some(msg))
}

pub(super) fn has_merge_prov(host: &DeliveryHost) -> bool {
    orbit_types::workflow::pr_completion_has_merge_provenance(&host.history(TASK_ID))
}

pub(super) fn pr_head(fx: &Fixture) -> Option<String> {
    fx.forge_state("pr-head")
}

pub(super) fn pr_base(fx: &Fixture) -> Option<String> {
    fx.forge_state("pr-base")
}

pub(super) fn line_count(path: &Path) -> usize {
    fs::read_to_string(path).unwrap().lines().count()
}

pub(super) fn deferred_log(host: &DeliveryHost) -> Value {
    host.validation_log(TASK_ID, DEFERRED_SANDBOX_ARTIFACT)
}

pub(super) fn claim_fail_log(host: &DeliveryHost) -> Value {
    host.claim_log("validation/claim-landing/0.failed.json")
}

pub(super) fn run_vcs(op: &str, input: &Value) -> Res<Value> {
    run_private_vcs_operation(&orbit_common::Env::capture(), op, input)
}

pub(super) fn log_paths(route: &str) -> (String, String) {
    if route == "candidate_validate" {
        (
            format!("validation/{RUN_ID}/0.json"),
            format!("validation/{RUN_ID}/0.baseline.json"),
        )
    } else {
        (
            "validation/claim-landing/0.failed.json".into(),
            "validation/claim-landing/0.baseline.json".into(),
        )
    }
}

pub(super) fn route_err(
    fx: &Fixture,
    host: &DeliveryHost,
    cmd: &str,
    mut check: impl FnMut(&str, &str),
) {
    host.require_commands(&[cmd]);
    for (route, input) in validation_routes(fx) {
        check(route, &action_err(host, route, &input).to_string());
    }
}

pub(super) fn sync_handoff(fx: &Fixture, step: &str, code: &str, msg: &str) -> Value {
    json!({
        "failed_step_id": step, "error_code": code, "error_message": msg, "run_id": RUN_ID,
        "job_input": {"task_ids": [TASK_ID], "base_branch": BASE, "base_sync": "local"},
        "pipeline": {
            "worktree": {"job_run_id": RUN_ID, "workspace_path": fx.repo},
            "sync_base": {"head": BRANCH, "base": BASE, "base_ref": BASE},
        },
    })
}

pub(super) fn claim_handoff_in(fx: &Fixture, host: &DeliveryHost, sync: &str) -> Value {
    let mut input = json!({"workspace_path": fx.repo, "base_sync": "local"});
    let validated = claim_ok(host, &input);
    (input["candidate"], input["validation"], input["base_sync"]) = (
        validated["candidate"].clone(),
        validated["validation"].clone(),
        json!(sync),
    );
    input
}

pub(super) fn handoff_after_cleared_rebase(
    fx: &Fixture,
    host: &DeliveryHost,
    paths: Option<&[&str]>,
    message: &str,
) -> Value {
    let path = "feature.txt";
    let code = if paths.is_some() {
        "recoverable_vcs_conflict"
    } else {
        "pipeline_step_failed"
    };
    let mut input = stopped_rebase_input(fx, path, code, message);
    fx.git(&["add", "--", path]);
    let unmerged = fx.git(&["diff", "--name-only", "--diff-filter=U"]);
    assert_eq!(
        unmerged, "",
        "the index must have no unmerged paths before handoff"
    );
    if let Some(paths) = paths {
        input["conflicting_paths"] = json!(paths);
    }
    handoff_ok(host, &input)
}

/// Commit `path` on both the candidate and the base, stop `git rebase` on that conflict, and return
/// the `sync_base` failure handoff input for it.
pub(super) fn stopped_rebase_input(fx: &Fixture, path: &str, code: &str, message: &str) -> Value {
    let candidate = fx.commit(path, "candidate\n");
    fx.commit_on_base(path, "base\n");
    let base = fx.git(&["rev-parse", BASE]);
    let rebase = crate::git_test_support::command()
        .current_dir(&fx.repo)
        .args(["rebase", BASE])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&rebase.stderr);
    assert!(
        !rebase.status.success(),
        "rebase must stop on the conflict: {stderr}"
    );
    let mut input = failure_input(fx, "sync_base", code, message);
    input["job_input"]["base_branch"] = json!(BASE);
    input["job_input"]["base_sync"] = json!("local");
    input["pipeline"]["prepare_branch"] =
        json!({"head": BRANCH, "head_sha": candidate, "base_sha": base});
    input
}

pub(super) fn batch_merge_input(fx: &Fixture) -> Value {
    json!({"job_run_id": RUN_ID, "strategy": "pr_merge", "base": BASE, "workspace_path": fx.repo})
}

/// Open the candidate's pull request, promote it into review, and approve it, as the pipeline
/// leaves a batch before `git_merge` runs.
pub(super) fn approve_batch(fx: &Fixture, host: &DeliveryHost) {
    host.record_run_state(RUN_ID, orbit_types::workflow::JobRunState::Running);
    locked(&host.runs).get_mut(RUN_ID).unwrap().input = Some(json!({"task_ids": [TASK_ID]}));
    let mut input = open_in(fx);
    let opened = pr_open_ok(host, &input);
    (input["pr_number"], input["pr_url"]) = (opened["pr_number"].clone(), opened["pr_url"].clone());
    action_ok(host, "pr_promote", &input);
    locked(&host.tasks).get_mut(TASK_ID).unwrap().pr_status = Some("APPROVED".into());
}

/// Opens the fixture's candidate and hands it to review, returning how many `gh` calls publication
/// made so completion's own calls can be isolated.
pub(super) fn open_for_completion(fx: &Fixture, host: &DeliveryHost) -> usize {
    open_review(fx, host);
    fx.forge_calls().len()
}

pub(super) fn complete_with_logical_clock(host: &DeliveryHost, input: &Value) -> Res<Value> {
    with_completion_clock(|| action(host, "pr_complete", input))
}

/// Advance completion's absolute clock by logical waits, including adapter retries.
pub(super) fn with_completion_clock<T>(run: impl FnOnce() -> T) -> T {
    let clock = std::rc::Rc::new(std::cell::Cell::new(1_000_000_u64));
    let (now, waited) = (std::rc::Rc::clone(&clock), std::rc::Rc::clone(&clock));
    orbit_engine::test_support::with_prerequisite_clock(
        move || {
            let current = now.get();
            now.set(current.saturating_add(1));
            current
        },
        |_, _| {},
        || {
            orbit_engine::test_support::with_vcs_retry_wait(
                move |dur| {
                    waited.set(
                        waited
                            .get()
                            .saturating_add(u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)),
                    )
                },
                run,
            )
        },
    )
}

/// The adoption checkpoint `candidate_resume` leaves when its squash merge conflicted.
pub(super) fn adopted_conflict_input(fx: &Fixture, step: &str, paths: &[&str]) -> Value {
    let mut input = sync_handoff(fx, step, "pipeline_step_failed", "no credential source");
    input["pipeline"]["sync_base"]["base_sha"] = json!(fx.base_sha);
    input["pipeline"]["resume_candidate"] = json!({
        "phase": "candidate_resume", "outcome": "resumed_repaired", "implement": true,
        "repair": {"trigger": "conflict", "conflicting_paths": paths, "output": "CONFLICT"},
    });
    input
}

pub(super) fn named_tests(tests: &[&str]) -> Vec<String> {
    tests
        .iter()
        .map(|test| format!("test orbit-core::runtime {test}"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The step error each held-failure row hands to the failure handoff.
pub(super) fn held_failure_message(code: &str) -> String {
    match code {
        "provider_refusal" => format!(
            "step `implement_one`: {}",
            provider_failure_text(
                ProviderFailureClass::Refusal,
                "codex",
                "cli subprocess exited with code 1: codex provider refused the request: \
                 This content was flagged for possible cybersecurity risk.",
            )
        ),
        "upgrade_pending" => {
            let blocker = AgentBlocker {
                kind: "orbit.generation_switch_pending".into(),
                evidence: concat!(
                    "upgrade admission refused: cannot record the pending generation ",
                    "switch: Operation not permitted (os error 1)",
                )
                .into(),
                requires_os: None,
            };
            format!(
                "{}\noriginal error before recovery: the review report was never recorded",
                blocker.step_failure_message()
            )
        }
        "child_timeout" => concat!(
            "child_timeout: parent run jrun-parent stopped waiting for child run ",
            "jrun-child after 14400 s",
        )
        .into(),
        "owner_signoff_required" => {
            "The validated candidate awaits recorded owner approval.".into()
        }
        _ => unreachable!("unknown held failure {code}"),
    }
}

/// The adoption checkpoint for a `validate` failure whose squash merge conflicted on `README.md`.
pub(super) fn adopted_readme_conflict(fx: &Fixture) -> Value {
    adopted_conflict_input(fx, "validate", &["README.md"])
}

/// The task's history entries recorded as `event`.
pub(super) fn history_events(host: &DeliveryHost, event: &str) -> Vec<TaskHistoryEntry> {
    host.history(TASK_ID)
        .into_iter()
        .filter(|ent| ent.event == event)
        .collect()
}

/// Whether one task comment contains every needle.
pub(super) fn has_comment(host: &DeliveryHost, needles: &[&str]) -> bool {
    host.comments(TASK_ID)
        .iter()
        .any(|cm| needles.iter().all(|nd| cm.message.contains(nd)))
}

/// A validation log the route attached: a task artifact for `candidate_validate`, a claim log for
/// `claim_validate`.
pub(super) fn route_log(host: &DeliveryHost, route: &str, path: &str) -> Value {
    if route == "candidate_validate" {
        host.validation_log(TASK_ID, path)
    } else {
        host.claim_log(path)
    }
}

/// The forge calls one completion makes around a single base-modified merge refusal, when the
/// refreshed reads see `checks` (the first entry answers the read before the first merge).
pub(super) fn base_race_forge_calls(candidate: &str, checks: &[&str]) -> Vec<String> {
    let runs_call = format!(
        "api repos/{{owner}}/{{repo}}/commits/{candidate}/check-runs?filter=latest&per_page=100"
    );
    let mut expected = vec![
        "pr view",
        "api graphql",
        "repo view",
        "api graphql",
        MERGE_CALL,
    ];
    let mut pending = false;
    for &check in checks.iter().skip(1) {
        if pending {
            expected.extend(["pr view", runs_call.as_str()]);
            if check == "pending" {
                continue;
            }
            pending = false;
        }
        expected.push("pr view");
        if check == "pending" {
            pending = true;
        } else {
            expected.push("api graphql");
        }
    }
    if checks.len() == 1 {
        expected.extend(["pr view", "api graphql"]);
    }
    expected.extend(["repo view", "api graphql", MERGE_CALL, "pr view"]);
    let policy = [
        "api repos/{owner}/{repo}/rules/branches/agent-main?per_page=100",
        "api repos/{owner}/{repo}/branches/agent-main/protection",
    ];
    let mut with_policy = Vec::new();
    for (idx, &call) in expected.iter().enumerate() {
        if call == MERGE_CALL {
            with_policy.push("api graphql");
            with_policy.extend(policy);
        }
        with_policy.push(call);
        if call == "api graphql" && expected.get(idx + 1) == Some(&"repo view") {
            with_policy.extend(policy);
        }
    }
    with_policy.into_iter().map(str::to_string).collect()
}

/// The gate a known-red coverage row runs: it prints `notice` (or commits it, `dropped`, into the
/// middle of a long output), fails the base's tests, and writes a summary of `tests_run` tests.
pub(super) fn known_red_coverage_gate(
    fx: &Fixture,
    sandbox: &Path,
    case: &str,
    notice: Option<&str>,
    dropped: bool,
    tests_run: Option<u64>,
) -> Gate {
    let stream = if case == "skip" || dropped {
        ""
    } else {
        " >&2"
    };
    let notice_sh = if dropped {
        let pad = "padding line that names no failure\n".repeat(8 * 1024);
        fx.commit("failing.txt", &format!("{pad}{}\n{pad}", notice.unwrap()));
        "cat failing.txt\n".to_string()
    } else {
        notice
            .as_ref()
            .map_or_else(String::new, |ln| format!("printf '%s\\n' '{ln}'{stream}\n"))
    };
    let gate = Gate::new(sandbox);
    if case == "replay-missing-tool" {
        gate.set(&format!(
            "'{}'",
            sandbox.join("missing-required-tool").display()
        ));
    } else {
        let summary = tests_run.map_or_else(String::new, |count| {
            if case == "replay-executed" {
                format!(
                    "selection=\"$ORBIT_VALIDATION_SELECTION\"; \
                     [ -n \"$selection\" ] || selection='{{\"packages\":[\"fixture\"]}}'; \
                     printf '{{\"schema_version\":1,\"selection\":%s,\"tests_run\":{count},\
                     \"executed_tests\":[\"orbit-core::runtime suite::broken\",\
                     \"orbit-core::runtime suite::flaky\"]}}' \
                     \"$selection\" > \"$ORBIT_VALIDATION_SUMMARY\""
                )
            } else {
                reported_tests(count)
            }
        });
        let fail_lines: String = nextest_failures(&KNOWN_RED_BASE)
            .lines()
            .map(|ln| format!("echo '{ln}'\n"))
            .collect();
        gate.set(&format!("{notice_sh}{fail_lines}\n{summary}\nexit 2"));
    }
    gate
}

/// The owner's cached base verdicts, shared by every checkout of the repository.
pub(super) fn owner_baseline_cache(fx: &Fixture) -> PathBuf {
    PathBuf::from(fx.git(&["rev-parse", "--git-common-dir"])).join("orbit-baseline")
}

/// The owner's recheck of a claimed known-red report at `base_sha`, from an empty verdict cache.
pub(super) fn owner_recheck_known_red(
    host: &DeliveryHost,
    fx: &Fixture,
    base_sha: &str,
    failures: &BTreeSet<String>,
) -> Result<BTreeSet<String>, KnownRedUnconfirmed> {
    let cache = owner_baseline_cache(fx);
    if cache.exists() {
        fs::remove_dir_all(&cache).unwrap();
    }
    verify_claimed_known_red(
        host,
        &fx.repo,
        &ClaimedKnownRed {
            base_branch: BASE,
            base_sync: BaseSyncMode::Local,
            base_sha,
            command: RED_TESTS,
            selection: None,
            exit_code: 2,
            failures,
        },
        std::time::Instant::now() + Duration::from_secs(120),
    )
}

/// The route's validation input: `candidate_validate` or `claim_validate`.
pub(super) fn route_input(fx: &Fixture, route: &str) -> Value {
    if route == "candidate_validate" {
        fx.validate_input()
    } else {
        fx.claim_input()
    }
}

/// Every byte string the route retained: task artifacts, or claim log contents.
pub(super) fn route_retained_bytes(host: &DeliveryHost, route: &str) -> Vec<Vec<u8>> {
    if route == "candidate_validate" {
        locked(&host.artifacts).values().cloned().collect()
    } else {
        locked(&host.claim_log_contents).values().cloned().collect()
    }
}
