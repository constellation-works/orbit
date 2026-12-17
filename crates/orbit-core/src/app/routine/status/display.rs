use super::*;
use crate::app::routine::template::is_seeded_routine_file;

/// Consecutive failures at the head of a routine's fire history.
#[derive(Debug, Clone)]
pub struct RoutineFailureStreak {
    /// Number of distinct fires whose latest attempt failed.
    pub count: usize,
    /// Slot of the oldest failure in the streak (RFC 3339).
    pub since: Option<String>,
    /// History ended before a non-failure was seen: count is a lower bound
    /// and the streak may have started before `since`.
    pub truncated: bool,
}

/// Full effective state of one routine on this host.
#[derive(Debug, Clone)]
pub struct RoutineStatus {
    /// The loaded definition plus its provenance.
    pub routine: LoadedRoutine,
    /// Host-local pause, when one is set (RFC 3339 pause timestamp).
    pub paused_at: Option<String>,
    /// First scheduler observation on this host (RFC 3339).
    pub first_observed_at: Option<String>,
    /// Most recent scheduled slot consumed by the scheduler (RFC 3339).
    pub last_evaluated_slot: Option<String>,
    /// Next scheduled slot (RFC 3339, host-local), when computable.
    pub next_due: Option<String>,
    /// Most recent fire recorded on this host, from whichever trigger fired
    /// it: the cron fire store, or for a state-, delivery- or
    /// condition-triggered routine the newest run that routine's automation
    /// admitted when that is newer.
    pub last_fire: Option<RoutineFireRecord>,
    /// Recent distinct fires, newest first, including automation runs.
    pub recent_fires: Vec<RoutineFireRecord>,
    /// Latest consecutive failures; success, skips and in-flight fires reset it.
    pub failure_streak: RoutineFailureStreak,
    /// This host's circuit breaker for the routine, when it has ever tripped.
    pub breaker: Option<RoutineBreakerRecord>,
    /// Server-computed trial phase of [`Self::breaker`], matching the
    /// scheduler's observed-fire check.
    pub breaker_trial_phase: BreakerTrialPhase,
    /// When an armed trial is expected to fire (RFC 3339), or `None` when
    /// no trial is armed or the routine waits for an event.
    pub breaker_trial_expected_at: Option<String>,
    pub automation: Option<serde_json::Value>,
}

impl RoutineStatus {
    /// Whether the routine would currently fire on this host when due:
    /// enabled and not paused.
    pub fn effective(&self) -> bool {
        self.routine.definition.enabled && self.paused_at.is_none()
    }

    /// The open circuit breaker holding this routine, if one is.
    pub fn tripped(&self) -> Option<&RoutineBreakerRecord> {
        self.breaker
            .as_ref()
            .filter(|breaker| breaker.state == RoutineBreakerState::Open)
    }

    /// Backoff expiry while the breaker waits out its backoff; the admission
    /// time (`updated_at`) while a trial runs (`trial_started_at`) or a bypass
    /// is pending (`bypass_requested_at`), not a future trial — possibly past
    /// for an event-driven trial. Readers looking for the upcoming trial use
    /// `breaker_trial_phase` and `breaker_trial_expected_at`. A new Orbit
    /// build admits one earlier.
    pub fn next_trial_at(&self) -> Option<String> {
        let breaker = self.tripped()?;
        if breaker.bypass_requested_at.is_some() || breaker.trial_started_at.is_some() {
            return Some(breaker.updated_at.clone());
        }
        breaker.next_trial_at.clone()
    }

