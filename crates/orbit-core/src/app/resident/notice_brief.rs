//! The notices a resident cycle's brief quotes to the model, bounded.
//!
//! The complete in-scope listing feeds the authority, maintenance and
//! standing-warn reads. The model sees only a fixed window of it: the
//! scope filter runs first, then this cut, so retained history of the
//! mandate's own workspaces can never grow the brief. The rest stay
//! reachable by id through `orbit.notice.show` and `orbit.notice.list`.

use orbit_types::record::{EffectiveStatus, Notice};
use serde_json::{Value, json};

use crate::app::notice::BRIEF_BODY_CHARS;

/// Most notices one cycle's brief quotes: the open-notice cap of a workspace.
pub(super) const RESIDENT_BRIEF_NOTICES: usize = 20;

/// The brief's `notices` and the counts that say what it left out.
pub(super) struct BriefNotices {
    pub(super) entries: Vec<Value>,
    pub(super) total: usize,
    pub(super) omitted: usize,
}

/// The bounded quote of `notices`, which are already in the mandate's scope
/// and in list order: open ones first, then the retained closed and expired
/// ones, at most [`RESIDENT_BRIEF_NOTICES`], each body cut to
/// [`BRIEF_BODY_CHARS`] characters.
pub(super) fn brief_notices(notices: &[Notice]) -> BriefNotices {
    let (open, ended): (Vec<&Notice>, Vec<&Notice>) = notices
        .iter()
        .partition(|notice| notice.status == EffectiveStatus::Open);
    let entries: Vec<Value> = open
        .into_iter()
        .chain(ended)
        .take(RESIDENT_BRIEF_NOTICES)
        .map(entry)
        .collect();
    let omitted = notices.len() - entries.len();
    BriefNotices {
        entries,
        total: notices.len(),
        omitted,
    }
}

fn entry(notice: &Notice) -> Value {
    let limit = BRIEF_BODY_CHARS as usize;
    let body_truncated = notice.body.chars().count() > limit;
    let body: String = if body_truncated {
        notice.body.chars().take(limit).collect()
    } else {
        notice.body.clone()
    };
    json!({
        "id": notice.id,
        "kind": notice.kind,
        "status": notice.status,
        "workspace": notice.workspace.name,
        "untrusted_title": notice.title,
        "untrusted_body": body,
        "body_truncated": body_truncated,
    })
}
