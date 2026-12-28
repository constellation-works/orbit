//! Classification of repository-wide runs into current, stale, in-flight and
//! deferred evidence.

use orbit_types::workflow::{
    CiEvidenceField, CiEvidenceId, CiFailedJob, CiFailureRow, CiRunSummary, CiSupersedingRun,
};
use serde_json::Value;

use super::refs::{CandidateProbeResults, RefKind, ScannedRef};
use super::run_event::is_branch_event;
use super::unsuccessful_conclusion;

/// Where each run lands once it has been classified.
#[derive(Default)]
pub(super) struct RunPartition {
    pub(super) latest: Vec<CiFailureRow>,
    pub(super) skipped: Vec<CiFailureRow>,
    pub(super) current: Vec<CiFailureRow>,
    pub(super) stale: Vec<CiFailureRow>,
    pub(super) in_flight: Vec<CiFailureRow>,
    pub(super) mixed_candidates: Vec<CiFailureRow>,
    pub(super) deferred: Vec<CiFailureRow>,
    /// Cancelled current runs keyed by run id, mapped to the newest run of the
    /// same workflow on the same branch. GitHub concurrency cancels a run in
    /// favour of exactly such a successor, so once expansion shows the
    /// cancellation has no failed step it is superseded rather than evidence.
    pub(super) cancelled_successors: std::collections::BTreeMap<u64, Value>,
    /// Current runs keyed by run id, mapped to every newer branch-event run of
    /// the same workflow on the same branch that is still queued or in progress
    /// at a different commit, newest first. Whether one of them is at a
    /// descendant commit needs Git, so collection decides the deferral.
    pub(super) in_flight_successors: std::collections::BTreeMap<u64, Vec<Value>>,
    /// For each run in `in_flight_successors`, the next older completed run
    /// of the same workflow on the same branch: the run a held failure has
    /// to have reproduced on to be filed without waiting.
    pub(super) previous_completed: std::collections::BTreeMap<u64, Value>,
}

/// Which runs of one workflow and head branch may supersede each other.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RunLane {
    /// A branch-event run on a landing branch: evidence about a landed commit.
    Landing,
    /// Any other event whose head branch merely shares a landing branch's name.
    LandingNamesake,
    /// Every run of a branch that is not a landing branch, whatever its event.
    Other,
}

