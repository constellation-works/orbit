//! [ORB-23003] Landing follow-through for an owner-local delivery left in
//! review: watch its pull request's checks and record what they show.
//!
//! A follower's handoff is landed by the owner's landing job, which waits on
//! the pull request's checks and records each classified failure on the
//! task. An owner-local delivery that ends in review (a dashboard ship,
//! `orbit run ship`, a drain leaf without `--complete` or `--auto-fix`) has no
//! handoff, so nothing used to watch its pull request: a red one sat in
//! review with no sign on the task. This activity is that watch.
//!
//! It polls the pull request until its checks settle or its budget runs out,
//! classifies failed checks exactly as the landing does
//! ([`classify_watched_failures`]), and appends one
//! [`LANDING_CHECKS_OBSERVED_EVENT`] to the task's history. Logged transient
//! failures use completion's durable, bounded rerun path before observation.
//! It never merges, updates the branch, starts a repair or changes status.
//! A status read lost to a transient provider failure (after the read's own
//! bounded retries) keeps the watch polling until its deadline; if the outage,
//! a status read, or a CI retry/deferred-read poll wait reaches deadline expiry
//! while the task stays in review, it records a held `pending` observation
//! naming no head or check. Any permanent read failure still fails at once. A
//! task that left review, or a pull request that merged or closed, ends the
//! watch without an entry.

use orbit_common::OrbitError;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::handoff::{
    HistoricalLandingChecksObservation, LANDING_CHECKS_OBSERVED_EVENT,
    LandingChecksObservationState as ObservedState, RecordedLandingChecksObservation,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::run::transport_failure;
use crate::context::retry_wait::fixed_wait;
use crate::context::{
    HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate, VcsEnvironment,
};
use crate::executor::automation::ci::bounded_u64;
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::resolve_pr_base;
use crate::executor::automation::vcs::checks::{
    BaseComparison, classify_watched_failures, failed_checks,
};
use crate::executor::automation::vcs::delivery::ReviewCiRetryStep;
use crate::executor::automation::vcs::delivery::poll_cadence::{
    PendingPollCadence, PendingPollObservation,
};
use crate::executor::automation::vcs::delivery::recover_review_ci;
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::pr::answer::{
    CheckState, PullRequestStatus, read_pr_status_before,
};
use crate::executor::automation::vcs::pr::read_view;
use crate::executor::automation::vcs::pr::{
    PendingCheckTarget, PendingChecksVerdict, PrMergeState, classify_pr_state,
    read_commit_check_runs,
};

const DEFAULT_MAX_WAIT_SECONDS: u64 = 3600;

const MAX_WAIT_SECONDS: u64 = 6 * 60 * 60;

const DEFAULT_POLL_INTERVAL_SECONDS: u64 = 30;

const MIN_POLL_INTERVAL_SECONDS: u64 = 5;

const MAX_POLL_INTERVAL_SECONDS: u64 = 10 * 60;

/// Who the history entry names.
const WATCH_ACTOR: &str = "owner-landing";

const TRANSIENT_OUTAGE_HOLD: &str =
    "the provider kept failing transiently, so the checks were not observed";

const DEADLINE_EXPIRED_HOLD: &str =
    "the watch's deadline expired before the pull request's status was observed";

enum NextPoll {
    Continue,
    Expired,
    TaskLeftReview(Value),
}

enum WatchStep<T> {
    Continue,
    FallThrough(T),
    Completed(Value),
}

struct WatchState<'a, H: ?Sized> {
    host: &'a H,
    input: &'a Value,
    task_id: &'a str,
    pr_number: &'a str,
    workspace: &'a Path,
    max_wait_seconds: u64,
    deadline_ms: u64,
    saw_transient_failure: bool,
    pending_check_wait: Option<(PendingCheckTarget, PullRequestStatus)>,
    cadence: PendingPollCadence,
}

