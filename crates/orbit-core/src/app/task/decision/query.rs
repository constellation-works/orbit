//! Read a task's effective decisions from one bundle snapshot.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::contract::TaskRow;
use orbit_types::task::{
    ArtifactManifestFileV2, DecisionBinding, DecisionRequest, DecisionRequestState, Task,
    TaskComment, TaskHistoryEntry, TaskStatus,
};

use crate::app::task;
use crate::app::task::pilot::PilotAuditReadError;
use crate::app::task::pilot::latest_pilot_operation_id;
use crate::app::task::pilot::observe_task_pilot_audit;
use crate::app::task::pilot::pilot_admission_hold_with_audit;
use crate::app::task::pilot::task_pilot_audit;
use crate::app::task::pilot::task_pilot_audit_with_reader;
use crate::runtime::Run;

/// How often a read derives answers for a task that keeps changing under it.
const MAX_DERIVATIONS: usize = 3;

/// How a decision read handles unreadable pilot evidence when checking a
/// backlog task's pilot admission hold.
#[derive(Clone, Copy)]
pub(super) enum PilotEvidencePolicy {
    /// Admission, approval and answering fail closed on unreadable evidence.
    Strict,
    /// Read projections degrade unreadable pilot evidence per task while
    /// propagating every unrelated error.
    DegradeUnreadable,
    /// Multi-task listings read no request of a task whose pilot evidence
    /// is unreadable and report its cause; I/O and unrelated errors still
    /// propagate.
    IsolateUnreadable,
}

/// Where a decision read takes artifact manifests from (the manifest it has
/// already loaded, if any), whether it derives evidence-dependent answers,
/// and whether unreadable pilot evidence degrades or fails closed.
#[derive(Clone, Copy)]
struct ArtifactReads<'a> {
    manifest: Option<&'a [ArtifactManifestFileV2]>,
    /// Derive the answers whose eligibility reads candidate, review and
    /// forge evidence (`land`, `accept-findings`, discard disclosure).
    /// A local projection folds the same requests without them.
    derive: bool,
    pilot_evidence: PilotEvidencePolicy,
    /// Preserve `recommended` on a published block-triage requeue refused only
    /// for red/pending checks or a conflicting pull request (resident source
    /// repair admission).
    keep_checks_or_conflict_recommendation: bool,
}

/// A digest of the local records that decide derived answer eligibility:
/// the task (status, specification, linked run, references), its history
/// (block episodes, receipts, review settlements, discards, answers) and
/// its artifact manifest (review report, handoff receipt). Comments do not
/// decide a derived answer, so a concurrent comment does not refuse one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DecisionInputs(String);

impl DecisionInputs {
    fn of(
        task: &Task,
        history: &[TaskHistoryEntry],
        artifacts: &[ArtifactManifestFileV2],
    ) -> Result<Self, OrbitError> {
        let encoded = serde_json::to_vec(&(task, history, artifacts))
            .map_err(|error| OrbitError::Execution(format!("encode decision inputs: {error}")))?;
        Ok(Self(orbit_common::security::release::sha256_hex(&encoded)))
    }
}

/// A task's decision requests folded for a read projection, together with the
/// pilot-evidence error when unreadable evidence prevented checking at least
/// one otherwise-pending `PilotOperation` decision request. Under
/// [`PilotEvidencePolicy::IsolateUnreadable`] the error is set, and no request
/// read, whatever requests the task carries.
pub(crate) struct ProjectedDecisionRequests {
    pub(crate) requests: Vec<DecisionRequest>,
    pub(crate) unreadable_pilot_evidence: Option<String>,
}

/// One task's requests as a scan reads them, and the bundle they were read from.
pub(super) struct TaskDecisionRead {
    pub(super) projected: ProjectedDecisionRequests,
    pub(super) observed_at: chrono::DateTime<chrono::Utc>,
    /// The whole-bundle stamp of the bundle these requests were read from;
    /// `None` when nothing can vouch for it.
    pub(super) stamp: Option<String>,
}

/// One bundle read under the task read section, and its local fold.
struct FoldedBundle {
    row: TaskRow,
    fold: ProjectedDecisionRequests,
    observed_at: chrono::DateTime<chrono::Utc>,
    stamp: Option<String>,
}

