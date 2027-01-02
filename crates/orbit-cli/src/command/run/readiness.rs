//! `orbit run readiness` read-only auto-drain diagnostic.

use chrono::Utc;
use clap::Args;
use orbit_common::OrbitError;
use orbit_core::Core;
use orbit_core::app::drain::{
    self, QueuedDrain, ReadinessApprovals, ReadinessAutoFix, ReadinessCapacity, ReadinessReport,
    ReadinessRuntime, ReadinessTask,
};
use orbit_core::app::run::exec;

use super::admission_forecast::{ForecastOrigin, ForecastView, admission_lines, skip_detail};
use super::drain_summary::{ApprovalView, DrainIntentView, approval_lines, drain_intent_line};
use super::format::{
    WaitView, WaitingTaskFormatter, format_duration, shows_detail_inline, waiting_reason,
};
use crate::command::{Block, CommandOut, ExecuteCore, Payload, host};
use crate::output::common::timestamp::{short_utc, short_utc_prose};

const DEFAULT_LIMIT: usize = 50;

#[derive(Args)]
#[command(
    about = "Explain why backlog tasks can or cannot start in auto-drain",
    override_usage = "orbit run readiness [<TASK_ID>...] [OPTIONS]",
    after_help = concat!(
        "This is a read-only snapshot: it does not reserve work, reconcile stale runs, submit ",
        "a run, or mutate tasks. Eligible tasks are not guaranteed to start. An explicit ",
        "--concurrency overrides the live drain's ceiling; --allow-crew previews a crew ",
        "restriction without changing the drain.\n\nExamples:\n  orbit run readiness\n  orbit ",
        "run readiness TASK-123 TASK-124\n  orbit run readiness --concurrency 8 --allow-crew ",
        "sol --json",
    )
)]
pub struct ReadinessCommand {
    /// Optional task IDs to explain. Omit to inspect a bounded backlog snapshot.
    #[arg(value_name = "TASK_ID", num_args = 0..)]
    pub task_ids: Vec<String>,
    /// Leaf concurrency to evaluate (default: the live drain's ceiling, else 5)
    #[arg(long, value_name = "N")]
    pub concurrency: Option<u32>,
    /// Most tasks to explain, selected ones included (1-500).
    #[arg(long, default_value_t = DEFAULT_LIMIT, value_name = "N")]
    pub limit: usize,
    /// Evaluate as if the drain were restricted to these configured crews
    #[arg(long = "allow-crew", value_name = "CREW", value_delimiter = ',')]
    pub allow_crew: Vec<String>,
}

impl ExecuteCore for ReadinessCommand {
    fn execute(self, core: &Core) -> CommandOut {
        validate_task_ids(&self.task_ids)?;
        let (report, tasks) = exec(
            core,
            drain::readiness(
                &self.task_ids,
                self.concurrency,
                self.limit,
                &self.allow_crew,
            ),
        )?
        .value;
        readiness_payload(&report, &WaitingTaskFormatter::new(tasks))
    }
}

fn validate_task_ids(task_ids: &[String]) -> Result<(), OrbitError> {
    for task_id in task_ids {
        if task_id.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task id in readiness selection must not be empty".to_string(),
            ));
        }
    }
    Ok(())
}

/// `pilot: off` and the unprepared backlog tasks whose readiness the
/// pilot-off waiver covers without an assessment. The count is current
/// backlog readiness the waiver covers, not admissions that happened; it
/// includes tasks with selectors, which keep their file locks, so the
/// heading scopes the no-lock claim to tasks with no context files;
/// nothing while a task pilot is enabled.
fn task_pilot_lines(report: &ReadinessReport) -> Vec<String> {
    let Some(pilot) = &report.task_pilot else {
        return Vec::new();
    };
    let total = pilot.unprepared.total;
    let noun = if total == 1 { "task" } else { "tasks" };
    let mut lines = vec![format!(
        "Task pilot: off. The pilot-off waiver applies to {total} unprepared backlog {noun} now: tasks with no context files run beside other work without file locks, and tasks with selectors keep their file locks."
    )];
    for task in &pilot.unprepared.tasks {
        lines.push(format!("  {}: {}", task.task_id, task.gaps.join(", ")));
    }
    let shown = pilot.unprepared.tasks.len();
    if shown < total {
        lines.push(format!("  and {} more; use --limit N", total - shown));
    }
    lines
}

