use super::{
    ArtifactWriter, BTreeMap, OrbitError, Path, REVIEW_EVIDENCE_HOLD_ARTIFACT,
    REVIEW_GATE_ARTIFACT, ReviewCertificate, ReviewEvidenceCarried, ReviewEvidenceHold,
    ReviewEvidenceKind, ReviewEvidenceRequirement, ReviewEvidenceRerequestReason,
    ReviewExternalEvidence, ReviewGateHistoryEvent, SourceRevision, Stored, Task, TaskStatus,
    ValidationOutcome, Value, canonical_artifact_path, combined_task_meaning_digest,
    is_reserved_review_artifact, json, task, task_meaning_digest, validate_relative_artifact_path,
};
use crate::app::review::fulfilment::fulfilment_artifact_paths;
use crate::app::review::resumes_owner;

/// [ORB-14450] Whether evidence checked on the task's last settled candidate
/// counts for `head`, a candidate on `base` with another tree.
pub(crate) enum EvidenceCarry {
    /// Nothing to carry: no evidence on an earlier tree, or the same tree.
    None,
    /// The patch is unchanged, so that evidence counts for `head`.
    Carried(ReviewEvidenceCarried),
    /// The evidence does not count for `head` and is requested again.
    Rerequested {
        from_tree: String,
        to_tree: String,
        reason: ReviewEvidenceRerequestReason,
    },
}

impl EvidenceCarry {
    pub(crate) fn carried(&self) -> Option<&ReviewEvidenceCarried> {
        match self {
            Self::Carried(carried) => Some(carried),
            Self::None | Self::Rerequested { .. } => None,
        }
    }

    /// The admission output's `evidence_carry`.
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Self::None => Value::Null,
            Self::Carried(carried) => json!({"outcome": "carried", "carried": carried}),
            Self::Rerequested {
                from_tree,
                to_tree,
                reason,
            } => json!({
                "outcome": "rerequested",
                "from_tree": from_tree,
                "to_tree": to_tree,
                "reason": reason,
            }),
        }
    }
}

/// Use the store's key for every evidence locator guard. Keep the review
/// contract's refusal of leading `./`, even though the store strips it.
pub(in crate::app::review) fn evidence_artifact_path(raw: &str) -> Option<String> {
    validate_relative_artifact_path(raw).ok()?;
    let path = canonical_artifact_path(raw).ok()?;
    (!is_reserved_review_artifact(&path)).then_some(path)
}

/// Normalize locators before persisting a hold or comparing requirements.
pub(crate) fn canonical_requirements(
    requirements: &[ReviewEvidenceRequirement],
) -> Option<Vec<ReviewEvidenceRequirement>> {
    let mut seen = std::collections::BTreeSet::new();
    requirements
        .iter()
        .map(|required| {
            let (artifact, log) = fulfilment_artifact_paths(&required.artifact).ok()?;
            // [ORB-14478] A host-run check must name the OS it runs on.
            if required.name.trim().is_empty()
                || required.command.trim().is_empty()
                || (required.kind == ReviewEvidenceKind::HostSandboxTest && required.os.is_none())
                || !seen.insert(artifact.clone())
                || !seen.insert(log)
            {
                return None;
            }
            Some(ReviewEvidenceRequirement {
                artifact,
                ..required.clone()
            })
        })
        .collect()
}

pub(crate) fn evidence_hold(
    runtime: &Stored,
    task_id: &str,
) -> Result<Option<ReviewEvidenceHold>, OrbitError> {
    let Some(artifact) = task::get_task_artifact(runtime, task_id, REVIEW_EVIDENCE_HOLD_ARTIFACT)?
    else {
        return Ok(None);
    };
    match serde_json::from_slice::<ReviewEvidenceHold>(&artifact.content) {
        Ok(hold) => Ok(Some(hold)),
        Err(error) => {
            tracing::warn!(
                task_id,
                artifact = REVIEW_EVIDENCE_HOLD_ARTIFACT,
                %error,
                "ignoring unreadable review evidence hold"
            );
            // Artifact upserts call `resume_evidence_hold` after they have
            // committed. Treat a partial or agent-written hold as absent so
            // that a malformed artifact cannot turn a successful write into
            // a reported failure, or make later review admission fail.
            Ok(None)
        }
    }
}

