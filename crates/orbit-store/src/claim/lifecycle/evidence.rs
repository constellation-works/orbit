use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::io::atomic_write_bytes;
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactManifestV2, TASK_ARTIFACT_SCHEMA_VERSION,
    TASK_ARTIFACTS_DIR_NAME, TASK_COMMENTS_FILE_NAME, TaskArtifact, TaskCommentRowV2, TaskRelation,
    TaskRelationType, push_external_ref_if_missing,
};
use orbit_types::workflow::automation::{COVERAGE_ARTIFACT, ClaimedSubmission};
use orbit_types::workflow::{
    REVIEW_REPORT_ARTIFACT, REVIEW_REPORT_HISTORY_ARTIFACT, ReviewReport, ReviewReportHistory,
    ReviewReportRevision,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::invalid;
use crate::boundary::TaskCommitIntent;
use crate::claim::TaskCoordination;
use crate::contract::{ClaimCommitEffects, ClaimEvidence, ClaimRun};
use crate::driver::file::task_bundle::{jsonl_valid_prefix_len, truncate_jsonl_file};
use crate::repository::task_bundle::{
    self, TaskBundleV2, TaskDocumentV2, normalize_v2_artifact_path, resolve_v2_artifact_file_path,
    task_from_bundle,
};

impl<B: std::ops::Deref<Target = crate::boundary::TaskCommitBoundary>> TaskCoordination<B> {
    /// Measure the failure's committed task, while its bundle is still locked,
    /// and stamp the receipt rows written by that same journal transaction.
    pub(crate) fn stamp_failure_revision(
        &self,
        rows: &mut [crate::contract::TaskCoordinationRow],
        bundle: &TaskBundleV2,
        intent: &TaskCommitIntent,
    ) -> Result<(), OrbitError> {
        let mut failed = bundle.clone();
        failed.envelope = intent.envelope.clone();
        failed.events.extend(intent.events.iter().cloned());
        failed
            .comments
            .extend(intent.evidence.comments.iter().cloned());
        if let Some(plan) = &intent.evidence.plan {
            failed.plan = plan.clone();
        }
        let comments = failed
            .comments
            .iter()
            .cloned()
            .map(crate::repository::task_bundle::task_comment_from_row)
            .collect::<Vec<_>>();
        let history = task_bundle::task_history_from_events(failed.events.clone());
        let task = task_from_bundle(failed);
        let revision = crate::contract::FinalRecoveryTaskRevision::of(&task, &comments, &history);
        for row in rows
            .iter_mut()
            .filter(|row| row.kind == super::codec::RECEIPT)
        {
            let mut receipt: super::MutationReceipt = super::decode(&row.payload_json)?;
            receipt.result.failure_revision = Some(revision.clone());
            row.payload_json = super::encode(&receipt)?;
        }
        Ok(())
    }

    pub(crate) fn prepare_claim_evidence(
        &self,
        intent: &mut TaskCommitIntent,
        bundle: &TaskBundleV2,
        evidence: &ClaimEvidence,
        binding: Option<&ClaimRun>,
        actor: &str,
        effects: &ClaimCommitEffects,
    ) -> Result<(), OrbitError> {
        // Only a host update may publish this record; release/failure
        // payloads are ordinary worker claims, not gate publications.
        if evidence.review_settlement.is_some()
            && (effects.worker_update.is_none() || evidence.comment.is_none())
        {
            return Err(invalid(
                "review settlement metadata requires a host verdict comment",
            ));
        }
        let origin = effects.execution_origin.as_ref();
        let record_actor = effects.claimed_submission.as_ref().map(|(_, run)| {
            use orbit_types::identity::{
                RecordActor, RecordActorKind, agent_from_model, provider_for_agent_family,
            };

            let mut record = RecordActor::new(RecordActorKind::JobRun, actor);
            record.job_run_id = Some(run.run_id.clone());
            record.task_id = Some(intent.task_id.clone());
            record.crew.clone_from(&evidence.crew);
            record.model.clone_from(&evidence.crew_model);
            record.provider = record
                .model
                .as_deref()
                .and_then(agent_from_model)
                .and_then(provider_for_agent_family)
                .map(ToOwned::to_owned);
            Box::new(record)
        });
        for event in &mut intent.events {
            if event.by == actor && event.actor.is_none() {
                event.actor.clone_from(&record_actor);
            }
        }
        if let Some(update) = &effects.worker_update {
            intent.evidence.plan = update.plan.clone();
            if let Some(context) = &update.context_files {
                intent.envelope.context_files = context.clone();
            }
            for reference in &update.external_refs {
                push_external_ref_if_missing(&mut intent.envelope.external_refs, reference.clone());
            }
            intent.envelope.validate()?;
        }
        for target in &effects.regression_from {
            // An existing link, classified or not, already records this culprit.
            if !intent.envelope.relations.iter().any(|relation| {
                relation.relation_type == TaskRelationType::RegressionFrom
                    && relation.target == *target
            }) {
                intent.envelope.relations.push(TaskRelation {
                    relation_type: TaskRelationType::RegressionFrom,
                    target: target.clone(),
                    regression: None,
                });
            }
        }
        if !effects.regression_from.is_empty() {
            intent.envelope.validate()?;
        }
        if let Some(run) = binding {
            intent.envelope.job_run_id = Some(run.run_id.clone());
            // A machine's display name never participates in ownership checks.
            intent.envelope.job_run_machine = origin.cloned();
        }
        intent.evidence.summary = evidence.summary.clone();
        let comments: Vec<(&str, &String)> = evidence
            .comment
            .iter()
            .map(|message| (actor, message))
            // An observation is automation's record, whoever settles the
            // claim: its author must never read as operator steering.
            .chain(
                effects
                    .observation_comments
                    .iter()
                    .map(|message| ("system", message)),
            )
            .collect();
        if !comments.is_empty() {
            let path = self
                .boundary
                .bundle_path(&intent.task_id)?
                .join(TASK_COMMENTS_FILE_NAME);
            intent.evidence.comments_len = Some(jsonl_valid_prefix_len(&path)?);
            let next = crate::repository::task_bundle::next_sequence(&bundle.comments, "C-");
            for (offset, (by, message)) in comments.into_iter().enumerate() {
                let comment = TaskCommentRowV2 {
                    actor: if offset == 0 && evidence.comment.is_some() {
                        record_actor.clone()
                    } else {
                        None
                    },
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    comment_id: format!("C-{:04}", next + offset),
                    at: Utc::now(),
                    by: by.into(),
                    body: message.clone(),
                    operation_id: None,
                };
                comment.validate()?;
                if offset == 0
                    && evidence.comment.is_some()
                    && let Some(settlement) = &evidence.review_settlement
                {
                    let entry = settlement.history_entry(comment.at, by);
                    let next_event =
                        crate::repository::task_bundle::next_sequence(&bundle.events, "EV-")
                            + intent.events.len();
                    intent.events.push(orbit_types::task::TaskEventRowV2 {
                        actor: None,
                        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                        event_id: format!("EV-{next_event:04}"),
                        at: entry.at,
                        by: entry.by,
                        event_type: entry.event,
                        note: entry.note,
                        from_status: None,
                        to_status: None,
                        operation_id: None,
                        decision: entry.decision,
                        surface: None,
                        caller: None,
                    });
                }
                intent.evidence.comments.push(comment);
            }
        }
        if !evidence.artifacts.is_empty() {
            let mut files: BTreeMap<_, _> = bundle
                .artifact_manifest
                .clone()
                .unwrap_or(ArtifactManifestV2 {
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    files: vec![],
                })
                .files
                .into_iter()
                .map(|f| (f.path.clone(), f))
                .collect();
            // A claimed reviewer's report reaches the owner here, not through
            // an ordinary update; retain its revision the same way [ORB-14192].
            // Only the worker's live update can still be corrected, so only it
            // is held to the record-id contract at submission [ORB-14370].
            if evidence.artifacts.iter().any(|artifact| {
                normalize_v2_artifact_path(&artifact.path).ok().as_deref()
                    == Some(REVIEW_REPORT_HISTORY_ARTIFACT)
            }) {
                reject_reserved_artifact(REVIEW_REPORT_HISTORY_ARTIFACT, true)?;
            }
            let history = review_report_history(
                &self.boundary.bundle_path(&intent.task_id)?,
                &files,
                &evidence.artifacts,
                actor,
                Utc::now(),
                effects.worker_update.is_some(),
            )?;
            let mut coverage = None;
            for artifact in &evidence.artifacts {
                let path = normalize_v2_artifact_path(&artifact.path)?;
                reject_reserved_artifact(&path, true)?;
                if path == COVERAGE_ARTIFACT {
                    coverage = Some(&artifact.content);
                }
            }
            let witness = coverage
                .zip(effects.claimed_submission.as_ref())
                .map(|(content, (claim_id, run))| {
                    coverage_witness(
                        &intent.task_id,
                        content,
                        &run.run_id,
                        Some(ClaimedSubmission {
                            claim_id: claim_id.clone(),
                            machine_id: run.machine_id.clone(),
                        }),
                    )
                })
                .transpose()?;
            let mut stored = Vec::with_capacity(evidence.artifacts.len() + 2);
            let mut seen_in_request = BTreeSet::new();
            for artifact in evidence.artifacts.iter().chain(&history).chain(&witness) {
                // Same canonical contract as an ordinary artifact write, resolved
                // before the journal decision. `validate_relative_artifact_path`
                // accepts `notes/`, `a//b`, and surrounding whitespace because
                // `Path` components drop them; storing that raw string records a
                // blob the atomic write does not create.
                let path = normalize_v2_artifact_path(&artifact.path)?;
                if !seen_in_request.insert(path.clone()) {
                    return Err(invalid("duplicate artifact path"));
                }
                let aliases: Vec<String> = files
                    .keys()
                    .filter(|existing| {
                        normalize_v2_artifact_path(existing).ok().as_deref() == Some(path.as_str())
                    })
                    .cloned()
                    .collect();
                for alias in aliases {
                    files.remove(&alias);
                }
                let digest = sha256_hex(&artifact.content);
                files.insert(
                    path.clone(),
                    ArtifactManifestFileV2 {
                        actor: record_actor.clone(),
                        path: path.clone(),
                        blob: format!("files/{path}"),
                        sha256: digest,
                        media_type: artifact.media_type.clone(),
                        size_bytes: artifact.content.len() as u64,
                        created_by: actor.into(),
                        created_at: Utc::now(),
                        origin: origin.cloned(),
                        // A claimed worker authored these bytes; its claim
                        // grants no trusted writer class.
                        writer: None,
                    },
                );
                stored.push(TaskArtifact {
                    path,
                    media_type: artifact.media_type.clone(),
                    content: artifact.content.clone(),
                    created_by: artifact.created_by.clone(),
                });
            }
            let manifest = ArtifactManifestV2 {
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                files: files.into_values().collect(),
            };
            manifest.validate()?;
            // `Path` equality merges `a//b` with `a/b`, so the ancestor set
            // cannot see duplicate aliases. Compare canonical strings first.
            let mut canonical_paths = Vec::with_capacity(manifest.files.len());
            let mut canonical_seen = BTreeSet::new();
            for file in &manifest.files {
                let path = normalize_v2_artifact_path(&file.path)?;
                if !canonical_seen.insert(path.clone()) {
                    return Err(invalid("duplicate artifact path"));
                }
                canonical_paths.push(path);
            }
            let paths: BTreeSet<_> = canonical_paths
                .iter()
                .map(|path| Path::new(path.as_str()))
                .collect();
            for path in &paths {
                if path
                    .ancestors()
                    .skip(1)
                    .any(|parent| paths.contains(parent))
                {
                    return Err(invalid("artifact file conflicts with an ancestor artifact"));
                }
            }
            let root = self
                .boundary
                .bundle_path(&intent.task_id)?
                .join(TASK_ARTIFACTS_DIR_NAME)
                .join("files");
            for artifact in &stored {
                let destination = root.join(&artifact.path);
                // Walk top-down so an existing file ancestor is refused before
                // attempting metadata on its impossible children. No directories
                // or bytes are created until after the journal decision.
                for path in destination
                    .ancestors()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                {
                    match std::fs::metadata(path) {
                        Ok(metadata) => {
                            let compatible = if path == destination {
                                metadata.is_file()
                            } else {
                                metadata.is_dir()
                            };
                            if !compatible {
                                return Err(invalid(
                                    "artifact destination conflicts with an existing file or directory",
                                ));
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            intent.evidence.manifest = Some(manifest);
            intent.evidence.artifacts = stored;
        }
        Ok(())
    }

    pub(crate) fn apply_claim_evidence(&self, intent: &TaskCommitIntent) -> Result<(), OrbitError> {
        let id = &intent.task_id;
        let root = self.boundary.bundle_path(id)?;
        if let Some(plan) = &intent.evidence.plan {
            self.boundary
                .rewrite_document(id, TaskDocumentV2::Plan, plan)?;
        }
        if let Some(summary) = &intent.evidence.summary {
            self.boundary
                .rewrite_document(id, TaskDocumentV2::ExecutionSummary, summary)?;
        }
        if let Some(len) = intent.evidence.comments_len {
            truncate_jsonl_file(&root.join(TASK_COMMENTS_FILE_NAME), len)?;
            self.boundary
                .append_comments(id, &intent.evidence.comments)?;
        }
        for artifact in &intent.evidence.artifacts {
            let destination = root
                .join(TASK_ARTIFACTS_DIR_NAME)
                .join("files")
                .join(&artifact.path);
            if let Some(parent) = destination.parent() {
                orbit_common::fs::io::create_private_dir_all(parent)?;
            }
            atomic_write_bytes(&destination, &artifact.content)
                .map_err(|e| OrbitError::from_write_io(&destination, e))?;
        }
        if let Some(manifest) = &intent.evidence.manifest {
            self.boundary.rewrite_artifact_manifest(id, manifest)?;
        }
        Ok(())
    }
}

/// Builds the report history to write beside a before-PR review report this
/// update replaces [ORB-14192], appending its new revision to the held history.
///
/// Both artifact writers call this under the task lock. It lands in the same
/// manifest rewrite as the report, so no accepted revision can be replaced
/// before it is retained, whether or not settlement ran in between; a crash
/// leaves either both or neither. A report that does not parse carries no
/// obligations and adds no revision; settlement refuses it on its own. A held
/// history this build cannot read refuses the update rather than being
/// overwritten.
///
/// With `reviewer_can_correct`, the report must also meet the record-id
/// contract [ORB-14370]: every required record carries a distinct stable id,
/// and no earlier revision's required record id of its attempt is dropped.
/// The reviewer's own put sets it — an ordinary update, or a claimed
/// reviewer's live update reaching the owner — because a refusal returns to a
/// reviewer that can still correct and resubmit the report. A claimed worker's
/// evidence or failure settlement runs after the reviewer stopped, so it
/// retains the revision and leaves any gap to settlement rather than
/// discarding the rest of the evidence.
///
/// `reviewer_can_correct` is true when a reviewer can correct and resubmit the
/// report, and false when recording claimed-worker evidence or failure
/// settlement after the reviewer has stopped.
pub(crate) fn review_report_history(
    bundle_dir: &Path,
    held: &BTreeMap<String, ArtifactManifestFileV2>,
    artifacts: &[TaskArtifact],
    actor: &str,
    now: chrono::DateTime<Utc>,
    reviewer_can_correct: bool,
) -> Result<Option<TaskArtifact>, OrbitError> {
    let Some(report) = artifacts.iter().rev().find(|artifact| {
        normalize_v2_artifact_path(&artifact.path).ok().as_deref() == Some(REVIEW_REPORT_ARTIFACT)
    }) else {
        return Ok(None);
    };
    let Ok(parsed) = ReviewReport::parse(&report.content) else {
        return Ok(None);
    };
    if reviewer_can_correct {
        ReviewReportHistory::check_required_record_ids(&parsed)?;
    }
    let mut history = match held.get(REVIEW_REPORT_HISTORY_ARTIFACT) {
        Some(file) => {
            let path = resolve_v2_artifact_file_path(bundle_dir, &file.blob)?.ok_or_else(|| {
                OrbitError::Store(format!(
                    "{REVIEW_REPORT_HISTORY_ARTIFACT} blob {} is missing",
                    file.blob
                ))
            })?;
            let content = fs::read(&path).map_err(|err| OrbitError::Io(err.to_string()))?;
            ReviewReportHistory::parse(&content)?
        }
        None => {
            // A report written before revision retention was introduced is
            // still an obligation source. Import the held report before
            // replacing it, in this same locked manifest rewrite. Otherwise
            // the first new-version put can erase a required failure before
            // settlement ever has a chance to observe it.
            let mut history = ReviewReportHistory::default();
            if let Some(file) = held.get(REVIEW_REPORT_ARTIFACT) {
                let path = resolve_v2_artifact_file_path(bundle_dir, &file.blob)?.ok_or_else(|| {
                    OrbitError::Store(format!(
                        "legacy {REVIEW_REPORT_ARTIFACT} blob {} is missing; refusing to replace evidence whose obligations cannot be established",
                        file.blob
                    ))
                })?;
                let content = fs::read(&path).map_err(|err| OrbitError::Io(err.to_string()))?;
                let legacy = ReviewReport::parse(&content).map_err(|error| {
                    OrbitError::Store(format!(
                        "legacy {REVIEW_REPORT_ARTIFACT} is unreadable; refusing to replace evidence whose obligations cannot be established: {error}"
                    ))
                })?;
                history.record(ReviewReportRevision {
                    attempt_id: legacy.attempt_id,
                    sha256: sha256_hex(&content),
                    observed_at: file.created_at,
                    recorded_by: file.created_by.clone(),
                    verdict: legacy.verdict,
                    validation: legacy.validation,
                    record_id_contract_checked: None,
                })?;
            }
            history
        }
    };
    // Name the dropped record while the reviewer can still correct it; at
    // settlement nobody could.
    if reviewer_can_correct {
        history.check_record_continuity(&parsed)?;
    }
    let recorded = history.record(ReviewReportRevision {
        attempt_id: parsed.attempt_id,
        sha256: sha256_hex(&report.content),
        observed_at: now,
        recorded_by: actor.to_string(),
        verdict: parsed.verdict,
        validation: parsed.validation,
        record_id_contract_checked: Some(reviewer_can_correct),
    })?;
    if !recorded {
        return Ok(None);
    }
    Ok(Some(TaskArtifact {
        path: REVIEW_REPORT_HISTORY_ARTIFACT.to_string(),
        media_type: "application/json".to_string(),
        content: serde_json::to_vec_pretty(&history)
            .map_err(|err| OrbitError::Store(err.to_string()))?,
        created_by: None,
    }))
}

pub(crate) fn reject_reserved_artifact(path: &str, claimed: bool) -> Result<(), OrbitError> {
    use orbit_types::workflow::automation::EVIDENCE_AUTHORITY_ARTIFACT;
    if path == EVIDENCE_AUTHORITY_ARTIFACT {
        return Err(OrbitError::InvalidInput(if claimed {
            "automation evidence authority is reserved".into()
        } else {
            "automation evidence authority is reserved for the artifact store".into()
        }));
    }
    if path == REVIEW_REPORT_HISTORY_ARTIFACT {
        return Err(OrbitError::InvalidInput(if claimed {
            "review report history is reserved".into()
        } else {
            format!("{REVIEW_REPORT_HISTORY_ARTIFACT} is reserved for the artifact store")
        }));
    }
    Ok(())
}

pub(crate) fn coverage_witness(
    task_id: &str,
    content: &[u8],
    run_id: &str,
    claim: Option<orbit_types::workflow::automation::ClaimedSubmission>,
) -> Result<TaskArtifact, OrbitError> {
    use orbit_types::workflow::automation::{EVIDENCE_AUTHORITY_ARTIFACT, EvidenceSubmission};
    let witness = EvidenceSubmission {
        action_id: task_id.into(),
        evidence_digest: sha256_hex(content),
        run_id: run_id.into(),
        claim,
    };
    Ok(TaskArtifact {
        path: EVIDENCE_AUTHORITY_ARTIFACT.into(),
        media_type: "application/json".into(),
        content: serde_json::to_vec(&witness).map_err(|e| OrbitError::Store(e.to_string()))?,
        created_by: None,
    })
}