/// Classify repository-wide runs by relevant workflow/ref identity.
///
/// `latest_runs` still records the newest run of each workflow for audit.
/// GitHub-managed dynamic Dependabot updates are audited as skipped before
/// they can suppress repository runs or enter any failure partition.
/// Current failures are the newest unsuccessful completed run per
/// `(workflow, head_branch)` that a *relevant* newer success has not
/// suppressed. On a landing branch only branch-event runs share that identity:
/// a pull request opened from a branch of the same name (a fork's, or the
/// landing branch itself) is classified apart, as a non-landing failure.
/// A queued or in-progress successor is listed in `in_flight` and, when it is
/// the newest run of that identity, also becomes a mixed-state candidate so
/// already-failed jobs can be observed. Landing-branch
/// (integration/release) failures are only suppressed by a newer completed
/// non-unsuccessful run of the same workflow on the same ref. Non-landing
/// failures may also be suppressed by a landing-branch success of that
/// workflow, so an abandoned Dependabot run does not revive after the
/// integration head has gone green. Red runs on a branch origin no longer has,
/// or whose pull request was closed at the branch's current head, are stale.
pub(super) fn partition_runs(
    refs: &[ScannedRef],
    runs: &[Value],
    probes: &CandidateProbeResults,
    out: &mut RunPartition,
) {
    let CandidateProbeResults {
        retired,
        closed,
        unverified,
    } = probes;
    let landing_branches = landing_branch_names(refs);
    let mut workflows = std::collections::BTreeMap::<String, Vec<&Value>>::new();
    for run in runs {
        let workflow = run
            .get("workflow")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        workflows.entry(workflow).or_default().push(run);
    }

    for workflow_runs in workflows.values_mut() {
        workflow_runs.sort_by_key(|run| std::cmp::Reverse(run_order(run)));
        let Some(latest) = workflow_runs.first().copied() else {
            continue;
        };
        out.latest
            .push(run_summary(ref_for_run(refs, latest), latest));

        workflow_runs.retain(|run| {
            if !is_dependabot_update(run) {
                return true;
            }
            let mut entry = run_summary(ref_for_run(refs, run), run);
            entry.reason = Some("github_managed_dependabot_update".into());
            entry.evidence = Some(
                "GitHub-managed dependency update job, not repository CI; security alerts \
                 are handled by the Dependabot alert sweep"
                    .into(),
            );
            out.skipped.push(entry);
            false
        });

        let landing_success = workflow_runs.iter().copied().find(|run| {
            run_is_completed(run)
                && !run_is_unsuccessful(run)
                && run_lane(&landing_branches, run) == RunLane::Landing
        });

        let mut by_ref = std::collections::BTreeMap::<(&str, RunLane), Vec<&Value>>::new();
        for run in workflow_runs.iter().copied() {
            by_ref
                .entry((run_branch(run), run_lane(&landing_branches, run)))
                .or_default()
                .push(run);
        }

        for ((_, lane), ref_runs) in &mut by_ref {
            ref_runs.sort_by_key(|run| std::cmp::Reverse(run_order(run)));
            let same_ref_success = ref_runs
                .iter()
                .copied()
                .find(|run| run_is_completed(run) && !run_is_unsuccessful(run));
            let suppressor = if *lane == RunLane::Landing {
                same_ref_success
            } else {
                same_ref_success
                    .into_iter()
                    .chain(landing_success)
                    .max_by_key(|run| run_order(run))
            };

            let mut seen_current = false;
            let mut seen_in_flight = false;
            for run in ref_runs.iter().copied() {
                if !run_is_completed(run) {
                    out.in_flight.push(run_summary(ref_for_run(refs, run), run));
                    if !seen_in_flight
                        && !unverified.contains_key(run_branch(run))
                        && !retired.contains(run_branch(run))
                        && !closed.contains_key(run_branch(run))
                        && suppressor.is_none_or(|success| run_order(run) > run_order(success))
                    {
                        out.mixed_candidates
                            .push(run_summary(ref_for_run(refs, run), run));
                    }
                    seen_in_flight = true;
                    continue;
                }
                if !run_is_unsuccessful(run) {
                    continue;
                }
                if retired.contains(run_branch(run)) {
                    out.stale.push(retired_ref_entry(refs, run));
                    continue;
                }
                if let Some(pull_request) = closed.get(run_branch(run)) {
                    out.stale
                        .push(closed_pull_request_entry(refs, run, pull_request));
                    continue;
                }
                if let Some(success) =
                    suppressor.filter(|success| run_order(success) > run_order(run))
                {
                    out.stale.push(stale_entry(refs, run, success));
                    continue;
                }
                if seen_current {
                    if let Some(newer) = ref_runs.iter().copied().find(|candidate| {
                        run_is_completed(candidate)
                            && run_is_unsuccessful(candidate)
                            && run_order(candidate) > run_order(run)
                    }) {
                        out.stale.push(stale_entry(refs, run, newer));
                    }
                    continue;
                }
                if unverified.contains_key(run_branch(run)) {
                    out.deferred.push(run_summary(ref_for_run(refs, run), run));
                    seen_current = true;
                    continue;
                }
                out.current.push(run_summary(ref_for_run(refs, run), run));
                let successors = in_flight_branch_successors(ref_runs, run);
                if let (Some(run_id), false) = (
                    run.get("run_id").and_then(Value::as_u64),
                    successors.is_empty(),
                ) {
                    out.in_flight_successors.insert(run_id, successors);
                    if let Some(previous) = ref_runs
                        .iter()
                        .copied()
                        .find(|older| run_is_completed(older) && run_order(older) < run_order(run))
                    {
                        out.previous_completed.insert(run_id, previous.clone());
                    }
                }
                // A cancelled run is still inspected, but job expansion has to
                // decide whether it is actionable. Claiming the current slot
                // here would hide an older real failure behind a zero-step
                // cancellation that has nothing to repair.
                if !run_is_cancelled(run) {
                    seen_current = true;
                } else if let (Some(run_id), Some(newer)) = (
                    run.get("run_id").and_then(Value::as_u64),
                    ref_runs
                        .first()
                        .copied()
                        .filter(|newer| run_order(newer) > run_order(run)),
                ) {
                    out.cancelled_successors.insert(run_id, newer.clone());
                }
            }
        }
    }
}

/// GitHub's updater does not build repository code. Match both event and
/// workflow so ordinary pull-request CI on Dependabot branches stays in scope.
pub(super) fn is_dependabot_update(run: &Value) -> bool {
    run.get("event").and_then(Value::as_str) == Some("dynamic")
        && run.get("workflow").and_then(Value::as_str) == Some("Dependabot Updates")
}

