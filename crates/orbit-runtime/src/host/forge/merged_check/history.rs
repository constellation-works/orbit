//! Check-suite and workflow-run timeline verification for merged-PR pre-merge
//! check recovery across authenticated PR-close skips.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_engine::CheckState;
use orbit_types::workflow::RequiredGate;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{RollupEntry, lower_str, parse_timestamp, trimmed_str, upper_str};
use crate::host::forge::{
    BaseCiRun, MergedChecksProofGap, MergedPullRequest, PullRequestBlockers, task_forge_gh_request,
};

const MAX_WORKFLOW_RUN_PAGES: usize = 5;

const CLOSE_EVENT_MAX_DELAY_SECS: i64 = 300;

pub(super) struct RecoveryInput<'a> {
    pub(super) env: &'a orbit_common::EnvSnapshot,
    pub(super) repo_root: &'a Path,
    pub(super) merge: &'a MergedPullRequest,
    pub(super) pull: &'a Value,
    pub(super) configured: &'a [RequiredGate],
    pub(super) rollup_entries: &'a [RollupEntry],
}

#[derive(Debug, Clone)]
struct HistorySuite {
    database_id: Option<u64>,
    created_at: Option<DateTime<Utc>>,
    status: Option<String>,
    conclusion: Option<String>,
    app_id: Option<u64>,
    workflow_run_id: Option<u64>,
    workflow_id: Option<u64>,
    check_runs: Vec<HistoryCheckRun>,
}

#[derive(Debug, Clone)]
struct HistoryCheckRun {
    database_id: Option<u64>,
    name: String,
    status: Option<String>,
    conclusion: Option<String>,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
    is_required: bool,
}

#[derive(Debug, Clone)]
struct WorkflowRunPr {
    number: u64,
    head_sha: Option<String>,
    base_ref: Option<String>,
}

#[derive(Debug, Clone)]
struct WorkflowRunRecord {
    id: u64,
    /// The workflow's name, else its file.
    workflow: Option<String>,
    /// The run's head repository is the repository it ran in, so no fork's.
    own_repository: bool,
    workflow_id: Option<u64>,
    check_suite_id: Option<u64>,
    head_sha: String,
    head_branch: Option<String>,
    event: Option<String>,
    run_attempt: Option<u64>,
    status: Option<String>,
    conclusion: Option<String>,
    created_at: Option<DateTime<Utc>>,
    run_started_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
    pull_requests: Vec<WorkflowRunPr>,
}

#[derive(Debug, Clone)]
struct PreMergePass {
    app_id: Option<u64>,
    workflow_id: Option<u64>,
    workflow_run_id: Option<u64>,
}

enum WorkflowRunsRead {
    Complete(BTreeMap<u64, WorkflowRunRecord>),
    Incomplete(String),
}

enum GatePreMerge {
    Passed(PreMergePass),
    Absent(String),
    Incomplete(String),
}

struct CloseSkipContext<'a> {
    merge: &'a MergedPullRequest,
    close_deadline: DateTime<Utc>,
    workflow_runs: &'a BTreeMap<u64, WorkflowRunRecord>,
    inconclusive_names: &'a [String],
}

