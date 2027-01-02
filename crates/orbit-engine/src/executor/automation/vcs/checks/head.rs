//! Read failed-check evidence for a pull request repair.

use orbit_types::workflow::PrAutoFixFailedCheck;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

use super::annotations::{source_annotations, verify_candidate_paths};
use super::changed_path::candidate_changed_paths;
use super::dependency_excerpt::{DependencyProofScope, dependency_repair_excerpt};
use super::jobs::{
    answers, commit_jobs, concluded_stopped, dependency_only_log, excerpt, exclusive_awaited_stop,
    failed_step, handoff_step_set, infrastructure_evidence, job_label, unsuccessful,
};
use super::log::{CheckReadGap, DeferredLogRead, prerequisite_log};
use crate::context::RuntimeHostRunSettings;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::ci::log_signature::error_signature;
use crate::executor::automation::vcs::git::git_output;
use crate::executor::automation::vcs::pr::RequiredChecks;

/// What the failed checks on a pull request's head show an `--auto-fix`
/// watcher, read with the same job and log answers the landing uses.
pub(in crate::executor::automation::vcs) enum HeadCheckEvidence {
    /// Every failed check is a workflow job whose log was read and shows no
    /// runner or network failure, or a required check run outside a workflow
    /// whose authenticated annotations name source failures: hand it to a
    /// repair with this evidence and the retained provider answers.
    Repair {
        evidence: String,
        annotations: Vec<Value>,
        /// The workflow-job failures read from their logs, with their
        /// normalized signatures. Annotation-only checks are not listed.
        failures: Vec<PrAutoFixFailedCheck>,
        /// Every failed check is in `failures` with a diagnostic of its own,
        /// and none cites a file the candidate changed.
        outside_candidate: bool,
    },
    /// Not a failure a code repair can clear, or not one this read could
    /// establish, for this reason.
    Stop(String),
    /// The failed job's log shows the runner or the network failed, not the
    /// candidate. The watcher holds this; it does not admit a code repair.
    Infrastructure(String),
    /// The check log could not be read conclusively, so no repair is known
    /// to clear the failure.
    Inconclusive(String),
    /// The cited failure needs the base's own result before any repair.
    WaitForBase(String),
    /// The provider throttled the failed job's log read. Nothing was read,
    /// so this is no evidence; the caller's policy decides whether the same
    /// pinned read may repeat.
    ReadDeferred(DeferredLogRead),
}

/// One read of a pull request head's failed checks for a repair: the
/// owner tasks, the PR and its head, the failed and required checks, and
/// `dependency_context`, the head branch and accepted base a dependency
/// proof binds to.
pub(in crate::executor::automation::vcs) struct HeadCheckRead<'a> {
    pub(in crate::executor::automation::vcs) workspace: &'a Path,
    pub(in crate::executor::automation::vcs) tasks: &'a [String],
    pub(in crate::executor::automation::vcs) pr: &'a str,
    pub(in crate::executor::automation::vcs) head: &'a str,
    pub(in crate::executor::automation::vcs) base_branch: Option<&'a str>,
    pub(in crate::executor::automation::vcs) failed: &'a [(Option<String>, String)],
    pub(in crate::executor::automation::vcs) required: &'a RequiredChecks,
    pub(in crate::executor::automation::vcs) allow_suspect_repair: bool,
    pub(in crate::executor::automation::vcs) deadline_ms: Option<u64>,
    pub(in crate::executor::automation::vcs) dependency_context: Option<(&'a str, &'a str)>,
}

/// Resolve the accepted base revision a dependency proof binds to: the merge
/// base of `head` and `origin/<base_branch>`.
pub(in crate::executor::automation::vcs) fn dependency_base<H: RuntimeHostRunSettings + ?Sized>(
    host: &H,
    workspace: &Path,
    head: &str,
    base_branch: Option<&str>,
) -> Option<String> {
    let base = base_branch?;
    git_output(
        &host.run_settings().execution.delivery,
        workspace,
        &["merge-base", head, &format!("refs/remotes/origin/{base}")],
    )
    .ok()
}