/// Newer branch-event runs (push, schedule or dispatch) of `run`'s workflow
/// and branch that have not completed and carry a different event commit,
/// newest first. `ref_runs` is already sorted newest first.
fn in_flight_branch_successors(ref_runs: &[&Value], run: &Value) -> Vec<Value> {
    let commit = run.get("reported_head_sha").and_then(Value::as_str);
    ref_runs
        .iter()
        .copied()
        .filter(|newer| {
            !run_is_completed(newer)
                && newer
                    .get("event")
                    .and_then(Value::as_str)
                    .is_some_and(is_branch_event)
                && run_order(newer) > run_order(run)
                && newer
                    .get("reported_head_sha")
                    .and_then(Value::as_str)
                    .is_some_and(|sha| Some(sha) != commit)
        })
        .cloned()
        .collect()
}

fn lane(
    landing_branches: &std::collections::BTreeSet<&str>,
    branch: &str,
    event: Option<&str>,
) -> RunLane {
    if !landing_branches.contains(branch) {
        RunLane::Other
    } else if event.is_some_and(is_branch_event) {
        RunLane::Landing
    } else {
        RunLane::LandingNamesake
    }
}

fn run_lane(landing_branches: &std::collections::BTreeSet<&str>, run: &Value) -> RunLane {
    lane(
        landing_branches,
        run_branch(run),
        run.get("event").and_then(Value::as_str),
    )
}

fn landing_branch_names(refs: &[ScannedRef]) -> std::collections::BTreeSet<&str> {
    refs.iter()
        .filter(|scanned| matches!(scanned.kind, RefKind::Integration | RefKind::Release))
        .map(|scanned| scanned.branch.as_str())
        .collect()
}

/// Positive landing evidence: a branch-event run (push, schedule or dispatch)
/// checks out its event commit on a landing ref, or an observed checkout equals
/// a landing tip (including PR/merge queue). Missing checkout evidence keeps
/// branch-event candidates here for ordinary deferral; it never makes an
/// unmerged PR a landing failure.
pub(super) fn is_landing_failure(refs: &[ScannedRef], failure: &CiFailureRow) -> bool {
    let run = &failure.run;
    let checkout = run
        .actual_checkout_shas
        .as_deref()
        .and_then(|shas| match shas {
            [sha] => Some(sha.as_str()),
            _ => None,
        });
    refs.iter()
        .filter(|scanned| matches!(scanned.kind, RefKind::Integration | RefKind::Release))
        .any(|scanned| {
            checkout.is_some_and(|sha| scanned.head_sha.as_deref() == Some(sha))
                || (run.head_branch.as_deref().unwrap_or_default() == scanned.branch
                    && run.event.as_deref().is_some_and(is_branch_event)
                    && checkout
                        .is_none_or(|sha| run.event_reported_head_sha.as_deref() == Some(sha)))
        })
}

pub(super) fn run_branch(run: &Value) -> &str {
    run.get("head_branch").and_then(Value::as_str).unwrap_or("")
}

pub(super) fn run_is_completed(run: &Value) -> bool {
    run.get("status").and_then(Value::as_str) == Some("completed")
}

pub(super) fn run_is_unsuccessful(run: &Value) -> bool {
    unsuccessful_conclusion(run.get("conclusion").and_then(Value::as_str))
}

pub(super) fn run_is_cancelled(run: &Value) -> bool {
    run.get("conclusion").and_then(Value::as_str) == Some("cancelled")
}

pub(super) fn is_actionable_current_failure(failure: &CiFailureRow) -> bool {
    if failure.run.status.as_deref() == Some("completed") {
        return unsuccessful_conclusion(failure.run.conclusion.as_deref());
    }
    failure
        .failed_jobs
        .as_ref()
        .is_some_and(|jobs| !jobs.is_empty())
}

/// A red run on a branch origin no longer has. Not superseded by a newer run —
/// there is simply no ref left for the failure to be current on.
fn retired_ref_entry(refs: &[ScannedRef], run: &Value) -> CiFailureRow {
    let mut entry = run_summary(ref_for_run(refs, run), run);
    entry.reason = Some("ref_no_longer_exists".into());
    entry.evidence = Some(format!(
        "branch '{}' has no head on origin: its pull request was merged or the branch was \
         deleted, so this run describes code that is either already landed — where the landing \
         branch's own runs are the current evidence — or abandoned",
        run_branch(run)
    ));
    entry
}

