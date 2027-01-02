use orbit_core::app::drain::ReadinessTask;
use orbit_core::app::run::CatalogReferenceLayer;
use orbit_core::app::run::RunFailureCause;
use orbit_core::app::run::RunProviderProcess;
use orbit_core::app::run::WaitingTask;
use orbit_types::plugin::escape_terminal_control;
use orbit_types::task::{TaskStatus, is_valid_orb_task_id};
use orbit_types::workflow::{
    JobRunState, JobRunTrigger, JobRunTriggerKind, PipelineState, run_id_role,
};
use serde_json::Value;

use crate::output::common::color;
use crate::output::common::timestamp::short_utc;

/// `CatalogReferenceLayer::layer` for a definition this binary ships.
const SHIPPED_CATALOG_LAYER: &str = "shipped";

/// Which view lists a waiting task. Both print the same reason codes, but a
/// few details are short enough for one line in only one of them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitView {
    /// `run readiness`: the workspace's own backlog now.
    Readiness,
    /// `run show` on a drain: its last admission pass and approval holds.
    DrainPass,
}

/// What one task waits on, from a readiness row or a recorded drain wait.
#[derive(Default)]
pub(crate) struct TaskBlockers<'a> {
    reason: &'a str,
    /// Unfinished dependencies, as ID and status.
    dependencies: Vec<(&'a str, &'a str)>,
    /// Held locks, as the holding task and the file requested.
    lock_conflicts: Vec<(&'a str, &'a str)>,
    /// Blocking tasks named without a file.
    task_ids: &'a [String],
}

impl<'a> From<&'a ReadinessTask> for TaskBlockers<'a> {
    fn from(task: &'a ReadinessTask) -> Self {
        Self {
            reason: &task.reason,
            dependencies: task
                .dependencies
                .iter()
                .map(|dependency| (dependency.task_id.as_str(), dependency.status.as_str()))
                .collect(),
            lock_conflicts: task.lock_conflicts().collect(),
            task_ids: task.blocking_task_ids(),
        }
    }
}

impl<'a> From<&'a WaitingTask> for TaskBlockers<'a> {
    fn from(task: &'a WaitingTask) -> Self {
        Self {
            reason: task.reason.as_deref().unwrap_or_default(),
            task_ids: &task.blocked_by,
            ..Self::default()
        }
    }
}

/// Text-only blocker details. Statuses are read once per command; older
/// checkpoints and unavailable tasks still render the IDs they recorded.
pub(crate) struct WaitingTaskFormatter {
    statuses: std::collections::BTreeMap<String, orbit_types::task::TaskStatus>,
    /// Registered hosts of the OS each host-OS wait needs, and whether each
    /// is pulling, by task ID. Only a local drain's waits are this
    /// workspace's own to look up.
    host_fleet: std::collections::BTreeMap<String, String>,
}

impl WaitingTaskFormatter {
    pub(crate) fn new(tasks: orbit_core::app::run::WaitingTasks) -> Self {
        Self {
            statuses: tasks.statuses,
            host_fleet: tasks.host_fleet,
        }
    }

    pub(crate) fn host_fleet(&self, task_id: &str) -> Option<&str> {
        self.host_fleet.get(task_id).map(String::as_str)
    }

    /// `id` plus its current status, when the status index has the task.
    pub(crate) fn task_with_status(&self, id: &str) -> String {
        self.task_label(id, None)
    }

    /// Whether a failed leaf's retry line still applies to this task.
    ///
    /// A failed run leaves its task `blocked`. Readmission and completion move
    /// it on, so the drain must not keep offering `orbit job resume`. An
    /// unreadable task keeps the advice: missing status is not evidence the
    /// task has moved on.
    pub(crate) fn retry_still_applies(&self, id: &str) -> bool {
        match self.statuses.get(id) {
            Some(TaskStatus::Blocked) | None => true,
            Some(_) => false,
        }
    }

