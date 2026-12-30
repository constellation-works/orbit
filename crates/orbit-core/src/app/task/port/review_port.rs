//! What task reads and writes need from review evidence [ORB-17936].
//!
//! Task records and the desktop snapshot render a task's review projection,
//! an evidence write resumes a review hold, and a desktop review completes a
//! changed merged head only on an accepted review reconciliation. `review`
//! owns all of that, and it also drives task writes, so a direct call from
//! here would close a cycle. This port is the way in: `review` implements it
//! on a runtime-backed adapter bound in `app::port`.

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use orbit_types::task::{ArtifactManifestFileV2, Task};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::ReviewAdmission;
use orbit_types::workflow::handoff::AcceptedHandoff;
use serde_json::Value;

use crate::app::task::{HandoffPullRequest, NativePublicationIdentity, ToolCall, ToolCaller};

/// Whether a blocked task's owner-question hold still owes Linux host
/// evidence [ORB-29978].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnerQuestionEvidence {
    /// No current owner-question hold.
    Absent,
    /// The hold is current and a Linux host result is still missing.
    Pending,
    /// The hold is current and every held result is recorded.
    Ready,
}

/// A landing review judged before the task write lock.
///
/// `certificate_identity` is the certificate's attempt id and final commit.
/// `digest` is the task-meaning digest that certificate carried. Both are
/// empty when the check did not read a certificate. Under the lock, a
/// refreshed head is accepted only while the receipt head and these two
/// still match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandoffLandingReview {
    /// The handoff receipt head the unlocked check judged.
    pub(crate) receipt_head: String,
    /// Attempt id and final candidate commit of the certificate that check read.
    pub(crate) certificate_identity: String,
    /// Task-meaning digest stored on that certificate.
    pub(crate) digest: String,
    /// Whether the full review check, including a refreshed-head fetch, accepted.
    pub(crate) accepted: bool,
}

/// The review-evidence operations task code calls, implemented by `review`.
pub(crate) trait TaskReviewPort {
    /// Reset a task's review through the task tool.
    fn reset_review(&self, input: &Value) -> Result<Value, OrbitError>;

    /// Reconcile a task's review through the task tool.
    fn reconcile_review(
        &self,
        context: &ToolSessionContext,
        input: &Value,
    ) -> Result<Value, OrbitError>;

    /// Recover a claim through the operator or resident task tool.
    fn recover_claim(
        &self,
        call: ToolCall<'_>,
        input: &OperationInput,
    ) -> Result<(Value, Option<String>), OrbitError>;

    /// Retry an owner handoff through the task tool.
    fn retry_handoff(
        &self,
        caller: ToolCaller<'_>,
        input: &OperationInput,
    ) -> Result<(Value, Option<String>), OrbitError>;

    /// Revoke an owner handoff through the task tool.
    fn revoke_handoff(
        &self,
        caller: ToolCaller<'_>,
        input: &OperationInput,
    ) -> Result<(Value, Option<String>), OrbitError>;

    /// The authenticated, accepted and complete review's final candidate as
    /// recorded, without reading its Git objects: this checkout may not hold
    /// them yet. Only [`Self::accepted_review_candidate`] may authorize a write.
    fn recorded_review_candidate(
        &self,
        task: &Task,
        publication: &NativePublicationIdentity,
    ) -> Result<Option<orbit_types::workflow::ReviewCertificate>, OrbitError>;

    /// [`Self::recorded_review_candidate`] whose candidate this checkout's Git
    /// objects also prove.
    fn accepted_review_candidate(
        &self,
        task: &Task,
        publication: &NativePublicationIdentity,
    ) -> Result<Option<orbit_types::workflow::ReviewCertificate>, OrbitError>;

    /// The head Orbit's own passed review certificate for `task` covers,
    /// authenticated by the owner ledger, or `None`. No remote read.
    fn certified_review_head(&self, task: &Task) -> Result<Option<String>, OrbitError>;

    /// Recheck the artifact and latest attempt locally under the settlement lock.
    fn confirm_replacement_review(
        &self,
        task: &Task,
        certificate: &orbit_types::workflow::ReviewCertificate,
    ) -> Result<bool, OrbitError>;

    /// The required hosted jobs the task's passed review owed the pull
    /// request's own checks instead of running them [ORB-34907]; empty when
    /// no passed certificate names any.
    fn landing_owed_hosted_checks(&self, task: &Task) -> Result<Vec<String>, OrbitError>;

    /// The current effective review admission, before any per-run request.
    fn forecast_review_admission(&self) -> Result<ReviewAdmission, OrbitError>;

    /// Whether every current or captured pre-landing review covers this exact handoff head.
    fn handoff_landing_review_ready(
        &self,
        task: &Task,
        head: Option<&str>,
        manifest: Option<&[ArtifactManifestFileV2]>,
    ) -> Result<bool, OrbitError>;

    /// Judge the landing review before the task write lock. A refreshed head
    /// may fetch the base branch here. [`TaskReviewPort::confirm_handoff_landing_review`]
    /// accepts that judgement under the lock only while its local inputs match.
    fn prepare_handoff_landing_review(
        &self,
        task: &Task,
        head: Option<&str>,
    ) -> Result<HandoffLandingReview, OrbitError>;

    /// Re-check a prepared landing review from local records. No git fetch and
    /// no other remote read. A head that differs from the reviewed commit is
    /// accepted only when `review` already accepted this receipt head,
    /// certificate identity and digest.
    fn confirm_handoff_landing_review(
        &self,
        task: &Task,
        head: Option<&str>,
        review: &HandoffLandingReview,
    ) -> Result<bool, OrbitError>;

    /// The review gate evidence for `task`, read from the certificate its
    /// `artifacts` list; `None` when no gate ever settled it.
    fn task_review_evidence(
        &self,
        task: &Task,
        artifacts: &[ArtifactManifestFileV2],
    ) -> Result<Option<Value>, OrbitError>;

    /// Resume the review evidence hold of in-progress task `task_id` once
    /// the evidence it waited for is attached.
    fn resume_review_evidence(&self, task_id: &str) -> Result<(), OrbitError>;

    /// The owner-question host hold on blocked `task_id`, if that hold is
    /// still the certificate's question for this attempt and candidate.
    fn owner_question_evidence(&self, task_id: &str) -> Result<OwnerQuestionEvidence, OrbitError>;

    /// Why the merged head of `pull_request`, which differs from the
    /// handed-off candidate, cannot complete `task`; `None` when an accepted
    /// review reconciliation covers exactly that head.
    fn merged_head_reconciliation_refusal(
        &self,
        task: &Task,
        accepted: &AcceptedHandoff,
        pull_request: &HandoffPullRequest,
    ) -> Result<Option<String>, OrbitError>;
}
