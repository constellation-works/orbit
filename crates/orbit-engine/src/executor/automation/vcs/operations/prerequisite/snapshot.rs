use orbit_common::OrbitError;
use orbit_types::workflow::RequiredGate;
use serde_json::{Value, json};
use std::path::Path;

use super::support::{api, encoded, unreadable};
use crate::context::VcsEnvironment;
use crate::context::retry_wait::fixed_wait;
use crate::executor::automation::vcs::operations::completion_deadline::Deadline;
use crate::executor::automation::vcs::operations::input::{number, same, text};
use crate::executor::automation::vcs::operations::read_reset::SnapshotWaits;
use crate::executor::automation::vcs::operations::{input, read_cache, read_reset};

/// First wait between reads of unreadable-but-possibly-transient evidence.
const FIRST_RETRY_WAIT_MS: u64 = 5_000;

/// Poll interval a snapshot's retry wait grows to when the caller names none:
/// the completion wait's default.
const DEFAULT_POLL_INTERVAL_MS: u64 = 30_000;

enum SnapshotError {
    Permanent(OrbitError),
    Other(OrbitError),
}

impl From<OrbitError> for SnapshotError {
    fn from(error: OrbitError) -> Self {
        Self::Other(error)
    }
}

pub(in crate::executor::automation::vcs::operations) struct Snapshot {
    pub(in crate::executor::automation::vcs::operations) repository: String,
    pub(in crate::executor::automation::vcs::operations) repository_id: u64,
    pub(in crate::executor::automation::vcs::operations) pr: Value,
    pub(in crate::executor::automation::vcs::operations) required: Vec<RequiredGate>,
    pub(in crate::executor::automation::vcs::operations) policy: Value,
    pub(in crate::executor::automation::vcs::operations) checks: Value,
    check_history: Option<Value>,
    pub(in crate::executor::automation::vcs::operations) statuses: Value,
    pub(in crate::executor::automation::vcs::operations) runs: Value,
}

impl Snapshot {
    pub(in crate::executor::automation::vcs::operations) fn check_run_evidence(
        &self,
    ) -> Option<orbit_tools::github_cli::CheckRunEvidence<'_>> {
        orbit_tools::github_cli::CheckRunEvidence::from_responses(
            self.pr["head"]["sha"].as_str()?,
            self.check_history.as_ref()?,
            &self.runs,
        )
    }
}

/// The pull request and the head, branch and base a snapshot must still show.
pub(in crate::executor::automation::vcs::operations) struct PullRequestSelector<'a> {
    pub(in crate::executor::automation::vcs::operations) pr: &'a str,
    pub(in crate::executor::automation::vcs::operations) head: &'a str,
    pub(in crate::executor::automation::vcs::operations) branch: &'a str,
    pub(in crate::executor::automation::vcs::operations) base: &'a str,
}

fn permanent(reason: &str) -> SnapshotError {
    SnapshotError::Permanent(unreadable(reason))
}

fn snapshot_list<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, SnapshotError> {
    let list = value[key].as_array().ok_or_else(|| unreadable(key))?;
    if value["total_count"].as_u64() != Some(list.len() as u64) || list.len() > 100 {
        return Err(permanent(&format!("truncated {key}")));
    }
    Ok(list)
}

/// The caller's poll interval, in milliseconds: the optional
/// `poll_interval_seconds` input within the completion wait's bounds
/// (5 s to 10 min), else its 30 s default.
pub(in crate::executor::automation::vcs::operations) fn poll_interval_ms(input: &Value) -> u64 {
    input
        .get("poll_interval_seconds")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_POLL_INTERVAL_MS, |seconds| {
            seconds.clamp(5, 600) * 1_000
        })
}