    /// Readiness has conflicts and dependencies; drain checkpoints have only
    /// `blocked_by`. Prefer the richer snapshot without repeating its IDs.
    pub(crate) fn blockers<'a>(&self, blockers: impl Into<TaskBlockers<'a>>) -> String {
        let blockers = blockers.into();
        if !blockers.dependencies.is_empty() {
            let dependencies = blockers
                .dependencies
                .iter()
                .map(|(id, status)| self.task_label(id, Some(status)))
                .collect::<Vec<_>>();
            return format!(" waits-on {}", dependencies.join(", "));
        }

        // Preserve payload order, group files by holder, and count additional
        // distinct files per holder rather than hiding other blocking tasks.
        let mut holders: Vec<(&str, Vec<&str>)> = Vec::new();
        for (id, file) in blockers.lock_conflicts {
            match holders.iter_mut().find(|(holder, _)| *holder == id) {
                Some((_, files)) if files.contains(&file) => {}
                Some((_, files)) => files.push(file),
                None => holders.push((id, vec![file])),
            }
        }
        let mut labels = holders
            .iter()
            .map(|(id, files)| {
                let mut label = self.task_label(id, None);
                if let Some(first) = files.first() {
                    label.push_str(&format!(" on {first}"));
                    if files.len() > 1 {
                        label.push_str(&format!(" +{} more", files.len() - 1));
                    }
                }
                label
            })
            .collect::<Vec<_>>();
        for id in blockers.task_ids {
            if !holders.iter().any(|(holder, _)| *holder == id) {
                labels.push(self.task_label(id, None));
            }
        }
        if labels.is_empty() {
            String::new()
        } else if waiting_reason(blockers.reason) == "unmet_dependency" {
            format!(" waits-on {}", labels.join(", "))
        } else {
            format!(" blocked-by={}", labels.join(", "))
        }
    }

    fn task_label(&self, id: &str, status: Option<&str>) -> String {
        let status = status
            .map(str::to_string)
            .or_else(|| self.statuses.get(id).map(ToString::to_string));
        match status {
            Some(status) => format!("{id} ({status})"),
            None => id.to_string(),
        }
    }
}

/// The tasks holding each selector a run is waiting on, keyed by selector.
pub(crate) type LockHolders = std::collections::BTreeMap<String, Vec<String>>;

/// One text vocabulary for readiness payloads and recorded drain waits.
/// Persisted reason codes and JSON projections remain unchanged.
pub(crate) fn waiting_reason(reason: &str) -> &str {
    match reason {
        "dependency_not_done" => "unmet_dependency",
        other => other,
    }
}

/// Whether `view` prints `reason`'s recorded detail on the task's own line.
///
/// A host-OS wait names the host it waits for, a provider limit the reading,
/// its reset and the skipped crews, a browser-kit wait the install command, a
/// native-OS requirement the tag to add, a local-route review hold the remedy
/// and an unverified review finding the verification job to run. A drain pass
/// also shows a scheduled task's time and a verified-no-diff hold's evidence
/// with the commits it cites. Readiness also shows what a task with no
/// footprint waits for [ORB-15191], and the status and next step of a task
/// outside the backlog. Other details (long repair instructions) stay in
/// `--json`.
pub(crate) fn shows_detail_inline(reason: &str, view: WaitView) -> bool {
    match reason {
        "host_os_mismatch"
        | "host_labels_missing"
        | "browser_kit_missing"
        | "native_os_required"
        | "local_route_before_pr"
        | "local_route_before_landing"
        | "provider_limit"
        | "unverified_review_finding" => true,
        "crew_unavailable"
        | "owner_hold"
        | "scheduled"
        | "invalid_candidate"
        | "pilot_verified_no_diff" => view == WaitView::DrainPass,
        "not_backlog"
        | "awaiting_footprint"
        | "awaiting_exclusive_slot"
        | "perf_lane_busy"
        | "dependency_not_delivered" => view == WaitView::Readiness,
        _ => false,
    }
}