/// Read the failed jobs behind `failed` on `head`, the exact commit the
/// rollup reported, so the evidence a repair receives is bound to it.
///
/// A required check run outside a workflow is attributed to code only by
/// its own source failure annotations ([`annotations`](super::annotations));
/// any other check no workflow job answers (an external status, a policy
/// gate) is not. An unreadable job or log proves nothing and stops without a
/// repair. A log that shows the runner or the network failing is not the
/// candidate's: it is [`HeadCheckEvidence::Infrastructure`], so the watcher
/// can hold it instead of failing the run.
/// Independent job recovery requires repeated-failure evidence for an untouched
/// file. Auto-fix sets `allow_suspect_repair`: suspicion does not gate its repair
/// admission; its caller separately preserves the known-red-base hold. A log read the
/// provider throttled is [`HeadCheckEvidence::ReadDeferred`]; `deadline_ms`,
/// when set, bounds the log read by the completion's absolute deadline.
pub(in crate::executor::automation::vcs) fn head_check_evidence<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    read: HeadCheckRead<'_>,
) -> HeadCheckEvidence {
    let HeadCheckRead {
        workspace,
        tasks,
        pr,
        head,
        base_branch,
        failed,
        required,
        allow_suspect_repair,
        deadline_ms,
        dependency_context,
    } = read;
    let jobs = match commit_jobs(host, workspace, head) {
        Ok(jobs) => jobs,
        Err(error) => {
            return HeadCheckEvidence::Inconclusive(format!(
                "the jobs on head {head} could not be read: {error}"
            ));
        }
    };
    // [ORB-23813] Every failed job stopped in a declared dependency-handoff
    // step: CI could not hand a job its dependency's output. That is no
    // failure a code repair clears, readable log or not.
    if let Some((_, roots)) = handoff_step_set(
        &host.run_settings().pr_config.ci_handoff_steps,
        &jobs,
        failed,
    ) {
        let stopped = roots
            .iter()
            .map(|root| format!("'{}' ({})", root.check, root.signature))
            .collect::<Vec<_>>()
            .join(", ");
        return HeadCheckEvidence::Stop(format!(
            "every failed job on head {head} stopped in a dependency-handoff step \
             (workflow.ci_infrastructure_retry.handoff_steps): {stopped}; CI infrastructure, \
             not the candidate, failed"
        ));
    }
    let mut details = Vec::new();
    let mut waits = Vec::new();
    let mut annotations = Vec::new();
    let mut failures = Vec::new();
    let mut outside_candidate = true;
    let mut changed_paths: Option<Result<BTreeSet<String>, String>> = None;
    // Cancelled and timed-out jobs are not candidate failures. They stop
    // repair only when nothing else in the set is a source failure, so a
    // mixed failure is still classified from its log.
    let mut conclusion_stops = Vec::new();
    for check in failed {
        let label = match &check.0 {
            Some(workflow) => format!("{workflow} / {}", check.1),
            None => check.1.clone(),
        };
        let Some(job) = jobs
            .iter()
            .find(|job| unsuccessful(job) && answers(job, check))
        else {
            match source_annotations(host, workspace, pr, head, check, required, deadline_ms) {
                Ok(found) => {
                    let changed = changed_paths.get_or_insert_with(|| {
                        let base = resolved_base_commit(
                            host,
                            workspace,
                            head,
                            base_branch,
                            dependency_context,
                        )?;
                        candidate_changed_paths(
                            &host.run_settings().execution.delivery,
                            workspace,
                            &base,
                            head,
                        )
                        .map_err(|error| error.to_string())
                    });
                    if let Err(gap) = verify_candidate_paths(
                        &found.paths,
                        changed.as_ref().map_err(String::as_str),
                    ) {
                        return HeadCheckEvidence::Stop(format!(
                            "no failed workflow job on head {head} answers check '{label}', and \
                             its annotations do not establish a source failure ({gap}), so it is \
                             not a failure a code repair is known to clear"
                        ));
                    }
                    details.push(found.detail);
                    annotations.push(found.provider);
                    continue;
                }
                Err(gap) => {
                    return HeadCheckEvidence::Stop(format!(
                        "no failed workflow job on head {head} answers check '{label}', and its \
                         annotations do not establish a source failure ({gap}), so it is not a \
                         failure a code repair is known to clear"
                    ));
                }
            }
        };
        let (Some(run_id), Some(job_id)) = (job.run_id.number(), job.job_id.number()) else {
            return HeadCheckEvidence::Stop(format!(
                "the failed job behind check '{label}' reported no identity"
            ));
        };
        if let Some(conclusion) = concluded_stopped(job) {
            conclusion_stops.push(format!(
                "the job '{label}' concluded {conclusion}: the runner stopped the job, not the candidate"
            ));
            continue;
        }
        let log = match prerequisite_log(host, workspace, head, job, run_id, job_id, deadline_ms) {
            Ok(log) => log,
            Err(CheckReadGap::Deferred(deferred)) => {
                return HeadCheckEvidence::ReadDeferred(*deferred);
            }
            Err(CheckReadGap::Unavailable(reason)) => {
                return HeadCheckEvidence::Inconclusive(reason);
            }
        };
        if let Some(evidence) = infrastructure_evidence(host, &log) {
            return HeadCheckEvidence::Infrastructure(format!(
                "the log of '{}' shows `{evidence}`: the runner or the network failed, not \
                 the candidate",
                job_label(job)
            ));
        }
        if exclusive_awaited_stop(&log).is_some() {
            conclusion_stops.push(format!(
                "the log of '{}' shows only that a job it awaited was cancelled or timed out, \
                 not a candidate failure",
                job_label(job)
            ));
            continue;
        }
        let signature = error_signature(&log, failed_step(job));
        if signature.step_fallback {
            return HeadCheckEvidence::Inconclusive(format!(
                "the log of '{}' names no emitted diagnostic, only the failed step",
                job_label(job)
            ));
        }
        if !allow_suspect_repair {
            match super::suspect::watcher_suspicion(
                host,
                workspace,
                tasks,
                head,
                base_branch,
                super::suspect::LoggedFailure {
                    job,
                    log: &log,
                    signature: &signature.text,
                },
                pr.parse::<u64>().ok(),
            ) {
                Ok(Some(reason)) => {
                    waits.push(reason);
                    continue;
                }
                Err(reason) => return HeadCheckEvidence::Stop(reason),
                Ok(None) => {}
            }
        }
        let dependency = log.contains("orbit-dependency-evidence:").then(|| {
            let ((branch, accepted), base) = dependency_context
                .zip(base_branch)
                .ok_or("the PR and base context needed for dependency proof is unavailable")?;
            dependency_repair_excerpt(
                host,
                DependencyProofScope {
                    workspace,
                    pr,
                    head,
                    head_branch: branch,
                    base_branch: base,
                    accepted_base: accepted,
                },
                job,
                deadline_ms,
            )
        });
        let (log_excerpt, dependency_note) = match dependency {
            Some(Ok(leaf)) => (leaf, String::new()),
            Some(Err(reason)) if dependency_only_log(&log) => (
                excerpt(&log),
                format!("; dependency evidence unavailable because {reason}"),
            ),
            _ => (excerpt(&log), String::new()),
        };
        // A job that only reports the dependency it waited on has no
        // diagnostic of its own to compare with another pull request's.
        outside_candidate = outside_candidate
            && !dependency_only_log(&log)
            && dependency_context.is_some_and(|(_, accepted_base)| {
                super::suspect::cites_changed_candidate(
                    &host.run_settings().execution.delivery,
                    workspace,
                    head,
                    accepted_base.trim(),
                    &log,
                )
                .is_ok_and(|cites| !cites)
            });
        failures.push(PrAutoFixFailedCheck {
            check: job_label(job),
            step: failed_step(job).to_string(),
            signature: signature.text.clone(),
        });
        details.push(format!(
            "'{}' failed in step `{}` on head {head} (run {run_id}, job {job_id}) with signature `{}`{dependency_note}; log excerpt:\n{log_excerpt}",
            job_label(job),
            failed_step(job),
            signature.text,
        ));
    }
    if !waits.is_empty() {
        return HeadCheckEvidence::WaitForBase(waits.join("; "));
    }
    if details.is_empty() {
        if !conclusion_stops.is_empty() {
            return HeadCheckEvidence::Stop(conclusion_stops.join("; "));
        }
        return HeadCheckEvidence::Stop(format!("the rollup names no failed check on head {head}"));
    }
    HeadCheckEvidence::Repair {
        evidence: details.join("\n"),
        annotations,
        outside_candidate: outside_candidate && failures.len() == failed.len(),
        failures,
    }
}

fn resolved_base_commit<H: RuntimeHostRunSettings + ?Sized>(
    host: &H,
    workspace: &Path,
    head: &str,
    base_branch: Option<&str>,
    dependency_context: Option<(&str, &str)>,
) -> Result<String, String> {
    if let Some((_, accepted_base)) = dependency_context {
        let trimmed = accepted_base.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    let branch = base_branch
        .map(|branch| branch.strip_prefix("origin/").unwrap_or(branch).trim())
        .filter(|branch| !branch.is_empty())
        .ok_or("the candidate's base branch is unavailable")?;
    let env = &host.run_settings().execution.delivery;
    let tip = git_output(
        env,
        workspace,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/remotes/origin/{branch}^{{commit}}"),
        ],
    )
    .or_else(|_| {
        git_output(
            env,
            workspace,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{branch}^{{commit}}"),
            ],
        )
    })
    .map_err(|error| format!("the candidate's base commit could not be read: {error}"))?;
    let base = git_output(env, workspace, &["merge-base", head, tip.trim()])
        .map_err(|error| format!("the candidate's base merge-base could not be read: {error}"))?;
    Ok(base.trim().to_string())
}
