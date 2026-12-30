//! [ORB-36562] Revisit a stopped delivery's pull request once the base
//! failure its head inherited has cleared.
//!
//! The completion watcher holds a head whose required checks fail as its
//! base does (`pr_auto_fix_base_red`, `ci_base_suspect`) and refreshes it
//! once the base turns green [ORB-30216], but only while it runs. A delivery
//! that stopped first, or whose requeued successor held before it published,
//! leaves that pull request red with nothing watching it. An `--auto-fix`
//! drain pass therefore routes such a pull request itself:
//!
//! - every failed required check on the unchanged head matches the head's
//!   inherited evidence: a recorded check name (a `workflow / job` label
//!   matches its job name), or a base-red hold that named no check, which
//!   covers the whole head it held. Any other failure is unrelated and takes
//!   the ordinary repair path;
//! - the base branch was repaired: its required checks are green on its
//!   current tip, or on its newest finished commit when that contains every
//!   commit recorded red for the head ([`base_wait`]). While it is not, the
//!   pass waits and spends no repair attempt; when the forge cannot tell, the
//!   ordinary path decides;
//! - a clean pull request missing the current tip is refreshed onto it
//!   through the audited refresh, at most once per head and base tip
//!   ([`PR_INHERITED_REFRESH_EVENT`], reserved before the forge write). The
//!   pass records the seconds from the last inherited-failure record of the
//!   head to the refresh that started its new checks;
//! - a conflict or a failure on a head that already contains the tip goes
//!   through the repair ledger. When the task's newest delivery is a held
//!   successor that stopped before it published, the repair resumes the
//!   newest delivery that opened the pull request in its place, unless the
//!   successor holds the task's claim, which resume never takes over
//!   (`successor_bound`).

use chrono::{DateTime, Utc};
use orbit_common::fs::git::{GitAncestry, git_ancestry};
use orbit_engine::RunLifecycle;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    CI_BASE_SUSPECT_EVENT, CI_BASE_SUSPECT_RECLASSIFIED_EVENT, CiBaseSuspectReclassification,
    CiBaseSuspectRecord, DeliveryRefreshRequest, JobRun, PR_AUTO_FIX_BASE_RED_EVENT,
    PrAutoFixAttempt, PrAutoFixBaseRed, PullRequestRefreshOutcome, read_pr_ledger_note,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;

use super::base_wait::{BaseWait, base_wait};
use super::{PassReads, RepairAuthority, Verdict};
use crate::app::task;
use crate::app::task::{EngineHostPort, SYSTEM_ACTOR_LABEL};
use crate::runtime::task_pr_forge::PullRequestBlockers;
use crate::runtime::{Host, Run};

/// Task history event of a drain's refresh of a pull request whose inherited
/// failure cleared: `phase` `reserved` before the forge write, then its
/// outcome. A head is refreshed at most once per base tip.
pub(super) const PR_INHERITED_REFRESH_EVENT: &str = "pr_inherited_refresh";

/// How long one pass waits for a base branch's check answer.
pub(super) const BASE_READ_BUDGET: Duration = Duration::from_secs(30);

/// What the inherited evidence of a pull request's head decides.
pub(super) enum InheritedRoute {
    /// The head records no inherited failure that covers its blockers, or the
    /// forge cannot tell whether the base is green: the ordinary path
    /// decides. The detail says why.
    Ordinary(String),
    /// The inherited failure has not cleared yet; nothing is spent.
    Wait(&'static str, String),
    /// Refresh the clean pull request onto the green base tip.
    Refresh(InheritedRefresh),
    /// Repair a conflict or a failure on a head already containing the base.
    Repair,
}

/// A refresh the pass decided to start.
pub(in crate::app::run::resume::pr_repair) struct InheritedRefresh {
    pub(super) task_id: String,
    pub(super) status: TaskStatus,
    pub(super) pr_number: String,
    pub(super) pull_number: u64,
    pub(super) head_branch: String,
    pub(super) base_branch: String,
    pub(super) head_sha: String,
    pub(super) base_sha: String,
    /// The green base commit that ended the wait: the tip, or one behind it.
    pub(super) green_base_sha: String,
    pub(super) failed_checks: Vec<String>,
    /// The last time a delivery recorded the head's failure as inherited.
    pub(super) inherited_since: DateTime<Utc>,
    /// The held successor the refresh routes past, if any.
    pub(super) held_successor: Option<String>,
}

impl InheritedRefresh {
    /// The decided refresh, before it starts.
    pub(in crate::app::run::resume::pr_repair) fn summary(&self, run: &JobRun) -> Value {
        json!({
            "task_id": self.task_id,
            "source_run_id": run.run_id,
            "action": "inherited_refresh",
            "blocker": "failed_checks",
            "pr_number": self.pr_number,
            "head_sha": self.head_sha,
            "base_branch": self.base_branch,
            "base_sha": self.base_sha,
            "green_base_sha": self.green_base_sha,
            "failed_checks": self.failed_checks,
            "held_successor": self.held_successor,
        })
    }