fn readiness_payload(report: &ReadinessReport, formatter: &WaitingTaskFormatter) -> CommandOut {
    let lines = readiness_lines(report, formatter);
    Ok(Payload::blocks(report.to_json(), vec![Block::prose(lines.join("\n"))]).into())
}

fn readiness_lines(report: &ReadinessReport, formatter: &WaitingTaskFormatter) -> Vec<String> {
    let capacity = &report.capacity;
    let mut lines = vec![format!(
        "Snapshot only — eligible does not guarantee a task will start. Active leaf runs: {}/{}; free slots: {}.",
        capacity.active_leaf_runs, capacity.max_active_leaf_runs, capacity.free_slots,
    )];
    if let Some(runtime) = &report.runtime {
        lines.extend(host::acknowledged_host_lines(&runtime.acknowledged));
    }
    for warning in &report.crew_pool_warnings {
        lines.push(format!("Warning: {warning}"));
    }
    if let Some(warning) = report
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.validation_env_warning.as_ref())
    {
        lines.push(format!("Validation environment warning: {warning}"));
    }
    for warning in &capacity.build_budget_warnings {
        lines.push(format!(
            "Build-budget warning ({}): {}",
            warning.run_id, warning.message
        ));
    }
    if let Some(error) = &capacity.build_budget_error {
        lines.push(format!("Build-budget error: {error}"));
    }
    if let Some(run_id) = &capacity.drain_run_id {
        lines.push(format!("Running drain: {run_id}."));
    }
    if let Some(runtime) = &report.runtime {
        lines.push(drain_intent_line(&DrainIntentView::Current(runtime)));
        lines.extend(drain_keeper_line(runtime));
    }
    lines.extend(task_pilot_lines(report));
    if let Some(run_id) = &capacity.pull_drain_run_id {
        let stopped = if capacity.pull_drain_admissions_stopped {
            " (admissions stopped)"
        } else {
            ""
        };
        lines.push(format!("Running pull drain: {run_id}{stopped}."));
        // [ORB-16337] Name the ceiling only when this pull drain supplies it.
        // A local drain, an explicit `--concurrency`, or the idle default
        // keep the lines they already print.
        let source = capacity.limit_source;
        if source.starts_with("pull_") {
            lines.push(format!("Leaf ceiling: {run_id} ({source})."));
        }
        // [ORB-15637] Name why it requests nothing, or an open breaker reads
        // like an idle owner.
        if let Some(refusal) = &capacity.pull_drain_refusal {
            lines.push(format!("Pull drain requests held: {refusal}"));
        }
    }
    for drain in &capacity.queued_drains {
        lines.extend(queued_drain_lines(drain, capacity));
    }
    lines.extend(host_shutdown_line(capacity));
    lines.push(format!(
        "Resource throttle CPU source: {}.",
        capacity.resource_cpu_source
    ));
    // [ORB-13901] Named up front like a shutdown hold: it holds every task.
    if let Some(throttle) = &capacity.resource_throttle {
        lines.push(throttle.hold_reason());
    }
    lines.extend(forecast_lines(capacity));
    let now = Utc::now();
    // [ORB-14698] One line per provider usage reading that keeps crews out of
    // admission: its window, use against the threshold, reset and the crews
    // skipped until then.
    lines.extend(
        report
            .provider_limits
            .iter()
            .filter(|reading| reading.gated)
            .map(|reading| format!("Provider limits: {}", reading.skipped_line(now))),
    );
    lines.extend(report.provider_pressures.iter().map(|provider| {
        format!(
            "Provider pressure: {} {}",
            provider.label(),
            provider.usage.describe(now)
        )
    }));
    lines.extend(
        report
            .crew_pressures
            .iter()
            .map(|crew| format!("Crew pressure: {} {}", crew.crew, crew.usage.describe(now))),
    );
    lines.extend(cpu_light_budget_line(capacity));
    lines.extend(occupancy_line(capacity));
    if let ReadinessApprovals::On(approvals) = &report.approvals {
        lines.extend(approval_lines(
            &approvals.report,
            &ApprovalView::Readiness(approvals),
        ));
    }
    lines.extend(
        report
            .out_of_run_auto_fix
            .iter()
            .map(out_of_run_auto_fix_line),
    );
    for task in &report.tasks {
        lines.extend(task_lines(task, formatter));
    }
    if report.tasks.len() < report.total {
        lines.push(format!(
            "showing {} of {} backlog tasks; use --limit N or name task ids",
            report.tasks.len(),
            report.total
        ));
    }
    // Core-built sentences (pool-crew warnings, a drain refusal, task
    // details) carry full RFC 3339 values, which their JSON form keeps;
    // the human lines shorten every such timestamp at print time.
    lines
        .into_iter()
        .map(|line| short_utc_prose(&line))
        .collect()
}

