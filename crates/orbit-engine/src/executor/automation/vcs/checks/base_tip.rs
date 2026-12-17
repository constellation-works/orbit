//! Known-red evidence from the base branch's latest push jobs, read back
//! along its first-parent history from the tip.

use orbit_types::workflow::PrAutoFixBaseRed;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

use super::base_update::contains;
use super::jobs::{
    answers, commit_jobs, excerpt, failed_step, infrastructure_evidence, same_job, unsuccessful,
};
use super::log::{CheckReadGap, prerequisite_log};
use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::ci::log_signature::error_signature;
use crate::executor::automation::vcs::git::git_output;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::operations::{
    CiCommitJobEvidence, CiCommitJobsAnswer, CiJobConclusion, CiJobStatus,
};

/// Base commits, the starting one included, read for a job that ran to a
/// result before the evidence counts as missing.
const BASE_WALK_LIMIT: usize = 8;

/// The base branch's latest push jobs, read once per commit in one call.
struct BaseHistory<'a, H: ?Sized> {
    host: &'a H,
    workspace: &'a Path,
    base_branch: &'a str,
    jobs: HashMap<String, Option<Vec<CiCommitJobEvidence>>>,
}

impl<H: HostEnvironment + ?Sized> BaseHistory<'_, H> {
    /// The newest commit, from `start` back along first-parent history and
    /// at most [`BASE_WALK_LIMIT`] commits, whose `job` ran to success or
    /// failure, with that job. `None` when a same job has not concluded,
    /// a commit lists that job more than once, a listing or the history
    /// cannot be read, or no commit in the bound ran it to a result.
    fn decisive(
        &mut self,
        process_env: &dyn VcsEnvironment,
        start: &str,
        job: &CiCommitJobEvidence,
    ) -> Option<(String, CiCommitJobEvidence)> {
        let limit = format!("--max-count={BASE_WALK_LIMIT}");
        let commits = git_output(
            process_env,
            self.workspace,
            &["rev-list", "--first-parent", &limit, start],
        )
        .ok()?;
        for commit in commits.split_whitespace() {
            let (host, workspace, base_branch) = (self.host, self.workspace, self.base_branch);
            let jobs = self
                .jobs
                .entry(commit.to_string())
                .or_insert_with(|| latest_push_jobs(host, workspace, commit, base_branch))
                .as_deref()?;
            let matching = jobs
                .iter()
                .filter(|candidate| same_job(candidate, job))
                .collect::<Vec<_>>();
            match matching.as_slice() {
                [] => {}
                [found] if found.status.value() != Some(&CiJobStatus::Completed) => return None,
                [found]
                    if matches!(
                        found.conclusion.value(),
                        Some(CiJobConclusion::Success | CiJobConclusion::Failure)
                    ) =>
                {
                    return Some((commit.to_string(), (*found).clone()));
                }
                [_] => {}
                _ => return None,
            }
        }
        None
    }
}

/// The base either still fails a required check or supplies refresh evidence.
#[derive(Clone, Copy)]
enum BaseTipKind {
    KnownRed,
    Refresh,
}

impl BaseTipKind {
    fn path(self) -> &'static str {
        match self {
            Self::KnownRed => "known_red_base",
            Self::Refresh => "base_refresh",
        }
    }
}

enum BaseJobOutcome {
    Passed {
        job: CiCommitJobEvidence,
        fork_point_failed: bool,
    },
    Failed {
        job: CiCommitJobEvidence,
        signature: String,
        log_excerpt: String,
    },
}

struct BaseTipCheck {
    failed_job: CiCommitJobEvidence,
    base_commit: String,
    outcome: BaseJobOutcome,
}

impl BaseTipCheck {
    fn to_json(&self) -> Value {
        match &self.outcome {
            BaseJobOutcome::Passed {
                job,
                fork_point_failed,
            } => json!({
                "failed_job": self.failed_job,
                "passing_job": job,
                "base_commit": self.base_commit,
                "fork_point_failed": fork_point_failed,
            }),
            BaseJobOutcome::Failed {
                job,
                signature,
                log_excerpt,
            } => json!({
                "failed_job": self.failed_job,
                "base_job": job,
                "base_commit": self.base_commit,
                "signature": signature,
                "log_excerpt": log_excerpt,
            }),
        }
    }
}

/// Reusable job evidence from comparing a failed head with the base tip.
pub(in crate::executor::automation::vcs) struct BaseTipOutcome {
    kind: BaseTipKind,
    head: String,
    tip: String,
    branch: String,
    fork_point: Option<String>,
    checks: Vec<BaseTipCheck>,
}

impl BaseTipOutcome {
    pub(in crate::executor::automation::vcs) fn is_refresh(&self) -> bool {
        matches!(self.kind, BaseTipKind::Refresh)
    }