impl FoldedBundle {
    /// Whether `other` read the same records, whatever its stamp says: a
    /// platform without file identity stamps no bundle.
    fn same_records(&self, other: &Self) -> bool {
        self.row.task == other.row.task
            && self.row.history == other.row.history
            && self.row.comments == other.row.comments
            && self.row.artifacts == other.row.artifacts
            && self.fold.requests == other.fold.requests
    }

    fn into_read(self, requests: Vec<DecisionRequest>) -> TaskDecisionRead {
        TaskDecisionRead {
            projected: ProjectedDecisionRequests {
                requests,
                unreadable_pilot_evidence: self.fold.unreadable_pilot_evidence,
            },
            observed_at: self.observed_at,
            stamp: self.stamp,
        }
    }
}

/// A task's decision requests folded from local records, with the digest of
/// the records a derived answer is judged on.
pub(crate) struct LocalDecisions {
    pub(crate) requests: Vec<DecisionRequest>,
    pub(crate) inputs: DecisionInputs,
}

/// Read effective human-decision requests, rechecking the current task,
/// block episode and pilot admission hold without changing task records.
pub fn get_task_decision_requests(rt: &Run, id: &str) -> Result<Vec<DecisionRequest>, OrbitError> {
    Ok(read_task_decision_requests(rt, id, PilotEvidencePolicy::Strict)?.requests)
}

/// [`get_task_decision_requests`] under `pilot_evidence`, recording the
/// decision snapshot of a task whose evidence was read.
pub(super) fn read_task_decision_requests(
    rt: &Run,
    id: &str,
    pilot_evidence: PilotEvidencePolicy,
) -> Result<ProjectedDecisionRequests, OrbitError> {
    // Owner-routed reads retain their authority and transport contract.
    if rt.stored().task().held_by_owner() {
        let task = task::get_task(rt.stored(), id)?;
        let history = task::get_task_history(rt.stored(), id)?;
        let comments = task::get_task_comments(rt.stored(), id)?;
        return derived_task_decision_requests(
            rt,
            &task,
            &history,
            &comments,
            chrono::Utc::now(),
            pilot_evidence,
        );
    }
    let TaskDecisionRead {
        projected,
        observed_at,
        stamp,
    } = get_task_decision_requests_for_scan(rt, id, true, pilot_evidence)?;
    if projected.unreadable_pilot_evidence.is_some() {
        return Ok(projected);
    }
    let requests = &projected.requests;
    if !requests.is_empty() || stamp.is_some() {
        super::listing::record_decision_snapshots(
            rt.stored(),
            &[orbit_store::contract::TaskDecisionSnapshot {
                task_id: id.to_string(),
                // An unstampable observation can still index the owner;
                // an empty stamp never matches a real bundle proof.
                stamp: stamp.unwrap_or_default(),
                projection_key: super::listing::decision_projection_key(rt.host()),
                observed_at,
                requests: requests.clone(),
                history: requests
                    .iter()
                    .map(orbit_types::task::DecisionHistoryProjection::of)
                    .collect(),
            }],
        );
    }
    Ok(projected)
}

