//! The `notice_standing` consumer: one member per standing fleet notice.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use orbit_automation::AutomationError;
use orbit_automation::members::{MemberAdmission, MemberHost, MemberOutcome, MemberPage};
use orbit_types::record::{AuthorClass, EffectiveStatus, Notice, NoticeKind};
use orbit_types::workflow::automation::members::{
    MAX_BATCH_SIZE, MemberAttempt, MemberBatchEvidence, MemberEvidence, StateMember, bundle_crew,
};
use serde_json::json;

use crate::app::notice::{NoticeListFilter, NoticeStatusFilter, list_notices};
use crate::application::automation::members::Host;

/// Why a retained notice member is admitted or released.
///
/// `Standing` carries no notice body: the member key is already the notice
/// id, and that is the fingerprint a successful run assesses.
enum NoticeDisposition {
    /// `notice_after` is `off`.
    Off,
    /// The notice is gone from this owner's effective read.
    Missing,
    Closed,
    Expired,
    /// Still stored and open, but not a standing warn.
    NotStanding,
    Standing,
}

impl Host<'_> {
    fn is_standing(notice: &Notice, now: DateTime<Utc>, wait_seconds: u64) -> bool {
        if notice.status != EffectiveStatus::Open
            || notice.kind != NoticeKind::Warn
            || notice.author.class == AuthorClass::Operator
            || notice.is_resident_status_line()
        {
            return false;
        }
        let age = now.signed_duration_since(notice.opened_at).num_seconds();
        age >= i64::try_from(wait_seconds).unwrap_or(i64::MAX)
    }

    /// Notice ids that are standing at this evaluation's clock.
    pub(super) fn standing_notice_ids(
        &self,
        now: DateTime<Utc>,
    ) -> Result<BTreeSet<String>, AutomationError> {
        Ok(self
            .standing_notices(now)?
            .into_iter()
            .map(|notice| notice.id)
            .collect())
    }

    /// One page of standing notices, oldest first. A notice that does not
    /// match is omitted. The cursor is `(opened_at, id)`.
    pub(super) fn observe_notice_page(
        &self,
        after: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<MemberPage, AutomationError> {
        let now = self.notice_clock(now);
        let cursor = after
            .map(serde_json::from_str::<(DateTime<Utc>, String)>)
            .transpose()
            .map_err(|error| {
                AutomationError::Evidence(format!("invalid notice continuation: {error}"))
            })?;
        let (_, source) = MemberHost::head(self, &self.trigger.branch)?;
        let mut standing = self.standing_notices(now)?;
        if let Some((opened_at, id)) = cursor.as_ref() {
            standing.retain(|notice| (&notice.opened_at, &notice.id) > (opened_at, id));
        }
        let more = standing.len() > MAX_BATCH_SIZE;
        let mut candidates = Vec::new();
        let mut page_end: Option<(DateTime<Utc>, String)> = None;
        for notice in standing.into_iter().take(MAX_BATCH_SIZE) {
            page_end = Some((notice.opened_at, notice.id.clone()));
            let task_ids = notice
                .linked_task
                .as_ref()
                .map(|task| vec![task.id.clone()])
                .unwrap_or_default();
            candidates.push(StateMember {
                key: notice.id.clone(),
                task_ids,
                fingerprint: notice.id.clone(),
                source: source.clone(),
                evidence: json!({
                    "notice_id": notice.id,
                    "revision": notice.revision,
                    "workspace_id": notice.workspace.id,
                    "workspace_name": notice.workspace.name,
                    "linked_task": notice.linked_task.as_ref().map(|task| &task.id),
                    "linked_task_status": notice
                        .linked_task
                        .as_ref()
                        .and_then(|task| task.status.clone()),
                }),
                first_seen: now,
                changed_at: now,
                crew: bundle_crew(None),
            });
        }
        let next = if more {
            page_end
                .map(|(opened_at, id)| serde_json::to_string(&(opened_at, id)))
                .transpose()
                .map_err(|error| AutomationError::Evidence(error.to_string()))?
        } else {
            None
        };
        Ok(MemberPage {
            candidates,
            withheld: BTreeMap::new(),
            next,
        })
    }

    /// Admit a notice that is still standing for the same id.
    pub(super) fn notice_admission(
        &self,
        member: &StateMember,
    ) -> Result<MemberAdmission, AutomationError> {
        let now = self.notice_clock(Utc::now());
        Ok(match self.disposition(&member.key, now)? {
            NoticeDisposition::Off => MemberAdmission::Retire("notice_after_off".into()),
            NoticeDisposition::Missing | NoticeDisposition::Closed => {
                MemberAdmission::Retire("notice_closed".into())
            }
            NoticeDisposition::Expired => MemberAdmission::Retire("notice_expired".into()),
            NoticeDisposition::NotStanding => MemberAdmission::Retire("notice_not_standing".into()),
            NoticeDisposition::Standing => {
                if member.fingerprint != member.key {
                    MemberAdmission::Retire("material_changed".into())
                } else {
                    MemberAdmission::Admit
                }
            }
        })
    }

    /// A notice that left open releases its member without assessing it.
    /// A run that succeeded while the notice still stands assesses the
    /// notice id. A run that stopped unsuccessfully retries.
    pub(super) fn notice_outcome(
        &self,
        attempt: &MemberAttempt,
        action_id: &str,
        stopped: bool,
        run_state: orbit_types::workflow::JobRunState,
    ) -> Result<MemberOutcome, AutomationError> {
        let now = self.notice_clock(Utc::now());
        let mut applied = Vec::new();
        let mut failed = BTreeMap::new();
        let mut superseded = BTreeMap::new();
        for member in attempt.members() {
            match self.disposition(&member.key, now)? {
                NoticeDisposition::Standing => {
                    if !stopped {
                        return Ok(MemberOutcome::Pending);
                    }
                    if run_state != orbit_types::workflow::JobRunState::Success {
                        failed.insert(member.key.clone(), "notification_not_completed".into());
                        continue;
                    }
                    applied.push(MemberEvidence {
                        action_id: action_id.into(),
                        attempt_id: attempt.id.clone(),
                        member_key: member.key.clone(),
                        input_fingerprint: member.fingerprint.clone(),
                        resulting_fingerprint: member.key.clone(),
                        ready: true,
                        result: member.evidence.clone(),
                    });
                }
                NoticeDisposition::Off => {
                    superseded.insert(member.key.clone(), "notice_after_off".into());
                }
                NoticeDisposition::Missing | NoticeDisposition::Closed => {
                    superseded.insert(member.key.clone(), "notice_closed".into());
                }
                NoticeDisposition::Expired => {
                    superseded.insert(member.key.clone(), "notice_expired".into());
                }
                NoticeDisposition::NotStanding => {
                    superseded.insert(member.key.clone(), "notice_not_standing".into());
                }
            }
        }
        Ok(MemberOutcome::Settled(MemberBatchEvidence {
            action_id: action_id.into(),
            attempt_id: attempt.id.clone(),
            applied,
            failed,
            superseded,
        }))
    }

    fn notice_clock(&self, fallback: DateTime<Utc>) -> DateTime<Utc> {
        if self.notice_now.get().is_none() {
            self.notice_now.set(Some(fallback));
        }
        self.notice_now.get().unwrap_or(fallback)
    }

    /// Every notice this owner's effective read returns, cached for the
    /// evaluation clock. The list is the home workspace plus global notices;
    /// a global notice is one row.
    fn effective_notices(&self, now: DateTime<Utc>) -> Result<Vec<Notice>, AutomationError> {
        let now = self.notice_clock(now);
        if let Some((cached_at, notices)) = self.notice_scan.borrow().as_ref()
            && *cached_at == now
        {
            return Ok(notices.clone());
        }
        let filter = NoticeListFilter {
            status: NoticeStatusFilter::All,
            include_global: true,
            all_workspaces: false,
            limit: None,
            ..Default::default()
        };
        let listing = list_notices(self.runtime, &filter)?;
        *self.notice_scan.borrow_mut() = Some((now, listing.notices.clone()));
        Ok(listing.notices)
    }

    fn disposition(
        &self,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<NoticeDisposition, AutomationError> {
        let Some(wait) = self.runtime.decision_channel_notice_after() else {
            return Ok(NoticeDisposition::Off);
        };
        let now = self.notice_clock(now);
        let Some(notice) = self
            .effective_notices(now)?
            .into_iter()
            .find(|notice| notice.id == id)
        else {
            return Ok(NoticeDisposition::Missing);
        };
        Ok(match notice.status {
            EffectiveStatus::Closed => NoticeDisposition::Closed,
            EffectiveStatus::Expired => NoticeDisposition::Expired,
            EffectiveStatus::Open => {
                if Self::is_standing(&notice, now, wait) {
                    NoticeDisposition::Standing
                } else {
                    NoticeDisposition::NotStanding
                }
            }
        })
    }

    fn standing_notices(&self, now: DateTime<Utc>) -> Result<Vec<Notice>, AutomationError> {
        let Some(wait) = self.runtime.decision_channel_notice_after() else {
            return Ok(Vec::new());
        };
        let now = self.notice_clock(now);
        let mut standing = self
            .effective_notices(now)?
            .into_iter()
            .filter(|notice| Self::is_standing(notice, now, wait))
            .collect::<Vec<_>>();
        standing.sort_by(|left, right| {
            left.opened_at
                .cmp(&right.opened_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(standing)
    }
}
