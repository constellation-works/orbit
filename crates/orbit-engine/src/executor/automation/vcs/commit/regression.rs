//! Resolve `regression_from` targets' landed commits for commit-message
//! trailers, from recorded delivery or landing evidence only.

use orbit_types::task::{Task, TaskHistoryEntry, TaskRelationType, TaskStatus};
use orbit_types::workflow::handoff::{
    EXTERNAL_MERGE_SETTLED_EVENT, ExternalMergeSettlementEvidence, LANDING_COMPLETED_EVENT,
    LandingCompletedNote,
};
use std::collections::BTreeSet;
use std::path::Path;

use super::message::{RegressionLandedCommit, RegressionLandedCommits};
use crate::context::RuntimeHostRunSettings;
use crate::context::{PrConfig, RunLifecycle, VcsEnvironment};
use crate::executor::automation::vcs::delivery_marker::commits_matching;
use crate::executor::automation::vcs::git::git_output;

/// Best-effort: a target that cannot be resolved is simply absent, which
/// omits its `Fixes:` line and never fails the commit.
pub(in crate::executor::automation::vcs) fn resolve_regression_landed_commits<
    H: RunLifecycle + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    workspace: &Path,
    tasks: &[Task],
    pr_config: &PrConfig,
) -> RegressionLandedCommits {
    let mut landed = RegressionLandedCommits::new();
    if !pr_config.conventions.regression_trailers {
        return landed;
    }
    let mut targets = BTreeSet::new();
    for task in tasks {
        for relation in &task.relations {
            if relation.relation_type == TaskRelationType::RegressionFrom {
                targets.insert(relation.target.clone());
            }
        }
    }
    for target in targets {
        if let Some(commit) = resolve_one(host, workspace, &target) {
            landed.insert(target, commit);
        }
    }
    landed
}

fn resolve_one<H: RunLifecycle + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    workspace: &Path,
    target: &str,
) -> Option<RegressionLandedCommit> {
    if let Some(sha) = host
        .get_task_history(target)
        .ok()
        .and_then(|history| landed_commit_from_history(&history))
        && let Some(subject) =
            commit_subject(&host.run_settings().execution.delivery, workspace, &sha)
    {
        return Some(RegressionLandedCommit { sha, subject });
    }
    let marker = format!("[{target}]");
    // This fallback requires the marker in the commit's own subject, beyond
    // the subject/body/trailer ownership used for dependency delivery.
    commits_matching(
        &host.run_settings().execution.delivery,
        workspace,
        &marker,
        &["HEAD"],
        None,
    )
    .ok()?
    .into_iter()
    .find_map(|sha| {
        let subject = commit_subject(&host.run_settings().execution.delivery, workspace, &sha)?;
        subject
            .contains(&marker)
            .then_some(RegressionLandedCommit { sha, subject })
    })
}

fn commit_subject(process_env: &dyn VcsEnvironment, workspace: &Path, sha: &str) -> Option<String> {
    let subject = git_output(process_env, workspace, &["show", "-s", "--format=%s", sha]).ok()?;
    let subject = subject.trim().to_string();
    (!subject.is_empty()).then_some(subject)
}

/// The landed commit a target's history records: an owner
/// `landing_completed` note, else the latest transition into `done` with
/// verified pull-request merge evidence (`external_merge_settled` typed
/// decision or legacy note, else an owner PR completion note).
fn landed_commit_from_history(history: &[TaskHistoryEntry]) -> Option<String> {
    history.iter().rev().find_map(|entry| {
        if entry.event == LANDING_COMPLETED_EVENT {
            return LandingCompletedNote::from_history_entry(entry)?
                .landed_commit()
                .map(ToOwned::to_owned);
        }
        if entry.to_status != Some(TaskStatus::Done) {
            return None;
        }
        if entry.event == EXTERNAL_MERGE_SETTLED_EVENT {
            return ExternalMergeSettlementEvidence::from_history_entry(entry)
                .map(|evidence| evidence.merge_commit);
        }
        let note = entry.note.as_deref()?;
        pull_request_delivery(note).map(ToOwned::to_owned)
    })
}

fn pull_request_delivery(note: &str) -> Option<&str> {
    let (_, delivery) = note.rsplit_once("; delivered by pull request #")?;
    let (_, commit) = delivery.split_once(" merged as ")?;
    let commit = commit.trim();
    (commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(commit)
}