/// Re-read evidence rather than trusting a tag, task comment or summary.
pub(crate) fn evidence_ready(
    runtime: &Stored,
    task_id: &str,
    hold: &ReviewEvidenceHold,
) -> Result<bool, OrbitError> {
    if hold.schema_version != 1 || hold.requirements.is_empty() {
        return Ok(false);
    }
    let Some(requirements) = canonical_requirements(&hold.requirements) else {
        return Ok(false);
    };
    let evidence = satisfied_external_evidence(runtime, task_id, &hold.candidate)?;
    Ok(requirements.iter().all(|required| {
        evidence
            .values()
            .any(|result| result.matches_requirement(required, &hold.candidate))
    }))
}

/// [ORB-14530] Whether `writer` may supply a result of `kind`, or its log.
/// An operator may supply every kind; Orbit's own machinery only the checks
/// owner fulfilment runs: CodeQL and, on a Linux owner, `host_sandbox_test`
/// [ORB-14334]. An agent's put, a claimed worker's evidence and an
/// unclassified artifact never count, so the agent whose candidate is held
/// can never satisfy the check that holds it. A claimed leaf's own
/// `host_sandbox_test` runs [ORB-14478] count only in the settlement that ran
/// them, never through a later read of the artifact.
fn accepted_writer(kind: ReviewEvidenceKind, writer: Option<ArtifactWriter>) -> bool {
    match writer {
        Some(ArtifactWriter::Operator) => true,
        Some(ArtifactWriter::System) => matches!(
            kind,
            ReviewEvidenceKind::CodeQl | ReviewEvidenceKind::HostSandboxTest
        ),
        None => false,
    }
}

/// Collect passing result/log pairs on this tree from accepted writers.
/// Artifact paths and display names may change between reviews; they are
/// locators, not check identity.
pub(crate) fn satisfied_external_evidence(
    runtime: &Stored,
    task_id: &str,
    candidate: &SourceRevision,
) -> Result<BTreeMap<String, ReviewExternalEvidence>, OrbitError> {
    let writers: BTreeMap<String, Option<ArtifactWriter>> =
        task::get_task_artifact_manifest(runtime, task_id)?
            .into_iter()
            .map(|file| (file.path, file.writer))
            .collect();
    let mut satisfied = BTreeMap::new();
    for (path, writer) in &writers {
        if is_reserved_review_artifact(path) || writer.is_none() {
            continue;
        }
        let Some(artifact) = task::get_task_artifact(runtime, task_id, path)? else {
            continue;
        };
        let Ok(mut evidence) = serde_json::from_slice::<ReviewExternalEvidence>(&artifact.content)
        else {
            continue;
        };
        let Some(log_artifact) = evidence_artifact_path(&evidence.log_artifact) else {
            continue;
        };
        if evidence.schema_version != 1
            || candidate.tree.is_empty()
            || evidence.candidate.tree != candidate.tree
            || evidence.command.trim().is_empty()
            || evidence.outcome != ValidationOutcome::Passed
            || log_artifact == *path
            || !accepted_writer(evidence.kind, *writer)
            || !writers
                .get(&log_artifact)
                .is_some_and(|log_writer| accepted_writer(evidence.kind, *log_writer))
        {
            continue;
        }
        if task::get_task_artifact(runtime, task_id, &log_artifact)?
            .is_none_or(|log| log.content.is_empty())
        {
            continue;
        }
        evidence.log_artifact = log_artifact;
        satisfied.insert(path.clone(), evidence);
    }
    Ok(satisfied)
}

