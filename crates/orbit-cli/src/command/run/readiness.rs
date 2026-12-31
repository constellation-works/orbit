//! `orbit run readiness` read-only auto-drain diagnostic.

use chrono::Utc;
use clap::Args;
use orbit_common::OrbitError;
use orbit_core::Core;
use orbit_core::app::drain;
use orbit_core::app::run::exec;
use orbit_core::app::task::{ProviderLimitReading, ProviderUsageStatus};
use orbit_types::workflow::ResourceThrottle;
use serde_json::Value;

use super::format::{WaitingTaskFormatter, waiting_reason};
use crate::command::{Block, CommandOut, ExecuteCore, Payload, host};
use crate::output::common::timestamp::short_utc_prose;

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
        let (payload, tasks) = exec(
            core,
            drain::readiness(
                &self.task_ids,
                self.concurrency,
                self.limit,
                &self.allow_crew,
            ),
        )?
        .value;
        readiness_payload(payload, &WaitingTaskFormatter::new(tasks))
    }
}

// pub(super) widened for sibling-layout tests in run/tests/readiness.rs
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
fn task_pilot_lines(block: &Value) -> Vec<String> {
    if block["state"].as_str() != Some("off") {
        return Vec::new();
    }
    let unprepared = &block["unprepared"];
    let total = unprepared["total"].as_u64().unwrap_or(0);
    let noun = if total == 1 { "task" } else { "tasks" };
    let mut lines = vec![format!(
        "Task pilot: off. The pilot-off waiver applies to {total} unprepared backlog {noun} now: tasks with no context files run beside other work without file locks, and tasks with selectors keep their file locks."
    )];
    for task in unprepared["tasks"].as_array().into_iter().flatten() {
        let gaps = task["gaps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "  {}: {gaps}",
            task["task_id"].as_str().unwrap_or("-")
        ));
    }
    let shown = unprepared["tasks"].as_array().map_or(0, Vec::len) as u64;
    if shown < total {
        lines.push(format!("  and {} more; use --limit N", total - shown));
    }
    lines
}

fn readiness_payload(payload: Value, formatter: &WaitingTaskFormatter) -> CommandOut {
    let lines = readiness_lines(&payload, formatter);
    Ok(Payload::blocks(payload, vec![Block::prose(lines.join("\n"))]).into())
}

