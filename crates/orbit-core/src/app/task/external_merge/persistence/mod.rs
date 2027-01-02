//! Write a settlement of a merged delivery, and what its landing note records.

mod external_merge;
mod settlement;
mod verified_close;

use orbit_common::OrbitError;
use orbit_types::task::Task;

use super::candidate::DeliveryLanding;
use super::model::BacklogDelivery;
use super::rescued;
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::TaskRunReadPort;
use crate::runtime::Run;

pub(super) use external_merge::write_external_merge_settlement_as;
pub(super) use settlement::{write_settlement_as, write_settlement_checked};
pub(super) use verified_close::record_sweep_refusal;
pub(crate) use verified_close::{
    check_verified_close, close_owner_merged_handoff, verify_owner_handoff_merge,
};

/// What a settlement's landing note records besides the merge.
pub(in crate::app::task::external_merge) enum SettlementNote<'a> {
    /// An operator-rescued follower claim's merge.
    Rescued(&'a rescued::RecoveredMerge),
    /// A recorded delivery's merge. When the pull request merged at a clean
    /// base refresh, this names the verified starting head: the published
    /// head, or an accepted complete review's authenticated final candidate.
    Landing {
        delivery: &'a DeliveryLanding,
        backlog_delivery: Option<BacklogDelivery>,
    },
}

/// The mutable records used to authenticate an exact owner publication.
/// Comparing them under the write lock needs no Git or forge call.
#[derive(PartialEq, Eq)]
pub(in crate::app::task::external_merge) struct OwnerPublicationRevision {
    publisher: Option<String>,
    run: blake3::Hash,
    history: String,
}

impl OwnerPublicationRevision {
    fn publisher(&self) -> Option<&str> {
        self.publisher.as_deref()
    }
}

pub(in crate::app::task::external_merge) fn owner_publication_revision(
    rt: &Run,
    task: &Task,
    publisher: Option<&str>,
) -> Result<Option<OwnerPublicationRevision>, OrbitError> {
    let Some(run) = TaskJob(rt).current_publication_run_digest(task, publisher)? else {
        return Ok(None);
    };
    let history = match rt
        .stored()
        .stores()
        .task_history()
        .task_history_stamp(&task.id)?
    {
        Some(stamp) => stamp,
        None => {
            let history = serde_json::to_vec(&task::get_task_history(rt.stored(), &task.id)?)
                .map_err(|error| {
                    OrbitError::Store(format!("could not encode task history: {error}"))
                })?;
            blake3::hash(&history).to_hex().to_string()
        }
    };
    Ok(Some(OwnerPublicationRevision {
        publisher: publisher.map(str::to_owned),
        run,
        history,
    }))
}
