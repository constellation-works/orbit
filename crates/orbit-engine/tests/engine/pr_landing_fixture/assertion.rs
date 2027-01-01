//! Assertions shared by the PR landing scenarios; each names the case it checks.

use super::*;

pub(super) fn assert_held_without_pr(
    fx: &Fixture,
    handoff: &Value,
    remote_before: &str,
    case: &str,
) {
    assert_eq!(handoff["pr_created"], false, "{case}");
    assert_eq!(handoff["candidate_preserved"], true, "{case}");
    assert_eq!(fx.forge_state("pr-head"), None, "{case}: no PR is opened");
    assert_eq!(fx.remote_tip(BRANCH), remote_before, "{case}");
}

/// A held handoff that committed what the agent left and carried it to its durable ref, leaving the
/// task status for run finalization.
pub(super) fn assert_committed_held(
    fx: &Fixture,
    host: &DeliveryHost,
    handoff: &Value,
    head_before: &str,
    remote_before: &str,
    case: &str,
) {
    assert_held_without_pr(fx, handoff, remote_before, case);
    assert_ne!(fx.head(), head_before, "{case}: the candidate is committed");
    assert_eq!(handoff["head_sha"], fx.head(), "{case}");
    assert_eq!(fx.durable_candidate(handoff), fx.head(), "{case}");
    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress, "{case}");
}

/// The clean-refusal invariants: no merge was requested, the remote base did not move, the PR was
/// not merged, no landing was recorded, and the task status is unchanged.
pub(super) fn assert_nothing_landed(
    fx: &Fixture,
    host: &DeliveryHost,
    status: TaskStatus,
    case: &str,
) {
    assert!(fx.merge_requests().is_empty(), "{case}: no merge request");
    assert_eq!(fx.remote_tip(BASE), fx.base_sha, "{case}: base unchanged");
    assert_eq!(fx.forge_state("merged"), None, "{case}: PR not merged");
    assert!(host.landings().is_empty(), "{case}: no landing recorded");
    assert_eq!(host.status(TASK_ID), status, "{case}: status unchanged");
}

pub(super) fn assert_no_merge_or_landing(
    fx: &Fixture,
    host: &DeliveryHost,
    status: TaskStatus,
    case: &str,
) {
    assert!(fx.merge_requests().is_empty(), "{case}: no merge request");
    assert!(host.landings().is_empty(), "{case}: no landing recorded");
    assert_eq!(host.status(TASK_ID), status, "{case}: status unchanged");
}

pub(super) fn assert_landed_exactly(fx: &Fixture, host: &DeliveryHost, head: &str, case: &str) {
    assert_eq!(fx.merge_requests(), squash(head), "{case}");
    // [ORB-25009] The squash carries Orbit's composed message, never the
    // forge default.
    let titles = fx.forge_lines("merge-titles");
    assert!(
        titles.len() == 1 && titles[0].ends_with(" (#42)"),
        "{case}: composed squash title {titles:?}"
    );
    orbit_types::workflow::validate(&format!(
        "{}\n\n{}",
        titles[0],
        fx.forge_state("merge-message").unwrap_or_default()
    ))
    .unwrap_or_else(|violation| panic!("{case}: squash message {violation}"));
    assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
}

pub(super) fn has_all(text: &str, needles: &[&str], ctx: &str) {
    for needle in needles {
        assert!(text.contains(needle), "{ctx}: missing {needle:?} in {text}");
    }
}

pub(super) fn lacks_all(text: &str, needles: &[&str], ctx: &str) {
    for needle in needles {
        assert!(
            !text.contains(needle),
            "{ctx}: unexpected {needle:?} in {text}"
        );
    }
}

pub(super) fn status_is(host: &DeliveryHost, expected: TaskStatus, ctx: &str) {
    assert_eq!(host.status(TASK_ID), expected, "{ctx}");
}

pub(super) fn assert_released(host: &DeliveryHost, expected: &[&str], ctx: &str) {
    let ids: Vec<_> = host
        .releases()
        .into_iter()
        .map(|req| req.attempt_id)
        .collect();
    assert_eq!(ids, expected, "{ctx}");
}

pub(super) fn assert_pr_known_red(fx: &Fixture, tests: &[&str], case: &str) {
    let body = fx.forge_state("pr-body").unwrap();
    has!(body, case; "## Known-red validation");
    for test in tests {
        has!(body, case; &format!("`orbit-core::runtime {test}`"));
    }
}

pub(super) fn assert_no_merge_or_notes(host: &DeliveryHost, case: &str) {
    assert!(host.landings().is_empty(), "{case}");
    assert!(host.completion_notes().is_empty(), "{case}");
    status_is(host, TaskStatus::Review, case);
}