    fn record(&self, phase: &str, authority: &RepairAuthority<'_>, extra: Value) -> Value {
        let mut note = json!({
            "phase": phase,
            "pr_number": self.pr_number,
            "head_sha": self.head_sha,
            "head_branch": self.head_branch,
            "base_branch": self.base_branch,
            "base_sha": self.base_sha,
            "green_base_sha": self.green_base_sha,
            "failed_checks": self.failed_checks,
            "inherited_since": self.inherited_since,
            "held_successor": self.held_successor,
            "drain_run_id": authority.drain_run_id,
        });
        if let (Some(note), Value::Object(extra)) = (note.as_object_mut(), extra) {
            note.extend(extra);
        }
        note
    }
}

/// The head's recorded inherited failure.
struct InheritedEvidence {
    /// Check labels a record named.
    checks: Vec<String>,
    /// A base-red hold of this head named no check, so it held the whole
    /// head's failure as inherited.
    whole_head: bool,
    /// The base commits the records name as red.
    red_commits: BTreeSet<String>,
    since: DateTime<Utc>,
}

impl InheritedEvidence {
    fn covers(&self, failed: &str) -> bool {
        self.whole_head
            || self
                .checks
                .iter()
                .any(|recorded| names_same_check(recorded, failed))
    }
}

/// The candidate whose pull request a route is decided for.
#[derive(Clone, Copy)]
pub(super) struct RouteCandidate<'a> {
    pub(super) task_id: &'a str,
    pub(super) status: TaskStatus,
    /// The pull request number the task records.
    pub(super) number: &'a str,
    /// The base branch the delivery opened the pull request against.
    pub(super) base: Option<&'a str>,
    /// The held successor the candidate leaf stands in for.
    pub(super) successor: Option<&'a str>,
}

/// What a [`PR_INHERITED_REFRESH_EVENT`] note of any phase says was refreshed.
#[derive(Deserialize)]
struct RefreshIdentity {
    phase: Option<String>,
    pr_number: String,
    head_sha: String,
    base_sha: String,
}

#[derive(PartialEq, Eq)]
enum RefreshState {
    Available,
    Reserved,
    BaseContained,
}

/// Check the same history on the read-only path and again under the write lock.
/// A forge response can prove containment even without a local copy of the tip.
fn refresh_state(
    history: &[TaskHistoryEntry],
    number: &str,
    head: &str,
    base: &str,
) -> Result<RefreshState, orbit_common::OrbitError> {
    let mut state = RefreshState::Available;
    for entry in history
        .iter()
        .filter(|entry| entry.event == PR_INHERITED_REFRESH_EVENT)
    {
        let record = read_pr_ledger_note::<RefreshIdentity>(entry)?;
        if record.pr_number == number && record.head_sha == head && record.base_sha == base {
            state = if record.phase.as_deref() == Some("already_up_to_date") {
                RefreshState::BaseContained
            } else {
                RefreshState::Reserved
            };
        }
    }
    Ok(state)
}

/// Whether `history` records any failure as inherited from the base.
pub(in crate::app::run::resume::pr_repair) fn records_inherited_failure(
    history: &[TaskHistoryEntry],
) -> bool {
    history.iter().any(|entry| {
        matches!(
            entry.event.as_str(),
            PR_AUTO_FIX_BASE_RED_EVENT | CI_BASE_SUSPECT_EVENT
        )
    })
}