pub(super) fn recover_pre_merge_evidence(
    input: &RecoveryInput<'_>,
    blockers: &mut PullRequestBlockers,
) -> Result<(), OrbitError> {
    if input
        .rollup_entries
        .iter()
        .any(|entry| entry.name.is_none())
    {
        blockers.merged_proof_gap = Some(MergedChecksProofGap::IncompleteTimeline {
            inconclusive: blockers.inconclusive_required_checks.clone(),
            detail: "a required rollup check was missing its name".into(),
        });
        return Ok(());
    }
    let non_skipped: Vec<String> = input
        .rollup_entries
        .iter()
        .filter(|entry| {
            entry.state == Some(CheckState::Passed)
                && entry.owed_state != Some(CheckState::Passed)
                && (!entry.is_check_run || entry.conclusion.as_deref() != Some("SKIPPED"))
        })
        .filter_map(|entry| entry.name.clone())
        .collect();
    if !non_skipped.is_empty() {
        let mut names = non_skipped;
        names.sort();
        names.dedup();
        blockers.merged_proof_gap = Some(MergedChecksProofGap::AbsentPreMergeProof {
            missing_or_inconclusive: names.clone(),
            detail: format!(
                "required check(s) [{}] ended neutral or non-skipped rather than close-only skipped",
                names.join(", ")
            ),
        });
        return Ok(());
    }

    let Some(suites) = parse_check_suites(input.pull) else {
        blockers.merged_proof_gap = Some(MergedChecksProofGap::IncompleteTimeline {
            inconclusive: blockers.inconclusive_required_checks.clone(),
            detail: "commit check-suite history was missing, truncated, or unreadable".into(),
        });
        return Ok(());
    };

    let workflow_runs =
        match read_commit_workflow_runs(input.env, input.repo_root, &input.merge.head_sha)? {
            WorkflowRunsRead::Complete(runs) => runs,
            WorkflowRunsRead::Incomplete(detail) => {
                blockers.merged_proof_gap = Some(MergedChecksProofGap::IncompleteTimeline {
                    inconclusive: blockers.inconclusive_required_checks.clone(),
                    detail,
                });
                return Ok(());
            }
        };

    let gates = effective_gates(input.configured, input.rollup_entries);
    let mut pre_merge_passes: BTreeMap<(String, Option<u64>), PreMergePass> = BTreeMap::new();
    let mut absent_checks = Vec::new();
    let mut absent_reasons = Vec::new();
    let mut timeline_issues = Vec::new();

    for gate in &gates {
        match verify_gate_pre_merge(
            gate,
            input.merge,
            input.rollup_entries,
            &suites,
            &workflow_runs,
        ) {
            GatePreMerge::Passed(pass) => {
                pre_merge_passes.insert((gate.context.clone(), gate.app_id), pass);
            }
            GatePreMerge::Absent(reason) => {
                if !absent_checks.contains(&gate.context) {
                    absent_checks.push(gate.context.clone());
                }
                absent_reasons.push(reason);
            }
            GatePreMerge::Incomplete(reason) => {
                timeline_issues.push(reason);
            }
        }
    }

    let substantive_issues =
        find_substantive_post_merge_issues(input.merge, &suites, &workflow_runs);

    if !absent_checks.is_empty() {
        let mut detail = absent_reasons.join("; ");
        if !substantive_issues.is_empty() {
            detail.push_str(&format!(
                "; substantive post-merge activity also observed: {}",
                substantive_issues.join("; ")
            ));
        }
        blockers.merged_proof_gap = Some(MergedChecksProofGap::AbsentPreMergeProof {
            missing_or_inconclusive: absent_checks,
            detail,
        });
        return Ok(());
    }

    if !timeline_issues.is_empty() {
        blockers.merged_proof_gap = Some(MergedChecksProofGap::IncompleteTimeline {
            inconclusive: blockers.inconclusive_required_checks.clone(),
            detail: timeline_issues.join("; "),
        });
        return Ok(());
    }

    if !substantive_issues.is_empty() {
        blockers.merged_proof_gap = Some(MergedChecksProofGap::PostMergeNoiseUnproven {
            inconclusive: blockers.inconclusive_required_checks.clone(),
            detail: substantive_issues.join("; "),
        });
        return Ok(());
    }

    let ctx = CloseSkipContext {
        merge: input.merge,
        close_deadline: input.merge.merged_at + Duration::seconds(CLOSE_EVENT_MAX_DELAY_SECS),
        workflow_runs: &workflow_runs,
        inconclusive_names: &blockers.inconclusive_required_checks,
    };
    if let Err(gap) = verify_post_merge_close_skips(
        &ctx,
        &gates,
        input.rollup_entries,
        &suites,
        &pre_merge_passes,
    ) {
        blockers.merged_proof_gap = Some(gap);
        return Ok(());
    }

    blockers.inconclusive_required_checks.clear();
    blockers.merged_proof_gap = None;
    Ok(())
}

fn parse_check_suites(pull: &Value) -> Option<Vec<HistorySuite>> {
    let suites = pull.pointer("/commits/nodes/0/commit/checkSuites")?;
    if suites.pointer("/pageInfo/hasNextPage") != Some(&Value::Bool(false)) {
        return None;
    }
    let mut parsed = Vec::new();
    for suite in suites.get("nodes")?.as_array()? {
        let runs_conn = suite.get("checkRuns")?;
        if runs_conn.pointer("/pageInfo/hasNextPage") != Some(&Value::Bool(false)) {
            return None;
        }
        let mut check_runs = Vec::new();
        for run in runs_conn.get("nodes")?.as_array()? {
            let name = trimmed_str(run.get("name"))?.to_string();
            let is_required = run.get("isRequired")?.as_bool()?;
            check_runs.push(HistoryCheckRun {
                database_id: run.get("databaseId").and_then(Value::as_u64),
                name,
                status: upper_str(run.get("status")),
                conclusion: upper_str(run.get("conclusion")),
                started_at: parse_timestamp(run.get("startedAt")),
                completed_at: parse_timestamp(run.get("completedAt")),
                is_required,
            });
        }
        parsed.push(HistorySuite {
            database_id: suite.get("databaseId").and_then(Value::as_u64),
            created_at: parse_timestamp(suite.get("createdAt")),
            status: upper_str(suite.get("status")),
            conclusion: upper_str(suite.get("conclusion")),
            app_id: suite.pointer("/app/databaseId").and_then(Value::as_u64),
            workflow_run_id: suite
                .pointer("/workflowRun/databaseId")
                .and_then(Value::as_u64),
            workflow_id: suite
                .pointer("/workflowRun/workflow/databaseId")
                .and_then(Value::as_u64),
            check_runs,
        });
    }
    Some(parsed)
}