    /// How Operations (and other projections) should label the next slot.
    pub fn schedule_display_state(&self) -> ScheduleDisplayState {
        if !self.routine.definition.enabled {
            return ScheduleDisplayState::Disabled;
        }
        if self.paused_at.is_some() {
            return ScheduleDisplayState::Paused;
        }
        if self.tripped().is_some() {
            return ScheduleDisplayState::Tripped;
        }
        if automation_unavailable(self.automation.as_ref()) {
            return ScheduleDisplayState::Unavailable;
        }
        if self.routine.definition.trigger.deliveries_landed.is_some()
            || self.routine.definition.trigger.state.is_some()
            || self.routine.definition.trigger.condition.is_some()
        {
            return ScheduleDisplayState::Waiting;
        }
        if self.next_due.is_some() {
            return ScheduleDisplayState::Scheduled;
        }
        if self.first_observed_at.is_none() {
            return ScheduleDisplayState::NeverObserved;
        }
        ScheduleDisplayState::Unavailable
    }

    /// This status as the `(key, field)` columns a surface renders, in order.
    pub fn project(&self, columns: &[(&str, RoutineField)]) -> Map<String, Value> {
        columns
            .iter()
            .map(|(key, field)| ((*key).to_string(), self.field(*field)))
            .collect()
    }

    fn field(&self, field: RoutineField) -> Value {
        let routine = &self.routine;
        let definition = &routine.definition;
        match field {
            RoutineField::Name => json!(definition.name),
            RoutineField::Description => json!(definition.description),
            RoutineField::Source => json!(routine.source_workspace),
            RoutineField::Origin => json!(routine.origin.as_str()),
            RoutineField::Path => json!(routine.path.display().to_string()),
            RoutineField::Target => json!(definition.target.as_ref_string()),
            RoutineField::Enabled => json!(definition.enabled),
            RoutineField::PausedAt => json!(self.paused_at),
            RoutineField::Effective => json!(self.effective()),
            RoutineField::Cron => json!(definition.trigger.cron),
            RoutineField::Trigger => json!(definition.trigger),
            RoutineField::MissedRun => json!(definition.trigger.missed_run),
            RoutineField::Policy => json!(definition.policy),
            RoutineField::Automation => json!(self.automation),
            RoutineField::FirstObservedAt => json!(self.first_observed_at),
            RoutineField::LastEvaluatedSlot => json!(self.last_evaluated_slot),
            RoutineField::NextDue => json!(self.next_due),
            RoutineField::NextEvaluation => match self.schedule_display_state() {
                ScheduleDisplayState::Tripped => ScheduleDisplayState::Tripped
                    .next_evaluation(self.breaker_trial_expected_at.clone()),
                state => state.next_evaluation(self.next_due.clone()),
            },
            RoutineField::State => json!(self.schedule_display_state().as_str()),
            RoutineField::LastFire(columns) => json!(
                self.last_fire
                    .as_ref()
                    .map(|fire| project_fire(fire, columns))
            ),
            RoutineField::RecentFires(columns) => json!(
                self.recent_fires
                    .iter()
                    .map(|fire| project_fire(fire, columns))
                    .collect::<Vec<_>>()
            ),
            RoutineField::Breaker => breaker_json(self),
            RoutineField::OrbitDefault => json!(is_seeded_routine_file(&routine.path)),
            RoutineField::FailureStreak => json!({
                "count": self.failure_streak.count,
                "since": self.failure_streak.since,
                "truncated": self.failure_streak.truncated,
            }),
        }
    }
}

/// One field of the shared routine status projection ([`RoutineStatus::project`]).
/// Each surface pairs a field with the key it renders it under.
#[derive(Debug, Clone, Copy)]
pub enum RoutineField {
    Name,
    Description,
    /// Source workspace name.
    Source,
    Origin,
    /// Definition file path.
    Path,
    Target,
    /// Versioned definition `enabled`.
    Enabled,
    PausedAt,
    /// Enabled and not paused.
    Effective,
    Cron,
    /// The whole trigger definition.
    Trigger,
    MissedRun,
    Policy,
    /// Raw automation diagnostic of a state- or delivery-triggered routine.
    Automation,
    FirstObservedAt,
    LastEvaluatedSlot,
    NextDue,
    /// `ScheduleDisplayState::next_evaluation` over the next slot.
    NextEvaluation,
    /// `ScheduleDisplayState` token.
    State,
    /// The last fire, projected with these columns.
    LastFire(&'static [(&'static str, FireField)]),
    /// Recent distinct fires, newest first, projected with these columns.
    RecentFires(&'static [(&'static str, FireField)]),
    /// `{count, since, truncated}` of the latest consecutive failures.
    FailureStreak,
    /// The routine's circuit breaker (`breaker_json`), or null when it
    /// never tripped on this host.
    Breaker,
    /// Whether Orbit ships and seeds this routine's definition file: the file
    /// stem is the shipped name, not the workspace-qualified `name`.
    OrbitDefault,
}