    pub(in crate::executor::automation::vcs) fn tip(&self) -> &str {
        &self.tip
    }

    pub(in crate::executor::automation::vcs) fn branch(&self) -> &str {
        &self.branch
    }

    /// Serialize the established base-tip evidence format.
    pub(in crate::executor::automation::vcs) fn to_json(&self) -> Value {
        json!({
            "failed_head": self.head,
            "landed_base": self.tip,
            "base_branch": self.branch,
            "source": "latest_push",
            "checks": self.checks_json(),
            "path": self.kind.path(),
        })
    }

    pub(in crate::executor::automation::vcs) fn red_record(&self) -> Option<PrAutoFixBaseRed> {
        (!self.is_refresh()).then(|| PrAutoFixBaseRed {
            failed_head: self.head.clone(),
            reason: None,
            landed_base: Some(self.tip.clone()),
            base_branch: Some(self.branch.clone()),
            source: Some("latest_push".into()),
            checks: Some(self.checks_json()),
            path: Some(self.kind.path().into()),
        })
    }

    pub(in crate::executor::automation::vcs) fn base_red_reason(&self) -> String {
        format!(
            "base_red: required failures also fail on current base {}, so no repair agent runs",
            json!(self.tip)
        )
    }

    /// A refresh proves inheritance only when every check failed at the fork point.
    pub(super) fn inherited_fork_point(&self) -> Option<&str> {
        if !self.checks.iter().all(|check| {
            matches!(
                check.outcome,
                BaseJobOutcome::Passed {
                    fork_point_failed: true,
                    ..
                }
            )
        }) {
            return None;
        }
        self.fork_point.as_deref()
    }

    pub(super) fn failed_jobs(&self) -> impl Iterator<Item = &CiCommitJobEvidence> {
        self.checks.iter().map(|check| &check.failed_job)
    }

    pub(super) fn inherited_json(&self, fork_point: &str) -> Value {
        json!({
            "fork_point": fork_point,
            "landed_base": self.tip,
            "checks": self.checks_json(),
        })
    }

    fn checks_json(&self) -> Vec<Value> {
        self.checks.iter().map(BaseTipCheck::to_json).collect()
    }
}

