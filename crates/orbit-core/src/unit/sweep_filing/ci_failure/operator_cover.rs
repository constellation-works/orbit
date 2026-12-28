//! Archive and rejection holds, checked against the retained cause rather
//! than treating a historical broad job/step key as proof of equivalence.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{TaskRelationType, TaskStatus, is_valid_orb_task_id};
use serde::Serialize;
use std::collections::BTreeMap;

use super::cluster::FailureCluster;
use super::filing::CI_FAILURE_KEY_TAG_PREFIX;
use super::identity::CiTaskIdentities;
use crate::app::automation::source::Source;
use crate::app::task::ci_sweep_resolution::RESOLVED_ELSEWHERE_EVENT;
use crate::app::task::{self, FailedOperatorCover};
use crate::runtime::Run;
use crate::unit::crew_pool::CI_FAILURE_TAG;
use crate::unit::sweep_filing::duplicate_task::DuplicateTaskLookup;
use crate::unit::sweep_filing::{full_revision, landed_task_commit};

/// Hours an archived or rejected CI sweep task suppresses re-filing.
///
/// The former `ci_failure.operator_suppression_hours` default, fixed when the key was removed [ORB-22808].
pub(crate) const OPERATOR_SUPPRESSION_HOURS: i64 = 6;

pub(super) struct OperatorAssessment {
    pub(super) withheld: Option<OperatorCoverWithholding>,
    pub(super) failed_covers: Vec<FailedOperatorCover>,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(super) enum OperatorCoverWithholding {
    Withheld {
        reason: ArchiveWithholdingReason,
        archive_actor: Option<String>,
        task_id: String,
        owner: Option<String>,
        candidate_owner: Option<String>,
        failure_key: String,
        cluster_key: String,
        status: TaskStatus,
        until: Option<DateTime<Utc>>,
    },
    Covered {
        reason: CoverWithholdingReason,
        archive_actor: Option<String>,
        task_id: String,
        owner: String,
        cover: String,
        landed_commit: Option<String>,
        failure_key: String,
        cluster_key: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ArchiveWithholdingReason {
    ArchiveIdentityUnavailable,
    AutomationArchived,
    OperatorArchived,
    ArchiveProvenanceUnavailable,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CoverWithholdingReason {
    OperatorCoverOpen,
    OperatorCoverUnavailable,
    AwaitingCoverCommit,
}

/// Provenance of an owner's latest transition into its current status.
#[derive(Clone)]
struct StatusDecision {
    actor: Option<String>,
    at: DateTime<Utc>,
    resolved_elsewhere: bool,
}

enum CoverState {
    Open,
    Landed(String),
    Closed,
    Unavailable,
}

pub(super) struct OperatorCovers<'a> {
    runtime: &'a Run,
    source: Source<'a>,
    now: DateTime<Utc>,
    suppression: Duration,
    covers: BTreeMap<String, CoverState>,
    /// The status decision per assessed owner, read at most
    /// once however many clusters name the same owner.
    decisions: BTreeMap<String, Option<StatusDecision>>,
}

impl<'a> OperatorCovers<'a> {
    pub(super) fn new(runtime: &'a Run) -> Result<Self, OrbitError> {
        Ok(Self {
            runtime,
            source: Source::new(&runtime.base().paths().repo_root, runtime.base().env()),
            now: runtime.base().ci_failure_time().unwrap_or_else(Utc::now),
            suppression: Duration::hours(OPERATOR_SUPPRESSION_HOURS),
            covers: BTreeMap::new(),
            decisions: BTreeMap::new(),
        })
    }

    /// The owner's latest transition into its current status, with its
    /// provenance and an empty actor already filtered out.
    fn decision(
        &mut self,
        owner_id: &str,
        status: TaskStatus,
    ) -> Result<Option<StatusDecision>, OrbitError> {
        if let Some(decision) = self.decisions.get(owner_id) {
            return Ok(decision.clone());
        }
        let history = task::get_task_history(self.runtime.stored(), owner_id)?;
        let decision = history
            .iter()
            .rev()
            .find(|event| event.to_status == Some(status))
            .map(|event| StatusDecision {
                actor: Some(event.by.clone()).filter(|actor| !actor.trim().is_empty()),
                at: event.at,
                resolved_elsewhere: event.event == RESOLVED_ELSEWHERE_EVENT,
            });
        self.decisions
            .insert(owner_id.to_string(), decision.clone());
        Ok(decision)
    }

    pub(super) fn assess<L: DuplicateTaskLookup + ?Sized>(
        &mut self,
        cluster: &FailureCluster,
        lookup: &L,
        identities: &CiTaskIdentities<'_>,
    ) -> Result<OperatorAssessment, OrbitError> {
        let mut owners = BTreeMap::new();
        for key in std::iter::once(&cluster.failure_key).chain(&cluster.legacy_keys) {
            for task in
                lookup.list_task_metadata_by_tags(&[format!("{CI_FAILURE_KEY_TAG_PREFIX}{key}")])?
            {
                if matches!(task.status, TaskStatus::Archived | TaskStatus::Rejected)
                    && task.tags.iter().any(|tag| tag == CI_FAILURE_TAG)
                {
                    let task = lookup.get_listed_task(&task.id)?;
                    if cluster.compiler_cause.is_none()
                        && !cluster.signature_is_step_fallback
                        && identities.for_task(&task)?.is_some_and(|record| {
                            record.archive_signature.as_deref().is_some_and(|recorded| {
                                !cluster.matches_recorded_signature(recorded)
                            })
                        })
                    {
                        continue;
                    }
                    // Old compiler keys can collide on chatter. Retain the
                    // same supplying-evidence requirement as open-owner lookup.
                    if cluster.compiler_cause.is_some()
                        && key != &cluster.failure_key
                        && !identities.for_task(&task)?.is_some_and(|record| {
                            cluster
                                .sources
                                .iter()
                                .any(|source| record.matches_source(source))
                        })
                    {
                        continue;
                    }
                    owners.insert(task.id.clone(), task);
                }
            }
        }
        // A compiler failure key embeds the observed checkout, so a hold taken
        // at one commit is invisible to the exact-key lookup at the next. Match
        // closed CI-sweep owners on the same location-free diagnostic set the
        // open-owner lookup uses; the exact key stays the reported evidence.
        if let Some(identity) = cluster.open_compiler_identity() {
            for task in lookup.list_task_metadata()?.iter() {
                if matches!(task.status, TaskStatus::Archived | TaskStatus::Rejected)
                    && task.tags.iter().any(|tag| tag == CI_FAILURE_TAG)
                {
                    // Judge identity on the listed read: an unrelated archive's
                    // unreadable payload must not fail the batch first.
                    let task = lookup.get_listed_task(&task.id)?;
                    if identities.for_task(&task)?.is_some_and(|record| {
                        record.identity.open_compiler_set.as_ref() == Some(&identity)
                    }) {
                        owners.entry(task.id.clone()).or_insert(task);
                    }
                }
            }
        }
        let mut assessment = OperatorAssessment {
            withheld: None,
            failed_covers: Vec::new(),
        };
        for owner in owners.values() {
            // Later metadata edits must neither change provenance nor restart
            // the window taken from the status decision.
            let decision = self.decision(&owner.id, owner.status)?;
            if decision
                .as_ref()
                .is_some_and(|decision| decision.resolved_elsewhere)
            {
                continue;
            }
            let actor = decision
                .as_ref()
                .and_then(|decision| decision.actor.as_deref());
            let cause_known = cluster.compiler_cause.is_some()
                || (!cluster.signature_is_step_fallback
                    && identities.for_task(owner)?.is_some_and(|record| {
                        record
                            .archive_signature
                            .as_deref()
                            .is_some_and(|recorded| cluster.matches_recorded_signature(recorded))
                    }));
            let covers = owner
                .relations
                .iter()
                .filter(|relation| relation.relation_type == TaskRelationType::CoveredBy)
                .collect::<Vec<_>>();
            if covers.is_empty() || !cause_known {
                let archived_at = decision
                    .as_ref()
                    .map(|decision| decision.at)
                    .unwrap_or(owner.updated_at);
                let reason = if !cause_known {
                    ArchiveWithholdingReason::ArchiveIdentityUnavailable
                } else {
                    match actor {
                        Some(actor) if is_automation_actor(actor) => {
                            ArchiveWithholdingReason::AutomationArchived
                        }
                        Some(_) => ArchiveWithholdingReason::OperatorArchived,
                        None => ArchiveWithholdingReason::ArchiveProvenanceUnavailable,
                    }
                };
                if self.now < archived_at + self.suppression || !covers.is_empty() {
                    assessment.withheld = Some(OperatorCoverWithholding::Withheld {
                        reason,
                        archive_actor: actor.map(str::to_owned),
                        task_id: owner.id.clone(),
                        owner: cause_known.then(|| owner.id.clone()),
                        candidate_owner: (!cause_known).then(|| owner.id.clone()),
                        failure_key: cluster.failure_key.clone(),
                        cluster_key: cluster.cluster_key.clone(),
                        status: owner.status,
                        until: covers.is_empty().then_some(archived_at + self.suppression),
                    });
                    return Ok(assessment);
                }
                continue;
            }
            for relation in covers {
                let target = &relation.target;
                if !self.covers.contains_key(target) {
                    // Bound forge and delivery reads, failing closed per key.
                    let state = if self.covers.len() >= 16 {
                        CoverState::Unavailable
                    } else {
                        self.read_cover(target, lookup)
                    };
                    self.covers.insert(target.clone(), state);
                }
                let (reason, landed) = match &self.covers[target] {
                    CoverState::Closed => continue,
                    CoverState::Open => (CoverWithholdingReason::OperatorCoverOpen, None),
                    CoverState::Unavailable => {
                        (CoverWithholdingReason::OperatorCoverUnavailable, None)
                    }
                    CoverState::Landed(commit) => {
                        if matches!(
                            self.source.is_ancestor(commit, &cluster.tested_commit),
                            Ok(true)
                        ) {
                            assessment.failed_covers.push(FailedOperatorCover {
                                task_id: owner.id.clone(),
                                cover: target.clone(),
                                landed_commit: commit.clone(),
                                failure_key: cluster.failure_key.clone(),
                            });
                            continue;
                        }
                        (
                            CoverWithholdingReason::AwaitingCoverCommit,
                            Some(commit.clone()),
                        )
                    }
                };
                assessment.withheld = Some(OperatorCoverWithholding::Covered {
                    reason,
                    archive_actor: actor.map(str::to_owned),
                    task_id: owner.id.clone(),
                    owner: owner.id.clone(),
                    cover: target.clone(),
                    landed_commit: landed,
                    failure_key: cluster.failure_key.clone(),
                    cluster_key: cluster.cluster_key.clone(),
                });
                return Ok(assessment);
            }
        }
        Ok(assessment)
    }

    fn read_cover<L: DuplicateTaskLookup + ?Sized>(&self, target: &str, lookup: &L) -> CoverState {
        if is_valid_orb_task_id(target) {
            let Ok(task) = lookup.get_task(target) else {
                return CoverState::Unavailable;
            };
            return match task.status {
                TaskStatus::Done => landed_task_commit(self.runtime, target)
                    .map(CoverState::Landed)
                    .unwrap_or(CoverState::Unavailable),
                TaskStatus::Archived | TaskStatus::Rejected => CoverState::Closed,
                _ => CoverState::Open,
            };
        }
        let Some(reference) = target.strip_prefix("github-pr:") else {
            return CoverState::Unavailable;
        };
        let Ok(pr) = self.source.ci_cover_pull_request(reference) else {
            return CoverState::Unavailable;
        };
        match pr["state"].as_str() {
            Some("OPEN") => CoverState::Open,
            Some("CLOSED") => CoverState::Closed,
            Some("MERGED") => pr["mergeCommit"]["oid"]
                .as_str()
                .filter(|commit| full_revision(commit))
                .map(|commit| CoverState::Landed(commit.into()))
                .unwrap_or(CoverState::Unavailable),
            _ => CoverState::Unavailable,
        }
    }
}