impl<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized> WatchState<'_, H> {
    fn poll_pending_checks(&mut self) -> Result<WatchStep<()>, OrbitError> {
        let host = self.host;
        let task_id = self.task_id;
        let pr_number = self.pr_number;
        let workspace = self.workspace;
        let max_wait_seconds = self.max_wait_seconds;
        let deadline_ms = self.deadline_ms;
        if let Some((target, last_status)) = self.pending_check_wait.clone() {
            // Commit check runs cannot establish that this is still the PR's
            // head, or that the PR is still open. Refresh those facts first.
            match read_view(host).wait_identity(workspace, pr_number, deadline_ms) {
                // [ORB-38356] Only the authoritative state ends the watch
                // here. A merge timestamp on any other state disagrees with
                // the provider's own state, so the full status read below
                // records it as a blocked contradiction instead of ending as
                // merged.
                Ok(identity) if identity.state.as_deref() == Some("MERGED") => {
                    return Ok(WatchStep::Completed(ended(task_id, pr_number, "merged")));
                }
                Ok(identity)
                    if identity.state.as_deref() == Some("CLOSED")
                        && identity.merged_at.is_none() =>
                {
                    return Ok(WatchStep::Completed(ended(task_id, pr_number, "closed")));
                }
                Ok(identity)
                    if identity.state.as_deref() == Some("OPEN")
                        && identity.merged_at.is_none()
                        && identity.head_sha.as_deref() == Some(target.head_sha.as_str()) => {}
                _ => {
                    // The full reader handles changed or unreadable identity,
                    // including its normal transient and deadline handling.
                    self.pending_check_wait = None;
                    return Ok(WatchStep::FallThrough(()));
                }
            }
            match read_commit_check_runs(
                &read_view(host),
                workspace,
                &target.head_sha,
                Some(deadline_ms),
            ) {
                Ok(runs) if matches!(target.assess(&runs), PendingChecksVerdict::Pending) => {
                    if max_wait_seconds == 0 || now_ms()? >= deadline_ms {
                        return finish(
                            host,
                            task_id,
                            pr_number,
                            &pending_observation(&last_status, pr_number, max_wait_seconds),
                        )
                        .map(WatchStep::Completed);
                    }
                    let observation =
                        PendingPollObservation::from_check_runs(&target.head_sha, &runs);
                    match await_next_poll(
                        host,
                        &mut self.cadence,
                        task_id,
                        pr_number,
                        deadline_ms,
                        Some(&observation),
                    )? {
                        NextPoll::Continue => return Ok(WatchStep::Continue),
                        NextPoll::TaskLeftReview(ended) => return Ok(WatchStep::Completed(ended)),
                        NextPoll::Expired => {
                            return finish(
                                host,
                                task_id,
                                pr_number,
                                &pending_observation(&last_status, pr_number, max_wait_seconds),
                            )
                            .map(WatchStep::Completed);
                        }
                    }
                }
                Ok(_) => {
                    self.pending_check_wait = None;
                }
                Err(error) if transport_failure(&error) => {
                    self.saw_transient_failure = true;
                    tracing::warn!(
                        pr_number,
                        "the pull request check-runs read failed transiently; the watch keeps polling"
                    );
                    if max_wait_seconds == 0 {
                        if !in_review(host, task_id)? {
                            return Ok(WatchStep::Completed(ended(
                                task_id,
                                pr_number,
                                "task_left_review",
                            )));
                        }
                        return finish(
                            host,
                            task_id,
                            pr_number,
                            &unreadable(pr_number, TRANSIENT_OUTAGE_HOLD),
                        )
                        .map(WatchStep::Completed);
                    }
                    match await_next_poll(
                        host,
                        &mut self.cadence,
                        task_id,
                        pr_number,
                        deadline_ms,
                        None,
                    )? {
                        NextPoll::Continue => return Ok(WatchStep::Continue),
                        NextPoll::TaskLeftReview(ended) => return Ok(WatchStep::Completed(ended)),
                        NextPoll::Expired => {
                            return finish(
                                host,
                                task_id,
                                pr_number,
                                &unreadable(pr_number, TRANSIENT_OUTAGE_HOLD),
                            )
                            .map(WatchStep::Completed);
                        }
                    }
                }
                Err(error) if deadline_expired(&error) => {
                    if !in_review(host, task_id)? {
                        return Ok(WatchStep::Completed(ended(
                            task_id,
                            pr_number,
                            "task_left_review",
                        )));
                    }
                    let hold_reason = if self.saw_transient_failure {
                        TRANSIENT_OUTAGE_HOLD
                    } else {
                        DEADLINE_EXPIRED_HOLD
                    };
                    return finish(
                        host,
                        task_id,
                        pr_number,
                        &unreadable(pr_number, hold_reason),
                    )
                    .map(WatchStep::Completed);
                }
                Err(error) => {
                    tracing::warn!(
                        pr_number,
                        head = %target.head_sha,
                        %error,
                        "pr_checks_watch: pending check-runs read fell back to full PR status"
                    );
                    self.pending_check_wait = None;
                }
            }
        }
        Ok(WatchStep::FallThrough(()))
    }

    fn read_status(&mut self) -> Result<WatchStep<PullRequestStatus>, OrbitError> {
        let host = self.host;
        let task_id = self.task_id;
        let pr_number = self.pr_number;
        let workspace = self.workspace;
        let max_wait_seconds = self.max_wait_seconds;
        let deadline_ms = self.deadline_ms;
        let status = match read_pr_status_before(host, workspace, pr_number, deadline_ms) {
            Ok(status) => status,
            // An unknown observation: nothing is classified and nothing is
            // acted on until a read answers.
            Err(error) if transport_failure(&error) => {
                self.saw_transient_failure = true;
                tracing::warn!(
                    pr_number,
                    "the pull request status read failed transiently; the watch keeps polling"
                );
                if max_wait_seconds == 0 {
                    if !in_review(host, task_id)? {
                        return Ok(WatchStep::Completed(ended(
                            task_id,
                            pr_number,
                            "task_left_review",
                        )));
                    }
                    return finish(
                        host,
                        task_id,
                        pr_number,
                        &unreadable(pr_number, TRANSIENT_OUTAGE_HOLD),
                    )
                    .map(WatchStep::Completed);
                }
                match await_next_poll(
                    host,
                    &mut self.cadence,
                    task_id,
                    pr_number,
                    deadline_ms,
                    None,
                )? {
                    NextPoll::Continue => return Ok(WatchStep::Continue),
                    NextPoll::TaskLeftReview(ended) => return Ok(WatchStep::Completed(ended)),
                    NextPoll::Expired => {
                        return finish(
                            host,
                            task_id,
                            pr_number,
                            &unreadable(pr_number, TRANSIENT_OUTAGE_HOLD),
                        )
                        .map(WatchStep::Completed);
                    }
                }
            }
            Err(error) if deadline_expired(&error) => {
                if !in_review(host, task_id)? {
                    return Ok(WatchStep::Completed(ended(
                        task_id,
                        pr_number,
                        "task_left_review",
                    )));
                }
                let hold_reason = if self.saw_transient_failure {
                    TRANSIENT_OUTAGE_HOLD
                } else {
                    DEADLINE_EXPIRED_HOLD
                };
                return finish(
                    host,
                    task_id,
                    pr_number,
                    &unreadable(pr_number, hold_reason),
                )
                .map(WatchStep::Completed);
            }
            Err(error) => return Err(error),
        };
        Ok(WatchStep::FallThrough(status))
    }

    fn classify_status(
        &mut self,
        status: PullRequestStatus,
    ) -> Result<WatchStep<std::convert::Infallible>, OrbitError> {
        let host = self.host;
        let task_id = self.task_id;
        let pr_number = self.pr_number;
        let workspace = self.workspace;
        let max_wait_seconds = self.max_wait_seconds;
        let deadline_ms = self.deadline_ms;
        let input = self.input;
        let expired = max_wait_seconds == 0 || now_ms()? >= deadline_ms;
        let observed = match classify_pr_state(&status) {
            PrMergeState::Merged => {
                return Ok(WatchStep::Completed(ended(task_id, pr_number, "merged")));
            }
            PrMergeState::Closed => {
                return Ok(WatchStep::Completed(ended(task_id, pr_number, "closed")));
            }
            PrMergeState::Contradictory(why) => {
                observation(&status, pr_number, ObservedState::Blocked, Some(why))
            }
            PrMergeState::Conflict => observation(
                &status,
                pr_number,
                ObservedState::Conflicting,
                Some("the pull request conflicts with its base".to_string()),
            ),
            PrMergeState::Mergeable => observation(&status, pr_number, ObservedState::Passed, None),
            PrMergeState::Pending if !expired => {
                self.pending_check_wait =
                    watch_pending_target(&status).map(|target| (target, status.clone()));
                let observation = PendingPollObservation::from_status(&status, None, &[]);
                match await_next_poll(
                    host,
                    &mut self.cadence,
                    task_id,
                    pr_number,
                    deadline_ms,
                    Some(&observation),
                )? {
                    NextPoll::Continue => return Ok(WatchStep::Continue),
                    NextPoll::TaskLeftReview(ended) => return Ok(WatchStep::Completed(ended)),
                    NextPoll::Expired => pending_observation(&status, pr_number, max_wait_seconds),
                }
            }
            PrMergeState::Pending => pending_observation(&status, pr_number, max_wait_seconds),
            PrMergeState::Blocked(block) => {
                let failed = failed_checks(&status);
                let running = checks_running(&status);
                let mut now_expired = expired;
                if running && !now_expired {
                    self.pending_check_wait = failed
                        .is_empty()
                        .then(|| watch_pending_target(&status))
                        .flatten()
                        .map(|target| (target, status.clone()));
                    let observation = PendingPollObservation::from_status(&status, None, &[]);
                    match await_next_poll(
                        host,
                        &mut self.cadence,
                        task_id,
                        pr_number,
                        deadline_ms,
                        Some(&observation),
                    )? {
                        NextPoll::Continue => return Ok(WatchStep::Continue),
                        NextPoll::TaskLeftReview(ended) => return Ok(WatchStep::Completed(ended)),
                        NextPoll::Expired => now_expired = true,
                    }
                }
                if failed.is_empty() {
                    observation(
                        &status,
                        pr_number,
                        ObservedState::Blocked,
                        Some(block.to_string()),
                    )
                } else {
                    let mut retry_input = input.clone();
                    retry_input["workspace_path"] = json!(workspace);
                    let hold = if now_expired {
                        None
                    } else {
                        match recover_review_ci(
                            host,
                            &retry_input,
                            task_id,
                            pr_number,
                            &status,
                            deadline_ms,
                        )? {
                            ReviewCiRetryStep::PollAgain => {
                                match await_next_poll(
                                    host,
                                    &mut self.cadence,
                                    task_id,
                                    pr_number,
                                    deadline_ms,
                                    None,
                                )? {
                                    NextPoll::Continue => return Ok(WatchStep::Continue),
                                    NextPoll::TaskLeftReview(ended) => {
                                        return Ok(WatchStep::Completed(ended));
                                    }
                                    NextPoll::Expired => {
                                        return finish(
                                            host,
                                            task_id,
                                            pr_number,
                                            &unreadable(pr_number, DEADLINE_EXPIRED_HOLD),
                                        )
                                        .map(WatchStep::Completed);
                                    }
                                }
                            }
                            ReviewCiRetryStep::Hold(reason) => Some(reason),
                            ReviewCiRetryStep::Observe => None,
                        }
                    };
                    let observed = failed_observation(
                        host,
                        input,
                        workspace,
                        &status,
                        pr_number,
                        &failed,
                        deadline_ms,
                    );
                    match hold {
                        Some(reason) => observed.held(reason),
                        None => observed,
                    }
                }
            }
        };
        finish(host, task_id, pr_number, &observed).map(WatchStep::Completed)
    }
}

