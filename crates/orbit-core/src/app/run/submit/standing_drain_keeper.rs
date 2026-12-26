//! Standing drain phase 2 (ORB-25991): the opt-in keeper.
//!
//! Once per clock tick, on the workspace owner, the keeper submits one
//! bounded `workspace_auto_pipeline` drain through the same submission path as
//! `orbit run auto`, and only when every condition holds:
//!
//! 1. `workflow.standing_drain.enabled` is true (the default is false) and the
//!    recorded drain intent is `on`. A paused or never-recorded intent is
//!    never acted on: only a hand start lifts a pause.
//! 2. This checkout is the workspace owner and writes its own store.
//! 3. No drain of this workspace is pending or running, and the newest one
//!    is not `held` (a held run is resumable, and resuming it is a person's
//!    or the clock's upgrade resume's decision).
//! 4. Work is waiting: a `backlog` task a drain may admit, or a `proposed`
//!    task it may pilot. This is the waiting set the idle-with-work figure
//!    counts, so it is a ceiling; the drain's own admission ladder decides.
//! 5. `min_resubmit_interval` has passed since the newest drain ended.
//! 6. The crash breaker is closed: no `max_failed_resubmits` keeper drains
//!    ended failed or interrupted within one hour of each other since a
//!    person last started a drain. The breaker latches: once that many
//!    failures cluster inside an hour it stays open however much time passes,
//!    until a hand start. An upgrade interruption is a deploy, not a crash,
//!    and does not count.
//!
//! The keeper admits no task and adds no dispatch path: the drain it submits
//! goes through the unchanged admission ladder. Its flags come from config,
//! never from the last run. The submission is recorded as the keeper's (a
//! routine-kind trigger naming [`STANDING_DRAIN_KEEPER`], actor the same), so
//! it records no drain intent. Every submission leaves a
//! [`KEEPER_SUBMIT_AUDIT`] event with the effective flags; a skip leaves a
//! [`KEEPER_SKIP_AUDIT`] event with its reason when it differs from the
//! keeper's previous decision, so an unchanged reason is recorded once rather
//! than on every tick. With the keeper off nothing is read or written.

use chrono::{DateTime, TimeDelta, Utc};
use orbit_common::OrbitError;
use orbit_config::StandingDrainSettings;
use orbit_store::contract::{
    AuditEventFilter, DrainIntentRecord, DrainIntentState, JobRunOrder, JobRunQuery,
};
use orbit_types::task::TaskStatus;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{JobRunState, JobRunTrigger, WORKSPACE_AUTO_PIPELINE_JOB};
use serde_json::{Value, json};

use crate::app::run::AutoDrainRequest;
use crate::app::run::CompletionPolicy;
use crate::app::run::PipelineAuditRow;
use crate::app::run::log_best_effort;
use crate::app::run::record_workspace_pipeline_audit;
use crate::app::run::resume::upgrade_interrupted;
use crate::app::run::submit_workspace_auto_run;
use crate::app::run::workspace_drain_intent;
use crate::app::task;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// The keeper's identity: the routine name its drains' trigger records and
/// the actor its submissions and audit events carry.
pub const STANDING_DRAIN_KEEPER: &str = "standing-drain-keeper";

/// Audit tool name of a keeper submission.
pub(crate) const KEEPER_SUBMIT_AUDIT: &str = "drain.keeper.submit";

/// Audit tool name of a keeper skip.
pub(crate) const KEEPER_SKIP_AUDIT: &str = "drain.keeper.skip";

/// The span in which `max_failed_resubmits` keeper failures trip the breaker.
const BREAKER_WINDOW: TimeDelta = TimeDelta::hours(1);

/// Failed keeper drains read per breaker check; above any admitted threshold.
const BREAKER_SCAN_LIMIT: usize = 128;

/// One keeper decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeeperDecision {
    /// A drain was submitted.
    Submitted { run_id: String },
    /// Nothing was submitted, for `reason`.
    Skipped { reason: &'static str },
}

/// The crash breaker's reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeeperBreaker {
    /// Keeper drains that ended failed or interrupted inside the hour that
    /// tripped the breaker; while the breaker is closed, inside the last hour.
    pub failed: usize,
    /// `workflow.standing_drain.max_failed_resubmits`.
    pub threshold: u32,
    /// The newest failure counted in `failed`.
    pub last_failed_at: Option<DateTime<Utc>>,
}