/// One field of the shared fire projection ([`project_fire`]).
#[derive(Debug, Clone, Copy)]
pub enum FireField {
    Slot,
    Attempt,
    State,
    /// Coarse outcome: true on success, false on failure, null otherwise.
    Ok,
    RunId,
    Detail,
    /// When the attempt was recorded.
    StartedAt,
    /// Last update of a terminal attempt; null while it is in flight.
    FinishedAt,
    /// Wall-clock duration of a terminal attempt.
    DurationMs,
    UpdatedAt,
}

/// `{state, tripped, error_class, last_run_id, tripped_at, trips,
/// next_trial_at, trial_started_at, trial_reason, bypass_requested_at,
/// trial_phase, trial_expected_at}`:
/// the routine's circuit breaker on this host, or null when it never tripped.
pub fn breaker_json(status: &RoutineStatus) -> Value {
    let Some(breaker) = &status.breaker else {
        return Value::Null;
    };
    json!({
        "state": breaker.state.as_str(),
        "tripped": breaker.state == RoutineBreakerState::Open,
        "error_class": breaker.error_class,
        "last_run_id": breaker.last_run_id,
        "tripped_at": breaker.tripped_at,
        "trips": breaker.trips,
        "next_trial_at": status.next_trial_at(),
        "trial_started_at": breaker.trial_started_at,
        "trial_reason": breaker.trial_reason,
        "bypass_requested_at": breaker.bypass_requested_at,
        "trial_phase": status.breaker_trial_phase.as_str(),
        "trial_expected_at": status.breaker_trial_expected_at,
    })
}

/// One fire attempt as the `(key, field)` columns a surface renders, in order.
pub fn project_fire(fire: &RoutineFireRecord, columns: &[(&str, FireField)]) -> Value {
    let terminal = fire.state.is_terminal();
    let field = |field: FireField| match field {
        FireField::Slot => json!(fire.slot),
        FireField::Attempt => json!(fire.attempt),
        FireField::State => json!(fire.state.as_str()),
        FireField::Ok => json!(match fire.state {
            RoutineFireState::Succeeded => Some(true),
            RoutineFireState::Failed | RoutineFireState::TimedOut | RoutineFireState::Error => {
                Some(false)
            }
            RoutineFireState::Skipped | RoutineFireState::Intent | RoutineFireState::Dispatched => {
                None
            }
        }),
        FireField::RunId => json!(fire.run_id),
        FireField::Detail => json!(fire.detail),
        FireField::StartedAt => json!(fire.created_at),
        FireField::FinishedAt => json!(terminal.then(|| fire.updated_at.clone())),
        FireField::DurationMs => json!(terminal.then(|| fire_duration_ms(fire)).flatten()),
        FireField::UpdatedAt => json!(fire.updated_at),
    };
    Value::Object(
        columns
            .iter()
            .map(|(key, column)| ((*key).to_string(), field(*column)))
            .collect(),
    )
}

fn fire_duration_ms(fire: &RoutineFireRecord) -> Option<i64> {
    let start = DateTime::parse_from_rfc3339(&fire.created_at).ok()?;
    let end = DateTime::parse_from_rfc3339(&fire.updated_at).ok()?;
    Some((end - start).num_milliseconds())
}

fn automation_unavailable(automation: Option<&serde_json::Value>) -> bool {
    automation
        .and_then(|value| value.get("reason"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|reason| reason == "source_unavailable" || reason == "state_unavailable")
}