pub(in crate::executor::automation) fn pr_checks_watch<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let task_id = watched_task_id(input)
        .ok_or_else(|| invalid("task_id, or task_ids naming one task, is required"))?;
    let pr_number = input
        .get("pr_number")
        .and_then(|value| match value {
            Value::String(text) => Some(text.trim().to_string()),
            Value::Number(number) => number.as_u64().map(|n| n.to_string()),
            _ => None,
        })
        .filter(|number| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| invalid("pr_number must name a pull request"))?;
    let workspace = match input_string_field(input, "workspace_path") {
        Some(path) => PathBuf::from(path),
        None => PathBuf::from(host.run_settings().repo_root()?),
    };
    let max_wait_seconds = bounded_u64(
        input,
        "max_wait_seconds",
        DEFAULT_MAX_WAIT_SECONDS,
        MAX_WAIT_SECONDS,
    )?;
    let poll_interval_seconds = bounded_u64(
        input,
        "poll_interval_seconds",
        DEFAULT_POLL_INTERVAL_SECONDS,
        MAX_POLL_INTERVAL_SECONDS,
    )?
    .max(MIN_POLL_INTERVAL_SECONDS);
    let deadline_ms = now_ms()?.saturating_add(max_wait_seconds.saturating_mul(1000).max(60_000));
    let mut watch = WatchState {
        host,
        input,
        task_id: &task_id,
        pr_number: &pr_number,
        workspace: &workspace,
        max_wait_seconds,
        deadline_ms,
        saw_transient_failure: false,
        pending_check_wait: None,
        cadence: PendingPollCadence::new(poll_interval_seconds),
    };
    loop {
        if !in_review(host, &task_id)? {
            return Ok(ended(&task_id, &pr_number, "task_left_review"));
        }
        match watch.poll_pending_checks()? {
            WatchStep::Continue => continue,
            WatchStep::Completed(value) => return Ok(value),
            WatchStep::FallThrough(()) => {}
        }
        let status = match watch.read_status()? {
            WatchStep::Continue => continue,
            WatchStep::Completed(value) => return Ok(value),
            WatchStep::FallThrough(status) => status,
        };
        match watch.classify_status(status)? {
            WatchStep::Continue => continue,
            WatchStep::Completed(value) => return Ok(value),
            WatchStep::FallThrough(never) => match never {},
        }
    }
}

