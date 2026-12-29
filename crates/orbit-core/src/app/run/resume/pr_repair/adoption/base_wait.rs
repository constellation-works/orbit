//! Whether a base that failed an inherited check has been repaired.
//!
//! A base whose tip is green has. So has one whose newest finished commit is
//! green and contains every commit recorded red for the head: when commits
//! land faster than their checks finish, the tip is always still running, and
//! waiting for it alone would never end. The answer only ends the wait. The
//! refresh takes the current tip, and the pull request's own required checks
//! on the new head decide its merge.

use orbit_common::fs::git::{GitAncestry, git_ancestry};
use orbit_engine::CheckState;
use std::collections::BTreeSet;
use std::time::Instant;

use super::PassReads;
use super::inherited::BASE_READ_BUDGET;
use crate::runtime::Host;
use crate::runtime::task_pr_forge::{BaseBranchChecks, BaseCommitChecks};

/// What the base answers about a recorded inherited failure.
pub(super) enum BaseWait {
    /// The base was repaired; its tip now, and the green commit that shows it.
    Cleared { tip_sha: String, green_sha: String },
    /// The base is not proven repaired, for this reason.
    Red(String),
    /// The forge cannot tell whether the base is green.
    Unknown,
    /// The forge read failed.
    Unreadable(String),
}

/// Read whether `branch` was repaired after the commits in `red`.
pub(super) fn base_wait(
    rt: &Host,
    branch: &str,
    red: &BTreeSet<String>,
    reads: &mut PassReads,
) -> BaseWait {
    let tip = match read_base_checks(rt, branch, reads) {
        Ok(Some(checks)) => checks,
        Ok(None) => return BaseWait::Unknown,
        Err(error) => return BaseWait::Unreadable(error),
    };
    if tip.green {
        return BaseWait::Cleared {
            green_sha: tip.tip_sha.clone(),
            tip_sha: tip.tip_sha,
        };
    }
    let still_red = format!("'{branch}' is still red at {}", tip.tip_sha);
    if red.is_empty() {
        return BaseWait::Red(still_red);
    }
    let history = match read_base_history(rt, branch, reads) {
        Ok(Some(history)) => history,
        Ok(None) => return BaseWait::Red(still_red),
        Err(error) => return BaseWait::Unreadable(error),
    };
    let finished = history
        .iter()
        .position(|commit| commit.state != Some(CheckState::Pending));
    let (Some(newest), Some(finished)) = (history.first(), finished) else {
        return BaseWait::Red(format!(
            "'{branch}' is not green at {} and no recent commit finished its checks",
            tip.tip_sha
        ));
    };
    let green = &history[finished];
    match green.state {
        Some(CheckState::Passed) => {}
        Some(_) => {
            return BaseWait::Red(format!(
                "'{branch}' is still red at {}, its newest finished commit",
                green.sha
            ));
        }
        None => {
            return BaseWait::Red(format!(
                "'{branch}' is not green at {} and the checks of {} cannot be read",
                tip.tip_sha, green.sha
            ));
        }
    }
    if let Some(missing) = red
        .iter()
        .find(|red| !contains(rt, &history[finished..], red))
    {
        return BaseWait::Red(format!(
            "'{branch}' is not green at {}: its newest finished commit {} passes, but is not \
             known to contain {missing}, which was recorded red",
            tip.tip_sha, green.sha
        ));
    }
    BaseWait::Cleared {
        tip_sha: newest.sha.clone(),
        green_sha: green.sha.clone(),
    }
}

/// Whether the first commit of `history`, a first-parent chain, contains
/// `red`: `red` is on the chain, or behind its oldest commit in the local
/// checkout. An answer Git cannot give is no.
fn contains(rt: &Host, history: &[BaseCommitChecks], red: &str) -> bool {
    history.iter().any(|commit| commit.sha == red)
        || history.last().is_some_and(|oldest| {
            matches!(
                git_ancestry(
                    rt.base().env(),
                    &rt.base().paths().repo_root,
                    red,
                    &oldest.sha
                ),
                Ok(GitAncestry::Ancestor)
            )
        })
}

/// The base branch's check answer, read once per pass and branch. A genuine
/// forge failure is latched for the pass, as for pull request reads.
fn read_base_checks(
    rt: &Host,
    branch: &str,
    reads: &mut PassReads,
) -> Result<Option<BaseBranchChecks>, String> {
    if let Some(answer) = reads.bases.get(branch) {
        return answer.clone();
    }
    if let Some(error) = &reads.forge_error {
        return Err(format!(
            "not read after this pass's earlier forge failure: {error}"
        ));
    }
    let answer = rt
        .task_pr_forge()
        .base_branch_checks(
            &rt.base().paths().repo_root,
            branch,
            Instant::now() + BASE_READ_BUDGET,
        )
        .map_err(|error| {
            let error = error.to_string();
            reads.forge_error = Some(error.clone());
            error
        });
    reads.bases.insert(branch.to_string(), answer.clone());
    answer
}

/// The base branch's newest commits, read once per pass and branch. A failure
/// is not latched: the pull requests that need no such read go on.
fn read_base_history(
    rt: &Host,
    branch: &str,
    reads: &mut PassReads,
) -> Result<Option<Vec<BaseCommitChecks>>, String> {
    if let Some(answer) = reads.base_histories.get(branch) {
        return answer.clone();
    }
    let answer = rt
        .task_pr_forge()
        .base_branch_history(
            &rt.base().paths().repo_root,
            branch,
            Instant::now() + BASE_READ_BUDGET,
        )
        .map_err(|error| error.to_string());
    reads
        .base_histories
        .insert(branch.to_string(), answer.clone());
    answer
}