/// Decide what `blockers` of `candidate`'s pull request earn from the
/// inherited evidence in `history`.
pub(super) fn inherited_route(
    rt: &Host,
    candidate: &RouteCandidate<'_>,
    history: &[TaskHistoryEntry],
    blockers: &PullRequestBlockers,
    reads: &mut PassReads,
) -> InheritedRoute {
    let RouteCandidate {
        task_id,
        status,
        number,
        base,
        successor,
    } = *candidate;
    let head = blockers.head_sha.as_str();
    let Some(evidence) = inherited_evidence(history, number, head) else {
        return InheritedRoute::Ordinary(format!(
            "no delivery recorded head {head} failing as its base does"
        ));
    };
    if blockers.conflicting {
        // A conflict is repaired whatever the base reports; only a held
        // successor's stand-in waits for the base to clear first.
        if successor.is_none() {
            return InheritedRoute::Ordinary(format!("#{number} conflicts with its base"));
        }
    } else {
        if blockers.failed_required_checks.is_empty() {
            return InheritedRoute::Ordinary(format!("no required check failed on head {head}"));
        }
        let unrelated: Vec<&str> = blockers
            .failed_required_checks
            .iter()
            .map(String::as_str)
            .filter(|failed| !evidence.covers(failed))
            .collect();
        if !unrelated.is_empty() {
            return InheritedRoute::Ordinary(format!(
                "head {head} also fails {} that no delivery recorded as inherited",
                unrelated.join(", ")
            ));
        }
    }
    let Some(base_branch) = base.map(|base| base.strip_prefix("origin/").unwrap_or(base)) else {
        return InheritedRoute::Ordinary("the delivery recorded no base branch".to_string());
    };
    let (tip_sha, green_sha) = match base_wait(rt, base_branch, &evidence.red_commits, reads) {
        BaseWait::Cleared { tip_sha, green_sha } => (tip_sha, green_sha),
        BaseWait::Unknown => {
            return InheritedRoute::Ordinary(format!(
                "the forge cannot tell whether '{base_branch}' is green"
            ));
        }
        BaseWait::Unreadable(error) => return InheritedRoute::Wait("forge_unreadable", error),
        BaseWait::Red(why) => {
            return InheritedRoute::Wait(
                "base_red",
                format!(
                    "#{number} head {head} fails as its base does and {why}; it waits for a \
                     green base and spends no repair attempt"
                ),
            );
        }
    };
    if blockers.conflicting
        || head == tip_sha
        || matches!(
            git_ancestry(
                rt.base().env(),
                &rt.base().paths().repo_root,
                &tip_sha,
                head
            ),
            Ok(GitAncestry::Ancestor)
        )
    {
        return InheritedRoute::Repair;
    }
    match refresh_state(history, number, head, &tip_sha) {
        Ok(RefreshState::Available) => {}
        Ok(RefreshState::BaseContained) => return InheritedRoute::Repair,
        Ok(RefreshState::Reserved) => {
            return InheritedRoute::Wait(
                "already_refreshed",
                format!("#{number} head {head} was already refreshed toward base {tip_sha} once"),
            );
        }
        Err(error) => {
            return InheritedRoute::Wait(
                "store_unreadable",
                format!("read the refresh ledger: {error}"),
            );
        }
    }
    InheritedRoute::Refresh(InheritedRefresh {
        task_id: task_id.to_string(),
        status,
        pr_number: number.to_string(),
        pull_number: blockers.pull.number,
        head_branch: blockers.pull.head_branch.clone(),
        base_branch: base_branch.to_string(),
        head_sha: head.to_string(),
        base_sha: tip_sha,
        green_base_sha: green_sha,
        failed_checks: blockers.failed_required_checks.clone(),
        inherited_since: evidence.since,
        held_successor: successor.map(str::to_string),
    })
}