fn deadline_expired(error: &OrbitError) -> bool {
    matches!(
        error,
        OrbitError::DeliveryRefused {
            refusal: DeliveryRefusal::CompletionBudgetExpired,
            ..
        }
    )
}

/// Choose this poll's wait, then sleep. `observation` backs off while pending
/// checks are unchanged. `None` sleeps the configured interval and clears
/// that backoff. The sleep never runs past the watch deadline.
fn await_next_poll<H: RunLifecycle + ?Sized>(
    host: &H,
    cadence: &mut PendingPollCadence,
    task_id: &str,
    pr_number: &str,
    deadline_ms: u64,
    observation: Option<&PendingPollObservation>,
) -> Result<NextPoll, OrbitError> {
    let interval_ms = cadence.sleep_ms(deadline_ms.saturating_sub(now_ms()?), observation);
    wait_for_next_poll(host, task_id, pr_number, deadline_ms, interval_ms)
}

/// Wait up to `interval_ms` or the remaining watch budget, whichever ends
/// first. If the wait reaches the deadline after the task has left review,
/// return `TaskLeftReview` so no stale observation is recorded.
fn wait_for_next_poll<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    pr_number: &str,
    deadline_ms: u64,
    interval_ms: u64,
) -> Result<NextPoll, OrbitError> {
    let remaining_ms = deadline_ms.saturating_sub(now_ms()?);
    if remaining_ms > 0 {
        fixed_wait(Duration::from_millis(remaining_ms.min(interval_ms)));
    }
    if now_ms()? >= deadline_ms {
        if !in_review(host, task_id)? {
            return Ok(NextPoll::TaskLeftReview(ended(
                task_id,
                pr_number,
                "task_left_review",
            )));
        }
        return Ok(NextPoll::Expired);
    }
    Ok(NextPoll::Continue)
}

