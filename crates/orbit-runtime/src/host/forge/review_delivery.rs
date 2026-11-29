use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use orbit_common::{Env, OrbitError};
use orbit_engine::{CheckState, classify_rollup_context};
use orbit_exec::ExecRequest;
use orbit_tools::{github_cli, github_quota};
use serde_json::Value;

use super::classic_required_contexts;

const FRESH_FOR: Duration = Duration::from_secs(20);

/// An authoritative observation of the task's delivery pull request.
#[derive(Debug, Clone)]
pub enum ReviewDelivery {
    Open(ReviewDeliveryHead),
    Closed,
}

/// Evidence tied to the current head of an open delivery pull request.
#[derive(Debug, Clone)]
pub struct ReviewDeliveryHead {
    pub head_sha: String,
    pub conflicting: bool,
    pub failed_required_checks: Vec<String>,
    pub pending_required_checks: bool,
    pub base_green: bool,
    pub observed_at: DateTime<Utc>,
    /// The latest ref update that published the observed head SHA.
    pub pushed_at: Option<DateTime<Utc>>,
    /// The later of the head ref's update and its last completed check.
    pub activity_at: Option<DateTime<Utc>>,
}

type CachedDeliveries = HashMap<(PathBuf, u64), (Instant, ReviewDelivery)>;

#[derive(Debug, Clone, Default)]
pub(super) struct ReviewDeliveryCache(Arc<Mutex<CachedDeliveries>>);

impl ReviewDeliveryCache {
    pub(super) fn read(
        &self,
        env: &Env,
        repo: &Path,
        number: u64,
        deadline: Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        let key = (repo.to_path_buf(), number);
        {
            let cache = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Some((at, delivery)) = cache.get(&key)
                && at.elapsed() < FRESH_FOR
            {
                return Ok(Some(delivery.clone()));
            }
        }
        let delivery = read_delivery(env, repo, number, deadline)?;
        let mut cache = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        cache.retain(|_, (at, _)| at.elapsed() < FRESH_FOR);
        cache.insert(key, (Instant::now(), delivery.clone()));
        Ok(Some(delivery))
    }
}

fn read_delivery(
    env: &Env,
    repo: &Path,
    number: u64,
    deadline: Instant,
) -> Result<ReviewDelivery, OrbitError> {
    let answer = query(
        env,
        repo,
        deadline,
        github_cli::review_delivery_request(number),
    )?;
    let unreadable = || {
        OrbitError::Execution(format!(
            "GitHub did not report the current head and complete check rollup for PR #{number}"
        ))
    };
    let pull = &answer["data"]["repository"]["pullRequest"];
    match pull["state"].as_str() {
        Some("CLOSED" | "MERGED") => return Ok(ReviewDelivery::Closed),
        Some("OPEN") => {}
        _ => return Err(unreadable()),
    }
    let head = pull["headRefOid"]
        .as_str()
        .filter(|sha| !sha.is_empty())
        .ok_or_else(unreadable)?;
    let commit = &pull["commits"]["nodes"][0]["commit"];
    if commit["oid"].as_str() != Some(head) {
        return Err(unreadable());
    }
    let checks = contexts(commit).ok_or_else(unreadable)?;
    let mut required = classic_required_contexts(pull)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let mut failed_required_checks = Vec::new();
    let mut pending_required_checks = false;
    for check in checks {
        if !check["isRequired"].as_bool().ok_or_else(unreadable)? {
            continue;
        }
        let name = check_name(check).ok_or_else(unreadable)?;
        required.insert(name.to_owned());
        match classify_rollup_context(check) {
            Some(CheckState::Failed) => failed_required_checks.push(name.to_owned()),
            Some(CheckState::Passed) => {}
            _ => pending_required_checks = true,
        }
    }
    failed_required_checks.sort_unstable();
    failed_required_checks.dedup();
    let conflicting = pull["mergeable"] == "CONFLICTING";
    let pushed_at = pull["headRepository"]["nameWithOwner"]
        .as_str()
        .zip(pull["headRefName"].as_str())
        .and_then(|(repository, branch)| {
            let request =
                github_cli::review_delivery_head_activity_request(repository, branch).ok()?;
            head_push_time(env, repo, request, branch, head, deadline)
        });
    let activity_at = if conflicting || !failed_required_checks.is_empty() {
        let settled = checks
            .iter()
            .try_fold(None::<DateTime<Utc>>, |latest, check| {
                let timestamp = if check["status"] == "COMPLETED"
                    || matches!(
                        classify_rollup_context(check),
                        Some(CheckState::Passed | CheckState::Failed)
                    ) {
                    Some(
                        check["completedAt"]
                            .as_str()
                            .or_else(|| check["createdAt"].as_str())?
                            .parse::<DateTime<Utc>>()
                            .ok()?,
                    )
                } else {
                    None
                };
                Some(latest.max(timestamp))
            });
        pushed_at
            .zip(settled)
            .map(|(push, check)| check.map_or(push, |at| at.max(push)))
    } else {
        None
    };
    let base_green = base_green(pull, required);
    Ok(ReviewDelivery::Open(ReviewDeliveryHead {
        head_sha: head.to_owned(),
        conflicting,
        failed_required_checks,
        pending_required_checks,
        base_green,
        observed_at: Utc::now(),
        pushed_at,
        activity_at,
    }))
}

