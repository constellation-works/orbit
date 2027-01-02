use chrono::{DateTime, Utc};
use orbit_common::{Env, OrbitError};
use orbit_engine::{CheckState, classify_owed_rollup_context, classify_rollup_context};
use orbit_exec::ExecRequest;
use orbit_tools::{github_cli, github_quota};
use orbit_types::workflow::RequiredGate;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::rollup::{check_name, contexts, head_rollup};
use super::{classic_required_gates, graphql_ruleset_required_gates, proves};

const FRESH_FOR: Duration = Duration::from_secs(20);

const MAX_CACHED_DELIVERIES: usize = 1024;

/// Base commits one history read covers.
const BASE_HISTORY_COMMITS: usize = 20;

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
    /// `None` when GitHub did not say whether this is a draft.
    pub is_draft: Option<bool>,
    /// `Some(false)` on a conflict with the base; `None` when GitHub has not
    /// computed mergeability or did not report it.
    pub mergeable: Option<bool>,
    pub failed_required_checks: Vec<String>,
    /// A required check has no result yet, including one classic branch
    /// protection or a ruleset names that the head has not reported. `None`
    /// when none is seen but GitHub did not say what the rulesets require.
    pub pending_required_checks: Option<bool>,
    /// A required check concluded skipped or neutral, which landing does not
    /// take as a pass.
    pub inconclusive_required_checks: bool,
    pub base_green: bool,
    pub observed_at: DateTime<Utc>,
    /// The latest ref update that published the observed head SHA.
    pub pushed_at: Option<DateTime<Utc>>,
    /// The later of the head ref's update and its last completed check.
    pub activity_at: Option<DateTime<Utc>>,
}

/// A stored observation: when it was stored (freshness and eviction), when its
/// provider read began (ordering among reads of one pull request) and the
/// observation itself.
#[derive(Debug, Clone)]
struct CachedDelivery {
    stored_at: Instant,
    read_started: Instant,
    delivery: ReviewDelivery,
}

type CachedDeliveries = HashMap<(PathBuf, u64), CachedDelivery>;

#[derive(Debug, Clone, Default)]
pub(super) struct ReviewDeliveryCache(Arc<Mutex<CachedDeliveries>>);

impl ReviewDeliveryCache {
    pub(super) fn shared() -> Self {
        static CACHE: OnceLock<ReviewDeliveryCache> = OnceLock::new();
        CACHE.get_or_init(Self::default).clone()
    }

    #[cfg(test)]
    pub(super) fn seed_stale(&self, repo: &Path, number: u64) {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(
                (repo.to_path_buf(), number),
                CachedDelivery {
                    stored_at: Instant::now() - FRESH_FOR - Duration::from_secs(1),
                    read_started: Instant::now(),
                    delivery: ReviewDelivery::Closed,
                },
            );
    }

    /// The stored observation for `(repo, number)`, including one past
    /// [`FRESH_FOR`]. Does not call the forge and does not drop the entry.
    pub(super) fn cached(&self, repo: &Path, number: u64) -> Option<ReviewDelivery> {
        let key = (repo.to_path_buf(), number);
        let cache = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        cache.get(&key).map(|cached| cached.delivery.clone())
    }

    pub(super) fn read(
        &self,
        env: &Env,
        repo: &Path,
        number: u64,
        deadline: Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        if let Some(fresh) = self.fresh(repo, number) {
            return Ok(Some(fresh));
        }
        let read_started = Instant::now();
        let delivery = read_delivery(env, repo, number, deadline)?;
        Ok(Some(self.store(repo, number, read_started, delivery)))
    }

    /// The stored observation for `(repo, number)` while it is younger than
    /// [`FRESH_FOR`].
    pub(super) fn fresh(&self, repo: &Path, number: u64) -> Option<ReviewDelivery> {
        let key = (repo.to_path_buf(), number);
        let cache = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        cache
            .get(&key)
            .filter(|cached| cached.stored_at.elapsed() < FRESH_FOR)
            .map(|cached| cached.delivery.clone())
    }

