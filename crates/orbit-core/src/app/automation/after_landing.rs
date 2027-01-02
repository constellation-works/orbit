//! After-landing review: the `delivery-code-review` delivery consumer
//! [ORB-13896] [ORB-13992].
//!
//! The auto-task's own `enabled` flag is the switch. `workflow.purpose_crews.review`,
//! when set, is the crew of every review task it mints; a pool draws one
//! crew per batch [ORB-15195]. Nothing else performs
//! after-landing review, so [`after_landing_health`] states in one line
//! where that consumer runs, its health on this host and when its next batch
//! is due. `orbit doctor` and the review read views share that diagnostic.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_types::task::TaskOsRequirement;
use orbit_types::workflow::ReviewCrewPoolMember;
use orbit_types::workflow::automation::recovery::{CrewOsHold, ModelRefusedCrew, OsExcludedCrew};
use orbit_types::workflow::automation::{
    AutomationState, BatchAttempt, CoverageClass, Delivery, DeliveryTrigger,
};
use orbit_types::workflow::{AutoTaskDefinition, AutoTaskSchedule};
use serde::Serialize;
use std::collections::BTreeSet;

use super::{AutomationReviewPort, inspect};
use crate::app::automation::AutomationAutoTaskPort;
use crate::app::automation::source::{RemoteObservation, Source};
use crate::app::port::AutomationAutoTask;
use crate::app::port::AutomationReview;
use crate::app::task;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::crew_pool::seeded_crew_ticket;

/// The auto-task definition after-landing review runs through.
pub(crate) const AFTER_LANDING_CONSUMER: &str = "delivery-code-review";

/// Scheduling states that need an operator before the consumer admits again.
const BLOCKING_STATES: &[&str] = &[
    orbit_automation::delivery::DEFINITION_CHANGED,
    "needs_attention",
    "retry_deadline_expired",
];

/// The positive-weight `workflow.purpose_crews.review` members a review task
/// minted for `definition` may carry, and the members that are excluded: by
/// the task's `os:` tags, or because this host's provider account was verified
/// to refuse their model. All are empty when no pool replaces the
/// template's crew.
#[derive(Default)]
struct ReviewPool {
    eligible: Vec<ReviewCrewPoolMember>,
    os_excluded: Vec<OsExcludedCrew>,
    model_refused: Vec<ModelRefusedCrew>,
}

/// What turned after-landing review on or left it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterLandingSource {
    /// The auto-task's own `enabled` flag.
    AutoTask,
    /// No `delivery-code-review` definition loads here.
    Missing,
}

impl AfterLandingSource {
    /// The operator-facing provenance label.
    pub fn label(self) -> String {
        match self {
            AfterLandingSource::AutoTask => format!("auto-task {AFTER_LANDING_CONSUMER}"),
            AfterLandingSource::Missing => format!("auto-task {AFTER_LANDING_CONSUMER} missing"),
        }
    }
}