/// The recorded admission forecast. Both views carry the drain that recorded
/// them; a finished drain's forecast is labelled as history.
fn forecast_lines(capacity: &ReadinessCapacity) -> Vec<String> {
    let current = capacity.admission_forecast.as_ref();
    let last = capacity.last_admission_forecast.as_ref();
    let recorded_by = current.or(last);
    let origin = ForecastOrigin {
        run_id: recorded_by.and_then(|view| view.drain_run_id.as_deref()),
        ended: recorded_by.is_some_and(|view| !view.drain_live),
        none_live: capacity.drain_run_id.is_none() && capacity.pull_drain_run_id.is_none(),
    };
    admission_lines(
        current.map(ForecastView::from),
        last.map(ForecastView::from),
        &origin,
        |id| {
            [current, last]
                .into_iter()
                .flatten()
                .find_map(|view| view.task_titles.get(id).cloned())
        },
    )
}

/// One task's eligibility line, then its latest delivery hold.
fn task_lines(task: &ReadinessTask, formatter: &WaitingTaskFormatter) -> Vec<String> {
    let task_id = &task.task_id;
    let reason = waiting_reason(&task.reason);
    let crew = task
        .crew()
        .map(|crew| format!(" crew={crew}"))
        .unwrap_or_default();
    let blocked_by = formatter.blockers(task);
    // [ORB-15514] A blocker a follower's execution claim holds clears
    // when that claim settles, on the machine named here.
    let claimed = blocking_claims(task)
        .map(|claims| format!(" claimed-on={claims}"))
        .unwrap_or_default();
    // [ORB-25221] A recorded detail too long for this line points operators to
    // --json instead.
    let detail = if shows_detail_inline(reason, WaitView::Readiness) {
        task.host_os_wait
            .as_deref()
            .filter(|_| reason == "host_os_mismatch")
            .or(task.detail())
            .map(|detail| format!(": {detail}"))
            .unwrap_or_default()
    } else if task
        .detail()
        .is_some_and(|detail| !detail.trim().is_empty())
    {
        ": see --json for detail".to_string()
    } else {
        String::new()
    };
    // The primary OS wait already carries its local scope above.
    // Keep an OS wait behind another blocker as a secondary note.
    let secondary_os_wait = task
        .host_os_wait
        .as_deref()
        .filter(|_| reason != "host_os_mismatch");
    let host = match (secondary_os_wait, task.host_fleet.as_deref()) {
        (Some(wait), Some(fleet)) => format!("{detail}; then {wait}; {fleet}"),
        (Some(wait), None) => format!("{detail}; then {wait}"),
        (None, Some(fleet)) => format!("{detail}; {fleet}"),
        (None, None) => detail,
    };
    // [ORB-14624] Which tasks a CPU-only throttle still admits, and
    // which jump the queue before their frozen batch expires.
    let light = if task.cpu_light { " cpu-light" } else { "" };
    let deadline = task
        .frozen_batch_deadline
        .map(|deadline| format!(" frozen-batch-deadline={}", short_utc(deadline)))
        .unwrap_or_default();
    // A task resuming a preserved publication waits on no context
    // lock: its next run adopts the existing pull request first.
    let published = match &task.published_delivery {
        Some(delivery) => match &delivery.pull_request {
            Some(number) => format!(" resuming published delivery (PR #{number})"),
            None => " resuming published delivery".to_string(),
        },
        None => String::new(),
    };
    let observation = task.admission_forecast.as_ref();
    let profile = observation
        .and_then(|observation| observation.profile_source())
        .map(|source| format!(" profile-source={source} (last admission pass)"))
        .unwrap_or_default();
    let forecast_wait = observation
        .and_then(|observation| Some((&observation.mode, observation.skipped.as_ref()?)))
        .map(|(mode, skipped)| {
            let wait = if mode == "shadow" {
                "shadow would wait"
            } else {
                "forecast wait"
            };
            format!("; {wait}: {}", skip_detail(skipped))
        })
        .unwrap_or_default();
    // A task outside the backlog is named by its status, not as
    // waiting: finished tasks need nothing, and a proposed one
    // waits only until it is approved (the detail says how).
    let state = if task.eligible {
        "eligible"
    } else if reason == "not_backlog" && task.status != "backlog" {
        &task.status
    } else {
        "waiting"
    };
    let mut lines = vec![format!(
        "{task_id}: {state} ({reason}){published}{light}{deadline}{crew}{blocked_by}{claimed}{host}{profile}{forecast_wait}"
    )];
    if let Some(unread) = &task.latest_delivery_hold_error {
        lines.push(format!(
            "  Latest delivery hold unavailable: {}",
            unread.error
        ));
    }
    if let Some(hold) = &task.latest_delivery_hold {
        lines.push(format!(
            "  Latest delivery held: run {}, {}: {} {}",
            hold.run_id,
            hold.code,
            hold.message.as_deref().unwrap_or(""),
            hold.next
        ));
    }
    lines
}

