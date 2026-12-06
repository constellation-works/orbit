//! Lease notification of task surfaces, including publications without a
//! reservation. A stable surface key makes recovery and index repair replay safe.

use orbit_common::OrbitError;
use orbit_types::task::{TaskEnvelopeV2, TaskStatus, is_no_diff_expected};
use serde_json::json;

use super::TaskCoordination;
use super::admission::canonical_footprint;
use crate::repository::task_reservation::notices::TaskLeaseNotice;

impl<B: std::ops::Deref<Target = crate::boundary::TaskCommitBoundary>> TaskCoordination<B> {
    pub(crate) fn task_lease_notice(
        &self,
        envelope: &TaskEnvelopeV2,
    ) -> Result<Option<TaskLeaseNotice>, OrbitError> {
        if !matches!(envelope.status, TaskStatus::InProgress | TaskStatus::Review)
            || is_no_diff_expected(&envelope.tags)
            || envelope.context_files.is_empty()
        {
            return Ok(None);
        }
        let Some(checkout) = self.boundary.find_workspace_checkout()? else {
            return Ok(None);
        };
        let paths = canonical_footprint(&envelope.context_files, &checkout.repo_root)?;
        let orbit_dir = checkout.orbit_dir.to_string_lossy().into_owned();
        let workspace_id = self.boundary.workspace_id().to_owned();
        let task_id = envelope.id.clone();
        let event_key = format!("task:{}:{}", envelope.id, json!(paths));
        Ok(Some(TaskLeaseNotice {
            orbit_dir,
            workspace_id,
            task_id,
            paths,
            event_key,
        }))
    }

    pub(crate) fn record_task_lease_overlaps(
        &self,
        envelope: &TaskEnvelopeV2,
    ) -> Result<(), OrbitError> {
        if let Some(notice) = self.task_lease_notice(envelope)? {
            self.boundary
                .record_lease_overlaps(&notice.lease_overlap_event())?;
        }
        Ok(())
    }
}