fn pending_observation(
    status: &PullRequestStatus,
    pr_number: &str,
    max_wait_seconds: u64,
) -> RecordedLandingChecksObservation {
    observation(
        status,
        pr_number,
        ObservedState::Pending,
        Some(format!(
            "the checks had not settled after {max_wait_seconds}s"
        )),
    )
}

/// Record `observed` and report it as the watch's outcome.
fn finish<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    pr_number: &str,
    observed: &RecordedLandingChecksObservation,
) -> Result<Value, OrbitError> {
    record(host, task_id, observed)?;
    let observed = serde_json::to_value(observed).map_err(encode_failed)?;
    Ok(json!({
        "task_id": task_id,
        "pr_number": pr_number,
        "recorded": true,
        "observation": observed,
    }))
}

/// The held `pending` observation of a pull request whose status was not
/// answered before the watch's deadline. It names no head and no check: none
/// was observed.
fn unreadable(pr_number: &str, hold_reason: &str) -> RecordedLandingChecksObservation {
    RecordedLandingChecksObservation::settled(
        ObservedState::Pending,
        pr_number,
        None,
        Some("the pull request's status could not be read before the watch ended".to_string()),
    )
    .held(hold_reason)
}

/// The one task watched: `task_id`, or a `task_ids` list of exactly one, as
/// the delivery leaf forwards its own input.
fn watched_task_id(input: &Value) -> Option<String> {
    input_string_field(input, "task_id")
        .filter(|id| !id.trim().is_empty())
        .or_else(|| match input.get("task_ids")?.as_array()?.as_slice() {
            [only] => only.as_str().map(str::to_string),
            _ => None,
        })
}

fn invalid(message: &str) -> OrbitError {
    OrbitError::InvalidInput(format!("pr_checks_watch: {message}"))
}

fn encode_failed(error: serde_json::Error) -> OrbitError {
    OrbitError::Execution(format!("pr_checks_watch: {error}"))
}

fn ended(task_id: &str, pr_number: &str, reason: &str) -> Value {
    json!({"task_id": task_id, "pr_number": pr_number, "recorded": false, "ended": reason})
}

fn in_review<H: RunLifecycle + ?Sized>(host: &H, task_id: &str) -> Result<bool, OrbitError> {
    Ok(host.get_task(task_id)?.status == TaskStatus::Review)
}