/// Whether the `after-landing` consumer can review landed work on this host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AfterLandingHealth {
    /// The consumer definition's name.
    pub consumer: String,
    /// The definition loads and is not parked by an inactive plugin.
    pub present: bool,
    /// The consumer is enabled here.
    pub enabled: bool,
    /// This host is the consumer's resolved owner.
    pub owned_here: bool,
    /// The machine the consumer's ownership resolves to, if any.
    pub owner_machine: Option<String>,
    /// The branch the consumer watches.
    pub branch: Option<String>,
    /// Why that branch does not resolve, when it does not.
    pub branch_error: Option<String>,
    /// The admitted action the consumer is wedged on, if any.
    pub wedged_action: Option<String>,
    /// The recorded stall that suspends the consumer, if any.
    pub stall: Option<String>,
    /// The consumer's scheduling state as `orbit auto-task show` reports it.
    pub state: Option<String>,
    /// The crew its review tasks are minted with, when it is one crew.
    pub crew: Option<String>,
    /// The `workflow.purpose_crews.review` pool each batch's review task draws its
    /// crew from, when it names more than one [ORB-15195].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crew_pool: Vec<String>,
    /// Why that crew, or every crew of the pool, cannot be resolved on this
    /// host, when it cannot.
    pub crew_error: Option<String>,
    /// When the consumer's open batch was frozen and minted.
    pub last_batch_minted_at: Option<DateTime<Utc>>,
    /// When the consumer last accepted coverage evidence for a batch.
    pub last_batch_covered_at: Option<DateTime<Utc>>,
    /// When the next batch is due, as one phrase: in flight, due now, due by
    /// a time, or waiting for landed deliveries.
    pub next_batch_due: Option<String>,
    /// The instant the oldest pending delivery makes a batch due, when the
    /// threshold is not reached first.
    pub next_batch_due_at: Option<DateTime<Utc>>,
    /// The commit the consumer has observed, when it has a cursor and origin
    /// is configured. Absent for a repository with no remote, so this report
    /// stays the shape it had before remote observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_commit: Option<String>,
    /// `refs/remotes/origin/<branch>`, when that ref exists. Doctor reads it
    /// and does not fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_head: Option<String>,
    /// First-parent commits the observed cursor has not reached. `Some(0)`
    /// means the cursor matches the remote-tracking head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits_behind_remote: Option<u64>,
    /// The observed commit is not an ancestor of the remote-tracking head.
    #[serde(default, skip_serializing_if = "is_false")]
    pub remote_diverged: bool,
    /// Origin is configured and `refs/remotes/origin/<branch>` is missing.
    #[serde(default, skip_serializing_if = "is_false")]
    pub remote_unfetched: bool,
    /// Every reason the consumer cannot review landed work; empty when healthy.
    pub problems: Vec<String>,
}

impl AfterLandingHealth {
    /// Nothing stops the consumer from reviewing landed work.
    pub fn healthy(&self) -> bool {
        self.problems.is_empty()
    }

    /// The single operator-facing health line.
    pub fn line(&self) -> String {
        if !self.present {
            return format!(
                "unhealthy: consumer `{}` {}",
                self.consumer,
                self.problems.join("; ")
            );
        }
        let owner = match (&self.owner_machine, self.owned_here) {
            (Some(owner), true) => format!("owned here (`{owner}`)"),
            (Some(owner), false) => format!("owned by `{owner}`"),
            (None, _) => "no owner".to_string(),
        };
        let branch = self.branch_phrase();
        let progress = match (&self.wedged_action, &self.stall) {
            (Some(_), _) => "wedged on a closed batch task".to_string(),
            (None, Some(stall)) => format!("stalled ({stall})"),
            (None, None) => "not wedged or stalled".to_string(),
        };
        let minted = self
            .last_batch_minted_at
            .map(|at| format!("last batch minted at {}", at.to_rfc3339()))
            .unwrap_or_else(|| "no batch minted yet".to_string());
        let covered = self
            .last_batch_covered_at
            .map(|at| format!("last batch covered at {}", at.to_rfc3339()))
            .unwrap_or_else(|| "no batch covered yet".to_string());
        let facts = [
            format!(
                "consumer `{}` {}",
                self.consumer,
                if self.enabled { "enabled" } else { "disabled" }
            ),
            owner,
            progress,
            branch,
            if self.crew_pool.is_empty() {
                format!("crew `{}`", self.crew.as_deref().unwrap_or("-"))
            } else {
                format!("crews [{}] drawn per batch", self.crew_pool.join(", "))
            },
            format!("state {}", self.state.as_deref().unwrap_or("-")),
            minted,
            covered,
            format!(
                "next batch {}",
                self.next_batch_due.as_deref().unwrap_or("unknown")
            ),
        ]
        .join(", ");

        if self.healthy() {
            format!("healthy: {facts}")
        } else {
            format!("unhealthy: {}; {facts}", self.problems.join("; "))
        }
    }

    fn branch_phrase(&self) -> String {
        let base = match (&self.branch, &self.branch_error) {
            (Some(branch), None) => format!("branch `{branch}` resolves"),
            (Some(branch), Some(_)) => format!("branch `{branch}` does not resolve"),
            (None, _) => "no branch".to_string(),
        };
        match self.remote_clause() {
            Some(clause) => format!("{base}; {clause}"),
            None => base,
        }
    }