/// A red run on a branch whose pull request was closed or merged while the
/// branch still points at that pull request's head. Nobody is going to land
/// this code from this branch, so the failure has no ref left to repair.
fn closed_pull_request_entry(
    refs: &[ScannedRef],
    run: &Value,
    pull_request: &Value,
) -> CiFailureRow {
    let mut entry = run_summary(ref_for_run(refs, run), run);
    entry.reason = Some("pull_request_closed".into());
    entry.run.pr_number = pull_request["number"].as_u64().into();
    entry.run.pr_url = provider_text(&pull_request["url"]);
    entry.pr_state = provider_text(&pull_request["state"]);
    entry.evidence = Some(format!(
        "pull request #{} for branch '{}' is {} and the branch head is still the pull \
         request's head, so this run describes code that is not going to land from this branch",
        pull_request
            .get("number")
            .and_then(Value::as_u64)
            .map_or_else(|| "unknown".to_string(), |number| number.to_string()),
        run_branch(run),
        pull_request
            .get("state")
            .and_then(Value::as_str)
            .map_or_else(|| "closed".to_string(), str::to_lowercase),
    ));
    entry
}

/// After job expansion, a cancelled run that *does* have failed steps is the
/// current evidence for that workflow/ref. Older unresolved findings of the
/// same identity then become stale — the same rule partition already applies
/// to ordinary failures, which a zero-step cancellation is not allowed to
/// trigger on its own. A cancellation whose expansion failed or was skipped by
/// the investigation budget has no observed failed step either, so it stays
/// retryable beside the older failure instead of hiding it.
pub(super) fn supersede_older_when_cancelled_run_is_actionable(
    refs: &[ScannedRef],
    findings: Vec<CiFailureRow>,
    stale: &mut Vec<CiFailureRow>,
) -> Vec<CiFailureRow> {
    let landing_branches = landing_branch_names(refs);
    let mut newest_cancelled = std::collections::BTreeMap::new();
    for finding in &findings {
        if finding.run.conclusion.as_deref() != Some("cancelled")
            || !finding.failed_jobs.as_ref().is_some_and(|jobs| {
                jobs.iter()
                    .any(|job| !CiFailedJob::is_inconclusive_cancellation(job))
            })
        {
            continue;
        }
        let key = workflow_ref_key(&landing_branches, finding);
        let order = summary_order(&finding.run);
        if newest_cancelled
            .get(&key)
            .is_none_or(|(existing, _)| order > *existing)
        {
            newest_cancelled.insert(key, (order, superseding_summary(&finding.run)));
        }
    }

    let mut kept = Vec::new();
    let mut superseded_runs = std::collections::BTreeSet::new();
    for mut finding in findings {
        let key = workflow_ref_key(&landing_branches, &finding);
        let Some((order, newer)) = newest_cancelled.get(&key) else {
            kept.push(finding);
            continue;
        };
        if summary_order(&finding.run) < *order {
            let run_id = finding.run.run_id.as_u64().unwrap_or_default();
            if superseded_runs.insert((key, run_id)) {
                annotate_supersession(&mut finding, newer.clone());
                stale.push(finding);
            }
            continue;
        }
        kept.push(finding);
    }
    kept
}

/// A cancelled run with no failed step is superseded when it has a newer
/// run on the same workflow and ref.
pub(super) fn superseded_cancellation_entry(
    cancelled: &CiFailureRow,
    newer: &Value,
) -> CiFailureRow {
    let mut entry = cancelled.clone();
    annotate_supersession(&mut entry, superseding_run(newer));
    entry.reason = Some("cancelled_superseded_by_newer_workflow_run".into());
    entry.run.investigated = Some(true);
    entry
}

fn workflow_ref_key(
    landing_branches: &std::collections::BTreeSet<&str>,
    failure: &CiFailureRow,
) -> (String, String, RunLane) {
    let run = &failure.run;
    let branch = run.head_branch.as_deref().unwrap_or_default();
    (
        run.workflow.as_deref().unwrap_or_default().to_owned(),
        branch.to_owned(),
        lane(landing_branches, branch, run.event.as_deref()),
    )
}

