//! Manual and automatic notice closure.

mod operation;
mod resident;

use chrono::{DateTime, Utc};
use orbit_common::{NoticeRefusalCode, OrbitError};
use orbit_store::Store;
use orbit_store::contract::{NoticeEventRow, NoticeRow, NoticeScopeFilter};
use orbit_types::record::{
    AuthorClass, EffectiveStatus, Notice, NoticeAuthor, NoticeCloseCause, NoticeClosed,
};

#[cfg(feature = "test-support")]
use super::test_support;
use super::{
    LinkedDone, NoticeAudit, NoticeCaller, NoticeCloseResult, NoticeSelector, notice_row,
    parse_notice_row, refuse,
};
use crate::app::task::TaskNoticePort;
use crate::runtime::Run;
use crate::runtime::Stored;
use operation::SystemNoticeCloseCause;

pub(crate) use operation::TaskPort;
pub(super) use operation::linked_done_at;
pub use operation::{close_notice, run_notice_closure_tick};