    /// How the observed cursor relates to the remote-tracking head. Absent
    /// when the repository has no origin, so the branch wording stays put.
    fn remote_clause(&self) -> Option<String> {
        let branch = self.branch.as_deref()?;
        if self.remote_unfetched {
            return Some(format!("origin/{branch} has no remote-tracking ref"));
        }
        let remote = self.remote_head.as_deref()?;
        if self.remote_diverged {
            return Some(format!(
                "is not an ancestor of origin/{branch} ({remote}) (history_diverged)"
            ));
        }
        match self.commits_behind_remote {
            Some(0) => Some(format!("matches origin/{branch} ({remote})")),
            Some(behind) => Some(format!(
                "trails origin/{branch} ({remote}) by {behind} commits"
            )),
            None => Some(format!(
                "origin/{branch} is at {remote}; the consumer has not observed a commit yet"
            )),
        }
    }
}

/// Whether `definition` is enabled here: its own `enabled` flag. Every
/// delivery evaluation, inspection and listing reads this rather than
/// the raw field, so they cannot disagree.
pub fn auto_task_enabled(_rt: &Base, definition: &AutoTaskDefinition) -> bool {
    definition.enabled
}

/// The crews a review task minted for `definition` is drawn from instead of
/// the template's crew: `workflow.purpose_crews.review`, when this is the
/// after-landing consumer and the crew is set. Empty otherwise.
fn review_crew_pool(runtime: &Base, definition: &AutoTaskDefinition) -> Vec<String> {
    if definition.name != AFTER_LANDING_CONSUMER {
        return Vec::new();
    }
    runtime.operation_policy().review_crew.value.clone()
}

fn eligible_review_pool(
    runtime: &Run,
    definition: &AutoTaskDefinition,
) -> Result<ReviewPool, OrbitError> {
    let pool = review_crew_pool(runtime.base(), definition);
    if pool.is_empty() {
        return Ok(ReviewPool::default());
    }
    let members =
        AutomationReview(runtime).review_pool_members(&pool, orbit_config::REVIEW_CREW_KEY)?;
    let (by_os, os_excluded) = AutomationReview(runtime)
        .review_pool_split_by_os(members, &minted_tags(runtime.host(), definition)?)?;
    let (eligible, model_refused) =
        AutomationReview(runtime).review_pool_without_refused_models(by_os, Utc::now())?;
    Ok(ReviewPool {
        eligible,
        os_excluded,
        model_refused,
    })
}

/// The tags a review task minted for `definition` carries.
fn minted_tags(runtime: &Host, definition: &AutoTaskDefinition) -> Result<Vec<String>, OrbitError> {
    Ok(AutomationAutoTask(runtime)
        .auto_task_template_task_params(definition)?
        .tags)
}

/// Why no review task can be minted for `definition` under the current
/// configuration: every positive-weight `workflow.purpose_crews.review`
/// member's executor declares a `host_os` outside the task's `os:` tags, or
/// its model was verified refused on this host and account.
/// `None` when a positive-weight member remains, or when no pool replaces the
/// template's crew. The evaluator holds the claimed batch on this rather than
/// failing its mint every tick.
pub(super) fn review_crew_hold(
    runtime: &Run,
    definition: &AutoTaskDefinition,
) -> Result<Option<CrewOsHold>, OrbitError> {
    let pool = eligible_review_pool(runtime, definition)?;
    crew_os_hold(runtime.host(), definition, &pool)
}

fn crew_os_hold(
    runtime: &Host,
    definition: &AutoTaskDefinition,
    pool: &ReviewPool,
) -> Result<Option<CrewOsHold>, OrbitError> {
    if !pool.eligible.is_empty() || (pool.os_excluded.is_empty() && pool.model_refused.is_empty()) {
        return Ok(None);
    }
    Ok(Some(CrewOsHold {
        definition: definition.name.clone(),
        pool_key: orbit_config::REVIEW_CREW_KEY.to_string(),
        os_tags: TaskOsRequirement::from_tags(&minted_tags(runtime, definition)?)
            .any_of
            .iter()
            .map(|os| os.tag())
            .collect(),
        excluded: pool.os_excluded.clone(),
        model_refused: pool.model_refused.clone(),
    }))
}