fn read_commit_workflow_runs(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    head_sha: &str,
) -> Result<WorkflowRunsRead, OrbitError> {
    let mut runs = BTreeMap::new();
    let mut expected_total: Option<u64> = None;
    let mut collected = 0u64;
    for page in 1..=MAX_WORKFLOW_RUN_PAGES {
        let request = orbit_tools::github_cli::commit_workflow_runs_api_request(head_sha, page)?;
        let stdout = task_forge_gh_request(env, request, repo_root, "gh api actions/runs")?;
        let payload = orbit_tools::github_cli::parse_gh_json(&stdout, "gh api actions/runs")?;
        let Some(total) = payload.get("total_count").and_then(Value::as_u64) else {
            return Ok(WorkflowRunsRead::Incomplete(
                "workflow run listing omitted total_count".into(),
            ));
        };
        if let Some(previous) = expected_total {
            if previous != total {
                return Ok(WorkflowRunsRead::Incomplete(
                    "workflow run listing total_count changed during pagination".into(),
                ));
            }
        } else {
            expected_total = Some(total);
        }
        let Some(entries) = payload.get("workflow_runs").and_then(Value::as_array) else {
            return Ok(WorkflowRunsRead::Incomplete(
                "workflow run listing omitted workflow_runs array".into(),
            ));
        };
        for entry in entries {
            let Some(record) = parse_workflow_run(entry) else {
                return Ok(WorkflowRunsRead::Incomplete(
                    "workflow run listing contained an entry missing id or head_sha".into(),
                ));
            };
            if record.head_sha != head_sha {
                return Ok(WorkflowRunsRead::Incomplete(format!(
                    "workflow run {} reported head {} instead of {}",
                    record.id, record.head_sha, head_sha
                )));
            }
            if runs.insert(record.id, record).is_some() {
                return Ok(WorkflowRunsRead::Incomplete(
                    "workflow run listing contained duplicate run IDs".into(),
                ));
            }
            collected += 1;
        }
        if collected >= total || entries.is_empty() {
            break;
        }
    }
    if expected_total.is_none_or(|total| collected != total) {
        return Ok(WorkflowRunsRead::Incomplete(
            "workflow run listing for the merged head was truncated".into(),
        ));
    }
    Ok(WorkflowRunsRead::Complete(runs))
}

/// The trusted base CI runs on `merge_commit`, which merged into
/// `landing_branch`, ordered by run ID. An incomplete listing is an error, so
/// a missing run never reads as one that did not happen.
pub(in crate::host::forge) fn read_base_ci_runs(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    merge_commit: &str,
    landing_branch: &str,
) -> Result<Vec<BaseCiRun>, OrbitError> {
    match read_commit_workflow_runs(env, repo_root, merge_commit)? {
        WorkflowRunsRead::Complete(runs) => Ok(runs
            .values()
            .filter_map(|run| base_ci_run(run, landing_branch))
            .collect()),
        WorkflowRunsRead::Incomplete(detail) => Err(OrbitError::Execution(detail)),
    }
}

/// `run` as a base CI run: the workspace's own repository, started by a push
/// to `landing_branch` or by hand. A pull request run is not one.
fn base_ci_run(run: &WorkflowRunRecord, landing_branch: &str) -> Option<BaseCiRun> {
    let event = run.event.as_deref()?;
    let trusted = run.own_repository
        && match event {
            "push" => run.head_branch.as_deref() == Some(landing_branch),
            "workflow_dispatch" => true,
            _ => false,
        };
    trusted.then(|| BaseCiRun {
        workflow: run
            .workflow
            .clone()
            .unwrap_or_else(|| "unnamed workflow".to_string()),
        run_id: run.id,
        attempt: run.run_attempt,
        event: event.to_string(),
        result: run
            .conclusion
            .clone()
            .or_else(|| run.status.clone())
            .unwrap_or_else(|| "unknown".to_string()),
    })
}