/// [ORB-25991] The standing-drain keeper, only while it is enabled: off and
/// unreadable print nothing.
fn drain_keeper_line(runtime: &ReadinessRuntime) -> Option<String> {
    let keeper = runtime
        .drain_keeper
        .as_ref()
        .ok()
        .filter(|keeper| keeper.settings.enabled)?;
    let flags = &keeper.settings;
    let concurrency = flags
        .concurrency
        .map_or_else(|| "default".to_string(), |value| value.to_string());
    let mut line = format!(
        "Standing-drain keeper: enabled (window {}s, concurrency {concurrency}, complete {}, \
         approve_proposed {}, auto_fix {})",
        flags.window_seconds, flags.complete, flags.approve_proposed, flags.auto_fix,
    );
    if let Some(breaker) = keeper.breaker.filter(|breaker| breaker.open()) {
        line.push_str(&format!(
            "; crash breaker open ({} failed keeper drains within an hour) until a person starts a drain",
            breaker.failed
        ));
    }
    if let Some(last) = &keeper.last_decision {
        line.push_str(&format!(
            "; last decision {} {} at {}",
            last.decision,
            last.detail.as_deref().unwrap_or("-"),
            short_utc(last.at),
        ));
    }
    line.push('.');
    Some(line)
}

/// A live repair, or what the latest drain pass did with a repair candidate.
fn out_of_run_auto_fix_line(repair: &ReadinessAutoFix) -> String {
    let or_dash = |value: &Option<String>| value.clone().unwrap_or_else(|| "-".to_string());
    let recorded_tasks = |ids: &[Option<String>]| {
        ids.iter()
            .flatten()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    match repair {
        ReadinessAutoFix::Live(live) => format!(
            "Out-of-run auto-fix: {} PR #{} ({}) in run {} ({}), resumed from {}.",
            live.task_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", "),
            or_dash(&live.pr_number),
            live.blocker
                .as_deref()
                .or(live.hold_code.as_deref())
                .unwrap_or("-"),
            live.run_id,
            live.state,
            or_dash(&live.source_run_id),
        ),
        ReadinessAutoFix::HandedBack(handed_back) => format!(
            "Out-of-run auto-fix: {} PR #{} (-) in run - ({}), resumed from {}.",
            recorded_tasks(&handed_back.task_ids),
            or_dash(&handed_back.pr_number),
            handed_back.state,
            or_dash(&handed_back.source_run_id),
        ),
        ReadinessAutoFix::Skipped(skipped) => format!(
            "Out-of-run auto-fix skipped: {} PR #{} ({}): {} — {} (latest pass of {} {}, {}).",
            recorded_tasks(&skipped.task_ids),
            or_dash(&skipped.pr_number),
            skipped
                .blocker
                .as_deref()
                .or(skipped.hold_code.as_deref())
                .unwrap_or("blocker unknown"),
            skipped.reason.as_deref().unwrap_or("unknown"),
            or_dash(&skipped.detail),
            if skipped.drain_live {
                "drain"
            } else {
                "ended drain"
            },
            or_dash(&skipped.drain_run_id),
            skipped.observed_at.as_deref().unwrap_or("time unknown"),
        ),
    }
}