fn contexts(commit: &Value) -> Option<&[Value]> {
    let rollup = commit.get("statusCheckRollup")?;
    if rollup.is_null() {
        return Some(&[]);
    }
    let contexts = &rollup["contexts"];
    if contexts["pageInfo"]["hasNextPage"].as_bool()? {
        return None;
    }
    Some(contexts["nodes"].as_array()?)
}

fn check_name(check: &Value) -> Option<&str> {
    check["name"].as_str().or_else(|| check["context"].as_str())
}

fn base_green(pull: &Value, mut required: BTreeSet<String>) -> bool {
    let Some(checks) = contexts(&pull["baseRef"]["target"]) else {
        return false;
    };
    for check in checks {
        if check["isRequired"] == true
            && let Some(name) = check_name(check)
        {
            required.insert(name.to_owned());
        }
    }
    if required.is_empty() {
        return !checks.is_empty()
            && checks
                .iter()
                .all(|check| classify_rollup_context(check) == Some(CheckState::Passed));
    }
    required.iter().all(|name| {
        let mut matching = checks
            .iter()
            .filter(|check| check_name(check) == Some(name));
        matching
            .next()
            .is_some_and(|check| classify_rollup_context(check) == Some(CheckState::Passed))
            && matching.all(|check| classify_rollup_context(check) == Some(CheckState::Passed))
    })
}

fn head_push_time(
    env: &Env,
    repo: &Path,
    request: ExecRequest,
    branch: &str,
    head: &str,
    deadline: Instant,
) -> Option<DateTime<Utc>> {
    let activity = query(env, repo, deadline, request).ok()?;
    let newest = &activity[0];
    // A push racing the rollup read invalidates its age, including a push
    // back to an older commit whose previous checks are already completed.
    if newest["after"].as_str() != Some(head) || newest["ref"] != format!("refs/heads/{branch}") {
        return None;
    }
    newest["timestamp"]
        .as_str()
        .or_else(|| newest["pushed_at"].as_str())?
        .parse()
        .ok()
}

fn query(
    env: &Env,
    repo: &Path,
    deadline: Instant,
    mut request: ExecRequest,
) -> Result<Value, OrbitError> {
    let timeout = deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u64;
    if timeout == 0 {
        return Err(OrbitError::Execution(
            "Review delivery read budget exhausted".into(),
        ));
    }
    request.timeout_ms = Some(timeout);
    request.current_dir = Some(repo.to_string_lossy().into_owned());
    let result = github_quota::run_gh_request(env, github_quota::GithubCaller::Agent, &request)?;
    github_cli::check_gh_read_result(&result, "GitHub review delivery read")?;
    github_cli::parse_gh_json(&result.stdout, "GitHub review delivery read")
}