fn parse_workflow_run(entry: &Value) -> Option<WorkflowRunRecord> {
    let id = entry.get("id")?.as_u64()?;
    let head_sha = trimmed_str(entry.get("head_sha"))?.to_string();
    let pull_requests = match entry.get("pull_requests") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => {
            let mut parsed = Vec::with_capacity(list.len());
            for pr in list {
                parsed.push(WorkflowRunPr {
                    number: pr.get("number")?.as_u64()?,
                    head_sha: trimmed_str(pr.pointer("/head/sha")).map(str::to_string),
                    base_ref: trimmed_str(pr.pointer("/base/ref")).map(str::to_string),
                });
            }
            parsed
        }
        Some(_) => return None,
    };
    Some(WorkflowRunRecord {
        id,
        workflow: trimmed_str(entry.get("name"))
            .or_else(|| trimmed_str(entry.get("path")))
            .map(str::to_string),
        own_repository: trimmed_str(entry.pointer("/head_repository/full_name"))
            .is_some_and(|head| trimmed_str(entry.pointer("/repository/full_name")) == Some(head)),
        workflow_id: entry.get("workflow_id").and_then(Value::as_u64),
        check_suite_id: entry.get("check_suite_id").and_then(Value::as_u64),
        head_sha,
        head_branch: trimmed_str(entry.get("head_branch")).map(str::to_string),
        event: lower_str(entry.get("event")),
        run_attempt: entry.get("run_attempt").and_then(Value::as_u64),
        status: lower_str(entry.get("status")),
        conclusion: lower_str(entry.get("conclusion")),
        created_at: parse_timestamp(entry.get("created_at")),
        run_started_at: parse_timestamp(entry.get("run_started_at")),
        updated_at: parse_timestamp(entry.get("updated_at")),
        pull_requests,
    })
}

fn effective_gates(
    configured: &[RequiredGate],
    rollup_entries: &[RollupEntry],
) -> Vec<RequiredGate> {
    let mut gates = configured.to_vec();
    for entry in rollup_entries {
        let Some(name) = entry.name.as_deref() else {
            continue;
        };
        let already = gates.iter().any(|gate| {
            gate.context == name
                && gate
                    .app_id
                    .is_none_or(|app| entry.is_check_run && entry.app_id == Some(app))
        });
        if !already {
            gates.push(RequiredGate {
                context: name.to_string(),
                app_id: entry.is_check_run.then_some(entry.app_id).flatten(),
            });
        }
    }
    gates
}