pub(crate) fn format_root_cause_lines(causes: &[RunFailureCause]) -> Vec<String> {
    causes
        .iter()
        .enumerate()
        .map(|(index, cause)| {
            let label = if index == 0 {
                "Root cause:"
            } else {
                "Additional root cause:"
            };
            let mut lines = format!(
                "{label} run={} step={} error={}",
                cause.run_id,
                cause.step.as_deref().unwrap_or("-"),
                cause.message.as_deref().unwrap_or("-"),
            );
            if let Some(sentence) = cause.sentence.as_deref() {
                lines.push_str(&format!("\nWhat happened: {sentence}"));
            }
            lines.push_str(&format!("\nLogs: orbit run logs {}", cause.run_id));
            if let Some(step) = cause.step.as_deref() {
                lines.push_str(&format!(" -s {step}"));
            }
            lines
        })
        .collect()
}

/// Which side of a parent/child relationship a run id declares.
///
/// Sibling top-level runs and a run's own children share a minute stem, so the
/// marked sequence in the id is what tells them apart [ORB-12111]. An id minted
/// before the markers existed reads as unmarked rather than being assigned a
/// role its suffix never encoded.
pub(crate) fn format_run_role(run_id: &str) -> String {
    run_id_role(run_id).map_or_else(|| "unmarked".to_string(), |role| role.to_string())
}

/// ROLE column for `run history`: a routine-fired run names the routine
/// instead of the id marker (`top-level` / `unmarked`) [ORB-12255].
pub(crate) fn format_history_role(run_id: &str, trigger: Option<&JobRunTrigger>) -> String {
    if let Some(trigger) = trigger
        && trigger.kind == JobRunTriggerKind::Routine
    {
        return trigger
            .routine
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or("routine")
            .to_string();
    }
    format_run_role(run_id)
}

pub(crate) fn summarize_error_message(raw: Option<&str>) -> String {
    let value = raw.unwrap_or("-").replace('\n', " ");
    if value.chars().count() <= 120 {
        return value;
    }
    let truncated = value.chars().take(120).collect::<String>();
    format!("{truncated}...")
}

pub(crate) fn format_timestamp(value: Option<chrono::DateTime<chrono::Utc>>) -> String {
    value.map(short_utc).unwrap_or_else(|| "-".to_string())
}

/// A duration for human output: `3h 39m 51s`, or `250ms` under a second.
///
/// Leading zero units are dropped and inner ones kept (`1h 0m 5s`), so every
/// value reads as one span. Sub-second remainders of longer spans are
/// truncated; `--json` carries the exact milliseconds.
pub(crate) fn format_duration(value: Option<u64>) -> String {
    let Some(ms) = value else {
        return "-".to_string();
    };
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let total_seconds = ms / 1000;
    let (hours, minutes, seconds) = (
        total_seconds / 3600,
        total_seconds % 3600 / 60,
        total_seconds % 60,
    );
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m {seconds}s"),
        _ => format!("{hours}h {minutes}m {seconds}s"),
    }
}

pub(crate) fn format_waiting_line(
    run_state: JobRunState,
    state: Option<&PipelineState>,
) -> Option<String> {
    format_waiting_line_with_holders(run_state, state, &LockHolders::new())
}

/// [`format_waiting_line`], naming the task that holds each lock when known.
pub(crate) fn format_waiting_line_with_holders(
    run_state: JobRunState,
    state: Option<&PipelineState>,
    holders: &LockHolders,
) -> Option<String> {
    if run_state.is_terminal() {
        return None;
    }
    let state = state?;
    let deps = state
        .waiting_on_deps
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
        .collect::<Vec<_>>();
    let locks = state
        .waiting_on_locks
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(|selector| match holders.get(selector) {
            Some(tasks) if !tasks.is_empty() => {
                format!("{selector} (held by {})", tasks.join(","))
            }
            _ => selector.to_string(),
        })
        .collect::<Vec<_>>();

    let mut parts = Vec::new();
    if !deps.is_empty() {
        parts.push(format!("deps: {}", deps.join(", ")));
    }
    if !locks.is_empty() {
        parts.push(format!("locks: {}", locks.join(", ")));
    }
    (!parts.is_empty()).then(|| format!("Waiting on {}", parts.join("; ")))
}

