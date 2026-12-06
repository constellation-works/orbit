//! What the `notice_standing` consumer needs from notice [ORB-31031].
//!
//! The consumer reads this owner's effective notices and selects the ones
//! standing at the evaluation clock. `notice` owns the listing and the
//! standing rule, and it sits above automation in the declared order, so a
//! direct call from here would name an app above automation. This port is
//! the way in: `notice` implements it on a runtime-backed adapter bound in
//! `app::port`.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::record::Notice;

/// Notice reads the `notice_standing` consumer calls, implemented by
/// `notice`.
pub(crate) trait AutomationNoticePort {
    /// Every notice this owner's effective read returns: the home workspace
    /// plus global notices, of every status, with no limit.
    fn effective_notices(&self) -> Result<Vec<Notice>, OrbitError>;

    /// The standing notices of `notices` at `now`, oldest first: open
    /// warns that a non-operator posted and that have waited `wait` seconds.
    /// `None` selects none.
    fn standing_notices(
        &self,
        notices: Vec<Notice>,
        now: DateTime<Utc>,
        wait: Option<u64>,
    ) -> Vec<Notice>;
}