/// Read the current-gates evidence once it is readable. An unreadable cause
/// that cannot change returns at once; a transient one is read again after a
/// wait that starts at 5 s and doubles up to `poll_interval_ms`, until the
/// deadline ends the wait with the last unreadable cause.
pub(in crate::executor::automation::vcs::operations) fn snapshot(
    process_env: &dyn VcsEnvironment,
    deadline: Deadline,
    workspace: &Path,
    selector: PullRequestSelector<'_>,
    poll_interval_ms: u64,
    pass: &SnapshotWaits,
) -> Result<Snapshot, OrbitError> {
    let PullRequestSelector {
        pr,
        head,
        branch,
        base,
    } = selector;
    if pr.is_empty()
        || !pr.bytes().all(|byte| byte.is_ascii_digit())
        || !input::valid_expected_remote_sha(Some(head))
    {
        return Err(unreadable("PR/head selector"));
    }
    let mut previous_unreadable = None;
    let mut throttle_waits = 0;
    let wait_cap = poll_interval_ms.max(1);
    let mut next_wait = FIRST_RETRY_WAIT_MS.min(wait_cap);
    loop {
        let (error, permanent) = match snapshot_once_classified(
            process_env,
            deadline,
            workspace,
            pr,
            head,
            branch,
            base,
        ) {
            Ok(snapshot) => return Ok(snapshot),
            Err(SnapshotError::Other(error)) => (error, false),
            Err(SnapshotError::Permanent(error)) => (error, true),
        };
        // [ORB-25864] A rate-limited read waits for the provider's reset
        // within the deadline and reads the whole snapshot again.
        if read_reset::wait_for_reset(
            process_env,
            deadline,
            workspace,
            &error,
            &mut throttle_waits,
        ) {
            continue;
        }
        // The snapshot's waits are spent: the enclosing pass must not read
        // the snapshot again over the same throttle.
        if read_reset::is_rate_limited(&error) {
            pass.mark_spent();
        }
        // An in-flight retry can itself run out of time. Keep the last
        // unavailable snapshot's cause when that happens as well.
        if deadline.remaining().is_err() {
            return Err(previous_unreadable.unwrap_or(error));
        }
        // Only this adapter's unavailable-evidence errors are retried here.
        // Transport/authentication failures retain their provider class and
        // existing recovery policy. Never act on a partial snapshot.
        if !matches!(&error, OrbitError::WorkflowEvidenceUnavailable(_)) {
            return Err(error);
        }
        if permanent {
            return Err(error);
        }
        // Unreadable evidence may come from a stale repository identity.
        read_cache::forget_repository_identity(workspace);
        // The wait is bounded by the deadline itself, not by one read's cap.
        let Ok(remaining) = deadline.remaining_uncapped() else {
            return Err(error);
        };
        fixed_wait(std::time::Duration::from_millis(remaining.min(next_wait)));
        next_wait = next_wait.saturating_mul(2).min(wait_cap);
        // Keep the original unreadable-evidence diagnostic at exhaustion,
        // rather than replacing it with a generic deadline error.
        if deadline.remaining().is_err() {
            return Err(error);
        }
        previous_unreadable = Some(error);
    }
}

pub(in crate::executor::automation::vcs::operations) fn snapshot_once(
    process_env: &dyn VcsEnvironment,
    deadline: Deadline,
    workspace: &Path,
    pr: &str,
    head: &str,
    branch: &str,
    base: &str,
) -> Result<Snapshot, OrbitError> {
    snapshot_once_classified(process_env, deadline, workspace, pr, head, branch, base).map_err(
        |error| match error {
            SnapshotError::Permanent(error) | SnapshotError::Other(error) => error,
        },
    )
}