/// One line per child Run this run dispatched [ORB-10971].
///
/// Unlike the waiting line above this is not filtered by the parent's state:
/// the whole point of the dispatch checkpoint is that an operator staring at a
/// stalled — or cancelled — parent can name its child immediately, so the
/// lineage is printed for terminal runs too.
///
/// [ORB-11253] The worker ceiling in force on a drain, and who last moved it.
///
/// Printed only when an operator has retuned the run: an untouched drain is
/// admitting under the `max_active_leaf_runs` its input already shows, so a
/// line restating it would be noise.
pub(crate) fn format_worker_limit_line(state: Option<&PipelineState>) -> Option<String> {
    let limit = state?.pull_drain.drain_worker_limit.as_ref()?;
    let mut line = format!(
        "Workers: {} (was {}, revision {}, set by {})",
        limit.max_active_leaf_runs,
        limit.previous_max_active_leaf_runs,
        limit.revision,
        limit.actor,
    );
    if let Some(reason) = &limit.reason {
        line.push_str(&format!(" reason={reason}"));
    }
    Some(line)
}

/// [ORB-15383] The deadline an operator extended this drain's window to.
///
/// Printed only once an extension moved the deadline: an unextended drain
/// still runs to the deadline its own window step stamped.
pub(crate) fn format_window_extension_line(state: Option<&PipelineState>) -> Option<String> {
    let extension = state?.pull_drain.drain_window_extension.as_ref()?;
    let mut line = format!(
        "Window: extended to {} (was {}, revision {}, by {})",
        short_utc(extension.deadline),
        short_utc(extension.previous_deadline),
        extension.revision,
        extension.actor,
    );
    if let Some(reason) = &extension.reason {
        line.push_str(&format!(" reason={reason}"));
    }
    Some(line)
}

/// [ORB-11283] Whether this drain was told to stop new admissions.
///
/// Printed whenever the control is present, including on a finished run: that
/// is how an operator distinguishes a drain that wound down after `--stop`
/// from one that was cancelled.
pub(crate) fn format_admissions_stop_line(state: Option<&PipelineState>) -> Option<String> {
    let stop = state?.pull_drain.drain_admissions_stop.as_ref()?;
    let mut line = format!(
        "Admissions: stopped by {} at {}",
        stop.actor,
        short_utc(stop.stopped_at),
    );
    if let Some(reason) = &stop.reason {
        line.push_str(&format!(" reason={reason}"));
    }
    Some(line)
}

pub(crate) fn format_child_dispatch_lines(state: Option<&PipelineState>) -> Vec<String> {
    let Some(state) = state else {
        return Vec::new();
    };
    state
        .child_dispatches
        .iter()
        .map(|dispatch| {
            let mut line = format!(
                "Child {} job={} step={} phase={} queued={}",
                dispatch.child_run_id,
                dispatch.job_name,
                dispatch.parent_step_id.as_deref().unwrap_or("-"),
                dispatch.phase.as_str(),
                dispatch.queued,
            );
            if let Some(status) = &dispatch.child_status {
                line.push_str(&format!(" status={status}"));
            }
            if let Some(cancellation) = &dispatch.cancellation {
                line.push_str(&format!(
                    " cancellation={}/{}",
                    cancellation.policy.as_str(),
                    cancellation.outcome
                ));
            }
            if let Some(error) = &dispatch.error {
                line.push_str(&format!(" error={}", summarize_error_message(Some(error))));
            }
            line
        })
        .collect()
}