/// The crew the review task minted for `attempt` carries, or `None` to keep
/// the template's: `workflow.purpose_crews.review` replaces it whenever set.
/// Only members whose executor can run under the task's `os:` tags are
/// considered. Every pool — including a single configured member such as
/// `sol:3` or `sol@auto` — resolves through the review pool selector,
/// preferring a member that implemented none of the batch's deliveries
/// [ORB-15195]. The draw is seeded by the attempt's action key, so a retried
/// mint carries the same crew while the pool and tags are unchanged. With no
/// eligible member this refuses, naming the hold, and never substitutes
/// another crew.
pub(crate) fn minted_review_crew(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    attempt: &BatchAttempt,
) -> Result<Option<String>, OrbitError> {
    let pool = review_crew_pool(runtime.base(), definition);
    if pool.is_empty() {
        return Ok(None);
    }
    let review_pool = eligible_review_pool(runtime, definition)?;
    if let Some(hold) = crew_os_hold(runtime.host(), definition, &review_pool)? {
        return Err(OrbitError::PolicyDenied(hold.summary()));
    }
    let eligible = review_pool.eligible;
    let implementers = delivery_implementers(runtime.stored(), &attempt.batch.deliveries);
    AutomationReview(runtime)
        .draw_after_landing_reviewer(
            &eligible,
            &implementers,
            &mut seeded_crew_ticket(format!("review:{}", attempt.action_key)),
        )
        .map(|draw| Some(draw.crew.name))
}

/// The sentence `orbit auto-task show` and `update` print when `definition`
/// names a crew that `workflow.purpose_crews.review` replaces on every review
/// task it mints, or `None` when the definition's crew takes effect.
pub(crate) fn review_crew_overrides_definition(
    runtime: &Base,
    definition: &AutoTaskDefinition,
) -> Option<String> {
    let crew = definition.template.crew.as_deref()?;
    let pool = review_crew_pool(runtime, definition);
    if pool.is_empty() {
        return None;
    }
    Some(format!(
        "{} ({}) is set, so review tasks this definition mints carry a crew drawn from [{}]; \
         its crew `{crew}` takes effect only while that key is unset",
        orbit_config::REVIEW_CREW_KEY,
        runtime.operation_policy().review_crew.source.label(),
        pool.join(", ")
    ))
}

/// The crews recorded on the tasks `deliveries` landed. A task this checkout
/// cannot read adds nothing: independence is a preference, not a gate.
fn delivery_implementers(runtime: &Stored, deliveries: &[Delivery]) -> BTreeSet<String> {
    deliveries
        .iter()
        .flat_map(|delivery| delivery.task_ids.iter())
        .filter_map(|task_id| task::get_task(runtime, task_id).ok())
        .filter_map(|task| task.crew)
        .collect()
}

/// Whether after-landing review is on here, and why.
pub(crate) fn after_landing_switch(
    runtime: &Host,
) -> Result<(bool, AfterLandingSource), OrbitError> {
    let Some(definition) = after_landing_definition(runtime)? else {
        return Ok((false, AfterLandingSource::Missing));
    };
    Ok((definition.enabled, AfterLandingSource::AutoTask))
}

