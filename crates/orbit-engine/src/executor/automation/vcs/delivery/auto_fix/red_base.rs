//! Hold a head whose required failure is its base's own.

use orbit_common::OrbitError;
use orbit_types::workflow::{PrAutoFixBaseRed, PrAutoFixFailedCheck};
use serde_json::Value;
use std::path::Path;

use super::admission;
use super::checks::{AutoFixPull, required_failures, resolve_base};
use crate::context::{HostEnvironment, RunLifecycle};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::PrBase;
use crate::executor::automation::vcs::checks::{
    self, BaseComparison, BaseTipOutcome, BaseTipQuery, CheckReadGap, DeferredLogRead,
    UnmovedRedBase, standing_red_base, unmoved_red_base,
};

/// Why the red-base wait gave no answer on this poll.
pub(in crate::executor::automation::vcs::delivery) enum RedBaseWaitError {
    Stop(OrbitError),
    Deferred(Box<DeferredLogRead>),
}

/// A policy stop or a gap in the later base evidence.
pub(in crate::executor::automation::vcs::delivery) enum RequiredCheckGap {
    Stop(OrbitError),
    Read(CheckReadGap),
}

impl From<String> for RequiredCheckGap {
    fn from(reason: String) -> Self {
        Self::Read(CheckReadGap::Unavailable(reason))
    }
}

/// A required failure the base's own job already fails the same way, while
/// the base branch has not moved past that commit, or has moved to a commit
/// that cannot prove yet whether the base fixed it: its same job has not
/// concluded, did not run to a result, or cannot be read. A running job on the
/// tip does not hold once an older commit proves the repair (see
/// [`checks::base_tip_check_evidence`]).
///
/// `Some` names the reason and the record of the hold. It waits for the base
/// and spends no repair attempt; the next poll evaluates it again. `None`
/// keeps the ordinary repair path, including a candidate-caused failure and a
/// moved tip whose same jobs ran to success or failure. Only required failures
/// take part in the hold.
///
/// A hold recorded for this head also stands while the base's result is away
/// and no later base commit passes the check ([`standing_red_base`]), even
/// when the fork point passed it: an older green commit proves nothing about a
/// base that broke after it.
///
/// Git state or evidence this classification could not read (a base that
/// cannot be resolved, a head object that is not local, an unreadable job or
/// log) is not itself a red base. It holds only when an earlier poll already
/// recorded this head's failure as inherited (`pr_auto_fix_base_red`): a
/// read gap must not turn that recorded inheritance into a repair.
pub(in crate::executor::automation::vcs::delivery) fn red_base_wait<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    pull: AutoFixPull<'_>,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
) -> Result<Option<(String, PrAutoFixBaseRed)>, RedBaseWaitError> {
    let AutoFixPull {
        auto_fix,
        input,
        workspace_path,
        pr_number,
        status,
    } = pull;
    let Some(head) = status.head_sha.as_deref() else {
        return Ok(None);
    };
    // Check the current base before consulting fork-point evidence. A red
    // tip with the same signature remains a hold even after the base moved;
    // a recorded hold ends when that tip proves the failed checks green.
    match base_tip_checks(host, pull, failed, deadline_ms) {
        Ok(Some(evidence)) => {
            if let Some(record) = evidence.red_record() {
                return Ok(Some((evidence.base_red_reason(), record)));
            }
            if recorded_base_red(host, auto_fix, head) {
                return Ok(None);
            }
        }
        Err(RequiredCheckGap::Read(CheckReadGap::Deferred(deferred))) => {
            return Err(RedBaseWaitError::Deferred(deferred));
        }
        Err(RequiredCheckGap::Stop(error)) => return Err(RedBaseWaitError::Stop(error)),
        _ => {}
    }
    let held = |hold: UnmovedRedBase| {
        let mut record = PrAutoFixBaseRed::for_failed_head(head.to_string(), hold.reason.clone());
        record.red_base = hold.red_base;
        record.failures = hold.failures;
        (hold.reason, record)
    };
    let hold = evaluate_red_base(
        host,
        input,
        workspace_path,
        pr_number,
        head,
        failed,
        deadline_ms,
    )
    .and_then(|hold| match hold {
        Some(hold) => Ok(Some(hold)),
        None => with_base_query(host, pull, failed, deadline_ms, |query| {
            standing_red_base(host, query)
        }),
    });
    match hold {
        Ok(hold) => Ok(hold.map(held)),
        Err(RequiredCheckGap::Read(CheckReadGap::Deferred(deferred))) => {
            Err(RedBaseWaitError::Deferred(deferred))
        }
        Err(RequiredCheckGap::Stop(error)) => Err(RedBaseWaitError::Stop(error)),
        Err(RequiredCheckGap::Read(CheckReadGap::Unavailable(gap))) => Ok(recorded_base_red(
            host, auto_fix, head,
        )
        .then(|| {
            tracing::warn!(pr_number, head, %gap, "auto-fix kept the recorded base_red hold");
            held(UnmovedRedBase {
                reason: format!(
                    "base_red: head {head} was recorded failing as its base does, and this poll \
                     could not read the base evidence again, so no repair agent runs on this poll"
                ),
                red_base: recorded_red_commits(host, auto_fix, head).and_then(|mut red| red.pop()),
                failures: recorded_failures(host, auto_fix, head),
            })
        })),
    }
}