impl KeeperBreaker {
    /// Whether the breaker is open. The reading latches (see
    /// [`standing_drain_keeper_breaker`]), so this does not
    /// close as the failures age.
    #[must_use]
    pub fn open(&self) -> bool {
        self.failed >= self.threshold as usize
    }
}

/// The keeper's most recent recorded decision.
#[derive(Debug, Clone, PartialEq)]
pub struct KeeperLastDecision {
    /// `submit` or `skip`.
    pub decision: &'static str,
    pub at: DateTime<Utc>,
    /// The skip reason, or the submitted run id.
    pub detail: Option<String>,
}

/// What readiness, doctor and attention report about the keeper.
#[derive(Debug, Clone, PartialEq)]
pub struct StandingDrainKeeperView {
    pub settings: StandingDrainSettings,
    /// Read only while the keeper is enabled.
    pub breaker: Option<KeeperBreaker>,
    /// Read only while the keeper is enabled.
    pub last_decision: Option<KeeperLastDecision>,
}

impl StandingDrainKeeperView {
    /// The flags each keeper drain carries, as `drain.keeper.submit` records.
    #[must_use]
    pub fn flags_json(&self) -> Value {
        keeper_flags_json(&self.settings)
    }

    /// The readiness projection: `{"enabled": false}` while the keeper is off.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut value = json!({ "enabled": self.settings.enabled });
        if self.settings.enabled {
            value["flags"] = self.flags_json();
            value["min_resubmit_interval_seconds"] =
                json!(self.settings.min_resubmit_interval_seconds);
            value["breaker"] = self.breaker.map_or(Value::Null, |breaker| {
                json!({
                    "open": breaker.open(),
                    "failed_in_last_hour": breaker.failed,
                    "threshold": breaker.threshold,
                })
            });
            value["last_decision"] = self.last_decision.as_ref().map_or(Value::Null, |last| {
                json!({
                    "decision": last.decision,
                    "at": last.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    "detail": last.detail,
                })
            });
        }
        value
    }
}

/// One clock tick of the keeper for this workspace. `None` when the keeper
/// is off: nothing was read, decided or recorded.
pub(crate) fn run_standing_drain_keeper_tick(
    rt: &Run,
    now: DateTime<Utc>,
) -> Result<Option<KeeperDecision>, OrbitError> {
    let settings = rt.host().current_standing_drain();
    if !settings.enabled {
        return Ok(None);
    }
    // A follower's store is not the workspace's; it neither submits nor
    // records a keeper decision.
    if rt.stored().is_write_free() || rt.base().role().is_replica() {
        return Ok(Some(KeeperDecision::Skipped {
            reason: "not_owner",
        }));
    }
    let intent = workspace_drain_intent(rt.stored())?;
    if let Some(reason) = standing_drain_keeper_skip(rt.stored(), &settings, intent.as_ref(), now)?
    {
        record_keeper_skip(
            rt.stored(),
            reason,
            &settings,
            AuditEventStatus::Success,
            None,
        );
        return Ok(Some(KeeperDecision::Skipped { reason }));
    }
    let completion = if settings.complete {
        CompletionPolicy::Done
    } else {
        CompletionPolicy::Review
    };
    let submitted = submit_workspace_auto_run(
        rt,
        AutoDrainRequest {
            for_seconds: Some(settings.window_seconds),
            max_active_leaf_runs: settings.concurrency,
            completion,
            actor: Some(STANDING_DRAIN_KEEPER),
            trigger: JobRunTrigger::state_routine(STANDING_DRAIN_KEEPER, STANDING_DRAIN_KEEPER),
            approve_proposed: settings.approve_proposed,
            auto_fix: settings.auto_fix,
            ..AutoDrainRequest::default()
        },
    );
    match submitted {
        Ok(invoke) => {
            let mut arguments = keeper_flags_json(&settings);
            arguments["run_id"] = json!(invoke.run_id);
            record_keeper_audit(
                rt.stored(),
                KEEPER_SUBMIT_AUDIT,
                Some(&invoke.run_id),
                AuditEventStatus::Success,
                arguments,
                None,
            );
            Ok(Some(KeeperDecision::Submitted {
                run_id: invoke.run_id,
            }))
        }
        Err(error) => {
            record_keeper_skip(
                rt.stored(),
                "submit_refused",
                &settings,
                AuditEventStatus::Failure,
                Some(error.to_string()),
            );
            Err(error)
        }
    }
}