fn verify_gate_pre_merge(
    gate: &RequiredGate,
    merge: &MergedPullRequest,
    rollup_entries: &[RollupEntry],
    suites: &[HistorySuite],
    workflow_runs: &BTreeMap<u64, WorkflowRunRecord>,
) -> GatePreMerge {
    let mut pre_merge_runs: Vec<(&HistorySuite, &HistoryCheckRun, DateTime<Utc>)> = Vec::new();
    let mut wrong_app_seen: BTreeSet<u64> = BTreeSet::new();
    let mut pending_seen = false;

    for suite in suites {
        for run in &suite.check_runs {
            if run.name != gate.context {
                continue;
            }
            if let Some(expected_app) = gate.app_id
                && suite.app_id != Some(expected_app)
            {
                if let Some(other) = suite.app_id {
                    wrong_app_seen.insert(other);
                }
                continue;
            }
            if run.status.as_deref() != Some("COMPLETED") {
                pending_seen = true;
                continue;
            }
            let (Some(started), Some(completed)) = (run.started_at, run.completed_at) else {
                return GatePreMerge::Incomplete(format!(
                    "check '{}' is missing startedAt or completedAt timestamps",
                    gate.context
                ));
            };
            // A run that completed after the merge is no pre-merge proof;
            // the close-skip check judges it, and GitHub stamps skipped
            // close-event jobs with completedAt before startedAt.
            if completed_after_merge(run, started, completed, merge.merged_at) {
                continue;
            }
            if completed < started {
                return GatePreMerge::Incomplete(format!(
                    "check '{}' has completedAt earlier than startedAt",
                    gate.context
                ));
            }
            pre_merge_runs.push((suite, run, completed));
        }
    }

    if pre_merge_runs.is_empty() {
        return absent_pre_merge_gate(gate, merge, rollup_entries, wrong_app_seen, pending_seen);
    }

    let Some(latest_at) = pre_merge_runs
        .iter()
        .map(|(_, _, completed)| *completed)
        .max()
    else {
        return GatePreMerge::Absent(format!(
            "check '{}' had no completed pre-merge run",
            gate.context
        ));
    };

    let latest: Vec<_> = pre_merge_runs
        .into_iter()
        .filter(|(_, _, completed)| *completed == latest_at)
        .collect();

    let mut valid_passes = Vec::new();
    let mut non_passes = Vec::new();
    for (suite, run, _) in latest {
        if run.conclusion.as_deref() == Some("SUCCESS") && run.is_required {
            valid_passes.push((suite, run));
        } else {
            let conclusion = run.conclusion.as_deref().unwrap_or("UNKNOWN").to_string();
            let detail = if !run.is_required {
                format!("{conclusion} (not required)")
            } else {
                conclusion
            };
            non_passes.push(detail);
        }
    }

    if !non_passes.is_empty() {
        if !valid_passes.is_empty() {
            return GatePreMerge::Incomplete(format!(
                "check '{}' has conflicting pre-merge conclusions at identical timestamp {}",
                gate.context,
                latest_at.to_rfc3339()
            ));
        }
        non_passes.sort();
        non_passes.dedup();
        return GatePreMerge::Absent(format!(
            "check '{}' concluded {} before merge (no passing pre-merge proof)",
            gate.context,
            non_passes.join(", ")
        ));
    }

    let (suite, _) = valid_passes[0];
    if let Some(run_id) = suite.workflow_run_id {
        let Some(wr) = workflow_runs.get(&run_id) else {
            return GatePreMerge::Incomplete(format!(
                "pre-merge workflow run {} for '{}' was missing from commit workflow runs",
                run_id, gate.context
            ));
        };
        if !workflow_run_matches_pr(wr, merge)
            || wr
                .head_branch
                .as_deref()
                .is_some_and(|branch| branch != merge.pull.head_branch)
        {
            return GatePreMerge::Absent(format!(
                "pre-merge workflow run {} for '{}' does not match pull request #{} on {}",
                run_id, gate.context, merge.pull.number, merge.base_branch
            ));
        }
    }

    GatePreMerge::Passed(PreMergePass {
        app_id: suite.app_id,
        workflow_id: suite.workflow_id,
        workflow_run_id: suite.workflow_run_id,
    })
}

fn absent_pre_merge_gate(
    gate: &RequiredGate,
    merge: &MergedPullRequest,
    rollup_entries: &[RollupEntry],
    wrong_app_seen: BTreeSet<u64>,
    pending_seen: bool,
) -> GatePreMerge {
    // A legacy StatusContext that explicitly passed before merge satisfies an
    // unpinned gate only when the rollup itself is not an inconclusive CheckRun.
    if gate.app_id.is_none()
        && let Some(status_ctx) = rollup_entries.iter().find(|entry| {
            !entry.is_check_run
                && entry.name.as_deref() == Some(gate.context.as_str())
                && entry.owed_state == Some(CheckState::Passed)
        })
    {
        return match status_ctx.created_at {
            Some(created) if created <= merge.merged_at => GatePreMerge::Passed(PreMergePass {
                app_id: None,
                workflow_id: None,
                workflow_run_id: None,
            }),
            Some(_) => GatePreMerge::Absent(format!(
                "status context '{}' was created after merge",
                gate.context
            )),
            None => GatePreMerge::Incomplete(format!(
                "status context '{}' is missing createdAt timestamp",
                gate.context
            )),
        };
    }
    if !wrong_app_seen.is_empty() {
        let apps = wrong_app_seen
            .into_iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return GatePreMerge::Absent(format!(
            "check '{}' expects app {}, but pre-merge runs came from app(s) [{}]",
            gate.context,
            gate.app_id.unwrap_or_default(),
            apps
        ));
    }
    if pending_seen {
        return GatePreMerge::Absent(format!(
            "check '{}' has an unfinished run and no completed pre-merge success",
            gate.context
        ));
    }
    GatePreMerge::Absent(format!(
        "check '{}' had no completed pre-merge run on {}",
        gate.context, merge.head_sha
    ))
}

