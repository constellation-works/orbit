use serde::{Deserialize, Serialize};

/// Facts certified when conflict recovery leaves a candidate on its covering base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateAbsorbed {
    /// The recovered branch.
    pub head: String,
    /// The base commit the recovered branch sits on.
    pub base_sha: String,
    /// The base ref that still reaches the covering commit.
    pub base_ref: String,
    /// The commit that already carries the candidate's content.
    pub covering_commit: String,
}

impl std::fmt::Display for CandidateAbsorbed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[candidate_absorbed] git_rebase: conflict recovery left '{}' on base \
             '{}' with no candidate commit; covering commit {} on '{}' already carries the \
             candidate's change, so verified no-diff settlement completes the task",
            self.head, self.base_sha, self.covering_commit, self.base_ref
        )
    }
}

/// Why executable-generation admission refused an operation.
///
/// Clock ticks select quiet holds and recorded upgrade refusals by this kind;
/// the accompanying message remains diagnostic only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeAdmissionRefusalKind {
    /// A writer cannot join the still-running foreign generation.
    WritesWhileForeign,
    /// A pending generation switch holds admission, including an expired waiter.
    SwitchPending,
    /// Live participants did not yield for a breaking migration in time.
    BreakingWaiting,
    /// This binary cannot run beside the live participants.
    Incompatible,
    /// Another admission refusal, with no special clock handling.
    Other,
}

/// A typed admission refusal that retains the execution error's wire message.
/// Boxed in [`crate::OrbitError`] to keep its size bounded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeAdmissionRefusal {
    /// The admission decision, independent of its wording.
    pub kind: UpgradeAdmissionRefusalKind,
    /// The diagnostic and remedy, without the execution error prefix.
    pub message: String,
}

/// Orbit could not read or authenticate the evidence a workflow prerequisite
/// decision needs. Callers branch on this type; `reason` is diagnostic only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowEvidenceUnavailable {
    /// What could not be read or verified.
    pub reason: String,
}

impl std::fmt::Display for WorkflowEvidenceUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "workflow prerequisite evidence is unavailable ({})",
            self.reason
        )
    }
}

/// A delivery push the forge kept refusing past its retry budget, decided where
/// the push gave up. Callers read the hold from here, never from `message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgePushHoldFailure {
    /// The push the forge refused.
    pub hold: orbit_types::workflow::ForgeUnavailableHold,
    /// The rendered message, without the `execution failed: ` prefix.
    pub message: String,
}

/// How a failed private automation VCS operation reads, decided once where
/// the provider's diagnostic is read rather than from a rendered message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivateVcsFailureClass {
    /// A transient gateway, transport or GraphQL failure that carries no
    /// credential, permission or permanent-HTTP diagnostic, so a failed
    /// read-only observation may be retried later.
    TransientObservation,
    /// A transient failure whose diagnostic also names a credential,
    /// permission or permanent-HTTP refusal. A lookup may retry it; an
    /// observation is not resumable on it.
    Transient,
    /// A read-only completion observation lost to a transient observation
    /// failure before any completion mutation. The host may resume the
    /// unchanged completion only after authenticating its prefix.
    CompletionObservationUnavailable,
    /// The local GitHub quota guard refused a merge before dispatch.
    LocalMergeQuotaRefused,
    /// The local GitHub quota guard refused a delivery PR list before dispatch.
    LocalGraphqlPrListQuotaRefused,
    /// The local GitHub quota guard refused a delivery PR view before dispatch.
    LocalGraphqlPrViewQuotaRefused,
    /// The host holds no usable GitHub credential: no login or token, or the
    /// provider rejected the one sent.
    Credential,
    /// The provider accepted the credential but refused a permission the call
    /// needs, such as GitHub's "Resource not accessible by integration".
    Permission,
    /// Any other failure.
    Other,
}

impl PrivateVcsFailureClass {
    /// Whether the provider failure was transient, whatever completion then
    /// decided about it.
    pub fn is_transient(self) -> bool {
        !matches!(
            self,
            Self::Other
                | Self::Credential
                | Self::Permission
                | Self::LocalMergeQuotaRefused
                | Self::LocalGraphqlPrListQuotaRefused
                | Self::LocalGraphqlPrViewQuotaRefused
        )
    }
}

/// A private automation VCS operation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateVcsFailure {
    /// The operation that failed.
    pub operation: String,
    /// How the provider's diagnostic reads.
    pub class: PrivateVcsFailureClass,
    /// The rendered message, without the `execution failed: ` prefix.
    pub message: String,
    /// Throttling evidence from a provider read or the host's quota guard.
    /// The class decides whether the call is eligible for a transient retry.
    pub read_throttle: Option<ProviderReadThrottle>,
}

/// What an authenticated provider throttling answer to a read made
/// observable. Every field is optional: an absent field was not observed and
/// must never be invented. None of them carries a credential.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderReadThrottle {
    /// The provider's `Retry-After` wait, in seconds from the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
    /// The provider's rate-limit reset instant, in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_epoch_seconds: Option<u64>,
    /// `reset_epoch_seconds` is the end of the host guard's own cooldown,
    /// chosen because the provider gave no time. It says when a call may leave
    /// the host again, never when the provider's quota resets.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_cooldown: bool,
    /// The rate-limit resource the provider named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// The throttled account as the provider named it, such as `user ID 1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    /// The provider's request identifier for the throttled answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Set in memory only when the host's core quota guard refuses an eligible
    /// delivery read or merge before dispatch.
    #[serde(skip)]
    pub local_core_hold: Option<GithubCoreQuotaHold>,
}

impl ProviderReadThrottle {
    /// When the provider said its limit ends: the later of its reset and its
    /// `Retry-After` counted from `now`. `None` when it gave no usable time.
    #[must_use]
    pub fn provided_reset(&self, now: u64) -> Option<u64> {
        if self.local_cooldown {
            return None;
        }
        let retry_after = self
            .retry_after_seconds
            .and_then(|wait| now.checked_add(wait));
        [self.reset_epoch_seconds, retry_after]
            .into_iter()
            .flatten()
            .filter(|reset| is_usable_reset(*reset, now))
            .max()
    }
}

/// The credential binding and reset of a delivery request refused by the local
/// GitHub core quota guard. Provider diagnostics cannot construct this evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubCoreQuotaHold {
    /// Opaque account binding, resolved to the effective credential before
    /// the host records recovery evidence.
    pub account: String,
    /// Unix seconds at which the exhausted window ends.
    pub reset_epoch_seconds: u64,
    /// The hold to preserve when the current delivery cannot reuse its prefix.
    #[serde(skip)]
    pub fallback: Option<orbit_types::workflow::DeliveryRefusal>,
}

/// Whether `reset` lies after `now` and is an instant the host can represent.
#[must_use]
pub fn is_usable_reset(reset: u64, now: u64) -> bool {
    reset > now
        && i64::try_from(reset)
            .is_ok_and(|seconds| chrono::DateTime::from_timestamp(seconds, 0).is_some())
}