/// Why the keeper would not submit now, or `None` when it would.
fn standing_drain_keeper_skip(
    rt: &Stored,
    settings: &StandingDrainSettings,
    intent: Option<&DrainIntentRecord>,
    now: DateTime<Utc>,
) -> Result<Option<&'static str>, OrbitError> {
    let Some(intent) = intent else {
        return Ok(Some("intent_off"));
    };
    if intent.intent == DrainIntentState::Paused {
        return Ok(Some("intent_paused"));
    }
    let jobs = rt.stores().jobs();
    if !jobs
        .list_pending_or_running_job_runs(WORKSPACE_AUTO_PIPELINE_JOB)?
        .is_empty()
    {
        return Ok(Some("drain_live"));
    }
    let newest = jobs
        .list_job_runs_filtered(&JobRunQuery {
            job_id: Some(WORKSPACE_AUTO_PIPELINE_JOB.to_string()),
            order_by: JobRunOrder::Recency,
            limit: Some(1),
            include_steps: false,
            input_keys: Some(&[]),
            ..JobRunQuery::default()
        })?
        .into_iter()
        .next();
    if let Some(newest) = &newest {
        if newest.state == JobRunState::Held {
            return Ok(Some("drain_held"));
        }
        let ended = newest.finished_at.unwrap_or(newest.created_at);
        let interval = TimeDelta::seconds(
            i64::try_from(settings.min_resubmit_interval_seconds).unwrap_or(i64::MAX),
        );
        if now.signed_duration_since(ended) < interval {
            return Ok(Some("min_resubmit_interval"));
        }
    }
    if !standing_drain_work_waiting(rt)? {
        return Ok(Some("no_work"));
    }
    if standing_drain_keeper_breaker(rt, settings, Some(intent), now)?.open() {
        return Ok(Some("breaker_open"));
    }
    Ok(None)
}

/// Whether a `backlog` or `proposed` task is waiting.
pub(crate) fn standing_drain_work_waiting(rt: &Stored) -> Result<bool, OrbitError> {
    Ok(task::list_task_metadata(rt)?
        .iter()
        .any(|task| matches!(task.status, TaskStatus::Backlog | TaskStatus::Proposed)))
}

/// The crash breaker. It latches: it is open once `max_failed_resubmits`
/// keeper drains ended failed or interrupted within one hour of each
/// other, and stays open however long ago that was, until a hand start
/// (the drain intent set `on` by a person) closes it. Only drains created
/// after the latest hand start count. Upgrade interruptions are deploys
/// and do not count. While closed, `failed` is the number of failures in
/// the last hour. While the intent is not `on` (paused or never started)
/// the last hand start is retained across pauses. Legacy paused records without
/// a known start use the last hour of history.
pub(crate) fn standing_drain_keeper_breaker(
    rt: &Stored,
    settings: &StandingDrainSettings,
    intent: Option<&DrainIntentRecord>,
    now: DateTime<Utc>,
) -> Result<KeeperBreaker, OrbitError> {
    let hand_start = intent.and_then(|intent| {
        intent
            .last_started_at
            .or_else(|| (intent.intent == DrainIntentState::On).then_some(intent.updated_at))
    });
    let failed = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
        job_id: Some(WORKSPACE_AUTO_PIPELINE_JOB.to_string()),
        trigger_routine: Some(STANDING_DRAIN_KEEPER.to_string()),
        states: vec![JobRunState::Failed, JobRunState::Interrupted],
        created_since: hand_start,
        // Old paused records may have no known hand start.
        // compat-until: 2027-01-09 (a6b42c22a2, ORB-35113)
        recency_since: hand_start.is_none().then_some(now - BREAKER_WINDOW),
        order_by: JobRunOrder::Recency,
        limit: Some(BREAKER_SCAN_LIMIT),
        include_steps: true,
        input_keys: Some(&[]),
        ..JobRunQuery::default()
    })?;
    let mut ended_at = Vec::new();
    for run in failed {
        // A drain created before the latest hand start belongs to the
        // breaker that start closed.
        if hand_start.is_some_and(|started| run.created_at < started) {
            continue;
        }
        if upgrade_interrupted(&run) {
            continue;
        }
        if let Some(ended) = run.finished_at {
            ended_at.push(ended);
        }
    }
    // Newest first.
    ended_at.sort_unstable_by(|a, b| b.cmp(a));
    let threshold = settings.max_failed_resubmits;
    let span = usize::try_from(threshold).unwrap_or(usize::MAX).max(1);
    // The newest run of `threshold` failures that fit inside one hour
    // trips the breaker.
    let tripped = ended_at
        .windows(span)
        .position(|run| run[0].signed_duration_since(run[span - 1]) <= BREAKER_WINDOW);
    let (since, newest) = match tripped {
        Some(newest) => (ended_at[newest] - BREAKER_WINDOW, newest),
        None => (now - BREAKER_WINDOW, 0),
    };
    let counted: Vec<DateTime<Utc>> = ended_at
        .iter()
        .skip(newest)
        .copied()
        .take_while(|ended| *ended >= since)
        .collect();
    Ok(KeeperBreaker {
        failed: counted.len(),
        threshold,
        last_failed_at: counted.first().copied(),
    })
}