fn find_substantive_post_merge_issues(
    merge: &MergedPullRequest,
    suites: &[HistorySuite],
    workflow_runs: &BTreeMap<u64, WorkflowRunRecord>,
) -> Vec<String> {
    let mut issues = Vec::new();

    for wr in workflow_runs.values() {
        let status = wr.status.as_deref().unwrap_or("unknown");
        let conclusion = wr.conclusion.as_deref();
        if status != "completed" {
            issues.push(format!(
                "workflow run {} ({}) is still {}",
                wr.id,
                wr.event.as_deref().unwrap_or("unknown"),
                status
            ));
            continue;
        }
        let active_after_merge = wr.updated_at.is_none_or(|ts| ts > merge.merged_at)
            || wr.created_at.is_some_and(|ts| ts >= merge.merged_at)
            || wr.run_started_at.is_some_and(|ts| ts >= merge.merged_at);
        if active_after_merge && is_substantive_non_success_conclusion(conclusion) {
            issues.push(format!(
                "workflow run {} ({}) concluded {} after merge",
                wr.id,
                wr.event.as_deref().unwrap_or("unknown"),
                conclusion.unwrap_or("unknown")
            ));
        }
        if active_after_merge && wr.run_attempt.is_some_and(|attempt| attempt > 1) {
            issues.push(format!(
                "workflow run {} was rerun (attempt {}) after merge",
                wr.id,
                wr.run_attempt.unwrap_or_default()
            ));
        }
    }

    for suite in suites {
        for run in &suite.check_runs {
            let status = run.status.as_deref().unwrap_or("UNKNOWN");
            if status != "COMPLETED"
                && (run.is_required || suite.created_at.is_some_and(|ts| ts >= merge.merged_at))
            {
                issues.push(format!("check '{}' is still {}", run.name, status));
                continue;
            }
            if run.completed_at.is_some_and(|ts| ts > merge.merged_at)
                && is_substantive_non_success_conclusion_upper(run.conclusion.as_deref())
            {
                let run_label = suite
                    .workflow_run_id
                    .map(|id| format!(" (workflow run {id})"))
                    .unwrap_or_default();
                issues.push(format!(
                    "check '{}'{} concluded {} after merge",
                    run.name,
                    run_label,
                    run.conclusion.as_deref().unwrap_or("UNKNOWN")
                ));
            }
        }
    }

    issues.sort();
    issues.dedup();
    issues
}

fn completed_after_merge(
    run: &HistoryCheckRun,
    started: DateTime<Utc>,
    completed: DateTime<Utc>,
    merged_at: DateTime<Utc>,
) -> bool {
    completed > merged_at
        || (completed == merged_at
            && started >= merged_at
            && run.conclusion.as_deref() == Some("SKIPPED"))
}

fn verify_post_merge_close_skips(
    ctx: &CloseSkipContext<'_>,
    gates: &[RequiredGate],
    rollup_entries: &[RollupEntry],
    suites: &[HistorySuite],
    pre_merge_passes: &BTreeMap<(String, Option<u64>), PreMergePass>,
) -> Result<(), MergedChecksProofGap> {
    // Every inconclusive rollup entry must resolve to a post-merge CheckRun in
    // checkSuites so stale or partial snapshots cannot slip through.
    for entry in rollup_entries.iter().filter(|entry| {
        entry.state == Some(CheckState::Passed) && entry.owed_state != Some(CheckState::Passed)
    }) {
        let Some(entry_name) = entry.name.as_deref() else {
            return Err(MergedChecksProofGap::IncompleteTimeline {
                inconclusive: ctx.inconclusive_names.to_vec(),
                detail: "an inconclusive rollup check was missing its name".into(),
            });
        };
        let matched = suites.iter().any(|suite| {
            entry
                .suite_id
                .is_none_or(|suite_id| suite.database_id == Some(suite_id))
                && suite.check_runs.iter().any(|run| {
                    run.name == entry_name
                        && entry
                            .check_run_id
                            .is_none_or(|run_id| run.database_id == Some(run_id))
                        && run.started_at.is_some_and(|ts| ts >= ctx.merge.merged_at)
                        && run.completed_at.is_some_and(|ts| ts >= ctx.merge.merged_at)
                })
        });
        if !matched {
            return Err(MergedChecksProofGap::IncompleteTimeline {
                inconclusive: ctx.inconclusive_names.to_vec(),
                detail: format!(
                    "inconclusive rollup check '{entry_name}' was not matched to a post-merge check run in checkSuites"
                ),
            });
        }
    }

    for gate in gates {
        let Some(pre_merge) = pre_merge_passes.get(&(gate.context.clone(), gate.app_id)) else {
            return Err(MergedChecksProofGap::AbsentPreMergeProof {
                missing_or_inconclusive: vec![gate.context.clone()],
                detail: format!("check '{}' lacked verified pre-merge proof", gate.context),
            });
        };

        for suite in suites {
            for run in &suite.check_runs {
                if run.name != gate.context {
                    continue;
                }
                let (Some(started), Some(completed)) = (run.started_at, run.completed_at) else {
                    return Err(MergedChecksProofGap::IncompleteTimeline {
                        inconclusive: ctx.inconclusive_names.to_vec(),
                        detail: format!(
                            "check '{}' has a run missing startedAt or completedAt",
                            gate.context
                        ),
                    });
                };
                if !completed_after_merge(run, started, completed, ctx.merge.merged_at) {
                    continue;
                }
                if started < ctx.merge.merged_at {
                    return Err(MergedChecksProofGap::PostMergeNoiseUnproven {
                        inconclusive: ctx.inconclusive_names.to_vec(),
                        detail: format!(
                            "check '{}' started before merge ({}) and completed after merge ({})",
                            gate.context,
                            started.to_rfc3339(),
                            completed.to_rfc3339()
                        ),
                    });
                }

                authenticate_close_only_suite(ctx, gate, pre_merge, suite, run)?;
            }
        }
    }

    Ok(())
}