/// [`red_base_wait`]'s reading: `Ok(Some)` holds, `Ok(None)` does not, and
/// `Err` names what could not be read.
// Same immutable observation context as red_base_wait; no new budget is inferred.
fn evaluate_red_base<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    workspace_path: &str,
    pr_number: &str,
    head: &str,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
) -> Result<Option<UnmovedRedBase>, RequiredCheckGap> {
    // [ORB-16416] An optional failure that no job answers would otherwise
    // switch the hold off for a required inherited failure beside it.
    let (failed, _) = required_failures(host, workspace_path, pr_number, head, failed)
        .map_err(|stop| stop.into_gap(pr_number))?;
    let base_name =
        input_string_field(input, "base").ok_or_else(|| "the input names no base".to_string())?;
    let workspace = Path::new(workspace_path);
    let PrBase {
        fork_point: base,
        branch,
        tip,
    } = resolve_base(host, workspace, input, &base_name, Some(head))
        .map_err(|error| error.to_string())?;
    let base = base.as_deref().unwrap_or_default();
    unmoved_red_base(
        BaseComparison {
            host,
            workspace,
            head,
            base,
            base_branch: &branch,
            moved_tip: (tip != base).then_some(tip.as_str()),
            deadline_ms,
            base_jobs: None,
            tip_jobs: None,
        },
        &failed,
    )
    .map_err(RequiredCheckGap::Read)
}

/// Compare required failures with the current base tip before repair admission.
pub(in crate::executor::automation::vcs::delivery) fn base_tip_checks<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    pull: AutoFixPull<'_>,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
) -> Result<Option<BaseTipOutcome>, RequiredCheckGap> {
    with_base_query(host, pull, failed, deadline_ms, |query| {
        checks::base_tip_check_evidence(host, query)
    })
}

/// Run `read` on the required failures of the pinned head, the current base
/// tip and what earlier polls recorded about them; `None` without a head or a
/// base to compare.
fn with_base_query<H: RunLifecycle + HostEnvironment + ?Sized, T>(
    host: &H,
    pull: AutoFixPull<'_>,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
    read: impl FnOnce(BaseTipQuery<'_>) -> Result<Option<T>, CheckReadGap>,
) -> Result<Option<T>, RequiredCheckGap> {
    let AutoFixPull {
        auto_fix,
        input,
        workspace_path,
        pr_number,
        status,
    } = pull;
    let workspace = Path::new(workspace_path);
    let Some(head) = status.head_sha.as_deref() else {
        return Ok(None);
    };
    let (failed, _) = required_failures(host, workspace_path, pr_number, head, failed)
        .map_err(|stop| stop.into_gap(pr_number))?;
    let Some(base) = input_string_field(input, "base") else {
        return Ok(None);
    };
    let Ok(PrBase { branch, tip, .. }) = resolve_base(host, workspace, input, &base, None) else {
        return Ok(None);
    };
    read(BaseTipQuery {
        workspace,
        head,
        base_branch: &branch,
        tip: &tip,
        failed: &failed,
        recorded_red: recorded_red_commits(host, auto_fix, head).as_deref(),
        recorded_failures: &recorded_failures(host, auto_fix, head),
        deadline_ms,
    })
    .map_err(RequiredCheckGap::Read)
}

/// What earlier polls recorded about `head` failing as its base does, on the
/// tasks this run watches, in record order. An unreadable history is no record.
fn recorded_holds<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    head: &str,
) -> Vec<PrAutoFixBaseRed> {
    auto_fix
        .task_ids
        .iter()
        .filter_map(|task| host.get_task_history(task).ok())
        .flatten()
        .filter_map(|entry| PrAutoFixBaseRed::from_entry(&entry))
        .filter(|record| record.failed_head == head)
        .collect()
}

/// Whether an earlier poll recorded `head`'s failure as inherited from the
/// base.
fn recorded_base_red<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    head: &str,
) -> bool {
    !recorded_holds(host, auto_fix, head).is_empty()
}

/// The failures of `head` earlier polls found its base failing too.
fn recorded_failures<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    head: &str,
) -> Vec<PrAutoFixFailedCheck> {
    let mut failures = Vec::new();
    for failure in recorded_holds(host, auto_fix, head)
        .into_iter()
        .flat_map(|record| record.failures)
    {
        if !failures.contains(&failure) {
            failures.push(failure);
        }
    }
    failures
}

/// The base commits earlier polls recorded red for `head`, in record order;
/// `None` when a history cannot be read.
pub(super) fn recorded_red_commits<H: RunLifecycle + ?Sized>(
    host: &H,
    auto_fix: &admission::AutoFix,
    head: &str,
) -> Option<Vec<String>> {
    let mut commits = Vec::new();
    for task in &auto_fix.task_ids {
        for record in host
            .get_task_history(task)
            .ok()?
            .iter()
            .filter_map(PrAutoFixBaseRed::from_entry)
            .filter(|record| record.failed_head == head)
        {
            commits.extend(record.red_commits().into_iter().map(str::to_string));
        }
    }
    Some(commits)
}