/// One lightweight bundle read supplies the current task, history and
/// comments together. Worker reads stay on the owner's existing route.
/// Without `derive` the requests are folded from local records only (see
/// [`local_task_decision_requests`]).
///
/// The task commit lock is held for the bundle read and its local fold, never
/// for a Git or forge read: the answers are derived once it is released. They
/// count only for the bundle they were derived from, so a task that changed
/// meanwhile is read and derived again, and one that keeps changing is served
/// from local records with its recommendations unchecked.
pub(super) fn get_task_decision_requests_for_scan(
    rt: &Run,
    id: &str,
    derive: bool,
    pilot_evidence: PilotEvidencePolicy,
) -> Result<TaskDecisionRead, OrbitError> {
    if rt.stored().task().held_by_owner() {
        let projected = if derive {
            read_task_decision_requests(rt, id, pilot_evidence)?
        } else {
            read_local_task_decision_requests(rt, id, pilot_evidence)?.0
        };
        return Ok(TaskDecisionRead {
            projected,
            observed_at: chrono::Utc::now(),
            stamp: None,
        });
    }
    let mut read = read_folded_bundle(rt, id, pilot_evidence)?;
    if derive {
        for _ in 0..MAX_DERIVATIONS {
            // A closed request derives nothing.
            if !has_open_request(&read.fold.requests) {
                let requests = std::mem::take(&mut read.fold.requests);
                return Ok(read.into_read(requests));
            }
            let mut requests = read.fold.requests.clone();
            let derived = derive_answers(
                rt,
                &read.row.task,
                &read.row.history,
                &read.row.comments,
                Some(&read.row.artifacts),
                false,
                &mut requests,
            );
            if read.stamp.is_some() && read.stamp == bundle_stamp(rt, id) {
                derived?;
                return Ok(read.into_read(requests));
            }
            let current = read_folded_bundle(rt, id, pilot_evidence)?;
            if current.same_records(&read) {
                derived?;
                return Ok(current.into_read(requests));
            }
            read = current;
        }
        tracing::debug!(task_id = %id, "task kept changing; decision answers left unchecked");
    }
    let mut requests = std::mem::take(&mut read.fold.requests);
    leave_unchecked(&mut requests);
    Ok(read.into_read(requests))
}

/// The task's whole-bundle stamp now, `None` when nothing can vouch for it.
fn bundle_stamp(rt: &Run, id: &str) -> Option<String> {
    task::task_bundle_stamps(rt.stored(), &[id.to_string()]).remove(id)
}

/// Read one bundle and fold its requests from local records, as one read
/// section. No Git or forge read belongs in it.
fn read_folded_bundle(
    rt: &Run,
    id: &str,
    pilot_evidence: PilotEvidencePolicy,
) -> Result<FoldedBundle, OrbitError> {
    // Keep the row and its immutable payload checks in one task read
    // section, so an ordinary bundle rewrite cannot interleave them.
    // Bypass the listed-row cache: decision scans reuse cross-process
    // proofs and assert exact bundle reads, while readiness shares the
    // in-process cache across requests.
    task::in_task_read_section(rt.stored(), || {
        // Taken inside the section, so it names the bundle read here.
        let stamp = bundle_stamp(rt, id);
        let row = rt
            .stored()
            .stores()
            .tasks()
            .get_task_row_uncached(id)?
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, id.to_string()))?;
        // A lightweight row deliberately defers payload validation. Decisions
        // historically warn for any corrupt blob, including unrelated evidence,
        // so authenticate its manifest entries without reopening the bundle.
        // Entries with operator-acknowledged payload loss pass when absent,
        // while containment violations, tampered blobs, and unacknowledged
        // missing blobs still fail closed.
        for file in &row.artifacts {
            rt.stored()
                .stores()
                .task_artifacts()
                .verify_manifest_artifact(id, file)?;
        }
        let observed_at = chrono::Utc::now();
        let fold = fold_local_requests(
            rt,
            &row.task,
            &row.history,
            &row.comments,
            observed_at,
            pilot_evidence,
            &|receipt| {
                task_pilot_audit_with_reader(rt.base(), id, receipt, &|path| match row
                    .artifacts
                    .iter()
                    .find(|file| file.path == path)
                {
                    Some(file) => rt
                        .stored()
                        .stores()
                        .task_artifacts()
                        .read_manifest_artifact(id, file)
                        .map(Some),
                    None => Ok(None),
                })
            },
        )?;
        Ok(FoldedBundle {
            row,
            fold,
            observed_at,
            stamp,
        })
    })
}