/// Compare `head`'s patch over `base` with the patch of the task's last
/// settled candidate over its base, when passing external evidence exists
/// on that candidate's tree or on the tree it was already carried from.
/// A resumed held candidate on a moved base and a
/// completion-step rebase both land here: the evidence carries only when
/// `git patch-id --stable` of the whole change is unchanged.
pub(crate) fn evidence_carry(
    runtime: &Stored,
    task_id: &str,
    workspace_path: &Path,
    base: &SourceRevision,
    head: &SourceRevision,
) -> Result<EvidenceCarry, OrbitError> {
    let Some(certificate) = task::get_task_artifact(runtime, task_id, REVIEW_GATE_ARTIFACT)?
        .and_then(|artifact| serde_json::from_slice::<ReviewCertificate>(&artifact.content).ok())
    else {
        return Ok(EvidenceCarry::None);
    };
    let source = &certificate.final_candidate;
    if source.tree.is_empty() || source.tree == head.tree {
        return Ok(EvidenceCarry::None);
    }
    // The evidence was checked on the settled tree itself, or on the tree
    // that settlement already carried it from.
    let on_tree = |tree: &str| {
        let revision = SourceRevision {
            commit: String::new(),
            tree: tree.to_string(),
        };
        satisfied_external_evidence(runtime, task_id, &revision).map(|found| !found.is_empty())
    };
    let evidence_tree = if on_tree(&source.tree)? {
        source.tree.clone()
    } else {
        match certificate
            .evidence_carried
            .as_ref()
            .filter(|carried| carried.to_tree == source.tree)
        {
            Some(carried) if carried.from_tree != head.tree && on_tree(&carried.from_tree)? => {
                carried.from_tree.clone()
            }
            _ => return Ok(EvidenceCarry::None),
        }
    };
    let rerequested = |reason| EvidenceCarry::Rerequested {
        from_tree: evidence_tree.clone(),
        to_tree: head.tree.clone(),
        reason,
    };
    let Ok(from) = orbit_engine::review_gate::patch_id(
        runtime.base().env(),
        workspace_path,
        &certificate.base.commit,
        &source.commit,
    ) else {
        return Ok(rerequested(
            ReviewEvidenceRerequestReason::SourceUnavailable,
        ));
    };
    let to = orbit_engine::review_gate::patch_id(
        runtime.base().env(),
        workspace_path,
        &base.commit,
        &head.commit,
    )?;
    Ok(match (from, to) {
        (Some(from), Some(to)) if from == to => EvidenceCarry::Carried(ReviewEvidenceCarried {
            from_tree: evidence_tree.clone(),
            to_tree: head.tree.clone(),
            patch_id: to,
        }),
        _ => rerequested(ReviewEvidenceRerequestReason::PatchChanged),
    })
}

/// [ORB-14450] The passing result/log pairs on the tree `carry` came from,
/// restated for `candidate`. Empty unless `carry` leads to its tree.
pub(crate) fn carried_external_evidence(
    runtime: &Stored,
    task_id: &str,
    candidate: &SourceRevision,
    carry: Option<&ReviewEvidenceCarried>,
) -> Result<BTreeMap<String, ReviewExternalEvidence>, OrbitError> {
    let Some(carry) = carry.filter(|carry| carry.to_tree == candidate.tree) else {
        return Ok(BTreeMap::new());
    };
    let source = SourceRevision {
        commit: String::new(),
        tree: carry.from_tree.clone(),
    };
    Ok(satisfied_external_evidence(runtime, task_id, &source)?
        .into_iter()
        .map(|(path, mut evidence)| {
            evidence.candidate = candidate.clone();
            (path, evidence)
        })
        .collect())
}

/// Whether `hold` is still the in-progress task's latest delivery decision:
/// the task is linked to the held run or its checkpoint owner, its meaning
/// is unchanged, and no later status decision or review superseded the hold.
/// A stale artifact left behind after an operator changed the task or a
/// later review failed is never current.
pub(crate) fn hold_is_current(
    runtime: &Stored,
    task: &Task,
    hold: &ReviewEvidenceHold,
) -> Result<bool, OrbitError> {
    if task.status != TaskStatus::InProgress
        || hold.schema_version != 1
        || combined_task_meaning_digest(&[(
            task.id.to_string(),
            task_meaning_digest(task).map_err(orbit_automation::automation_error_to_orbit)?,
        )])
        .map_err(orbit_automation::automation_error_to_orbit)?
            != hold.task_meaning_digest
    {
        return Ok(false);
    }
    let Some(owner) = task.job_run_id.as_deref() else {
        return Ok(false);
    };
    // A follower's held leaf is linked by its own run ID. Only a local binding
    // may walk the held run's chain in this store; a foreign binding must match
    // the held run exactly, so a same-ID local run never stands in for it.
    if owner != hold.run_id
        && (!runtime.task_run_is_local(task) || !resumes_owner(runtime, &hold.run_id, owner)?)
    {
        return Ok(false);
    }
    let history = task::get_task_history(runtime, &task.id)?;
    if history.last().is_some_and(|entry| {
        matches!(
            entry.to_status,
            Some(
                TaskStatus::Blocked
                    | TaskStatus::Done
                    | TaskStatus::Archived
                    | TaskStatus::Rejected
            )
        )
    }) {
        return Ok(false);
    }
    let holds_evidence = |entry: &orbit_types::task::TaskHistoryEntry| {
        ReviewGateHistoryEvent::from_event(&entry.event)
            == Some(ReviewGateHistoryEvent::AwaitingEvidence)
    };
    Ok(history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some() || holds_evidence(entry))
        .is_some_and(holds_evidence))
}
