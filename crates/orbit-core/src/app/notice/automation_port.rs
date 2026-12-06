//! Notice's side of the automation-owned notice port.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::record::Notice;

use super::{NoticeListFilter, NoticeStatusFilter, list_notices, select_standing_notices};
use crate::OrbitRuntime;
use crate::app::automation::AutomationNoticePort;

/// Binds the `notice_standing` consumer's notice reads to the current
/// workspace runtime.
pub(crate) struct AutomationPort<'a>(pub(crate) &'a OrbitRuntime);

impl AutomationNoticePort for AutomationPort<'_> {
    fn effective_notices(&self) -> Result<Vec<Notice>, OrbitError> {
        let filter = NoticeListFilter {
            status: NoticeStatusFilter::All,
            include_global: true,
            all_workspaces: false,
            limit: None,
            ..Default::default()
        };
        Ok(list_notices(self.0, &filter)?.notices)
    }

    fn standing_notices(
        &self,
        notices: Vec<Notice>,
        now: DateTime<Utc>,
        wait: Option<u64>,
    ) -> Vec<Notice> {
        select_standing_notices(notices, now, wait)
    }
}