/// [ORB-14624] While CPU alone throttles, the reserved light slots are the
/// only ones open, so say how many are left.
fn cpu_light_budget_line(capacity: &ReadinessCapacity) -> Option<String> {
    let budget = &capacity.cpu_light_budget;
    budget.applies.then(|| {
        format!(
            "CPU-light budget: {} of {} reserved slots in use, {} left; only cpu-light \
             auto-tasks start while CPU alone is held.",
            budget.active, budget.reserved, budget.remaining,
        )
    })
}

/// A drain waiting for the live window's slot: what its window will admit,
/// when it starts, the `execution.env.pass` names its submission lacked, and
/// the Claude crews in its window that will start with no worker credential.
fn queued_drain_lines(drain: &QueuedDrain, capacity: &ReadinessCapacity) -> Vec<String> {
    let run_id = &drain.run_id;
    let completion = &drain.completion;
    let ceiling = drain.max_active_leaf_runs;
    let crews = drain
        .allowed_crews
        .as_ref()
        .map_or_else(|| "all".to_string(), |crews| crews.join(", "));
    let window = match drain.for_seconds {
        0 => "single pass".to_string(),
        seconds => format_duration(Some(u64::from(seconds) * 1000)),
    };
    let age = format_duration(Some(drain.wait_seconds.saturating_mul(1000)));
    let blocker = drain.blocking_run_id.as_deref();
    let starts = match (drain.wait_reason, blocker) {
        ("live_predecessor", blocker) => {
            let live = blocker.unwrap_or("unknown");
            // `ends_at` is the local live drain's window, or the most recent
            // finished drain's when none is live. Name it only when the blocker
            // is that drain, never a pending run or an unrelated drain.
            let deadline = capacity
                .ends_at
                .as_deref()
                .filter(|_| blocker.is_some() && capacity.drain_run_id.as_deref() == blocker);
            match deadline {
                Some(ends_at) => format!("waiting behind {live} (window closes {ends_at})"),
                None => format!("waiting behind {live}"),
            }
        }
        ("stalled_launcher", _) => "launcher stopped before starting".to_string(),
        ("slot_free", _) => "job slot free; its launcher is starting it".to_string(),
        (_, Some(blocker)) => format!("queued behind {blocker}; liveness unknown"),
        (_, None) => "pending; liveness unknown".to_string(),
    };
    let mut lines = vec![format!(
        "Queued drain: {run_id} (completion: {completion}; ceiling: {ceiling}; crews: {crews}; window: {window}); {starts}; wait age: {age}."
    )];
    if !drain.env_pass_unset.is_empty() {
        lines.push(format!("  Unset env: {}.", drain.env_pass_unset.join(", ")));
    }
    if !drain.uncredentialed_crews.is_empty() {
        lines.push(format!(
            "  Starts without a Claude worker credential for crews: {}.",
            drain.uncredentialed_crews.join(", ")
        ));
    }
    lines
}

/// [ORB-12968] A pending host shutdown is named up front with its mode and
/// time either way. Admissions are held only inside the horizon.
fn host_shutdown_line(capacity: &ReadinessCapacity) -> Option<String> {
    let shutdown = capacity.host_shutdown.as_ref()?;
    let mode = &shutdown.mode;
    let at = short_utc(shutdown.scheduled_at);
    if !capacity.host_shutdown_holding {
        return Some(format!(
            "Host {mode} scheduled for {at}. Admissions continue until \
             180 minutes before that time; in-flight runs are not touched."
        ));
    }
    Some(format!(
        "Admissions held: host {mode} scheduled for {at}. New runs start again once the \
         schedule is cancelled or the host has restarted; in-flight runs are not touched."
    ))
}

/// [ORB-11973] A saturated drain reads the same whether its slots are working
/// or queued on each other's locks, so name the phases beside the count.
/// Phases that are zero are omitted; an occupancy block with nothing in it
/// prints no line at all.
fn occupancy_line(capacity: &ReadinessCapacity) -> Option<String> {
    let named = capacity
        .occupancy
        .phases
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(phase, count)| format!("{count} {}", phase.replace('_', "-")))
        .collect::<Vec<_>>();
    (!named.is_empty()).then(|| format!("Occupied slots: {}.", named.join(", ")))
}

fn blocking_claims(task: &ReadinessTask) -> Option<String> {
    let named = task
        .blocking_claims()
        .iter()
        .map(|claim| {
            let machine = claim.machine_name.as_deref().unwrap_or(&claim.machine_id);
            format!("{}@{machine}", claim.task_id)
        })
        .collect::<Vec<_>>();
    (!named.is_empty()).then(|| named.join(","))
}