fn snapshot_once_classified(
    process_env: &dyn VcsEnvironment,
    deadline: Deadline,
    workspace: &Path,
    pr: &str,
    head: &str,
    branch: &str,
    base: &str,
) -> Result<Snapshot, SnapshotError> {
    let repo = read_cache::repository_identity(process_env, deadline, workspace)?;
    let repository = text(&repo, "full_name", unreadable)?.to_string();
    let repository_id = number(&repo, "id", unreadable)?;
    let pull = api(
        process_env,
        deadline,
        workspace,
        &format!("repos/{{owner}}/{{repo}}/pulls/{pr}"),
    )?;
    same(
        &pull["number"],
        &json!(pr.parse::<u64>().map_err(|_| permanent("PR number"))?),
        "PR",
        unreadable,
    )?;
    same(&pull["state"], &json!("open"), "PR state", unreadable)?;
    same(&pull["merged"], &json!(false), "merged PR", unreadable)?;
    for side in ["head", "base"] {
        same(
            &pull[side]["repo"]["id"],
            &json!(repository_id),
            "repository",
            unreadable,
        )?;
        same(
            &pull[side]["repo"]["full_name"],
            &json!(repository),
            "repository name",
            unreadable,
        )?;
    }
    same(&pull["head"]["sha"], &json!(head), "head", unreadable)?;
    same(&pull["head"]["ref"], &json!(branch), "branch", unreadable)?;
    same(&pull["base"]["ref"], &json!(base), "base", unreadable)?;
    // GraphQL supplies the effective classic rule for this exact base. The
    // active branch-rules endpoint adds organization/repository rulesets.
    let query = "query($pr:Int!,$owner:String!,$repo:String!){repository(owner:$owner,name:$repo){pullRequest(number:$pr){headRefOid baseRefName reviewDecision baseRef{branchProtectionRule{id requiredStatusChecks{context app{databaseId slug}}}}}}}";
    let response = deadline.execute(
        process_env,
        "gh",
        vec![
            "api".into(),
            "graphql".into(),
            "-F".into(),
            "owner={owner}".into(),
            "-F".into(),
            "repo={repo}".into(),
            "-F".into(),
            format!("pr={pr}"),
            "-f".into(),
            format!("query={query}"),
        ],
        workspace,
        "effective classic policy",
    )?;
    let classic: Value =
        serde_json::from_str(&response.stdout).map_err(|_| unreadable("classic policy JSON"))?;
    if classic.get("errors").is_some() {
        return Err(unreadable("classic policy errors").into());
    }
    let policy_pr = &classic["data"]["repository"]["pullRequest"];
    same(
        &policy_pr["headRefOid"],
        &json!(head),
        "policy head",
        unreadable,
    )?;
    same(
        &policy_pr["baseRefName"],
        &json!(base),
        "policy base",
        unreadable,
    )?;
    if !policy_pr["baseRef"].is_object()
        || policy_pr["baseRef"].get("branchProtectionRule").is_none()
    {
        return Err(permanent("classic branch rule"));
    }
    match policy_pr.get("reviewDecision") {
        Some(Value::Null) => {}
        Some(Value::String(decision)) if decision == "APPROVED" => {}
        _ => return Err(permanent("required or unreadable review decision")),
    }
    let mut required = Vec::new();
    let rule = &policy_pr["baseRef"]["branchProtectionRule"];
    if !rule.is_null() {
        for check in rule["requiredStatusChecks"]
            .as_array()
            .ok_or_else(|| permanent("classic required contexts"))?
        {
            let app = check
                .get("app")
                .ok_or_else(|| permanent("classic integration identity"))?;
            required.push(RequiredGate {
                context: text(check, "context", unreadable)?.into(),
                app_id: if app.is_null() {
                    None
                } else {
                    Some(number(app, "databaseId", unreadable)?)
                },
            });
        }
    }
    let rules = api(
        process_env,
        deadline,
        workspace,
        &format!(
            "repos/{{owner}}/{{repo}}/rules/branches/{}?per_page=100",
            encoded(base)
        ),
    )?;
    let rules_list = rules
        .as_array()
        .filter(|rules| rules.len() < 100)
        .ok_or_else(|| permanent("truncated effective rules"))?;
    for rule in rules_list {
        let kind = text(rule, "type", unreadable)?;
        if !matches!(
            kind,
            "required_status_checks"
                | "non_fast_forward"
                | "deletion"
                | "required_linear_history"
                | "pull_request"
        ) {
            return Err(permanent(
                "an additional administrative rule may block completion",
            ));
        }
        if kind == "required_status_checks" {
            number(rule, "ruleset_id", unreadable).map_err(SnapshotError::Permanent)?;
            text(rule, "ruleset_source", unreadable).map_err(SnapshotError::Permanent)?;
            text(rule, "ruleset_source_type", unreadable).map_err(SnapshotError::Permanent)?;
            for check in rule["parameters"]["required_status_checks"]
                .as_array()
                .ok_or_else(|| permanent("effective required checks"))?
            {
                let app_id = match check.get("integration_id") {
                    None => None,
                    Some(integration)
                        if integration.is_null() || integration.as_i64() == Some(-1) =>
                    {
                        None
                    }
                    Some(integration) => Some(
                        integration
                            .as_u64()
                            .filter(|n| *n > 0)
                            .ok_or_else(|| permanent("required integration"))?,
                    ),
                };
                let gate = RequiredGate {
                    context: text(check, "context", unreadable)?.into(),
                    app_id,
                };
                if !required.contains(&gate) {
                    required.push(gate);
                }
            }
        }
    }
    // A successfully read empty policy is valid for current-gate observation.
    // Recovery callers must still prove an actual missing workflow context.
    let checks = api(
        process_env,
        deadline,
        workspace,
        &format!("repos/{{owner}}/{{repo}}/commits/{head}/check-runs?per_page=100&filter=latest"),
    )?;
    let check_rows = snapshot_list(&checks, "check_runs")?;
    for check in check_rows {
        same(&check["head_sha"], &json!(head), "check head", unreadable)?;
        number(check, "id", unreadable)?;
        text(check, "name", unreadable)?;
        number(&check["app"], "id", unreadable)?;
    }
    // Combined status pins the latest legacy contexts to this repository and
    // commit. A context has no app identity and cannot satisfy an app-bound gate.
    let statuses = api(
        process_env,
        deadline,
        workspace,
        &format!("repos/{{owner}}/{{repo}}/commits/{head}/status?per_page=100"),
    )?;
    same(&statuses["sha"], &json!(head), "status head", unreadable)?;
    same(
        &statuses["repository"]["id"],
        &json!(repository_id),
        "status repository",
        unreadable,
    )?;
    same(
        &statuses["repository"]["full_name"],
        &json!(repository),
        "status repository name",
        unreadable,
    )?;
    for status in snapshot_list(&statuses, "statuses")? {
        number(status, "id", unreadable)?;
        text(status, "context", unreadable)?;
        text(status, "state", unreadable)?;
        same(
            &status["url"],
            &json!(format!(
                "{}/statuses/{head}",
                text(&repo, "url", unreadable)?
            )),
            "status context repository/head",
            unreadable,
        )?;
    }
    let runs = api(
        process_env,
        deadline,
        workspace,
        &format!("repos/{{owner}}/{{repo}}/actions/runs?head_sha={head}&per_page=100"),
    )?;
    snapshot_list(&runs, "workflow_runs")?;
    // The ordinary snapshot already has the workflow runs. A skipped required
    // check alone needs the complete check history to establish which run wins.
    let check_history = check_rows
        .iter()
        .any(|check| {
            check["status"] == "completed"
                && matches!(check["conclusion"].as_str(), Some("skipped" | "neutral"))
                && required
                    .iter()
                    .any(|gate| super::workflow::gate_check_matches(gate, check))
        })
        .then_some(head)
        .and_then(orbit_tools::github_cli::exact_head_check_history)
        .and_then(|request| {
            let endpoint = request.args.get(1)?;
            api(process_env, deadline, workspace, endpoint).ok()
        });
    Ok(Snapshot {
        repository,
        repository_id,
        pr: pull,
        required,
        policy: json!({"classic":classic,"effective_rules":rules}),
        checks,
        check_history,
        statuses,
        runs,
    })
}