/// Start `refresh` of `run`'s pull request: re-check that the task has not
/// moved and nothing of it started, reserve the head and base tip, then
/// refresh through the audited operation and record its outcome.
pub(in crate::app::run::resume::pr_repair) fn start_inherited_refresh(
    rt: &Run,
    run: &JobRun,
    authority: &RepairAuthority<'_>,
    refresh: InheritedRefresh,
) -> Verdict {
    let task_id = refresh.task_id.as_str();
    match task::get_task(rt.stored(), task_id) {
        Ok(task) if task.status == refresh.status => {
            if let Some(live) = task::live_task_delivery(rt.stored(), &task) {
                return Verdict::Skip("live_run", live);
            }
        }
        Ok(task) => {
            return Verdict::Skip(
                "task_moved",
                format!("the task moved to {} during the pass", task.status),
            );
        }
        Err(error) => {
            return Verdict::Skip("store_unreadable", format!("read the task: {error}"));
        }
    }
    match reserve(rt, &refresh, authority) {
        Ok(true) => {}
        Ok(false) => {
            return Verdict::Skip(
                "already_refreshed",
                format!(
                    "#{} head {} was already refreshed toward base {} once; a head is \
                     refreshed at most once per base tip",
                    refresh.pr_number, refresh.head_sha, refresh.base_sha
                ),
            );
        }
        Err(error) => {
            return Verdict::Skip("store_unreadable", format!("reserve the refresh: {error}"));
        }
    }
    let request = DeliveryRefreshRequest {
        run_id: authority
            .drain_run_id
            .or(authority.actor)
            .unwrap_or(SYSTEM_ACTOR_LABEL)
            .to_string(),
        task_ids: vec![refresh.task_id.clone()],
        pr_number: refresh.pull_number,
        head_branch: refresh.head_branch.clone(),
        base_branch: refresh.base_branch.clone(),
        expected_head_sha: refresh.head_sha.clone(),
    };
    let outcome = task::refresh_held_delivery_pull_request(rt.host(), &request);
    let now = Utc::now();
    let (phase, verdict, extra) = match outcome {
        Ok(PullRequestRefreshOutcome::Updated { head_sha }) => {
            let seconds = (now - refresh.inherited_since).num_seconds().max(0);
            tracing::info!(
                target: "orbit.core.drain",
                source_run_id = %run.run_id,
                task_id = %task_id,
                pr = %refresh.pr_number,
                from = %refresh.head_sha,
                to = %head_sha,
                seconds_to_new_checks = seconds,
                drain_run_id = authority.drain_run_id,
                "refreshed a pull request whose inherited base failure cleared",
            );
            let mut started = refresh.summary(run);
            started["new_head_sha"] = json!(head_sha);
            started["inherited_since"] = json!(refresh.inherited_since);
            started["checks_started_at"] = json!(now);
            started["seconds_to_new_checks"] = json!(seconds);
            (
                "updated",
                Verdict::Started(started),
                json!({"new_head_sha": head_sha, "checks_started_at": now,
                    "seconds_to_new_checks": seconds}),
            )
        }
        Ok(PullRequestRefreshOutcome::AlreadyUpToDate { head_sha }) => (
            "already_up_to_date",
            Verdict::Skip(
                "base_contained",
                format!(
                    "#{} head {head_sha} already contains the tip of '{}'",
                    refresh.pr_number, refresh.base_branch
                ),
            ),
            json!({"new_head_sha": head_sha}),
        ),
        Ok(PullRequestRefreshOutcome::Conflicting {
            conflicting_paths,
            reason,
        }) => (
            "conflicting",
            Verdict::Skip(
                "refresh_conflicted",
                format!(
                    "merging '{}' into #{} conflicts ({reason}); the head is unchanged and a \
                     later pass repairs the conflict",
                    refresh.base_branch, refresh.pr_number
                ),
            ),
            json!({"reason": reason, "conflicting_paths": conflicting_paths}),
        ),
        Ok(PullRequestRefreshOutcome::Refused { reason }) => (
            "refused",
            Verdict::Skip(
                "refresh_refused",
                format!(
                    "the refresh of #{} was refused: {reason}",
                    refresh.pr_number
                ),
            ),
            json!({"reason": reason}),
        ),
        Ok(PullRequestRefreshOutcome::ClosedAfterRequest { reason }) => (
            "failed",
            Verdict::Skip(
                "refresh_failed",
                format!(
                    "the refresh of #{} was accepted, but {reason}",
                    refresh.pr_number
                ),
            ),
            json!({"error": reason}),
        ),
        Err(error) => (
            "failed",
            Verdict::Skip(
                "refresh_failed",
                format!("the refresh of #{} failed: {error}", refresh.pr_number),
            ),
            json!({"error": error.to_string()}),
        ),
    };
    append(rt, task_id, refresh.record(phase, authority, extra));
    verdict
}