fn after_landing_definition(runtime: &Host) -> Result<Option<AutoTaskDefinition>, OrbitError> {
    Ok(AutomationAutoTask(runtime)
        .listed_auto_task_definitions()?
        .into_iter()
        .find(|definition| definition.name == AFTER_LANDING_CONSUMER))
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The after-landing consumer's health on this host, or `None` when
/// after-landing review is off.
pub(crate) fn after_landing_health(
    runtime: &Run,
    now: DateTime<Utc>,
) -> Result<Option<AfterLandingHealth>, OrbitError> {
    let definition = after_landing_definition(runtime.host())?;
    let requested = match &definition {
        Some(definition) => auto_task_enabled(runtime.base(), definition),
        None => false,
    };
    if !requested {
        return Ok(None);
    }

    let mut health = AfterLandingHealth {
        consumer: AFTER_LANDING_CONSUMER.to_string(),
        present: false,
        enabled: false,
        owned_here: false,
        owner_machine: None,
        branch: None,
        branch_error: None,
        wedged_action: None,
        stall: None,
        state: None,
        crew: None,
        crew_pool: Vec::new(),
        crew_error: None,
        last_batch_minted_at: None,
        last_batch_covered_at: None,
        next_batch_due: None,
        next_batch_due_at: None,
        observed_commit: None,
        remote_head: None,
        commits_behind_remote: None,
        remote_diverged: false,
        remote_unfetched: false,
        problems: Vec::new(),
    };

    let Some(definition) = definition else {
        health.problems.push(format!(
            "is missing or does not load, so no landed delivery is reviewed; reinstate it with \
             `orbit auto-task restore {AFTER_LANDING_CONSUMER}`"
        ));
        return Ok(Some(health));
    };
    let AutoTaskSchedule::Deliveries {
        deliveries_landed: declared,
        ..
    } = &definition.schedule
    else {
        health.problems.push(
            "is not a `deliveries_landed` definition, so it never reviews landed deliveries"
                .to_string(),
        );
        return Ok(Some(health));
    };
    health.present = true;
    health.enabled = auto_task_enabled(runtime.base(), &definition);
    health.branch = Some(declared.branch.clone());
    if declared.coverage != CoverageClass::LandedCodeReviewV1 {
        health.problems.push(format!(
            "uses `{}` coverage instead of `landed_code_review_v1`, so it does not certify code review",
            declared.coverage
        ));
    }

    let ownership = super::ownership::resolve(runtime.stored(), declared.owner_machine.as_deref());
    health.owned_here = ownership.owned_here;
    health.owner_machine = ownership.owner_machine.clone();
    let refusal = inspect::delivery_ownership_refusal(runtime.stored(), &definition);
    let expected_remote_review = refusal
        .as_ref()
        .is_some_and(|refusal| refusal.is_expected_remote_review(runtime.base()));
    if let Some(refusal) = refusal.filter(|_| !expected_remote_review) {
        health.problems.push(refusal.mismatch());
    }

    health.branch_error = inspect::branch_unavailable(
        &Source::new(&runtime.base().paths().repo_root, runtime.base().env()),
        &declared.branch,
    );
    if let Some(error) = &health.branch_error {
        refuse_descriptor_shortage(error)?;
        health.problems.push(format!(
            "branch `{}` does not resolve: {error}",
            declared.branch
        ));
    }

    let pool = review_crew_pool(runtime.base(), &definition);
    let mut crew_hold = None;
    if pool.len() > 1 {
        let candidates = eligible_review_pool(runtime, &definition).and_then(|pool| {
            crew_hold = crew_os_hold(runtime.host(), &definition, &pool)?;
            match crew_hold {
                Some(_) => Ok(Vec::new()),
                None => AutomationReview(runtime).review_pool_candidates(&pool.eligible),
            }
        });
        if let Err(error) = candidates {
            refuse_descriptor_shortage(&error.to_string())?;
            health.crew_error = Some(error.to_string());
            health
                .problems
                .push(format!("no crew of the review pool resolves: {error}"));
        }
        health.crew_pool = pool;
    } else {
        let mut pool_eligible = Vec::new();
        match eligible_review_pool(runtime, &definition) {
            Ok(review_pool) => {
                health.crew = review_pool
                    .eligible
                    .first()
                    .map(|member| member.name.clone())
                    .or_else(|| {
                        review_pool
                            .os_excluded
                            .first()
                            .map(|crew| crew.crew.clone())
                    })
                    .or_else(|| {
                        review_pool
                            .model_refused
                            .first()
                            .map(|crew| crew.crew.clone())
                    })
                    .or(definition.template.crew.clone());
                crew_hold = crew_os_hold(runtime.host(), &definition, &review_pool)?;
                pool_eligible = review_pool.eligible;
            }
            Err(error) => {
                refuse_descriptor_shortage(&error.to_string())?;
                health.crew_error = Some(error.to_string());
                health
                    .problems
                    .push(format!("no crew of the review pool resolves: {error}"));
            }
        }
        if crew_hold.is_none() {
            if !pool_eligible.is_empty() {
                if let Err(error) = AutomationReview(runtime).review_pool_candidates(&pool_eligible)
                {
                    refuse_descriptor_shortage(&error.to_string())?;
                    health.crew_error = Some(error.to_string());
                    let crew = health.crew.as_deref().unwrap_or_default();
                    health
                        .problems
                        .push(format!("review crew `{crew}` does not resolve: {error}"));
                }
            } else if pool.is_empty()
                && let Some(crew) = &health.crew
                && let Err(error) = runtime.host().resolve_crew_for_task(Some(crew), None)
            {
                refuse_descriptor_shortage(&error.to_string())?;
                health.crew_error = Some(error.to_string());
                health
                    .problems
                    .push(format!("review crew `{crew}` does not resolve: {error}"));
            }
        }
    }

    // The recorded stall names the same hold once evaluation has met it.
    let crew_hold_problem = crew_hold.map(|hold| {
        format!(
            "{}; no review task is minted until the pool, the definition's `os:` tags or model \
             access admit a crew, and the consumer then resumes on its own",
            hold.summary()
        )
    });

    // Consumer state is keyed by this host's machine identity.
    if runtime.stored().automation_machine_identity().is_none() {
        health.problems.extend(crew_hold_problem);
        return Ok(Some(health));
    }

    let diagnostic = inspect::inspect_auto_task(runtime, &definition, now)?;
    let configured_epoch = super::ownership::auto_task_epoch(
        &definition,
        &super::ownership::with_resolved_owner(declared, &ownership),
    )?;
    let definition_changed = diagnostic
        .state
        .as_ref()
        .is_some_and(|state| state.epoch != configured_epoch);
    if let Some(wedged) = inspect::wedged_delivery_consumers(runtime, now)?
        .into_iter()
        .find(|wedged| wedged.definition == AFTER_LANDING_CONSUMER)
    {
        health.problems.push(format!(
            "wedged on a batch task ({}) that closed without accepted coverage evidence{}; recover with `orbit auto-task recover {AFTER_LANDING_CONSUMER} {}--reissue-action --reason \"re-examine the unpaid batch\"`",
            wedged.terminal_status,
            wedged
                .reason
                .as_deref()
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default(),
            if definition_changed { "--adopt-settings " } else { "" }
        ));
        health.wedged_action = Some(wedged.action_id);
    }

    if let Some(stall) = diagnostic
        .state
        .as_ref()
        .and_then(|state| state.stall.as_ref())
    {
        match &stall.crew_hold {
            Some(hold) => {
                health.problems.push(format!(
                    "stalled since {} ({}: {}); it resumes on its own once the pool, the \
                     definition's `os:` tags or model access admit a crew",
                    stall.since.to_rfc3339(),
                    stall.reason,
                    hold.summary()
                ));
                health.stall = Some(format!("{}: {}", stall.reason, hold.summary()));
            }
            None => {
                health.problems.push(format!(
                    "stalled since {} ({})",
                    stall.since.to_rfc3339(),
                    stall.reason
                ));
                health.stall = Some(stall.reason.clone());
            }
        }
    }
    if !diagnostic
        .state
        .as_ref()
        .and_then(|state| state.stall.as_ref())
        .is_some_and(|stall| stall.crew_hold.is_some())
    {
        health.problems.extend(crew_hold_problem);
    }
    if BLOCKING_STATES.contains(&diagnostic.reason.as_str()) {
        let refused = if diagnostic.refusals.is_empty() {
            String::new()
        } else {
            format!(
                " (not adopted automatically: {})",
                diagnostic.refusals.join(", ")
            )
        };
        health.problems.push(format!(
            "consumer state is `{}`{refused}; inspect it with `orbit auto-task recover {AFTER_LANDING_CONSUMER}`",
            diagnostic.reason
        ));
    }
    health.last_batch_minted_at = diagnostic
        .state
        .as_ref()
        .and_then(|state| state.active.as_ref())
        .map(|active| active.batch.created_at);
    health.last_batch_covered_at = diagnostic
        .receipts
        .iter()
        .map(|receipt| receipt.accepted_at)
        .max();
    if health.last_batch_minted_at.is_none()
        && let Some(receipt) = diagnostic
            .receipts
            .iter()
            .max_by_key(|receipt| receipt.accepted_at)
        && let Ok(task) = task::get_task(runtime.stored(), &receipt.action_id)
    {
        health.last_batch_minted_at = Some(task.created_at);
    }
    if let Some(state) = &diagnostic.state {
        let (due, due_at) = next_batch_due(state, state.trigger.as_ref().unwrap_or(declared), now);
        health.next_batch_due = Some(due);
        health.next_batch_due_at = due_at;
    }
    // With no local state, an owner waits for a baseline. Expected remote
    // review keeps the inspection reason so the replica shows where it runs.
    health.state = Some(if diagnostic.state.is_none() && !expected_remote_review {
        "awaiting_baseline".to_string()
    } else {
        diagnostic.reason
    });
    apply_remote_trail(
        &mut health,
        &runtime.base().paths().repo_root,
        &declared.branch,
        declared.max_wait_minutes,
        diagnostic
            .state
            .as_ref()
            .map(|state| state.observed.commit.as_str()),
        now,
        runtime.base().env(),
    )?;

    Ok(Some(health))
}

/// A check that failed because this process ran out of file descriptors says
/// nothing about the consumer, and its error chain names internal reads, so
/// the report fails as a whole rather than list it as a problem; the caller
/// words the shortage plainly.
fn refuse_descriptor_shortage(error: &str) -> Result<(), OrbitError> {
    if orbit_common::fs::descriptor::exhausted_in(error) {
        return Err(OrbitError::Io(error.to_string()));
    }
    Ok(())
}

/// Compare the consumer's cursor with the remote-tracking head already in
/// the checkout. This does not fetch: a pass that cannot reach origin defers
/// on its own, and doctor has to stay read-only.
fn apply_remote_trail(
    health: &mut AfterLandingHealth,
    root: &std::path::Path,
    branch: &str,
    max_wait_minutes: u32,
    observed: Option<&str>,
    now: DateTime<Utc>,
    env: &orbit_common::Env,
) -> Result<(), OrbitError> {
    let observation = match Source::new(root, env).remote_observation(branch, observed) {
        Ok(observation) => observation,
        Err(error) => {
            refuse_descriptor_shortage(&error.to_string())?;
            health.problems.push(format!(
                "could not compare the observed source with origin/{branch}: {error}"
            ));
            return Ok(());
        }
    };
    let Some(observation) = observation else {
        return Ok(());
    };
    record_remote_observation(health, &observation);
    if observation.diverged {
        health.problems.push(format!(
            "observed source is not an ancestor of origin/{branch} (history_diverged)"
        ));
    }
    if observation.unfetched && observation.observed.is_some() {
        health.problems.push(format!(
            "origin/{branch} has no remote-tracking ref, so landed deliveries cannot be observed"
        ));
    }
    if let (Some(behind), Some(epoch)) = (observation.behind, observation.oldest_unobserved_epoch)
        && behind > 0
        && let Some(landed) = DateTime::from_timestamp(epoch, 0)
        && now.signed_duration_since(landed) >= Duration::minutes(i64::from(max_wait_minutes))
    {
        health.problems.push(format!(
            "observed source trails origin/{branch} by {behind} commits past max_wait_minutes ({max_wait_minutes})"
        ));
    }
    Ok(())
}

fn record_remote_observation(health: &mut AfterLandingHealth, observation: &RemoteObservation) {
    health.observed_commit = observation.observed.clone();
    health.remote_head = observation.remote_head.clone();
    health.commits_behind_remote = observation.behind;
    health.remote_diverged = observation.diverged;
    health.remote_unfetched = observation.unfetched;
}

/// When the consumer's next batch is due, mirroring the delivery evaluator:
/// a batch is due once `threshold` deliveries are pending or the oldest has
/// waited `max_wait_minutes`; nothing new is due while a batch is in flight.
fn next_batch_due(
    state: &AutomationState,
    trigger: &DeliveryTrigger,
    now: DateTime<Utc>,
) -> (String, Option<DateTime<Utc>>) {
    let pending = state.pending.len();
    let threshold = trigger.threshold;
    let classification = orbit_automation::delivery::classify_scheduling(state, trigger, now);
    if classification.has_active_batch() {
        return (
            format!("after the batch in flight ({pending} pending)"),
            None,
        );
    }
    let Some(oldest) = state.pending.first() else {
        return (
            format!("after {threshold} landed deliveries (none pending)"),
            None,
        );
    };
    let due_at = oldest.landed_at + Duration::minutes(i64::from(trigger.max_wait_minutes));
    if classification.is_due() {
        return (
            format!("due now ({pending}/{threshold} pending)"),
            Some(due_at.min(now)),
        );
    }
    (
        format!(
            "due by {} or at {threshold} landed deliveries ({pending} pending)",
            due_at.to_rfc3339()
        ),
        Some(due_at),
    )
}