/// Explain how an auto drain chose this run's crew, including the odds it drew
/// against [ORB-12604].
///
/// Absent for manually dispatched runs, which record no selection. A pool
/// admitted before weights existed lists plain names, and is rendered as the
/// bare names it was stored as. A draw recorded while crew-performance
/// weighting existed (before ORB-22804) appends each member's factor
/// (`haiku:40×1.57`) and names the mode and task type, or the reason the
/// snapshot was not used. A shadow record (`applied` false) keeps the
/// configured weight and says `applied=false`, because the factor was not
/// drawn. An older record with no `applied` field still shows the factor.
pub(crate) fn format_crew_selection_line(input: Option<&serde_json::Value>) -> Option<String> {
    let selection = input?.get("crew_selection")?.as_object()?;
    let text = |key: &str| {
        selection
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("-")
    };
    let pool = selection
        .get("eligible_pool")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| match entry {
            serde_json::Value::String(name) => name.clone(),
            entry => {
                let name = entry
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("-");
                let mut member = match entry.get("weight").and_then(serde_json::Value::as_u64) {
                    Some(weight) => format!("{name}:{weight}"),
                    None => name.to_string(),
                };
                if let Some(performance) = entry.get("performance")
                    && performance.get("unusable").is_none()
                    && performance.get("applied") != Some(&serde_json::Value::Bool(false))
                    && let Some(factor) = performance
                        .get("factor")
                        .and_then(serde_json::Value::as_f64)
                {
                    member.push_str(&format!("×{factor:.2}"));
                }
                member
            }
        })
        .collect::<Vec<_>>();
    let performance = selection
        .get("eligible_pool")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|entry| entry.get("performance"));
    let mut line = format!(
        "Crew Selection: {} source={} complexity={}",
        text("crew"),
        text("source"),
        text("complexity"),
    );
    if !pool.is_empty() {
        line.push_str(&format!(" eligible={}", pool.join(", ")));
    }
    if let Some(performance) = performance {
        let field = |key: &str| {
            performance
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("-")
        };
        line.push_str(&format!(
            " performance={} type={}",
            field("mode"),
            field("type")
        ));
        if let Some(reason) = performance
            .get("unusable")
            .and_then(serde_json::Value::as_str)
        {
            line.push_str(&format!(" performance_unusable={reason}"));
        }
        // An absent `applied` is a record from before shadow mode, whose
        // factor is already in the weight. Only an explicit false is named,
        // so the line does not read as if the factor was drawn.
        if performance.get("applied") == Some(&serde_json::Value::Bool(false)) {
            line.push_str(" applied=false");
        }
    }
    Some(line)
}

/// Show backlog admission exclusions retained in the pipeline checkpoint.
///
/// The structured state remains the source of truth; this projection is only
/// for the human-readable `orbit run show` view. Each entry prints the detail
/// its admission recorded, because that detail is the remedy the run was
/// refused with. `run readiness` reads the workspace's current ship mode, which
/// may have changed since, so it cannot stand in for the recorded detail. An
/// entry with no recorded detail points at its current readiness instead, when
/// its ID is a well-formed task ID. The checkpoint is unchecked JSON, so its
/// text is printed with terminal control characters escaped.
/// Older or partially written checkpoints are ignored so inspection remains
/// available when the optional diagnostic data is absent.
pub(crate) fn format_backlog_exclusion_lines(state: Option<&PipelineState>) -> Vec<String> {
    let Some(excluded) = state
        .and_then(|state| state.pipeline.get("list_backlog"))
        .and_then(|step| step.get("excluded"))
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };

    let entries = excluded
        .iter()
        .filter_map(|entry| {
            let task_id = entry.get("id").and_then(serde_json::Value::as_str)?;
            let reason = entry
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let crew = entry
                .get("crew")
                .and_then(serde_json::Value::as_str)
                .map(|crew| format!(" crew={crew}"))
                .unwrap_or_default();
            let conflicts = entry
                .get("conflicts")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|conflict| {
                    conflict
                        .get("locking_task_id")
                        .and_then(serde_json::Value::as_str)
                })
                .collect::<Vec<_>>();
            let blocked_by = if conflicts.is_empty() {
                String::new()
            } else {
                format!(" blocked-by={}", conflicts.join(","))
            };
            let summary = format!("Excluded task {task_id}: {reason}{crew}{blocked_by}");
            let mut lines = vec![escape_terminal_control(&summary).into_owned()];
            match entry
                .get("detail")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|detail| !detail.is_empty())
            {
                Some(detail) => {
                    let detail = detail
                        .lines()
                        .map(escape_terminal_control)
                        .collect::<Vec<_>>();
                    lines.push(format!("  detail: {}", detail.join("\n    ")));
                }
                // This ID goes into a command to paste into a shell.
                None if is_valid_orb_task_id(task_id) => lines.push(format!(
                    "  current state: orbit run readiness {task_id} --json"
                )),
                None => {}
            }
            Some(lines)
        })
        .collect::<Vec<_>>();

    if entries.is_empty() {
        return Vec::new();
    }

    let mut output = vec![format!("Excluded backlog tasks ({}):", entries.len())];
    output.extend(entries.into_iter().flatten());
    output
}