pub(super) fn assert_pr_open(fx: &Fixture) {
    assert_eq!(pr_head(fx).as_deref(), Some(BRANCH));
    assert_eq!(pr_base(fx).as_deref(), Some(BASE));
}

pub(super) fn assert_merge_recorded(
    fx: &Fixture,
    host: &DeliveryHost,
    merge: &Value,
    reviewed: bool,
    managed: bool,
    case: &str,
) -> String {
    let landed = fx.remote_tip(BASE);
    fields!(merge, case; "merged" => true, "landed_commit" => landed.as_str());
    fields!(merge, case; "managed_merge" => managed);
    assert_eq!(
        merge["delivery_evidence"]["head_sha"], fx.candidate,
        "{case}"
    );
    let landings = host.landings();
    if reviewed {
        assert_eq!(landings.len(), 1, "{case}");
        let land = &landings[0];
        assert_eq!(land.managed_merge, managed, "{case}");
        assert_eq!(
            land.landed_commit.as_deref(),
            Some(landed.as_str()),
            "{case}"
        );
        assert_eq!(land.reviewed_head_sha, fx.candidate, "{case}");
    } else {
        assert!(landings.is_empty(), "{case}: no review to land");
    }
    let notes = host.completion_notes();
    assert!(
        notes.len() == 1 && notes[0].contains(&landed),
        "{case}: {notes:?}"
    );
    status_is(host, TaskStatus::Done, case);
    landed
}

pub(super) fn assert_pull_ref_lag_settles(
    sandbox: &Path,
    meta_reads: usize,
    pull_reads: usize,
    script: impl FnOnce(&Fixture, &str) -> String,
) {
    let (fx, host, input, candidate) = fx_republished(sandbox);
    assert_eq!(fx.remote_tip(BRANCH), candidate, "branch ref is replaced");
    let metadata = scripted_heads(&fx.candidate, &candidate, meta_reads);
    let head_refs: Vec<_> = metadata.iter().map(String::as_str).collect();
    fx.script_heads(&head_refs, Some(&candidate));
    fx.write_forge("remote-heads", script(&fx, &candidate));
    let before = fx.status_reads();
    let completed = complete_ok(&host, &input);
    let merge = &completed["merge"];
    let waited = pull_reads * 5;
    fields!(merge, "pull-lag"; "stale_head_observations" => pull_reads, "waited_seconds" => waited);
    assert_eq!(fx.status_reads() - before, pull_reads + 2);
    assert_landed_exactly(&fx, &host, &candidate, "candidate");
}

pub(super) fn assert_failure_comment(msg: &str) {
    has!(msg, "failure-comment"; "orbit run show ", "--json");
    lacks!(msg, "failure-comment"; "\n", "```");
    let has_sha = msg
        .split(|chr: char| !chr.is_ascii_hexdigit())
        .any(|word| word.len() == 40);
    assert!(!has_sha, "{msg}");
}

pub(super) fn assert_create_failure(host: &DeliveryHost, error: &OrbitError, diagnostic: &str) {
    let expected =
        format!("execution failed: private automation VCS PR create failed: {diagnostic}");
    assert_eq!(error.to_string(), expected);
    let comments = host.comments(TASK_ID);
    assert_eq!(comments.len(), 1);
    assert_failure_comment(&comments[0].message);
    status_is(host, TaskStatus::InProgress, "create-failure");
}

pub(super) fn assert_lease_lost(
    fx: &Fixture,
    host: &DeliveryHost,
    pipeline: &str,
    started: TaskStatus,
) {
    let err = run_shipped_landing_push(fx, host, pipeline).unwrap_err();
    has!(err, pipeline; "push_lease_lost");
    lacks!(err, pipeline; "review_repair_after_merge");
    assert!(remote_ref(fx, &format!("refs/heads/orbit-evidence/{BRANCH}")).is_none());
    status_is(host, started, pipeline);
}

/// Shared by the two refresh-refusal tests: after one base-modification refusal, the fresh read in
/// each case must refuse without a second merge request, leaving the checkout, landings and task
/// untouched.
pub(super) fn assert_refresh_refuses(sandbox: &Path, cases: &[(&str, bool, &str, &str, &str)]) {
    for &(case, reviewed, outcome, checks, refusal) in cases {
        let (fx, host) = fx_open_review(sandbox);
        fx.script_checks(&["success", checks]);
        fx.script_merges(&[outcome]);
        let input = complete_in(&fx, reviewed);
        let err = complete_with_logical_clock(&host, &input)
            .unwrap_err()
            .to_string();
        has!(err, case; refusal);
        assert_eq!(fx.merge_requests().len(), 1, "{case}: no second mutation");
        assert_eq!(fx.status_reads(), 2, "{case}: one fresh read");
        assert_eq!(fx.head(), fx.candidate, "{case}: no local rewrite");
        assert_no_merge_or_notes(&host, case);
    }
}