/// The head's inherited evidence in `history`, if any.
fn inherited_evidence(
    history: &[TaskHistoryEntry],
    number: &str,
    head: &str,
) -> Option<InheritedEvidence> {
    let mut found: Option<InheritedEvidence> = None;
    for entry in history {
        if (entry.event == CI_BASE_SUSPECT_RECLASSIFIED_EVENT
            && CiBaseSuspectReclassification::from_history_note(entry.note.as_deref()).is_some_and(
                |record| {
                    record.head == head
                        && record.pr_number.is_none_or(|pr| pr.to_string() == number)
                },
            ))
            || PrAutoFixAttempt::from_entry(entry)
                .is_some_and(|attempt| attempt.head_sha == head && attempt.pr_number == number)
        {
            found = None;
            continue;
        }
        let (checks, whole_head, red) = if let Some(record) = PrAutoFixBaseRed::from_entry(entry) {
            if record.failed_head != head {
                continue;
            }
            let names: Vec<String> = record
                .failing_check_names()
                .into_iter()
                .map(str::to_string)
                .collect();
            let whole_head = names.is_empty();
            let red = record
                .red_commits()
                .into_iter()
                .map(str::to_string)
                .collect();
            (names, whole_head, red)
        } else if entry.event == CI_BASE_SUSPECT_EVENT
            && let Some(record) = CiBaseSuspectRecord::from_history_note(entry.note.as_deref())
        {
            if record.head.as_deref() != Some(head)
                || record
                    .pr_number
                    .is_some_and(|recorded| recorded.to_string() != number)
            {
                continue;
            }
            let Some(check) = record.check else {
                continue;
            };
            (vec![check], false, Vec::from_iter(record.base))
        } else {
            continue;
        };
        let evidence = found.get_or_insert_with(|| InheritedEvidence {
            checks: Vec::new(),
            whole_head: false,
            red_commits: BTreeSet::new(),
            since: entry.at,
        });
        evidence.checks.extend(checks);
        evidence.whole_head |= whole_head;
        evidence.red_commits.extend(red);
        evidence.since = evidence.since.max(entry.at);
    }
    found
}

/// Whether two check labels name the same check: equal, or one is the other's
/// job name under a `workflow / job` label.
fn names_same_check(recorded: &str, failed: &str) -> bool {
    recorded == failed
        || recorded
            .strip_suffix(failed)
            .is_some_and(|prefix| prefix.ends_with(" / "))
        || failed
            .strip_suffix(recorded)
            .is_some_and(|prefix| prefix.ends_with(" / "))
}

/// Reserve `refresh` under the task's write lock. `false` when this head was
/// already reserved toward this base tip. A record that cannot be read may
/// name this head, so it is an error.
fn reserve(
    rt: &Run,
    refresh: &InheritedRefresh,
    authority: &RepairAuthority<'_>,
) -> Result<bool, orbit_common::OrbitError> {
    let mut reserved = false;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(&refresh.task_id, &mut || {
            let history = task::get_task_history(rt.stored(), &refresh.task_id)?;
            if refresh_state(
                &history,
                &refresh.pr_number,
                &refresh.head_sha,
                &refresh.base_sha,
            )? != RefreshState::Available
            {
                return Ok(());
            }
            append_entry(
                rt,
                &refresh.task_id,
                refresh.record("reserved", authority, Value::Null),
            )?;
            reserved = true;
            Ok(())
        })?;
    Ok(reserved)
}

/// Append an outcome record; a lost one is logged, since the reservation
/// already bounds the refresh.
fn append(rt: &Run, task_id: &str, note: Value) {
    if let Err(error) = append_entry(rt, task_id, note) {
        tracing::warn!(
            target: "orbit.core.drain",
            task_id = %task_id,
            error = %error,
            "could not record the inherited-failure refresh outcome in task history",
        );
    }
}

fn append_entry(rt: &Run, task_id: &str, note: Value) -> Result<(), orbit_common::OrbitError> {
    rt.engine_host()
        .apply_task_automation_update(
            task_id,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(
                        Utc::now(),
                        SYSTEM_ACTOR_LABEL,
                        PR_INHERITED_REFRESH_EVENT,
                    )
                    .with_note(Some(note.to_string())),
                ],
                ..orbit_engine::TaskAutomationUpdate::default()
            },
        )
        .map(|_| ())
}