    /// Store `delivery`, read from a provider read that began at
    /// `read_started`, and return the observation the cache now holds.
    pub(super) fn store(
        &self,
        repo: &Path,
        number: u64,
        read_started: Instant,
        delivery: ReviewDelivery,
    ) -> ReviewDelivery {
        let key = (repo.to_path_buf(), number);
        let mut cache = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        // Runtimes in one process share this cache, so reads of one pull
        // request can finish out of order. A read that began before the stored
        // observation's read neither replaces it nor renews its freshness, and
        // answers with the newer observation instead.
        if let Some(newer) = cache
            .get(&key)
            .filter(|cached| cached.read_started > read_started)
        {
            return newer.delivery.clone();
        }
        if !cache.contains_key(&key)
            && cache.len() >= MAX_CACHED_DELIVERIES
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, cached)| cached.stored_at)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            key,
            CachedDelivery {
                stored_at: Instant::now(),
                read_started,
                delivery: delivery.clone(),
            },
        );
        delivery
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
        github_cli::review_delivery_request(number, "{owner}", "{repo}"),
        github_quota::GithubCaller::Agent,
    )?;
    let pull = &answer["data"]["repository"]["pullRequest"];
    let head_push = if pull["state"] == "OPEN" && head_rollup(pull).is_some() {
        pull["headRepository"]["nameWithOwner"]
            .as_str()
            .zip(pull["headRefName"].as_str())
            .and_then(|(repository, branch)| {
                let request =
                    github_cli::review_delivery_head_activity_request(repository, branch).ok()?;
                query(
                    env,
                    repo,
                    deadline,
                    request,
                    github_quota::GithubCaller::Agent,
                )
                .ok()
            })
            .map(|activity| activity[0].clone())
    } else {
        None
    };
    delivery_from_evidence(number, pull, head_push.as_ref())
}

/// Judge a `github.pr.delivery` answer: the pull request GitHub reported and
/// its head branch's latest push.
pub(super) fn delivery_from_answer(
    number: u64,
    answer: &Value,
) -> Result<ReviewDelivery, OrbitError> {
    let head_push = Some(&answer["head_push"]).filter(|push| !push.is_null());
    delivery_from_evidence(number, &answer["pull_request"], head_push)
}

/// The observation `pull` (GitHub's `pullRequest` node) and `head_push` (the
/// head branch's newest activity entry, when read) report.
fn delivery_from_evidence(
    number: u64,
    pull: &Value,
    head_push: Option<&Value>,
) -> Result<ReviewDelivery, OrbitError> {
    let unreadable = || {
        OrbitError::Execution(format!(
            "GitHub did not report the current head and complete check rollup for PR #{number}"
        ))
    };
    match pull["state"].as_str() {
        Some("CLOSED" | "MERGED") => return Ok(ReviewDelivery::Closed),
        Some("OPEN") => {}
        _ => return Err(unreadable()),
    }
    let rollup = head_rollup(pull).ok_or_else(unreadable)?;
    let (head, checks) = (rollup.head_sha, rollup.contexts);
    let classic = classic_required_gates(pull);
    let mut required = classic
        .iter()
        .map(|gate| gate.context.clone())
        .collect::<BTreeSet<_>>();
    let mut failed_required_checks = Vec::new();
    let unreported = |gate: &RequiredGate| !checks.iter().any(|check| proves(check, gate));
    // A classic required check the head has not reported from the required
    // source is still awaited.
    let mut awaited = classic.iter().any(unreported);
    let mut inconclusive_required_checks = false;
    for check in rollup.required_checks().ok_or_else(unreadable)? {
        let name = check.name.ok_or_else(unreadable)?;
        required.insert(name.to_owned());
        match check.state {
            Some(CheckState::Failed) => failed_required_checks.push(name.to_owned()),
            Some(CheckState::Passed) => {
                inconclusive_required_checks |= check.owed_state != Some(CheckState::Passed);
            }
            _ => awaited = true,
        }
    }
    // A check only a ruleset requires has no context on the head until it
    // reports. These names stay out of `base_green`, which judges the checks
    // the rollups report.
    let pending_required_checks = if awaited {
        Some(true)
    } else {
        graphql_ruleset_required_gates(pull).map(|gates| gates.iter().any(unreported))
    };
    failed_required_checks.sort_unstable();
    failed_required_checks.dedup();
    let is_draft = pull["isDraft"].as_bool();
    let mergeable = match pull["mergeable"].as_str() {
        Some("MERGEABLE") => Some(true),
        Some("CONFLICTING") => Some(false),
        _ => None,
    };
    let conflicting = mergeable == Some(false);
    let pushed_at = pull["headRefName"]
        .as_str()
        .zip(head_push)
        .and_then(|(branch, newest)| head_push_time(newest, branch, head));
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
        is_draft,
        mergeable,
        failed_required_checks,
        pending_required_checks,
        inconclusive_required_checks,
        base_green,
        observed_at: Utc::now(),
        pushed_at,
        activity_at,
    }))
}

fn base_green(pull: &Value, required: BTreeSet<String>) -> bool {
    let Some(checks) = contexts(&pull["baseRef"]["target"]) else {
        return false;
    };
    checks_green(checks, &base_required(checks, required))
}

fn base_required(checks: &[Value], mut required: BTreeSet<String>) -> BTreeSet<String> {
    for check in checks {
        if check["isRequired"] == true
            && let Some(name) = check_name(check)
        {
            required.insert(name.to_owned());
        }
    }
    required
}