pub(super) fn assert_commit_deferred(host: &DeliveryHost, record: &Value) {
    let sent = &host.scripted_input("test_stub_commit")["implementation"];
    assert_eq!(sent["deferred_sandbox_validation"], *record);
}

pub(super) fn assert_claim_env_notice(host: &DeliveryHost, input: &Value, notice: &str) {
    let held = claim_err(host, input);
    assert!(env_failure(&held) && held.contains(notice), "{held}");
}

pub(super) fn assert_baseline_hold_recorded(host: &DeliveryHost, hold: &BaselineRedHold) -> String {
    let (event, note, _) = last_status_event(host);
    assert_eq!(event.as_deref(), Some(BASELINE_RED_HOLD_EVENT));
    assert_eq!(
        note.as_deref().and_then(BaselineRedHold::from_text),
        Some(hold.clone())
    );
    note.unwrap()
}

pub(super) fn assert_baseline_hold_lifts_on_clean_base(
    fx: &Fixture,
    host: &DeliveryHost,
    hold: &BaselineRedHold,
) {
    fx.commit_on_base("Makefile", "ci-lint:\n\t@echo lint-ok\n");
    assert!(matches!(
        baseline_hold_status(host, &fx.repo, hold),
        BaselineHoldStatus::Lifted(_)
    ));
}

/// Both validation routes retain the same candidate/base failure identities and
/// reproduction decision; the claimed route keeps them under its claim namespace.
pub(super) fn assert_known_red_refusal(
    host: &DeliveryHost,
    route: &str,
    case: &str,
    base: &[&str],
    candidate: Option<&[&str]>,
    held: bool,
) {
    let ctx = format!("{route}/{case}");
    let (log, baseline) = failed_validation_logs(host, route);
    let kind = if held { "baseline_red" } else { "candidate" };
    let cand_ids = json!(named_tests(candidate.unwrap_or(base)));
    fields!(log, &ctx; "failure_kind" => kind, "baseline_reproduces" => held);
    assert_eq!(log["failures"], cand_ids, "{ctx}");
    let base_ids: Vec<_> = named_tests(base)
        .into_iter()
        .chain(base.first().map(|test| format!("test {test}")))
        .collect();
    assert_eq!(baseline["failures"], json!(base_ids), "{ctx}");
    assert_eq!(log["baseline"]["log"], log_paths(route).1, "{ctx}");
}

pub(super) fn assert_claim_both_logs_and_empty_handoffs(host: &DeliveryHost) {
    let expected = [
        "validation/claim-landing/0.failed.json",
        "validation/claim-landing/0.baseline.json",
    ];
    assert_eq!(*locked(&host.claim_logs), expected);
    assert!(host.handoffs().is_empty());
}

pub(super) fn assert_base_chase_exhausted(err: &OrbitError, ctx: &str) {
    let exhausted = matches!(
        err,
        OrbitError::DeliveryRefused { refusal, .. }
            if refusal.error_code() == "base_chase_exhausted"
    );
    assert!(exhausted, "{ctx}: {err}");
}

pub(super) fn assert_handoff_outcome(
    host: &DeliveryHost,
    input: &Value,
    decision: &str,
    status: TaskStatus,
    ctx: &str,
) {
    assert_eq!(handoff_ok(host, input)["decision"], decision, "{ctx}");
    status_is(host, status, ctx);
}

/// The checkout file at `path` holds exactly `expected`.
pub(super) fn assert_file(fx: &Fixture, path: &str, expected: &str, ctx: &str) {
    let actual = fs::read_to_string(fx.repo.join(path)).unwrap();
    assert_eq!(actual, expected, "{ctx}: {path}");
}

/// The last task comment is a failure comment; returns it for further checks.
pub(super) fn assert_last_failure_comment(host: &DeliveryHost) -> String {
    let comment = last_comment(host);
    assert_failure_comment(&comment);
    comment
}

/// Exactly one task comment was recorded, and it is a failure comment; returns it.
pub(super) fn assert_one_failure_comment(host: &DeliveryHost, ctx: &str) -> String {
    let comments = host.comments(TASK_ID);
    assert_eq!(comments.len(), 1, "{ctx}: one failure comment");
    assert_failure_comment(&comments[0].message);
    comments[0].message.clone()
}