/// Effective decision requests over records a read-only aggregate already loaded.
/// `task` must include its requirements: revision-bound requests cannot be
/// checked against bodyless task-index metadata.
pub(crate) fn task_decision_requests_in(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<DecisionRequest>, OrbitError> {
    Ok(derived_task_decision_requests(
        rt,
        task,
        history,
        comments,
        now,
        PilotEvidencePolicy::Strict,
    )?
    .requests)
}

/// [`task_decision_requests_in`] for resident delivery-recovery admission:
/// preserves `recommended` when a published block-triage requeue is refused
/// solely for red/pending required checks or a conflicting pull request, since
/// source repair is the route for those stops.
pub(crate) fn resident_recovery_decision_requests_in(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<DecisionRequest>, OrbitError> {
    Ok(task_decision_requests_with_audit(
        rt,
        task,
        history,
        comments,
        now,
        ArtifactReads {
            manifest: None,
            derive: true,
            pilot_evidence: PilotEvidencePolicy::Strict,
            keep_checks_or_conflict_recommendation: true,
        },
        &|receipt| task_pilot_audit(rt.stored(), &task.id, receipt),
    )?
    .requests)
}

/// Read-projection [`task_decision_requests_in`] for task show: degrades
/// unreadable pilot evidence per task while reporting the cause whenever a
/// pending pilot-backed decision request depended on it, and propagating
/// unrelated errors.
pub(crate) fn show_task_decision_requests_in(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<ProjectedDecisionRequests, OrbitError> {
    derived_task_decision_requests(
        rt,
        task,
        history,
        comments,
        now,
        PilotEvidencePolicy::DegradeUnreadable,
    )
}

fn derived_task_decision_requests(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
    pilot_evidence: PilotEvidencePolicy,
) -> Result<ProjectedDecisionRequests, OrbitError> {
    task_decision_requests_with_audit(
        rt,
        task,
        history,
        comments,
        now,
        ArtifactReads {
            manifest: None,
            derive: true,
            pilot_evidence,
            keep_checks_or_conflict_recommendation: false,
        },
        &|receipt| task_pilot_audit(rt.stored(), &task.id, receipt),
    )
}

/// The task's requests folded from local records only: request and
/// resolution history, expiry, supersession, binding and plugin lifecycle,
/// with stored answers as recorded. No answer whose eligibility needs
/// candidate, review or forge evidence is derived, so no remote Git or
/// forge read runs. An answer admission uses it under the task lock.
pub(crate) fn local_task_decision_requests(
    rt: &Run,
    task_id: &str,
) -> Result<LocalDecisions, OrbitError> {
    let (projected, inputs) =
        read_local_task_decision_requests(rt, task_id, PilotEvidencePolicy::Strict)?;
    Ok(LocalDecisions {
        requests: projected.requests,
        inputs,
    })
}

fn read_local_task_decision_requests(
    rt: &Run,
    task_id: &str,
    pilot_evidence: PilotEvidencePolicy,
) -> Result<(ProjectedDecisionRequests, DecisionInputs), OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    let history = task::get_task_history(rt.stored(), task_id)?;
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let artifacts = task::get_task_artifact_manifest(rt.stored(), task_id)?;
    let projected = task_decision_requests_with_audit(
        rt,
        &task,
        &history,
        &comments,
        chrono::Utc::now(),
        ArtifactReads {
            manifest: None,
            derive: false,
            pilot_evidence,
            keep_checks_or_conflict_recommendation: false,
        },
        &|receipt| task_pilot_audit(rt.stored(), &task.id, receipt),
    )?;
    Ok((projected, DecisionInputs::of(&task, &history, &artifacts)?))
}

/// Observational [`local_task_decision_requests`] over records a board
/// read already loaded: the projection behind board decision summaries and
/// dashboard details. Degrades unreadable pilot evidence per task while
/// reporting the cause whenever a pending pilot-backed decision request
/// depended on it, and propagating unrelated errors.
pub(crate) fn observe_local_task_decision_requests_in(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    artifacts: &[ArtifactManifestFileV2],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<ProjectedDecisionRequests, OrbitError> {
    task_decision_requests_with_audit(
        rt,
        task,
        history,
        comments,
        now,
        ArtifactReads {
            manifest: Some(artifacts),
            derive: false,
            pilot_evidence: PilotEvidencePolicy::DegradeUnreadable,
            keep_checks_or_conflict_recommendation: false,
        },
        &|receipt| observe_task_pilot_audit(rt.stored(), &task.id, receipt),
    )
}

fn task_decision_requests_with_audit(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
    reads: ArtifactReads<'_>,
    audit: &dyn Fn(
        orbit_types::task::CommentReceipt<'_>,
    ) -> Result<serde_json::Value, PilotAuditReadError>,
) -> Result<ProjectedDecisionRequests, OrbitError> {
    let ArtifactReads {
        manifest,
        derive,
        pilot_evidence,
        keep_checks_or_conflict_recommendation,
    } = reads;
    let mut projected =
        fold_local_requests(rt, task, history, comments, now, pilot_evidence, audit)?;
    if !derive {
        leave_unchecked(&mut projected.requests);
    } else if has_open_request(&projected.requests) {
        derive_answers(
            rt,
            task,
            history,
            comments,
            manifest,
            keep_checks_or_conflict_recommendation,
            &mut projected.requests,
        )?;
    }
    Ok(projected)
}

fn has_open_request(requests: &[DecisionRequest]) -> bool {
    requests
        .iter()
        .any(|request| request.state == DecisionRequestState::Open)
}

/// The requests local records alone decide, before any answer that needs
/// candidate, review or forge evidence is derived ([`derive_answers`]) or the
/// open ones are marked as not checked ([`leave_unchecked`]).
fn fold_local_requests(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    now: chrono::DateTime<chrono::Utc>,
    pilot_evidence: PilotEvidencePolicy,
    audit: &dyn Fn(
        orbit_types::task::CommentReceipt<'_>,
    ) -> Result<serde_json::Value, PilotAuditReadError>,
) -> Result<ProjectedDecisionRequests, OrbitError> {
    let mut degraded_pilot_error = None;
    let has_pilot_hold = if task.status == TaskStatus::Backlog {
        match pilot_admission_hold_with_audit(rt, task, comments, &|| Ok(history.to_vec()), audit) {
            Ok(hold) => hold.is_some(),
            Err(error) => match pilot_evidence {
                PilotEvidencePolicy::Strict => return Err(error.into()),
                PilotEvidencePolicy::DegradeUnreadable => {
                    degraded_pilot_error = Some(error.degrade_read_projection()?);
                    false
                }
                PilotEvidencePolicy::IsolateUnreadable => {
                    return Ok(ProjectedDecisionRequests {
                        requests: Vec::new(),
                        unreadable_pilot_evidence: Some(error.isolate_in_scan()?),
                    });
                }
            },
        }
    } else {
        false
    };
    let pilot_operation = if has_pilot_hold {
        latest_pilot_operation_id(comments)
    } else {
        None
    };
    let mut requests =
        orbit_types::task::decision_requests_from_history(task, history, pilot_operation, now);
    let unreadable_pilot_evidence = degraded_pilot_error.filter(|reason| {
        let affected = orbit_types::task::decision_requests_from_history(
            task,
            history,
            latest_pilot_operation_id(comments),
            now,
        )
        .iter()
        .any(|request| {
            request.state == DecisionRequestState::Open
                && matches!(request.binding, DecisionBinding::PilotOperation { .. })
        });
        if affected {
            tracing::warn!(
                task_id = %task.id,
                error = %reason,
                "pilot evidence unreadable; open decisions degraded"
            );
        }
        affected
    });
    super::raise::refresh_plugin_decision_states(rt.stored(), &mut requests)?;
    super::handoff_landing::fold_landing_answers(&mut requests);
    Ok(ProjectedDecisionRequests {
        requests,
        unreadable_pilot_evidence,
    })
}

/// Say of each open request that no answer was checked.
fn leave_unchecked(requests: &mut [DecisionRequest]) {
    super::admissibility::mark_undo(requests, &|| None);
    super::admissibility::mark_unchecked_recommendations(requests);
}

/// Derive and check the answers of the open requests from candidate, review
/// and forge evidence. It can wait on Git and the forge, so the caller holds no
/// task commit lock.
fn derive_answers(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    manifest: Option<&[ArtifactManifestFileV2]>,
    keep_checks_or_conflict_recommendation: bool,
    requests: &mut [DecisionRequest],
) -> Result<(), OrbitError> {
    super::handoff_landing::add_handoff_landing_answers_with(rt, task, requests, manifest)?;
    super::candidate_disposition::add_candidate_disposition_answers_with(
        rt, task, history, comments, manifest, requests,
    )?;
    super::admissibility::mark_undo(requests, &|| {
        task::finished_change_at_stake(rt, task, history)
    });
    super::admissibility::recheck_open_decision_requests_with(
        rt,
        task,
        history,
        requests,
        keep_checks_or_conflict_recommendation,
    );
    Ok(())
}
