//! Review's side of the automation-owned port [ORB-17939].

use chrono::{DateTime, Utc};
use orbit_automation::AutomationError;
use orbit_common::OrbitError;
use orbit_types::workflow::ReviewCrewPoolMember;
use orbit_types::workflow::automation::recovery::{ModelRefusedCrew, OsExcludedCrew};
use orbit_types::workflow::automation::{AutomationState, SourcePage};
use std::collections::BTreeSet;

use super::coverage::exclusions;
use super::crew::configured_pool_members;
use crate::OrbitRuntime;
use crate::app::automation::AutomationReviewPort;
use crate::app::automation::source::Source;
use crate::app::task::{CrewCandidate, CrewPoolDraw};

/// Review's implementation of the automation-owned [`AutomationReviewPort`],
/// bound in `app::port`.
pub(crate) struct AutomationPort<'a>(pub(crate) &'a OrbitRuntime);

impl AutomationReviewPort for AutomationPort<'_> {
    fn certified_review_exclusions(
        &self,
        source: &Source<'_>,
        state: &AutomationState,
        page: &mut SourcePage,
        dry_run: bool,
    ) -> Result<(), AutomationError> {
        exclusions(self.0, source, state, page, dry_run)
    }

    fn review_pool_members(
        &self,
        entries: &[String],
        key: &str,
    ) -> Result<Vec<ReviewCrewPoolMember>, OrbitError> {
        configured_pool_members(self.0.base(), entries, key)
    }

    fn review_pool_split_by_os(
        &self,
        pool: Vec<ReviewCrewPoolMember>,
        tags: &[String],
    ) -> Result<(Vec<ReviewCrewPoolMember>, Vec<OsExcludedCrew>), OrbitError> {
        super::crew::review_pool_by_os(self.0.host(), pool, tags)
    }

    fn review_pool_without_refused_models(
        &self,
        pool: Vec<ReviewCrewPoolMember>,
        now: DateTime<Utc>,
    ) -> Result<(Vec<ReviewCrewPoolMember>, Vec<ModelRefusedCrew>), OrbitError> {
        super::crew::review_pool_minus_refused_models(self.0.host(), pool, now)
    }

    fn review_pool_candidates(
        &self,
        pool: &[ReviewCrewPoolMember],
    ) -> Result<Vec<CrewCandidate>, OrbitError> {
        super::crew::review_crew_candidates(self.0.host(), pool)
    }

    fn draw_after_landing_reviewer(
        &self,
        eligible: &[ReviewCrewPoolMember],
        implementers: &BTreeSet<String>,
        random: &mut impl FnMut() -> Result<u64, OrbitError>,
    ) -> Result<CrewPoolDraw, OrbitError> {
        super::crew::select_review_crew(self.0.host(), eligible, implementers, random)
    }
}