/// One line per catalog reference, naming the layer that resolved it.
///
/// A `shipped` layer is the default answer and says nothing on a 20-activity
/// pipeline, so it is listed only under `--verbose`. Any other layer — a
/// workspace override, a plugin, an unresolved job — is what an operator asking
/// "which file is this step actually running" needs, and always prints.
pub(super) fn catalog_layer_lines(layers: &[CatalogReferenceLayer], verbose: bool) -> String {
    layers
        .iter()
        .filter(|layer| verbose || layer.layer != SHIPPED_CATALOG_LAYER)
        .map(|layer| format!("\n{} {}", color::bold("Catalog:"), layer.to_line()))
        .collect()
}

/// The operator-facing result of an agent invocation run [ORB-11354].
///
/// Empty for every other job. The outcome comes from the run record, not the
/// provider's exit code — an agent that exits 0 without terminating its
/// envelope stopped mid-turn, and the run says `failed`. The answer follows
/// in full, as the agent returned it [ORB-13899]; while the run is open, its
/// newest message and last activity stand in for it. The blob reference
/// names where the complete output is.
pub(super) fn agent_invocation_lines(value: &Value) -> String {
    let Some(result) = value.as_object() else {
        return String::new();
    };
    let text = |key: &str| result.get(key).and_then(Value::as_str);
    let mut lines = format!(
        "\n{} outcome={} envelope_completed={} timed_out={} exit_code={} provider_sandbox={}",
        color::bold("Invocation:"),
        text("outcome").unwrap_or("-"),
        result
            .get("completed_envelope")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        result
            .get("timed_out")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        result
            .get("exit_code")
            .and_then(Value::as_i64)
            .map_or_else(|| "-".to_string(), |code| code.to_string()),
        text("provider_sandbox").unwrap_or("-"),
    );
    if let Some(reason) = text("failure_reason") {
        lines.push_str(&format!("\n  reason: {reason}"));
    }
    match result.get("answer").and_then(Value::as_object) {
        Some(answer) => lines.push_str(&answer_lines(answer)),
        None => {
            if let Some(summary) = text("summary") {
                lines.push_str(&format!("\n  summary: {summary}"));
            }
        }
    }
    if let Some(progress) = result.get("progress").and_then(Value::as_object) {
        let progress_text = |key: &str| progress.get(key).and_then(Value::as_str);
        if let Some(at) = progress_text("last_activity_at") {
            lines.push_str(&format!("\n  last activity: {at}"));
        }
        // Once the answer is in, the newest sampled message is history.
        if result.get("answer").is_none_or(Value::is_null)
            && let Some(message) = progress_text("latest_message")
        {
            lines.push_str(&labelled_block(
                "latest message",
                message,
                progress
                    .get("latest_message_truncated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ));
        }
    }
    if let Some(blob) = text("stdout_blob_ref") {
        let truncated = result
            .get("preview_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        lines.push_str(&format!(
            "\n  output: {blob}{} (full text: orbit run logs <RUN_ID>)",
            if truncated {
                " — preview truncated"
            } else {
                ""
            }
        ));
    }
    lines
}

/// The agent's answer: named envelope fields, then every other result field,
/// then its final message.
fn answer_lines(answer: &serde_json::Map<String, Value>) -> String {
    let mut lines = String::new();
    if let Some(summary) = answer.get("summary").and_then(Value::as_str) {
        lines.push_str(&labelled_block("summary", summary, false));
    }
    for key in ["findings", "next_steps"] {
        let items = answer
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if items.is_empty() {
            continue;
        }
        lines.push_str(&format!("\n  {key}:"));
        for item in items {
            lines.push_str(&format!(
                "\n    - {}",
                indent(&display_value(item), "      ")
            ));
        }
    }
    for (key, value) in answer
        .get("extra")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        lines.push_str(&labelled_block(key, &display_value(value), false));
    }
    if let Some(message) = answer.get("final_message").and_then(Value::as_str) {
        lines.push_str(&labelled_block(
            "final message",
            message,
            answer
                .get("final_message_truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ));
    }
    lines
}

/// `label: text` on one line, or the label then the text indented beneath it
/// when the text spans lines.
fn labelled_block(label: &str, text: &str, truncated: bool) -> String {
    let suffix = if truncated {
        "\n    … truncated; full text: orbit run logs <RUN_ID>"
    } else {
        ""
    };
    if text.contains('\n') {
        format!("\n  {label}:\n    {}{suffix}", indent(text, "    "))
    } else {
        format!("\n  {label}: {text}{suffix}")
    }
}

fn indent(text: &str, prefix: &str) -> String {
    text.lines()
        .collect::<Vec<_>>()
        .join(&format!("\n{prefix}"))
}

fn display_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// One line per provider subprocess that has not reported an exit.
///
/// Finished children are omitted: their outcome is already in the step table,
/// and the question this answers is "is the agent still running or is the child
/// lost", which only applies to an open invocation. A live child blocked on a
/// descendant that stayed stopped past the supervisor's threshold is marked
/// `blocked=stopped-descendant`, not shown as plainly alive, and every stopped
/// descendant the supervisor reported follows on its own line.
pub(super) fn live_provider_process_lines(processes: &[RunProviderProcess]) -> String {
    processes
        .iter()
        .filter(|process| !process.finished)
        .map(|process| {
            let blocked = process.blocked_on_stopped_descendant();
            let mut lines = format!(
                "\n{} provider={} pid={} step={} liveness={}{} started_at={}",
                color::bold("Agent:"),
                process.provider.as_deref().unwrap_or("-"),
                process.pid,
                process.step_id.as_deref().unwrap_or("-"),
                process.liveness.as_str(),
                if blocked.is_some() {
                    " blocked=stopped-descendant"
                } else {
                    ""
                },
                process
                    .ts
                    .map_or_else(|| "-".to_string(), short_utc),
            );
            for descendant in &process.stopped_descendants {
                let outcome = if descendant.ended {
                    "ended by the supervisor".to_string()
                } else {
                    format!(
                        "the supervisor could not end it ({})",
                        descendant.error.as_deref().unwrap_or("no reason recorded")
                    )
                };
                lines.push_str(&format!(
                    "\n  stopped descendant: pid={} command=`{}` stopped for at least {}s; {outcome}{}",
                    descendant.pid,
                    descendant.command.as_deref().unwrap_or("-"),
                    descendant.stopped_ms.unwrap_or(0) / 1000,
                    if descendant.still_stopped {
                        "; still stopped"
                    } else {
                        ""
                    },
                ));
            }
            lines
        })
        .collect()
}