pub(in crate::executor::automation::vcs::operations) fn checked_run(
    process_env: &dyn VcsEnvironment,
    deadline: Deadline,
    workspace: &Path,
    snapshot: &Snapshot,
    run: &Value,
) -> Result<Value, OrbitError> {
    // Snapshot has already pinned these fields to the requested completion.
    let head = text(&snapshot.pr["head"], "sha", unreadable)?;
    let branch = text(&snapshot.pr["head"], "ref", unreadable)?;
    let base = text(&snapshot.pr["base"], "ref", unreadable)?;
    let run_id = number(run, "id", unreadable)?;
    let current = api(
        process_env,
        deadline,
        workspace,
        &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}"),
    )?;
    same(
        &current["run_attempt"],
        &run["run_attempt"],
        "latest attempt",
        unreadable,
    )?;
    same(
        &current["workflow_id"],
        &run["workflow_id"],
        "workflow",
        unreadable,
    )?;
    same(&current["id"], &json!(run_id), "run", unreadable)?;
    same(
        &current["repository"]["id"],
        &json!(snapshot.repository_id),
        "run repository",
        unreadable,
    )?;
    same(
        &current["head_repository"]["id"],
        &json!(snapshot.repository_id),
        "run head repository",
        unreadable,
    )?;
    same(&current["head_sha"], &json!(head), "run head", unreadable)?;
    same(
        &current["head_branch"],
        &json!(branch),
        "run branch",
        unreadable,
    )?;
    same(
        &current["event"],
        &json!("pull_request"),
        "workflow event",
        unreadable,
    )?;
    let pulls = current["pull_requests"]
        .as_array()
        .filter(|pulls| pulls.len() == 1)
        .ok_or_else(|| unreadable("run PR linkage"))?;
    same(
        &pulls[0]["number"],
        &snapshot.pr["number"],
        "run PR",
        unreadable,
    )?;
    same(
        &pulls[0]["head"]["sha"],
        &json!(head),
        "run PR head",
        unreadable,
    )?;
    same(
        &pulls[0]["base"]["ref"],
        &json!(base),
        "run PR base",
        unreadable,
    )?;
    same(
        &pulls[0]["base"]["repo"]["id"],
        &json!(snapshot.repository_id),
        "run PR repository",
        unreadable,
    )?;
    number(&current, "run_attempt", unreadable)?;
    number(&current, "check_suite_id", unreadable)?;
    number(&current["actor"], "id", unreadable)?;
    same(
        &current["actor"],
        &run["actor"],
        "original actor",
        unreadable,
    )?;
    Ok(current)
}