fn authenticate_close_only_suite(
    ctx: &CloseSkipContext<'_>,
    gate: &RequiredGate,
    pre_merge: &PreMergePass,
    suite: &HistorySuite,
    run: &HistoryCheckRun,
) -> Result<(), MergedChecksProofGap> {
    let unproven = |detail: String| MergedChecksProofGap::PostMergeNoiseUnproven {
        inconclusive: ctx.inconclusive_names.to_vec(),
        detail,
    };
    let incomplete = |detail: String| MergedChecksProofGap::IncompleteTimeline {
        inconclusive: ctx.inconclusive_names.to_vec(),
        detail,
    };

    if run.status.as_deref() != Some("COMPLETED") || run.conclusion.as_deref() != Some("SKIPPED") {
        return Err(unproven(format!(
            "post-merge check '{}' concluded {} instead of close-only SKIPPED",
            gate.context,
            run.conclusion.as_deref().unwrap_or("UNKNOWN")
        )));
    }
    if suite.status.as_deref() != Some("COMPLETED")
        || suite.conclusion.as_deref() != Some("SKIPPED")
    {
        return Err(unproven(format!(
            "post-merge check suite for '{}' concluded {} instead of close-only SKIPPED",
            gate.context,
            suite.conclusion.as_deref().unwrap_or("UNKNOWN")
        )));
    }
    let Some(suite_id) = suite.database_id else {
        return Err(incomplete(format!(
            "post-merge check suite for '{}' omitted databaseId",
            gate.context
        )));
    };
    let Some(suite_created) = suite.created_at else {
        return Err(incomplete(format!(
            "post-merge check suite {suite_id} for '{}' omitted createdAt",
            gate.context
        )));
    };
    if suite_created < ctx.merge.merged_at || suite_created > ctx.close_deadline {
        return Err(unproven(format!(
            "post-merge check suite {suite_id} for '{}' was created at {}, \
             outside the PR-close window after {}",
            gate.context,
            suite_created.to_rfc3339(),
            ctx.merge.merged_at.to_rfc3339()
        )));
    }
    if suite.app_id.is_none() || suite.app_id != pre_merge.app_id {
        return Err(unproven(format!(
            "post-merge check suite {suite_id} for '{}' app {:?} does not match pre-merge app {:?}",
            gate.context, suite.app_id, pre_merge.app_id
        )));
    }
    if let Some(expected_app) = gate.app_id
        && suite.app_id != Some(expected_app)
    {
        return Err(unproven(format!(
            "post-merge check suite {suite_id} for '{}' app {:?} does not match policy app {expected_app}",
            gate.context, suite.app_id
        )));
    }
    for sibling in &suite.check_runs {
        let (Some(sib_start), Some(sib_done)) = (sibling.started_at, sibling.completed_at) else {
            return Err(incomplete(format!(
                "post-merge check '{}' in suite {suite_id} omitted timestamps",
                sibling.name
            )));
        };
        // A skipped job's timestamps may come in either order; both must
        // fall after the merge.
        if sibling.status.as_deref() != Some("COMPLETED")
            || sibling.conclusion.as_deref() != Some("SKIPPED")
            || sib_start.min(sib_done) < ctx.merge.merged_at
        {
            return Err(unproven(format!(
                "post-merge check suite {suite_id} contains non-close-skip job '{}' ({})",
                sibling.name,
                sibling.conclusion.as_deref().unwrap_or("UNKNOWN")
            )));
        }
    }

    let Some(workflow_run_id) = suite.workflow_run_id else {
        return Err(unproven(format!(
            "post-merge skip for '{}' has no workflowRun identity to prove PR closure",
            gate.context
        )));
    };
    if pre_merge.workflow_run_id == Some(workflow_run_id) {
        return Err(unproven(format!(
            "post-merge skip for '{}' reused pre-merge workflow run {workflow_run_id} (rerun)",
            gate.context
        )));
    }
    let Some(wr) = ctx.workflow_runs.get(&workflow_run_id) else {
        return Err(incomplete(format!(
            "post-merge workflow run {workflow_run_id} for '{}' was not present in commit workflow runs",
            gate.context
        )));
    };
    if wr.check_suite_id != Some(suite_id) {
        return Err(unproven(format!(
            "workflow run {workflow_run_id} check_suite_id {:?} does not match suite {suite_id}",
            wr.check_suite_id
        )));
    }
    if wr.head_branch.as_deref() != Some(ctx.merge.pull.head_branch.as_str()) {
        return Err(unproven(format!(
            "workflow run {workflow_run_id} branch {:?} does not match pull request head branch '{}'",
            wr.head_branch, ctx.merge.pull.head_branch
        )));
    }
    if !workflow_run_matches_pr(wr, ctx.merge) {
        return Err(unproven(format!(
            "workflow run {workflow_run_id} does not match pull request #{} into {}",
            ctx.merge.pull.number, ctx.merge.base_branch
        )));
    }
    if wr.event.as_deref() != Some("pull_request") {
        return Err(unproven(format!(
            "post-merge workflow run {workflow_run_id} event '{}' is not pull_request close bookkeeping",
            wr.event.as_deref().unwrap_or("unknown")
        )));
    }
    if wr.run_attempt != Some(1) {
        return Err(unproven(format!(
            "post-merge workflow run {workflow_run_id} has run_attempt {:?} \
             (expected first-attempt close run)",
            wr.run_attempt
        )));
    }
    if wr.status.as_deref() != Some("completed") || wr.conclusion.as_deref() != Some("skipped") {
        return Err(unproven(format!(
            "post-merge workflow run {workflow_run_id} status/conclusion {:?}/{:?} \
             is not completed/skipped",
            wr.status, wr.conclusion
        )));
    }
    let Some(wr_created) = wr.created_at else {
        return Err(incomplete(format!(
            "post-merge workflow run {workflow_run_id} omitted created_at"
        )));
    };
    if wr_created < ctx.merge.merged_at || wr_created > ctx.close_deadline {
        return Err(unproven(format!(
            "post-merge workflow run {workflow_run_id} created at {} is outside the PR-close window \
             after {}",
            wr_created.to_rfc3339(),
            ctx.merge.merged_at.to_rfc3339()
        )));
    }
    if let Some(expected_wf) = pre_merge.workflow_id
        && (suite.workflow_id != Some(expected_wf) || wr.workflow_id != Some(expected_wf))
    {
        return Err(unproven(format!(
            "post-merge workflow run {workflow_run_id} workflow {:?} does not match \
             pre-merge workflow {expected_wf}",
            wr.workflow_id
        )));
    }

    Ok(())
}

fn workflow_run_matches_pr(wr: &WorkflowRunRecord, merge: &MergedPullRequest) -> bool {
    if wr.pull_requests.is_empty() {
        return true;
    }
    wr.pull_requests.iter().any(|pr| {
        pr.number == merge.pull.number
            && pr
                .head_sha
                .as_deref()
                .is_none_or(|sha| sha == merge.head_sha)
            && pr
                .base_ref
                .as_deref()
                .is_none_or(|base| base == merge.base_branch)
    })
}

fn is_substantive_non_success_conclusion(conclusion: Option<&str>) -> bool {
    matches!(
        conclusion,
        Some(
            "failure"
                | "cancelled"
                | "timed_out"
                | "action_required"
                | "startup_failure"
                | "stale"
                | "neutral"
        )
    )
}

fn is_substantive_non_success_conclusion_upper(conclusion: Option<&str>) -> bool {
    matches!(
        conclusion,
        Some(
            "FAILURE"
                | "CANCELLED"
                | "TIMED_OUT"
                | "ACTION_REQUIRED"
                | "STARTUP_FAILURE"
                | "STALE"
                | "NEUTRAL"
        )
    )
}
