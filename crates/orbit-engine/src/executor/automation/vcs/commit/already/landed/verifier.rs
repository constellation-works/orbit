//! The already-landed verifier: the worker's claim against Git identity, scope and checks.

use orbit_common::OrbitError;
use orbit_types::task::Task;
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::handoff::{
    AlreadyLandedEvidence as Evidence, already_landed_scope as scope,
};
use serde_json::{Value, json};
use std::path::Path;

use super::check::verify_checks;
use super::scope::{
    ScopeChange, comments_appended_since, scope_changed, scope_mismatch_after_run_widening,
    shape_hints, task_with_absorbed_anchors, verify_covering_scope,
};
use crate::context::{HostEnvironment, RunLifecycle};
use crate::executor::automation::vcs::commit::checkpoint::pinned_object_id;
use crate::executor::automation::vcs::commit::clean_tree::{Specification, Verifier};
use crate::executor::automation::vcs::commit::delivery_marker::delivery_markers;
use crate::executor::automation::vcs::commit::no_diff;
use crate::executor::automation::vcs::commit::retry_lineage::{
    LineageStep, LineageStop, RETRY_LINEAGE_MAX_HOPS, RetryLineage,
};
use crate::executor::automation::vcs::git;

pub(in crate::executor::automation::vcs::commit) const ARTIFACT: &str = "already-landed.json";

/// Checkpoint decision for a verified covering delivery.
pub(in crate::executor::automation::vcs::commit) const DECISION: &str = "verified_already_landed";

pub(in crate::executor::automation::vcs::commit) struct AlreadyLanded;

impl AlreadyLanded {
    fn verify_evidence<H: RunLifecycle + HostEnvironment + ?Sized>(
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
        tested_head: &str,
        supplied_regression_from: &[String],
        scope_change: ScopeChange,
    ) -> Result<Value, OrbitError> {
        let report = Self::artifact(host, &task.id, ARTIFACT)?;
        let evidence: Evidence = serde_json::from_slice(&report.content).map_err(|error| {
            let diagnostic = error.to_string();
            let hints = shape_hints(&diagnostic, &report.content);
            Self::refused(format!("invalid {ARTIFACT}: {diagnostic}{hints}"))
        })?;
        if evidence.schema_version != 1
            || evidence.task_id != task.id
            || evidence.covering_task_id.trim().is_empty()
        {
            return Err(Self::refused(
                "evidence must identify this task and a covering delivery",
            ));
        }
        let comments = host.get_task_comments(&task.id)?;
        if let Some(comparable) = scope_mismatch_after_run_widening(
            host,
            &evidence.scope,
            task,
            &comments,
            supplied_regression_from,
            run_id,
        )? {
            let expected_scope = scope(&comparable, &comments);
            let refused = Self::refused(scope_changed(&evidence.scope, &expected_scope));
            // Comments appended after capture make the evidence stale, not wrong,
            // at the commit step too. Any other drift still fails the step.
            let stale = matches!(scope_change, ScopeChange::StaleEvidence)
                || comments_appended_since(
                    &evidence.scope,
                    &comparable,
                    &comments,
                    supplied_regression_from,
                );
            return Err(match (stale, refused) {
                (true, OrbitError::Execution(message)) => OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: DeliveryRefusal::EvidenceStale,
                    message,
                },
                (_, refused) => refused,
            });
        }
        if !run_in_lineage(host, run_id, &evidence.run_id)? {
            return Err(Self::refused(
                "validation belongs to a different run; capture checks in this run or its recorded retry lineage",
            ));
        }
        let head = pinned_object_id(&evidence.tested_head)?;
        let covering = pinned_object_id(&evidence.covering_commit)?;
        if head != tested_head {
            return Err(Self::refused("tested HEAD is not the owner-observed base"));
        }

        let process_env = host.run_settings().execution.delivery.clone();
        git::git_success(
            &process_env,
            workspace,
            &[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                &covering,
                &head,
            ],
        )
        .map_err(|error| {
            Self::refused(format!(
                "covering commit is not a verified ancestor of tested HEAD: {error}"
            ))
        })?;
        let message = git::git_output(
            &process_env,
            workspace,
            &[
                "--no-replace-objects",
                "show",
                "-s",
                "--format=%B",
                &covering,
            ],
        )?;
        if !delivery_markers(&message).contains(&format!("[{}]", evidence.covering_task_id)) {
            return Err(Self::refused(
                "covering commit has no matching task delivery marker",
            ));
        }
        // Verify against local anchors from this run's absorbed candidate
        // when the declaration is empty. A declaration that is already
        // present stays as the task recorded it. Nothing is persisted until
        // every check has passed, so a refusal leaves the task untouched.
        let absorbed = task_with_absorbed_anchors(host, task, workspace, run_id, &head, &covering)?;
        verify_covering_scope(
            &host.run_settings().execution.delivery,
            &absorbed.task,
            workspace,
            &covering,
            &head,
        )?;
        let validation_provenance = verify_checks(host, &evidence, task)?;
        absorbed.record(host, task, workspace, run_id);