fn checks_green(checks: &[Value], required: &BTreeSet<String>) -> bool {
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

pub(super) fn read_base_branch_checks(
    env: &Env,
    repo: &Path,
    branch: &str,
    deadline: Instant,
) -> Result<Option<super::BaseBranchChecks>, OrbitError> {
    let answer = query(
        env,
        repo,
        deadline,
        github_cli::base_check_rollup_request(branch),
        super::FORGE_QUOTA_CALLER,
    )?;
    let base = &answer["data"]["repository"]["ref"];
    let Some(tip_sha) = base["target"]["oid"]
        .as_str()
        .filter(|oid| orbit_types::plugin::is_full_commit_id(oid))
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    let Some(checks) = contexts(&base["target"]) else {
        return Ok(None);
    };
    let Some(required) = configured_checks(env, repo, branch, deadline, base)? else {
        return Ok(None);
    };
    Ok(Some(super::BaseBranchChecks {
        tip_sha,
        green: commit_state(checks, &required) == Some(CheckState::Passed),
    }))
}

/// The branch's newest commits along first parents, tip first, each with how
/// its required checks ended.
pub(super) fn read_base_branch_history(
    env: &Env,
    repo: &Path,
    branch: &str,
    deadline: Instant,
) -> Result<Option<Vec<super::BaseCommitChecks>>, OrbitError> {
    let answer = query(
        env,
        repo,
        deadline,
        github_cli::base_check_history_request(branch, BASE_HISTORY_COMMITS),
        super::FORGE_QUOTA_CALLER,
    )?;
    let base = &answer["data"]["repository"]["ref"];
    let Some(nodes) = base["target"]["history"]["nodes"].as_array() else {
        return Ok(None);
    };
    let Some(required) = configured_checks(env, repo, branch, deadline, base)? else {
        return Ok(None);
    };
    let mut commits = Vec::new();
    let mut next = base["target"]["oid"].as_str();
    while let Some(sha) = next.filter(|sha| orbit_types::plugin::is_full_commit_id(sha)) {
        // The query asked for no more than this, so a longer chain repeats.
        if commits.len() == BASE_HISTORY_COMMITS {
            break;
        }
        let Some(commit) = nodes.iter().find(|node| node["oid"] == sha) else {
            break;
        };
        commits.push(super::BaseCommitChecks {
            sha: sha.to_owned(),
            state: contexts(commit).and_then(|checks| commit_state(checks, &required)),
        });
        next = commit["parents"]["nodes"][0]["oid"].as_str();
    }
    Ok((!commits.is_empty()).then_some(commits))
}

/// How the `required` checks of a commit ended, or every reported check when
/// the branch requires none. A queued run that a newer push replaced ends
/// cancelled without having run, so a cancelled check is no failure.
fn commit_state(checks: &[Value], required: &BTreeSet<String>) -> Option<CheckState> {
    let mut passed = BTreeSet::new();
    let mut undecided = false;
    let mut failed = false;
    for check in checks {
        let name = check_name(check);
        if !required.is_empty() && !name.is_some_and(|name| required.contains(name)) {
            continue;
        }
        if check["conclusion"] == "CANCELLED" {
            undecided = true;
            continue;
        }
        match classify_owed_rollup_context(check)? {
            CheckState::Passed => {
                passed.insert(name);
            }
            CheckState::Pending => undecided = true,
            CheckState::Failed => failed = true,
        }
    }
    Some(if failed {
        CheckState::Failed
    } else if undecided || passed.is_empty() || passed.len() < required.len() {
        CheckState::Pending
    } else {
        CheckState::Passed
    })
}

/// The checks classic protection and the rulesets require on `branch`, whose
/// answered ref is `base`. `None` when either cannot be read.
fn configured_checks(
    env: &Env,
    repo: &Path,
    branch: &str,
    deadline: Instant,
    base: &Value,
) -> Result<Option<BTreeSet<String>>, OrbitError> {
    let mut required = BTreeSet::new();
    match base.get("branchProtectionRule") {
        Some(Value::Null) => {}
        Some(rule) => {
            let Some(classic) = rule.get("requiredStatusChecks").and_then(Value::as_array) else {
                return Ok(None);
            };
            for check in classic {
                let Some(name) = check.get("context").and_then(Value::as_str) else {
                    return Ok(None);
                };
                required.insert(name.to_owned());
            }
        }
        None => return Ok(None),
    }
    let rules = query(
        env,
        repo,
        deadline,
        github_cli::branch_protection_rules_request(branch),
        super::FORGE_QUOTA_CALLER,
    )?;
    let Ok(configured) = github_cli::ruleset_required_checks(&rules) else {
        return Ok(None);
    };
    required.extend(configured.into_iter().map(|gate| gate.context));
    Ok(Some(required))
}

/// When the head branch's newest push published `head`, or `None` when that
/// push is another commit or another ref.
fn head_push_time(newest: &Value, branch: &str, head: &str) -> Option<DateTime<Utc>> {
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
    caller: github_quota::GithubCaller,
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
    let result = github_quota::run_gh_request(env, caller, &request)?;
    github_cli::check_gh_read_result(&result, "GitHub review delivery read")?;
    github_cli::parse_gh_json(&result.stdout, "GitHub review delivery read")
}
