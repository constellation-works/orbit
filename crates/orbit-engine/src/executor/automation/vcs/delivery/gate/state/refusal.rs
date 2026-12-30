use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;

use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::merge_state::BlockedCheckRefusal;

/// Why a BLOCKED head's check wait could not be refined. Displays as its
/// reason; `cause` is the provider read that failed, when one did, so a stop
/// built from the reason keeps that failure's class.
pub(in crate::executor::automation::vcs) struct CheckWaitRefusal {
    pub(super) reason: String,
    pub(super) cause: Option<Box<OrbitError>>,
    pub(super) refusal: Option<DeliveryRefusal>,
}

impl CheckWaitRefusal {
    /// A provider read failed before a verdict. A delivery refusal on `error`
    /// stays that refusal.
    pub(in crate::executor::automation::vcs) fn from_cause(error: OrbitError) -> Self {
        Self::unread(error.to_string(), error)
    }

    /// [`Self::from_cause`] with a `reason` that says which read failed.
    pub(in crate::executor::automation::vcs::delivery::gate) fn unread(
        reason: String,
        cause: OrbitError,
    ) -> Self {
        Self {
            reason,
            cause: Some(Box::new(cause)),
            refusal: None,
        }
    }

    /// The error `wrap` renders from the reason, carrying the class of the
    /// failed provider read behind it.
    pub(in crate::executor::automation::vcs) fn into_error(
        self,
        wrap: impl FnOnce(&str) -> OrbitError,
    ) -> OrbitError {
        let wrapper = wrap(&self.reason);
        let refusal = self.refusal.or(match self.cause.as_deref() {
            Some(OrbitError::DeliveryRefused { refusal, .. }) => Some(*refusal),
            _ => None,
        });
        if let Some(refusal) = refusal {
            let throttle = self
                .cause
                .as_deref()
                .and_then(OrbitError::private_vcs_failure)
                .and_then(|failure| failure.read_throttle.as_ref());
            return operations::process::carry_read_hold(throttle, wrapper, refusal);
        }
        match &self.cause {
            Some(cause) => operations::carry_class(cause, wrapper),
            None => wrapper,
        }
    }
}

impl From<String> for CheckWaitRefusal {
    fn from(reason: String) -> Self {
        Self {
            reason,
            cause: None,
            refusal: None,
        }
    }
}

impl From<BlockedCheckRefusal> for CheckWaitRefusal {
    fn from(reason: BlockedCheckRefusal) -> Self {
        Self {
            reason: reason.to_string(),
            cause: None,
            refusal: reason.delivery_refusal(),
        }
    }
}

impl From<&str> for CheckWaitRefusal {
    fn from(reason: &str) -> Self {
        reason.to_string().into()
    }
}

impl std::fmt::Display for CheckWaitRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}