/// The keeper's configuration, breaker and last decision, for readiness,
/// doctor and attention. With the keeper off only its settings are read,
/// so the frequently polled readiness read costs nothing more.
pub fn standing_drain_keeper_view(rt: &Host) -> Result<StandingDrainKeeperView, OrbitError> {
    let settings = rt.current_standing_drain();
    if !settings.enabled {
        return Ok(StandingDrainKeeperView {
            settings,
            breaker: None,
            last_decision: None,
        });
    }
    let intent = workspace_drain_intent(rt.stored())?;
    Ok(StandingDrainKeeperView {
        settings,
        breaker: Some(standing_drain_keeper_breaker(
            rt.stored(),
            &settings,
            intent.as_ref(),
            Utc::now(),
        )?),
        last_decision: standing_drain_keeper_last_decision(rt.stored())?,
    })
}

/// The newer of the keeper's last submission and last skip.
fn standing_drain_keeper_last_decision(
    rt: &Stored,
) -> Result<Option<KeeperLastDecision>, OrbitError> {
    let workspace_id = rt.base().workspace_id()?;
    let snapshot = rt.stores().host_store().read()?;
    let audit = snapshot.audit_event();
    let latest = |tool: &str| {
        audit
            .list(&AuditEventFilter {
                tool_name: Some(tool.to_string()),
                workspace_id: Some(workspace_id.clone()),
                limit: 1,
                ..AuditEventFilter::default()
            })
            .map(|events| events.into_iter().next())
    };
    let submit = latest(KEEPER_SUBMIT_AUDIT)?.map(|event| KeeperLastDecision {
        decision: "submit",
        at: event.timestamp,
        detail: event.target_id,
    });
    let skip = latest(KEEPER_SKIP_AUDIT)?.map(|event| KeeperLastDecision {
        decision: "skip",
        at: event.timestamp,
        detail: event
            .arguments_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|arguments| arguments["reason"].as_str().map(str::to_string)),
    });
    Ok(match (submit, skip) {
        (Some(submit), Some(skip)) => Some(if skip.at > submit.at { skip } else { submit }),
        (submit, skip) => submit.or(skip),
    })
}

/// Record a skip unless the keeper's last decision was a skip for the
/// same reason (a refused submission included), so an unchanged reason
/// writes one row rather than one per tick.
fn record_keeper_skip(
    rt: &Stored,
    reason: &'static str,
    settings: &StandingDrainSettings,
    status: AuditEventStatus,
    error: Option<String>,
) {
    match standing_drain_keeper_last_decision(rt) {
        Ok(Some(last)) if last.decision == "skip" && last.detail.as_deref() == Some(reason) => {
            return;
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(%error, "standing drain keeper: last decision unreadable");
        }
    }
    let mut arguments = keeper_flags_json(settings);
    arguments["reason"] = json!(reason);
    record_keeper_audit(rt, KEEPER_SKIP_AUDIT, None, status, arguments, error);
}

fn record_keeper_audit(
    rt: &Stored,
    tool: &str,
    run_id: Option<&str>,
    status: AuditEventStatus,
    arguments: Value,
    error: Option<String>,
) {
    log_best_effort(
        "record standing drain keeper audit",
        run_id.unwrap_or(STANDING_DRAIN_KEEPER),
        record_workspace_pipeline_audit(
            rt,
            PipelineAuditRow {
                tool_name: tool,
                target_id: run_id,
                actor: Some(STANDING_DRAIN_KEEPER),
                status,
                arguments,
                error_message: error,
                workspace_id: None,
            },
        ),
    );
}

fn keeper_flags_json(settings: &StandingDrainSettings) -> Value {
    json!({
        "window_seconds": settings.window_seconds,
        "concurrency": settings.concurrency,
        "complete": settings.complete,
        "approve_proposed": settings.approve_proposed,
        "auto_fix": settings.auto_fix,
    })
}