        Ok(json!({
            "phase": "commit",
            "decision": DECISION,
            "committed": false,
            "skipped_no_diff_expected": true,
            "task_id": task.id,
            "job_run_id": run_id,
            "base_sha": head,
            "already_landed": evidence,
            "validation_provenance": validation_provenance,
        }))
    }
}

impl Verifier for AlreadyLanded {
    const SPEC: Specification = Specification {
        decision: DECISION,
        evidence_key: "already_landed",
        refusal_prefix: "already_landed_unverified",
        head_changed: "tested HEAD changed; rerun required validation on the pinned current HEAD",
        dirty_tree: "worktree is no longer clean; deliver or reconcile the pending changes",
        missing_artifact_suffix: "; attach structured landing proof and required validation logs",
        task_count: "already-landed completion requires exactly one task",
        evidence_changed: "accepted landing evidence changed; rerun the commit verification step",
    };

    fn check_artifacts<H: RunLifecycle + ?Sized>(host: &H, task: &Task) -> Result<(), OrbitError> {
        if host.get_task_artifact(&task.id, ARTIFACT)?.is_none()
            && host
                .get_task_artifact(&task.id, no_diff::ARTIFACT)?
                .is_none()
        {
            return Err(Self::refused(format!(
                "missing task artifact {ARTIFACT} or {no_diff}; for a task that correctly changed nothing, attach {no_diff} naming this task, its run or retry lineage, the pinned HEAD as tested_head, a reason, and zero-exit validation logs carrying run_id, tested_head, command, exit_code and output; for work a covering commit delivered, attach {ARTIFACT} with structured landing proof and required validation logs",
                no_diff = no_diff::ARTIFACT,
            )));
        }
        Ok(())
    }

    fn verify_at_revision<H: RunLifecycle + HostEnvironment + ?Sized>(
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
        tested_head: &str,
    ) -> Result<Value, OrbitError> {
        Self::verify_at_revision_with_supplied_regression_from(
            host,
            task,
            workspace,
            run_id,
            tested_head,
            &[],
        )
    }

    fn verify_at_revision_with_supplied_regression_from<
        H: RunLifecycle + HostEnvironment + ?Sized,
    >(
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
        tested_head: &str,
        supplied_regression_from: &[String],
    ) -> Result<Value, OrbitError> {
        Self::verify_evidence(
            host,
            task,
            workspace,
            run_id,
            tested_head,
            supplied_regression_from,
            ScopeChange::Fails,
        )
    }

    /// The owner's recheck of a handoff's pinned evidence. A task whose scope
    /// changed after the evidence was captured is a deliberate, typed
    /// [`DeliveryRefusal::EvidenceStale`], so the owner's landing holds the
    /// candidate in review; every other refusal keeps its plain failure.
    fn verify_handoff_at_revision_with_supplied_regression_from<
        H: RunLifecycle + HostEnvironment + ?Sized,
    >(
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
        checkpoint: &Value,
        supplied_regression_from: &[String],
    ) -> Result<(), OrbitError> {
        let head = checkpoint["base_sha"].as_str().unwrap_or_default();
        let checked = Self::verify_evidence(
            host,
            task,
            workspace,
            run_id,
            head,
            supplied_regression_from,
            ScopeChange::StaleEvidence,
        )?;
        Self::compare_checkpoint(checkpoint, &checked)
    }
}

/// Whether `evidence_run` is the current run or a run in its recorded retry
/// lineage. Shared with the no-diff verifier.
pub(in crate::executor::automation::vcs::commit) fn run_in_lineage<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    evidence_run: &str,
) -> Result<bool, OrbitError> {
    let is_evidence = |id: &str| !evidence_run.is_empty() && id == evidence_run;
    if is_evidence(run_id) {
        return Ok(true);
    }
    let Some(run) = host.get_job_run(run_id)? else {
        return Ok(false);
    };
    // Matches the current run and at most `RETRY_LINEAGE_MAX_HOPS - 1`
    // ancestors by the id their descendant names, stored or not.
    let mut lineage = RetryLineage::any_job(&run);
    for _ in 1..RETRY_LINEAGE_MAX_HOPS {
        match lineage.step(host)? {
            LineageStep::Ancestor(source, _) if is_evidence(&source) => return Ok(true),
            LineageStep::Ancestor(..) => {}
            LineageStep::Stop(LineageStop::Missing(source)) => return Ok(is_evidence(&source)),
            LineageStep::Stop(_) => return Ok(false),
        }
    }
    Ok(false)
}