fn annotate_supersession(entry: &mut CiFailureRow, newer: CiSupersedingRun) {
    entry.reason = Some("superseded_by_newer_workflow_run".into());
    entry.evidence = Some(format!(
        "newer relevant run {} at {} is {} with conclusion {}",
        newer
            .run_id
            .as_u64()
            .map_or_else(|| "unknown".to_string(), |id| id.to_string()),
        newer.created_at.as_deref().unwrap_or("an unknown time"),
        newer.status.as_deref().unwrap_or("in an unknown state"),
        newer.conclusion.as_deref().unwrap_or("not yet completed"),
    ));
    entry.superseded_by = Some(newer);
}

fn superseding_run(run: &Value) -> CiSupersedingRun {
    CiSupersedingRun {
        run_id: CiEvidenceId::from_provider(&run["run_id"]).into(),
        url: provider_text(&run["url"]),
        created_at: provider_text(&run["created_at"]),
        status: provider_text(&run["status"]),
        conclusion: provider_text(&run["conclusion"]),
        ..Default::default()
    }
}

fn superseding_summary(run: &CiRunSummary) -> CiSupersedingRun {
    CiSupersedingRun {
        run_id: run.run_id.clone(),
        url: run.url.clone(),
        created_at: run.created_at.clone(),
        status: run.status.clone(),
        conclusion: run.conclusion.clone(),
        ..Default::default()
    }
}

fn stale_entry(refs: &[ScannedRef], older: &Value, newer: &Value) -> CiFailureRow {
    let mut entry = run_summary(ref_for_run(refs, older), older);
    annotate_supersession(&mut entry, superseding_run(newer));
    entry
}

/// Sortable position of a run: creation time first, run id as the tiebreak.
pub(super) fn run_order(run: &Value) -> (String, u64) {
    (
        run.get("created_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        run.get("run_id").and_then(Value::as_u64).unwrap_or(0),
    )
}

fn ref_for_run<'a>(refs: &'a [ScannedRef], run: &Value) -> Option<&'a ScannedRef> {
    let branch = run.get("head_branch").and_then(Value::as_str)?;
    refs.iter().find(|scanned| scanned.branch == branch)
}

fn run_summary(scanned: Option<&ScannedRef>, run: &Value) -> CiFailureRow {
    CiFailureRow {
        run: CiRunSummary {
            run_id: CiEvidenceId::from_provider(&run["run_id"]).into(),
            workflow: provider_text(&run["workflow"]),
            title: provider_text(&run["title"]),
            status: provider_text(&run["status"]),
            conclusion: provider_text(&run["conclusion"]),
            event: provider_text(&run["event"]),
            url: provider_text(&run["url"]),
            created_at: provider_text(&run["created_at"]),
            updated_at: provider_text(&run["updated_at"]),
            head_branch: provider_text(&run["head_branch"]),
            ref_kind: Some(scanned.map_or("other", |head| head.kind.as_str()).into()),
            pr_number: scanned
                .and_then(|head| head.pr_number.as_ref())
                .and_then(Value::as_u64)
                .into(),
            pr_url: scanned
                .and_then(|head| head.pr_url.as_ref())
                .and_then(Value::as_str)
                .map(str::to_owned)
                .into(),
            event_reported_head_sha: provider_text(&run["reported_head_sha"]),
            current_ref_head_sha: scanned.and_then(|head| head.head_sha.clone()).into(),
            actual_checkout_shas: Some(Vec::new()),
            investigated: Some(false),
        },
        ..Default::default()
    }
}

pub(super) fn provider_text(value: &Value) -> CiEvidenceField<String> {
    value.as_str().map(str::to_owned).into()
}

fn summary_order(run: &CiRunSummary) -> (String, u64) {
    (
        run.created_at.as_deref().unwrap_or_default().to_owned(),
        run.run_id.as_u64().unwrap_or_default(),
    )
}

/// Integration first, then release, then pull requests, then other refs;
/// newest run first within each. Investigation budget therefore lands on the
/// heads that gate delivery before pull requests, and on verified pull
/// requests before any other branch. A run that only shares a landing branch's
/// name ranks with pull requests.
pub(super) fn sort_current_failures(failures: &mut [CiFailureRow]) {
    let rank = |value: &CiFailureRow| {
        let branch_event = value.run.event.as_deref().is_some_and(is_branch_event);
        match value.run.ref_kind.as_deref() {
            Some("integration") if branch_event => 0,
            Some("release") if branch_event => 1,
            Some("integration" | "release" | "pull_request") => 2,
            _ => 3,
        }
    };
    failures.sort_by(|left, right| {
        rank(left)
            .cmp(&rank(right))
            .then_with(|| summary_order(&right.run).cmp(&summary_order(&left.run)))
    });
}