/// Whether any check in the rollup has not concluded.
fn checks_running(status: &PullRequestStatus) -> bool {
    status
        .status_checks
        .iter()
        .flatten()
        .any(|check| check.state == Some(CheckState::Pending))
}

fn watch_pending_target(status: &PullRequestStatus) -> Option<PendingCheckTarget> {
    let head_sha = status.head_sha.as_deref()?;
    let checks = status.status_checks.as_deref()?;
    if checks
        .iter()
        .any(|check| check.state == Some(CheckState::Failed))
    {
        return None;
    }
    let required_names: Vec<String> = checks
        .iter()
        .filter(|check| check.is_check_run && check.state == Some(CheckState::Pending))
        .filter_map(|check| check.name.clone())
        .collect();
    (!required_names.is_empty()).then(|| PendingCheckTarget {
        head_sha: head_sha.to_string(),
        required_names,
        owed_names: Vec::new(),
        owed_bare_names: BTreeMap::new(),
        names_are_pending_snapshot: true,
    })
}

fn observation(
    status: &PullRequestStatus,
    pr_number: &str,
    state: ObservedState,
    reason: Option<String>,
) -> RecordedLandingChecksObservation {
    RecordedLandingChecksObservation::settled(state, pr_number, status.head_sha.clone(), reason)
}

/// The `failed` observation: the failed checks by name, and the landing's
/// classification of them against the pull request's fork point and the
/// base branch's current tip.
fn failed_observation<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    workspace: &Path,
    status: &PullRequestStatus,
    pr_number: &str,
    failed: &[(Option<String>, String)],
    deadline_ms: u64,
) -> RecordedLandingChecksObservation {
    let failed_checks = failed
        .iter()
        .map(|(workflow, name)| match workflow {
            Some(workflow) => format!("{workflow} / {name}"),
            None => name.clone(),
        })
        .collect::<Vec<_>>();
    let classified = match (
        status.head_sha.as_deref(),
        fork_point(
            &host.run_settings().execution.delivery,
            input,
            workspace,
            status,
        ),
    ) {
        (None, _) => (
            "inconclusive",
            "the failure was not classified (the pull request reported no head)".to_string(),
        ),
        (Some(_), Err(why)) => (
            "inconclusive",
            format!("the failure was not classified ({why})"),
        ),
        (Some(head), Ok((base, base_branch, tip))) => {
            let watched = classify_watched_failures(
                BaseComparison {
                    host,
                    workspace,
                    head,
                    base: &base,
                    base_branch: &base_branch,
                    moved_tip: Some(tip.as_str()).filter(|tip| *tip != base),
                    deadline_ms: Some(deadline_ms),
                    base_jobs: None,
                    tip_jobs: None,
                },
                failed,
            );
            (watched.class, watched.detail)
        }
    };
    RecordedLandingChecksObservation::failed(
        pr_number,
        status.head_sha.clone(),
        failed_checks,
        classified.0,
        classified.1,
    )
}

/// The pull request's fork point from its base branch, that branch's name,
/// and the branch's current tip in the owner checkout.
fn fork_point(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    workspace: &Path,
    status: &PullRequestStatus,
) -> Result<(String, String, String), String> {
    let base_name = status
        .base_branch
        .clone()
        .or_else(|| input_string_field(input, "base"))
        .ok_or_else(|| "neither the pull request nor the input names its base".to_string())?;
    let head = status
        .head_sha
        .as_deref()
        .ok_or_else(|| "the pull request reported no head".to_string())?;
    let base = resolve_pr_base(process_env, workspace, input, &base_name, Some(head))
        .map_err(|error| error.to_string())?;
    Ok((base.fork_point.unwrap_or_default(), base.branch, base.tip))
}

/// Append the observation once: an entry with the same replay key (the
/// identical note of a resumed or repeated watch of the same head) is not
/// written again.
fn record<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    observed: &RecordedLandingChecksObservation,
) -> Result<(), OrbitError> {
    let replay_key = observed.replay_key().map_err(encode_failed)?;
    if host
        .get_task_history(task_id)?
        .iter()
        .filter_map(HistoricalLandingChecksObservation::from_history_entry)
        .any(|recorded| recorded.replay_key() == &replay_key)
    {
        return Ok(());
    }
    host.apply_task_automation_update(
        task_id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(
                    chrono::Utc::now(),
                    WATCH_ACTOR,
                    LANDING_CHECKS_OBSERVED_EVENT,
                )
                .with_note(Some(replay_key.into_note())),
            ],
            ..TaskAutomationUpdate::default()
        },
    )
}