// pub(super) widened for sibling-layout tests in run/tests/readiness.rs
fn readiness_lines(payload: &Value, formatter: &WaitingTaskFormatter) -> Vec<String> {
    let capacity = &payload["capacity"];
    let mut lines = vec![format!(
        "Snapshot only — eligible does not guarantee a task will start. Active leaf runs: {}/{}; free slots: {}.",
        capacity["active_leaf_runs"], capacity["max_active_leaf_runs"], capacity["free_slots"],
    )];
    lines.extend(host::acknowledged_host_lines(payload));
    for warning in payload["crew_pool_warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("Warning: {warning}"));
    }
    if let Some(warning) = payload["validation_env_warning"].as_str() {
        lines.push(format!("Validation environment warning: {warning}"));
    }
    for warning in capacity["build_budget_warnings"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(message) = warning["message"].as_str() {
            lines.push(format!(
                "Build-budget warning ({}): {message}",
                warning["run_id"].as_str().unwrap_or("drain")
            ));
        }
    }
    if let Some(error) = capacity["build_budget_error"].as_str() {
        lines.push(format!("Build-budget error: {error}"));
    }
    if let Some(run_id) = capacity["drain_run_id"].as_str() {
        lines.push(format!("Running drain: {run_id}."));
    }
    if let Some(line) = drain_intent_line(&payload["drain_intent"]) {
        lines.push(line);
    }
    if let Some(line) = drain_keeper_line(&payload["drain_keeper"]) {
        lines.push(line);
    }
    lines.extend(task_pilot_lines(&payload["task_pilot"]));
    if let Some(run_id) = capacity["pull_drain_run_id"].as_str() {
        let stopped = if capacity["pull_drain_admissions_stopped"].as_bool() == Some(true) {
            " (admissions stopped)"
        } else {
            ""
        };
        lines.push(format!("Running pull drain: {run_id}{stopped}."));
        // [ORB-16337] Name the ceiling only when this pull drain supplies it.
        // A local drain, an explicit `--concurrency`, or the idle default
        // keep the lines they already print.
        if let Some(source) = capacity["limit_source"]
            .as_str()
            .filter(|source| source.starts_with("pull_"))
        {
            lines.push(format!("Leaf ceiling: {run_id} ({source})."));
        }
        // [ORB-15637] Name why it requests nothing, or an open breaker reads
        // like an idle owner.
        if let Some(refusal) = capacity["pull_drain_refusal"].as_str() {
            lines.push(format!("Pull drain requests held: {refusal}"));
        }
    }
    for drain in capacity["queued_drains"].as_array().into_iter().flatten() {
        lines.extend(queued_drain_lines(drain, capacity));
    }
    if let Some(hold) = host_shutdown_line(
        &capacity["host_shutdown"],
        capacity["host_shutdown_holding"].as_bool(),
    ) {
        lines.push(hold);
    }
    if let Some(source) = capacity["resource_cpu_source"].as_str() {
        lines.push(format!("Resource throttle CPU source: {source}."));
    }
    // [ORB-13901] Named up front like a shutdown hold: it holds every task.
    if let Ok(throttle) =
        serde_json::from_value::<ResourceThrottle>(capacity["resource_throttle"].clone())
    {
        lines.push(throttle.hold_reason());
    }
    let forecast = &capacity["admission_forecast"];
    let last_forecast = &capacity["last_admission_forecast"];
    // Both views carry the drain that recorded them; a finished drain's
    // forecast is labelled as history.
    let origin = super::admission_forecast::ForecastOrigin {
        run_id: forecast["drain_run_id"]
            .as_str()
            .or_else(|| last_forecast["drain_run_id"].as_str()),
        ended: forecast["drain_live"]
            .as_bool()
            .or_else(|| last_forecast["drain_live"].as_bool())
            == Some(false),
        none_live: capacity["drain_run_id"].is_null() && capacity["pull_drain_run_id"].is_null(),
    };
    lines.extend(super::admission_forecast::admission_lines(
        forecast,
        last_forecast,
        &origin,
        |id| {
            forecast["task_titles"][id]
                .as_str()
                .or_else(|| last_forecast["task_titles"][id].as_str())
                .map(str::to_string)
        },
    ));
    lines.extend(provider_limit_lines(&payload["provider_limits"]));
    let now = Utc::now();
    if let Ok(providers) =
        serde_json::from_value::<Vec<ProviderUsageStatus>>(payload["provider_pressures"].clone())
    {
        lines.extend(providers.iter().map(|provider| {
            format!(
                "Provider pressure: {} {}",
                provider.label(),
                provider.usage.describe(now)
            )
        }));
    }
    if let Ok(crews) = serde_json::from_value::<Vec<orbit_core::app::task::CrewUsagePressure>>(
        payload["crew_pressures"].clone(),
    ) {
        lines.extend(
            crews
                .iter()
                .map(|crew| format!("Crew pressure: {} {}", crew.crew, crew.usage.describe(now))),
        );
    }
    if let Some(budget) = cpu_light_budget_line(&capacity["cpu_light_budget"]) {
        lines.push(budget);
    }
    if let Some(phases) = occupancy_phases(&capacity["occupancy"]["phases"]) {
        lines.push(format!("Occupied slots: {phases}."));
    }
    lines.extend(approval_lines(&payload["approvals"]));
    lines.extend(out_of_run_auto_fix_lines(&payload["out_of_run_auto_fix"]));
    if let Some(tasks) = payload["tasks"].as_array() {
        for task in tasks {
            let task_id = task["task_id"].as_str().unwrap_or("-");
            let reason = waiting_reason(task["reason"].as_str().unwrap_or("unknown"));
            let eligible = task["eligible"].as_bool().unwrap_or(false);
            let crew = task["crew"]
                .as_str()
                .map(|crew| format!(" crew={crew}"))
                .unwrap_or_default();
            let blocked_by = formatter.blockers(task);
            // [ORB-15514] A blocker a follower's execution claim holds clears
            // when that claim settles, on the machine named here.
            let claimed = blocking_claims(&task["blocking_claims"])
                .map(|claims| format!(" claimed-on={claims}"))
                .unwrap_or_default();
            // A host-OS wait names the host, a browser-kit wait the install
            // command, and a native-OS requirement the tag to add. A local-route review hold names the remedy, and
            // a provider limit its window, reset and skipped crews. A task
            // with no footprint names its wait and fix [ORB-15191], and an
            // unverified review finding the verification job to run. Other
            // long repair instructions stay in JSON; [ORB-25221] points
            // operators to --json when detail is recorded. A task outside
            // the backlog instead names its status and next step inline:
            // the detail is short, and a finished task is not waiting.
            let host = if matches!(
                reason,
                "not_backlog"
                    | "host_os_mismatch"
                    | "host_labels_missing"
                    | "browser_kit_missing"
                    | "native_os_required"
                    | "unverified_review_finding"
                    | "local_route_before_pr"
                    | "local_route_before_landing"
                    | "provider_limit"
                    | "awaiting_footprint"
                    | "awaiting_exclusive_slot"
                    | "perf_lane_busy"
                    | "dependency_not_delivered"
            ) {
                let detail = if reason == "host_os_mismatch" {
                    task["host_os_wait"]
                        .as_str()
                        .or_else(|| task["detail"].as_str())
                } else {
                    task["detail"].as_str()
                };
                detail.map(|d| format!(": {d}")).unwrap_or_default()
            } else if task["detail"]
                .as_str()
                .is_some_and(|detail| !detail.trim().is_empty())
            {
                ": see --json for detail".to_string()
            } else {
                String::new()
            };
            // The primary OS wait already carries its local scope above.
            // Keep an OS wait behind another blocker as a secondary note.
            let secondary_os_wait = task["host_os_wait"]
                .as_str()
                .filter(|_| reason != "host_os_mismatch");
            let host = match (secondary_os_wait, task["host_fleet"].as_str()) {
                (Some(wait), Some(fleet)) => format!("{host}; then {wait}; {fleet}"),
                (Some(wait), None) => format!("{host}; then {wait}"),
                (None, Some(fleet)) => format!("{host}; {fleet}"),
                (None, None) => host,
            };
            // [ORB-14624] Which tasks a CPU-only throttle still admits, and
            // which jump the queue before their frozen batch expires.
            let light = if task["cpu_light"].as_bool() == Some(true) {
                " cpu-light"
            } else {
                ""
            };
            let deadline = task["frozen_batch_deadline"]
                .as_str()
                .map(|deadline| format!(" frozen-batch-deadline={deadline}"))
                .unwrap_or_default();
            // A task resuming a preserved publication waits on no context
            // lock: its next run adopts the existing pull request first.
            let published = match &task["published_delivery"] {
                Value::Object(delivery) => match delivery["pull_request"].as_str() {
                    Some(number) => format!(" resuming published delivery (PR #{number})"),
                    None => " resuming published delivery".to_string(),
                },
                _ => String::new(),
            };
            let observation = &task["admission_forecast"];
            let profile = observation["profile_source"]
                .as_str()
                .map(|source| format!(" profile-source={source} (last admission pass)"))
                .unwrap_or_default();
            let forecast_wait = if observation["decision"] == "skipped" {
                let shadow = if observation["mode"] == "shadow" {
                    "shadow would wait"
                } else {
                    "forecast wait"
                };
                format!(
                    "; {shadow}: {}",
                    super::admission_forecast::skip_detail(observation)
                )
            } else {
                String::new()
            };
            // A task outside the backlog is named by its status, not as
            // waiting: finished tasks need nothing, and a proposed one
            // waits only until it is approved (the detail says how).
            let state = if eligible {
                "eligible"
            } else if reason == "not_backlog" {
                task["status"]
                    .as_str()
                    .filter(|status| !status.is_empty() && *status != "backlog")
                    .unwrap_or("waiting")
            } else {
                "waiting"
            };
            lines.push(format!(
                "{task_id}: {state} ({reason}){published}{light}{deadline}{crew}{blocked_by}{claimed}{host}{profile}{forecast_wait}"
            ));
            if let Some(error) = task["latest_delivery_hold_error"]["error"].as_str() {
                lines.push(format!("  Latest delivery hold unavailable: {error}"));
            }
            let hold = &task["latest_delivery_hold"];
            if let Some(run) = hold["run_id"].as_str() {
                lines.push(format!(
                    "  Latest delivery held: run {run}, {}: {} {}",
                    hold["code"].as_str().unwrap_or("held"),
                    hold["message"].as_str().unwrap_or(""),
                    hold["next"].as_str().unwrap_or("")
                ));
            }
        }
    }
    if let (Some(tasks), Some(total)) = (payload["tasks"].as_array(), payload["total"].as_u64())
        && (tasks.len() as u64) < total
    {
        lines.push(format!(
            "showing {} of {total} backlog tasks; use --limit N or name task ids",
            tasks.len()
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

/// [ORB-25965] The recorded drain intent: who paused it and when, or who
/// last started a drain by hand.
fn drain_intent_line(intent: &Value) -> Option<String> {
    let by = intent["by"].as_str().unwrap_or("unknown");
    let source = intent["source"].as_str().unwrap_or("unknown");
    let at = intent["at"].as_str().unwrap_or("unknown time");
    match intent["intent"].as_str()? {
        "paused" => {
            let reason = intent["reason"]
                .as_str()
                .map(|reason| format!(": {reason}"))
                .unwrap_or_default();
            Some(format!(
                "Drain intent: paused by {by} from {source} at {at}{reason}."
            ))
        }
        "on" => Some(format!(
            "Drain intent: on (last started by {by} from {source} at {at})."
        )),
        "off" => Some("Drain intent: off.".to_string()),
        _ => Some(format!(
            "Drain intent: unreadable ({}).",
            intent["error"].as_str().unwrap_or("unknown error")
        )),
    }
}

/// [ORB-25991] The standing-drain keeper, only while it is enabled: off
/// prints nothing new.
fn drain_keeper_line(keeper: &Value) -> Option<String> {
    if keeper["enabled"].as_bool() != Some(true) {
        return None;
    }
    let flags = &keeper["flags"];
    let concurrency = flags["concurrency"]
        .as_u64()
        .map_or_else(|| "default".to_string(), |value| value.to_string());
    let mut line = format!(
        "Standing-drain keeper: enabled (window {}s, concurrency {concurrency}, complete {}, \
         approve_proposed {}, auto_fix {})",
        flags["window_seconds"].as_u64().unwrap_or_default(),
        flags["complete"].as_bool().unwrap_or_default(),
        flags["approve_proposed"].as_bool().unwrap_or_default(),
        flags["auto_fix"].as_bool().unwrap_or_default(),
    );
    let breaker = &keeper["breaker"];
    if breaker["open"].as_bool() == Some(true) {
        line.push_str(&format!(
            "; crash breaker open ({} failed keeper drains within an hour) until a person starts a drain",
            breaker["failed_in_last_hour"].as_u64().unwrap_or_default()
        ));
    }
    if let Some(decision) = keeper["last_decision"]["decision"].as_str() {
        line.push_str(&format!(
            "; last decision {decision} {} at {}",
            keeper["last_decision"]["detail"].as_str().unwrap_or("-"),
            keeper["last_decision"]["at"]
                .as_str()
                .unwrap_or("unknown time"),
        ));
    }
    line.push('.');
    Some(line)
}

/// Live repairs and the latest drain pass's skipped repair candidates.
fn out_of_run_auto_fix_lines(repairs: &Value) -> Vec<String> {
    repairs
        .as_array()
        .into_iter()
        .flatten()
        .map(|repair| {
            let tasks = repair["task_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            if repair["state"] == "skipped" {
                let ended = if repair["drain_live"].as_bool() == Some(false) {
                    "ended drain"
                } else {
                    "drain"
                };
                return format!(
                    "Out-of-run auto-fix skipped: {tasks} PR #{} ({}): {} — {} (latest pass of {ended} {}, {}).",
                    repair["pr_number"].as_str().unwrap_or("-"),
                    repair["blocker"]
                        .as_str()
                        .or_else(|| repair["hold_code"].as_str())
                        .unwrap_or("blocker unknown"),
                    repair["reason"].as_str().unwrap_or("unknown"),
                    repair["detail"].as_str().unwrap_or("-"),
                    repair["drain_run_id"].as_str().unwrap_or("-"),
                    repair["observed_at"].as_str().unwrap_or("time unknown"),
                );
            }
            format!(
                "Out-of-run auto-fix: {tasks} PR #{} ({}) in run {} ({}), resumed from {}.",
                repair["pr_number"].as_str().unwrap_or("-"),
                repair["blocker"]
                    .as_str()
                    .or_else(|| repair["hold_code"].as_str())
                    .unwrap_or("-"),
                repair["run_id"].as_str().unwrap_or("-"),
                repair["state"].as_str().unwrap_or("-"),
                repair["source_run_id"].as_str().unwrap_or("-"),
            )
        })
        .collect()
}

/// [ORB-14117] An `--approve-proposed` drain's approvals so far, and why the
/// remaining proposed tasks are held. A task task-pilot verified as already
/// fixed gets its own line with the pilot's evidence.
fn approval_lines(approvals: &Value) -> Vec<String> {
    if approvals["enabled"].as_bool() != Some(true) {
        return Vec::new();
    }
    let held = approvals["held_by_reason"]
        .as_object()
        .map(|reasons| {
            reasons
                .iter()
                .map(|(reason, count)| format!("{reason}={count}"))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|reasons| !reasons.is_empty())
        .map(|reasons| format!(" ({reasons})"))
        .unwrap_or_default();
    let closed = match approvals["closed_total"].as_u64() {
        Some(total) if total > 0 => format!("; {total} closed as already fixed"),
        _ => String::new(),
    };
    let mut lines = vec![format!(
        "Proposed approval: {} approved by drain {}{closed}; {} awaiting pilot; {} held{held}.",
        approvals["approved_total"],
        approvals["drain_run_id"].as_str().unwrap_or("-"),
        approvals["awaiting_pilot"],
        approvals["held_total"],
    )];
    for task in approvals["held"].as_array().into_iter().flatten() {
        if task["reason"] == "pilot_verified_no_diff" {
            lines.push(format!(
                "  Task {}: pilot_verified_no_diff ({})",
                task["task_id"].as_str().unwrap_or("-"),
                task["detail"].as_str().unwrap_or("no evidence recorded"),
            ));
        }
        if task["reason"] == "warnings" {
            for finding in task["findings"].as_array().into_iter().flatten() {
                let Some(text) = finding["text"].as_str().filter(|text| !text.is_empty()) else {
                    continue;
                };
                lines.push(format!(
                    "  Task {}: {}: {text}",
                    task["task_id"].as_str().unwrap_or("-"),
                    finding["kind"].as_str().unwrap_or("warning"),
                ));
            }
        }
    }
    lines
}

/// [ORB-14698] One line per provider usage reading that keeps crews out of
/// admission: its window, use against the threshold, reset and the crews
/// skipped until then.
fn provider_limit_lines(readings: &Value) -> Vec<String> {
    let now = Utc::now();
    serde_json::from_value::<Vec<ProviderLimitReading>>(readings.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|reading| reading.gated)
        .map(|reading| format!("Provider limits: {}", reading.skipped_line(now)))
        .collect()
}

/// [ORB-14624] While CPU alone throttles, the reserved light slots are the
/// only ones open, so say how many are left.
fn cpu_light_budget_line(budget: &Value) -> Option<String> {
    if budget["applies"].as_bool() != Some(true) {
        return None;
    }
    Some(format!(
        "CPU-light budget: {} of {} reserved slots in use, {} left; only cpu-light \
         auto-tasks start while CPU alone is held.",
        budget["active"], budget["reserved"], budget["remaining"],
    ))
}

/// A drain waiting for the live window's slot: what its window will admit,
/// when it starts, the `execution.env.pass` names its submission lacked, and
/// the Claude crews in its window that will start with no worker credential.
fn queued_drain_lines(drain: &Value, capacity: &Value) -> Vec<String> {
    let names = |value: &Value| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let run_id = drain["run_id"].as_str().unwrap_or("-");
    let completion = drain["completion"].as_str().unwrap_or("review");
    let ceiling = &drain["max_active_leaf_runs"];
    let crews = Some(names(&drain["allowed_crews"]))
        .filter(|crews| !crews.is_empty())
        .unwrap_or_else(|| "all".to_string());
    let window = match drain["for_seconds"].as_u64() {
        Some(seconds) if seconds > 0 => {
            super::format::format_duration(Some(seconds.saturating_mul(1000)))
        }
        _ => "single pass".to_string(),
    };
    let age = drain["wait_seconds"]
        .as_u64()
        .map(|seconds| super::format::format_duration(Some(seconds.saturating_mul(1000))))
        .unwrap_or_else(|| "unknown".to_string());
    let starts = match drain["wait_reason"].as_str() {
        Some("live_predecessor") => {
            let blocker = drain["blocking_run_id"].as_str();
            let live = blocker.unwrap_or("unknown");
            // `ends_at` is the local live drain's window, or the most recent
            // finished drain's when none is live. Name it only when the blocker
            // is that drain, never a pending run or an unrelated drain.
            let deadline = capacity["drain_run_id"]
                .as_str()
                .filter(|live_drain| Some(*live_drain) == blocker)
                .and_then(|_| capacity["ends_at"].as_str());
            match deadline {
                Some(ends_at) => format!("waiting behind {live} (window closes {ends_at})"),
                None => format!("waiting behind {live}"),
            }
        }
        Some("stalled_launcher") => "launcher stopped before starting".to_string(),
        Some("slot_free") => "job slot free; its launcher is starting it".to_string(),
        _ => match drain["blocking_run_id"].as_str() {
            Some(blocker) => format!("queued behind {blocker}; liveness unknown"),
            None => "pending; liveness unknown".to_string(),
        },
    };
    let mut lines = vec![format!(
        "Queued drain: {run_id} (completion: {completion}; ceiling: {ceiling}; crews: {crews}; window: {window}); {starts}; wait age: {age}."
    )];
    let unset = names(&drain["env_pass_unset"]);
    if !unset.is_empty() {
        lines.push(format!("  Unset env: {unset}."));
    }
    let uncredentialed = names(&drain["uncredentialed_crews"]);
    if !uncredentialed.is_empty() {
        lines.push(format!(
            "  Starts without a Claude worker credential for crews: {uncredentialed}."
        ));
    }
    lines
}

/// [ORB-12968] A pending host shutdown is named up front with its mode and
/// time either way. Admissions are held only inside the horizon; a missing
/// `host_shutdown_holding` flag is treated as holding.
fn host_shutdown_line(shutdown: &Value, holding: Option<bool>) -> Option<String> {
    let mode = shutdown["mode"].as_str()?;
    let at = shutdown["scheduled_at"]
        .as_str()
        .unwrap_or("an unknown time");
    if holding == Some(false) {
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
fn occupancy_phases(phases: &Value) -> Option<String> {
    let named = phases
        .as_object()?
        .iter()
        .filter_map(|(phase, count)| {
            let count = count.as_u64().filter(|count| *count > 0)?;
            Some(format!("{count} {}", phase.replace('_', "-")))
        })
        .collect::<Vec<_>>();
    (!named.is_empty()).then(|| named.join(", "))
}

fn blocking_claims(claims: &Value) -> Option<String> {
    let named = claims
        .as_array()?
        .iter()
        .filter_map(|claim| {
            let task_id = claim["task_id"].as_str()?;
            let machine = claim["machine_name"]
                .as_str()
                .or_else(|| claim["machine_id"].as_str())?;
            Some(format!("{task_id}@{machine}"))
        })
        .collect::<Vec<_>>();
    (!named.is_empty()).then(|| named.join(","))
}