/// Compare every required failure with the base's latest push jobs. A green
/// base needs no historical fork-point logs. A red base needs the same
/// emitted diagnostic; sharing a job name alone is not enough to suppress a
/// candidate repair.
///
/// Each failed check is judged on the newest commit, from the current tip
/// back along the base branch's first-parent history and at most
/// [`BASE_WALK_LIMIT`] commits, whose same job ran to success or failure. A
/// commit whose CI skipped the job (a docs-only or change-scoped commit) or
/// lists no such job says nothing about it, so the read moves to its first
/// parent. A same job that has not concluded stops the read: it is the
/// answer the watcher waits for.
///
/// A green base commit is not proof that the base fixed that one failure.
/// When the head's fork point, read back the same way, also passed the same
/// job, the failure is the candidate's: that check adds no refresh evidence
/// and does not end the comparison. A required sibling that fails on the
/// base with the same diagnostic is still a known-red base, and it wins.
/// A known-red result's entries cover the examined checks that are not
/// candidate-owned. A check the fork point and the base both passed is the
/// candidate's and has no entry, even beside a red sibling. A red entry
/// (`base_job`, `signature`, `base_commit`) proves the base fails that check
/// with the head's normalized diagnostic. A `passing_job` entry proves only
/// that the base passed the check while the fork point did not pass it; it
/// proves no inherited failure, so consumers name the red entries alone. A
/// base refresh still merges the tip, which contains every green commit it
/// names, as one clean merge rather than a rebase. The reservation and ledger
/// stay those of a green tip, and a conflicting merge is left to ordinary
/// conflict recovery.
///
/// The result is `None`, so the watcher decides, when no check is
/// known-red and any of these holds: every required failure was
/// candidate-owned, at least one was (a green-base sibling must not spend
/// the base update, including when that update is already reserved), or the
/// tip is already contained in the head. An unreadable or undecided
/// fork-point history on a green base that no candidate-owned check
/// accompanies keeps the refresh. A pending base job, no job that ran to a
/// result within the bound, an ambiguous or unreadable listing, a different
/// diagnostic, or a transient log still returns `None` for the whole call;
/// for a failure the base already fails the same way,
/// [`unmoved_red_base`](super::unmoved_red_base) then holds instead of
/// admitting a repair. Log-read failures instead return a typed gap: throttles
/// retain the exact prerequisite identity and all reads share deadline_ms.
pub(in crate::executor::automation::vcs) fn base_tip_check_evidence<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    head: &str,
    base_branch: &str,
    tip: &str,
    failed: &[(Option<String>, String)],
    deadline_ms: Option<u64>,
) -> Result<Option<BaseTipOutcome>, CheckReadGap> {
    let Ok(jobs) = commit_jobs(host, workspace, head) else {
        return Ok(None);
    };
    let mut history = BaseHistory {
        host,
        workspace,
        base_branch,
        jobs: HashMap::new(),
    };
    let mut fork_point = None;
    let mut evidence = Vec::new();
    let mut red = false;
    // A check the fork point and the base both passed is the candidate's.
    // Remember it and keep reading. Returning here dropped a known-red
    // sibling, and completion then spent a repair on that inherited failure.
    let mut candidate_owned = false;
    for check in failed {
        let Some(job) = jobs
            .iter()
            .find(|job| unsuccessful(job) && answers(job, check))
        else {
            return Ok(None);
        };
        // Ambiguous workflow names, pending jobs and a history with no
        // result prove neither a passing base nor an inherited failure.
        let Some((base_commit, base_job)) =
            history.decisive(&host.run_settings().execution.delivery, tip, job)
        else {
            return Ok(None);
        };
        if base_job.conclusion.value() == Some(&CiJobConclusion::Success) {
            let fork_point = fork_point.get_or_insert_with(|| {
                git_output(
                    &host.run_settings().execution.delivery,
                    workspace,
                    &["merge-base", head, tip],
                )
                .ok()
                .map(|fork_point| fork_point.trim().to_string())
            });
            let fork_job = fork_point.as_deref().and_then(|fork_point| {
                history.decisive(&host.run_settings().execution.delivery, fork_point, job)
            });
            if fork_job.as_ref().is_some_and(|(_, fork_point_job)| {
                fork_point_job.conclusion.value() == Some(&CiJobConclusion::Success)
            }) {
                candidate_owned = true;
                continue;
            }
            let fork_failed = fork_job.is_some_and(|(_, fork_job)| {
                fork_job.conclusion.value() == Some(&CiJobConclusion::Failure)
            });
            evidence.push(BaseTipCheck {
                failed_job: job.clone(),
                base_commit,
                outcome: BaseJobOutcome::Passed {
                    job: base_job,
                    fork_point_failed: fork_failed,
                },
            });
            continue;
        }
        let (Some(run), Some(id), Some(base_run), Some(base_id)) = (
            job.run_id.number(),
            job.job_id.number(),
            base_job.run_id.number(),
            base_job.job_id.number(),
        ) else {
            return Ok(None);
        };
        let log = prerequisite_log(host, workspace, head, job, run, id, deadline_ms)?;
        let base_log = prerequisite_log(
            host,
            workspace,
            head,
            &base_job,
            base_run,
            base_id,
            deadline_ms,
        )?;
        if infrastructure_evidence(host, &log).is_some()
            || infrastructure_evidence(host, &base_log).is_some()
        {
            return Ok(None);
        }
        let signature = error_signature(&log, failed_step(job));
        let base_signature = error_signature(&base_log, failed_step(&base_job));
        if signature.step_fallback
            || base_signature.step_fallback
            || signature.text != base_signature.text
        {
            return Ok(None);
        }
        red = true;
        evidence.push(BaseTipCheck {
            failed_job: job.clone(),
            base_commit,
            outcome: BaseJobOutcome::Failed {
                job: base_job,
                signature: signature.text,
                log_excerpt: excerpt(&log),
            },
        });
    }
    // No known-red check, and either nothing to refresh or a candidate-owned
    // failure that must keep the ordinary repair. A green-base sibling alone
    // would be a base refresh; beside a candidate-owned check it is not.
    if evidence.is_empty()
        || (!red
            && (candidate_owned
                || contains(
                    &host.run_settings().execution.delivery,
                    workspace,
                    tip,
                    head,
                )))
    {
        return Ok(None);
    }
    Ok(Some(BaseTipOutcome {
        kind: if red {
            BaseTipKind::KnownRed
        } else {
            BaseTipKind::Refresh
        },
        head: head.to_string(),
        tip: tip.to_string(),
        branch: base_branch.to_string(),
        fork_point: fork_point.flatten(),
        checks: evidence,
    }))
}

/// The jobs of the latest push run of each workflow on `commit` of
/// `base_branch`; `None` when they could not be read.
fn latest_push_jobs<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    commit: &str,
    base_branch: &str,
) -> Option<Vec<CiCommitJobEvidence>> {
    let response = host
        .run_private_vcs_operation(
            operations::CI_COMMIT_JOBS,
            json!({"commit":commit,"workspace_path":workspace,"latest_push_branch":base_branch}),
        )
        .ok()?;
    CiCommitJobsAnswer::decode_response(response).map(|answer| answer.jobs)
}
