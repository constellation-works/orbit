//! Bounded single-flight GitHub provider reads for `ci_red` attention.
//!
//! Each workspace has at most one active `attention-ci-read` worker at a time,
//! capped process-wide at [`MAX_CI_READ_WORKERS`], and every phase checks the
//! deadline before starting its next provider call so timeouts never pile up
//! overlapping work or lose track of which phase stalled.

use orbit_common::security::redaction::redact_all;
use orbit_types::tool::ToolSessionContext;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::provider_source::{newest_red_candidates, parse_time, value_string};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Run;

pub(super) const CI_BRANCH_RUN_LIMIT: usize = 100;
/// Process-wide ceiling on concurrent `attention-ci-read` worker threads so
/// repeated timeouts cannot spawn unbounded overlapping provider calls.
const MAX_CI_READ_WORKERS: usize = 16;
const MAX_DIAGNOSTIC_ERROR_CHARS: usize = 240;

static ACTIVE_CI_WORKERS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderPhase {
    Auth,
    List,
    History,
}

impl ProviderPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::List => "list",
            Self::History => "history",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Auth => "auth check",
            Self::List => "initial run listing",
            Self::History => "history enrichment",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct HistorySummary {
    auth_ms: u64,
    list_ms: u64,
    history_ms: u64,
    pub(super) attempted: usize,
    succeeded: usize,
    failed: usize,
    skipped_deadline: usize,
    timed_out: bool,
}

impl HistorySummary {
    pub(super) fn incomplete(&self) -> bool {
        self.timed_out || self.skipped_deadline > 0
    }

    pub(super) fn diagnostic(&self) -> String {
        format!(
            "phase=history; auth_ms={}; list_ms={}; history_ms={}; attempted={}; succeeded={}; failed={}; skipped_deadline={}; timed_out={}",
            self.auth_ms,
            self.list_ms,
            self.history_ms,
            self.attempted,
            self.succeeded,
            self.failed,
            self.skipped_deadline,
            self.timed_out
        )
    }
}

#[derive(Clone, Debug)]
pub(super) struct ProviderReadOutcome {
    pub(super) runs: Vec<Value>,
    pub(super) history: HistorySummary,
}

struct InFlightState {
    phase: ProviderPhase,
    started_at: Instant,
    auth_ms: Option<u64>,
    list_ms: Option<u64>,
    history_started_at: Option<Instant>,
    history_ms: u64,
    history_attempted: usize,
    history_succeeded: usize,
    history_failed: usize,
    history_skipped_deadline: usize,
    latest_runs: Option<Vec<Value>>,
    finished: Option<Result<ProviderReadOutcome, String>>,
}

impl InFlightState {
    fn new(started_at: Instant) -> Self {
        Self {
            phase: ProviderPhase::Auth,
            started_at,
            auth_ms: None,
            list_ms: None,
            history_started_at: None,
            history_ms: 0,
            history_attempted: 0,
            history_succeeded: 0,
            history_failed: 0,
            history_skipped_deadline: 0,
            latest_runs: None,
            finished: None,
        }
    }

    fn partial_history_summary(&self, timed_out: bool) -> HistorySummary {
        let extra_history_ms = self
            .history_started_at
            .map(|started| millis_u64(started.elapsed()))
            .unwrap_or(0);
        HistorySummary {
            auth_ms: self.auth_ms.unwrap_or(0),
            list_ms: self.list_ms.unwrap_or(0),
            history_ms: self.history_ms.saturating_add(extra_history_ms),
            attempted: self.history_attempted,
            succeeded: self.history_succeeded,
            failed: self.history_failed,
            skipped_deadline: self.history_skipped_deadline,
            timed_out,
        }
    }
}

struct InFlightRead {
    base_branch: String,
    head_sha: String,
    state: Mutex<InFlightState>,
    done: Condvar,
}

struct InFlightGuard {
    cache_key: String,
    entry: Arc<InFlightRead>,
    worker_slot_held: bool,
}

impl InFlightGuard {
    fn release_entry(&self) {
        let mut map = in_flight_reads().lock().unwrap_or_else(|p| p.into_inner());
        if map
            .get(&self.cache_key)
            .is_some_and(|existing| Arc::ptr_eq(existing, &self.entry))
        {
            map.remove(&self.cache_key);
        }
    }

    fn finish(&mut self, result: Result<ProviderReadOutcome, String>) {
        self.release_entry();
        let mut state = self.entry.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.finished.is_none() {
            state.finished = Some(result);
        }
        self.entry.done.notify_all();
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.release_entry();
        {
            let mut state = self.entry.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.finished.is_none() {
                state.finished = Some(Err(format!(
                    "GitHub provider read aborted during {} (phase={})",
                    state.phase.label(),
                    state.phase.as_str()
                )));
            }
            self.entry.done.notify_all();
        }
        if self.worker_slot_held {
            ACTIVE_CI_WORKERS.fetch_sub(1, Ordering::AcqRel);
            self.worker_slot_held = false;
        }
    }
}

fn in_flight_reads() -> &'static Mutex<HashMap<String, Arc<InFlightRead>>> {
    static IN_FLIGHT: OnceLock<Mutex<HashMap<String, Arc<InFlightRead>>>> = OnceLock::new();
    IN_FLIGHT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn millis_u64(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

/// Redact and collapse a provider error into a single bounded diagnostic line.
fn sanitize_provider_error(raw: &str) -> String {
    let redacted = redact_all(raw);
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_DIAGNOSTIC_ERROR_CHARS {
        return collapsed;
    }
    let truncated: String = collapsed.chars().take(MAX_DIAGNOSTIC_ERROR_CHARS).collect();
    format!("{truncated}...")
}

fn try_acquire_ci_worker_slot() -> bool {
    let mut current = ACTIVE_CI_WORKERS.load(Ordering::Relaxed);
    loop {
        if current >= MAX_CI_READ_WORKERS {
            return false;
        }
        match ACTIVE_CI_WORKERS.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

fn format_timeout_message(
    state: &InFlightState,
    elapsed: Duration,
    timeout: Duration,
    in_flight: bool,
) -> String {
    let elapsed_ms = millis_u64(elapsed);
    let timeout_ms = millis_u64(timeout);
    let mut details = vec![format!("phase={}", state.phase.as_str())];
    if let Some(auth_ms) = state.auth_ms {
        details.push(format!("auth_ms={auth_ms}"));
    }
    if let Some(list_ms) = state.list_ms {
        details.push(format!("list_ms={list_ms}"));
    }
    if in_flight {
        details.push("in_flight=true".to_string());
    }
    let waiting = if in_flight {
        "waiting for in-flight "
    } else {
        "during "
    };
    format!(
        "GitHub provider read timed out {waiting}{} after {elapsed_ms}ms (limit {timeout_ms}ms; {})",
        state.phase.label(),
        details.join("; ")
    )
}

pub(super) fn call_provider(
    cache_key: &str,
    runtime: &Run,
    session: &ToolSessionContext,
    base_branch: &str,
    head_sha: &str,
    timeout: Duration,
) -> Result<ProviderReadOutcome, String> {
    if timeout.is_zero() {
        tracing::warn!(
            target: "orbit.attention",
            workspace = %cache_key,
            phase = "budget",
            "ci_red provider read skipped: workspace deadline exhausted"
        );
        return Err(
            "GitHub provider read skipped before auth check: workspace read deadline exhausted (phase=budget)"
                .to_string(),
        );
    }
    let caller_started = Instant::now();
    let deadline = caller_started + timeout;

    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(format!(
                "GitHub provider read timed out before auth check after {}ms (limit {}ms; phase=budget)",
                millis_u64(now.saturating_duration_since(caller_started)),
                millis_u64(timeout)
            ));
        }

        // Reuse any active read for this workspace rather than spawning
        // overlapping provider workers after a timeout.
        let (entry, joined_existing, same_target) = {
            let mut map = in_flight_reads().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = map.get(cache_key) {
                let same_target =
                    existing.base_branch == base_branch && existing.head_sha == head_sha;
                (Arc::clone(existing), true, same_target)
            } else {
                if !try_acquire_ci_worker_slot() {
                    tracing::warn!(
                        target: "orbit.attention",
                        workspace = %cache_key,
                        phase = "worker_cap",
                        limit = MAX_CI_READ_WORKERS,
                        "ci_red provider read deferred: worker cap reached"
                    );
                    return Err(format!(
                        "GitHub provider read deferred: active provider worker cap ({MAX_CI_READ_WORKERS}) reached (phase=worker_cap)"
                    ));
                }
                let created = Arc::new(InFlightRead {
                    base_branch: base_branch.to_string(),
                    head_sha: head_sha.to_string(),
                    state: Mutex::new(InFlightState::new(now)),
                    done: Condvar::new(),
                });
                map.insert(cache_key.to_string(), Arc::clone(&created));
                (created, false, true)
            }
        };

        if !joined_existing {
            let worker_entry = Arc::clone(&entry);
            let worker_runtime = runtime.clone();
            let worker_session = session.clone();
            let worker_branch = base_branch.to_string();
            let worker_head = head_sha.to_string();
            let worker_key = cache_key.to_string();
            let guard = InFlightGuard {
                cache_key: worker_key.clone(),
                entry: Arc::clone(&worker_entry),
                worker_slot_held: true,
            };
            let spawned = std::thread::Builder::new()
                .name("attention-ci-read".into())
                .spawn(move || {
                    run_provider_worker(
                        guard,
                        worker_key,
                        worker_entry,
                        worker_runtime,
                        worker_session,
                        worker_branch,
                        worker_head,
                        deadline,
                        timeout,
                    );
                });
            if let Err(error) = spawned {
                return Err(format!(
                    "GitHub provider read failed to start worker: {} (phase=spawn)",
                    sanitize_provider_error(&error.to_string())
                ));
            }
        }

        let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if let Some(finished) = state.finished.clone() {
                drop(state);
                if same_target {
                    return finished;
                }
                // Previous read was for a different head/branch; retry loop
                // with whatever deadline remains so we never substitute stale
                // runs from another head.
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if same_target && let Some(runs) = state.latest_runs.clone() {
                    let history = state.partial_history_summary(true);
                    tracing::warn!(
                        target: "orbit.attention",
                        workspace = %cache_key,
                        phase = "history",
                        auth_ms = history.auth_ms,
                        list_ms = history.list_ms,
                        history_ms = history.history_ms,
                        attempted = history.attempted,
                        succeeded = history.succeeded,
                        failed = history.failed,
                        skipped_deadline = history.skipped_deadline,
                        in_flight = joined_existing,
                        "ci_red provider history enrichment timed out; keeping initial listing"
                    );
                    return Ok(ProviderReadOutcome { runs, history });
                }
                let message = format_timeout_message(
                    &state,
                    caller_started.elapsed(),
                    timeout,
                    joined_existing,
                );
                tracing::warn!(
                    target: "orbit.attention",
                    workspace = %cache_key,
                    phase = state.phase.as_str(),
                    auth_ms = ?state.auth_ms,
                    list_ms = ?state.list_ms,
                    elapsed_ms = millis_u64(caller_started.elapsed()),
                    timeout_ms = millis_u64(timeout),
                    in_flight = joined_existing,
                    "ci_red provider read timed out"
                );
                return Err(message);
            }
            let (next_state, _) = entry
                .done
                .wait_timeout(state, remaining)
                .unwrap_or_else(|p| p.into_inner());
            state = next_state;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_provider_worker(
    mut guard: InFlightGuard,
    cache_key: String,
    entry: Arc<InFlightRead>,
    runtime: Run,
    session: ToolSessionContext,
    branch: String,
    head: String,
    deadline: Instant,
    timeout: Duration,
) {
    let result = (|| -> Result<ProviderReadOutcome, String> {
        let auth_started = Instant::now();
        let auth = runtime
            .run_tool_command_with_session(
                "github.auth.status",
                json!({}),
                None,
                None,
                session.clone(),
            )
            .map_err(|error| {
                let auth_ms = millis_u64(auth_started.elapsed());
                format!(
                    "GitHub provider auth check failed after {auth_ms}ms (phase=auth): {}",
                    sanitize_provider_error(&error.to_string())
                )
            })?;
        let auth_ms = millis_u64(auth_started.elapsed());
        {
            let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            state.auth_ms = Some(auth_ms);
        }
        if auth["available"] != json!(true) || auth["authenticated"] != json!(true) {
            return Err(format!(
                "GitHub authentication missing (phase=auth; auth_ms={auth_ms})"
            ));
        }

        // Stop at the phase boundary if auth already consumed the deadline:
        // do not launch an initial listing that the caller already abandoned.
        if Instant::now() >= deadline {
            let state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            return Err(format_timeout_message(
                &state,
                state.started_at.elapsed(),
                timeout,
                false,
            ));
        }
        {
            let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            state.phase = ProviderPhase::List;
        }

        let list_started = Instant::now();
        let listed = runtime
            .run_tool_command_with_session(
                "github.run.list",
                json!({"branch": branch, "limit": CI_BRANCH_RUN_LIMIT}),
                None,
                None,
                session.clone(),
            )
            .map_err(|error| {
                let list_ms = millis_u64(list_started.elapsed());
                format!(
                    "GitHub provider initial run listing failed after {list_ms}ms (phase=list; auth_ms={auth_ms}): {}",
                    sanitize_provider_error(&error.to_string())
                )
            })?;
        let list_ms = millis_u64(list_started.elapsed());
        let mut runs = listed["runs"].as_array().cloned().unwrap_or_default();
        let missing = newest_red_candidates(&runs, &branch, &head).1;
        {
            let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            state.list_ms = Some(list_ms);
            state.latest_runs = Some(runs.clone());
            if !missing.is_empty() {
                state.phase = ProviderPhase::History;
            }
            entry.done.notify_all();
        }

        let mut history = HistorySummary {
            auth_ms,
            list_ms,
            ..Default::default()
        };
        for (key, _) in missing {
            let Some(id) = key.strip_prefix("id:") else {
                continue;
            };
            if id.parse::<u64>().is_err() {
                continue;
            }
            if Instant::now() >= deadline {
                history.skipped_deadline += 1;
                let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
                state.history_skipped_deadline = history.skipped_deadline;
                continue;
            }
            history.attempted += 1;
            let step_started = Instant::now();
            {
                let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
                state.history_started_at = Some(step_started);
                state.history_attempted = history.attempted;
            }
            let step_result = runtime.run_tool_command_with_session(
                "github.run.list",
                json!({
                    "branch": branch,
                    "workflow": id,
                    "status": "completed",
                    "limit": CI_BRANCH_RUN_LIMIT,
                }),
                None,
                None,
                session.clone(),
            );
            let step_ms = millis_u64(step_started.elapsed());
            history.history_ms = history.history_ms.saturating_add(step_ms);
            match step_result {
                Ok(history_page) => {
                    history.succeeded += 1;
                    if let Some(entries) = history_page["runs"].as_array() {
                        runs.extend(
                            entries
                                .iter()
                                .filter(|run| {
                                    value_string(&run["workflow_id"]) == id
                                        && value_string(&run["head_branch"]) == branch
                                        && value_string(&run["status"]) == "completed"
                                        && !value_string(&run["conclusion"]).is_empty()
                                        && !value_string(&run["run_id"]).is_empty()
                                        && (parse_time(&run["created_at"]).is_some()
                                            || parse_time(&run["updated_at"]).is_some())
                                })
                                .cloned(),
                        );
                    }
                }
                Err(_) => {
                    history.failed += 1;
                }
            }
            {
                let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
                state.history_started_at = None;
                state.history_ms = history.history_ms;
                state.history_succeeded = history.succeeded;
                state.history_failed = history.failed;
                state.latest_runs = Some(runs.clone());
                entry.done.notify_all();
            }
        }
        tracing::debug!(
            target: "orbit.attention",
            workspace = %cache_key,
            auth_ms = history.auth_ms,
            list_ms = history.list_ms,
            history_ms = history.history_ms,
            attempted = history.attempted,
            succeeded = history.succeeded,
            failed = history.failed,
            skipped_deadline = history.skipped_deadline,
            "ci_red provider read finished"
        );
        Ok(ProviderReadOutcome { runs, history })
    })();
    guard.finish(result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_provider_error_redacts_secrets_and_collapses_whitespace() {
        let token = format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz1234567890");
        let raw = format!("HTTP 503\n  failed with token {token}\tupstream");
        let sanitized = sanitize_provider_error(&raw);
        assert!(
            !sanitized.contains(&token),
            "secret must be redacted: {sanitized}"
        );
        assert!(!sanitized.contains('\n'), "{sanitized}");
        assert!(sanitized.contains("HTTP 503"), "{sanitized}");
    }

    #[test]
    fn format_timeout_message_distinguishes_phase_and_in_flight() {
        let mut state = InFlightState::new(Instant::now());
        let auth_msg = format_timeout_message(
            &state,
            Duration::from_millis(200),
            Duration::from_millis(200),
            false,
        );
        assert!(auth_msg.contains("phase=auth"), "{auth_msg}");
        assert!(!auth_msg.contains("in_flight=true"), "{auth_msg}");

        state.phase = ProviderPhase::List;
        state.auth_ms = Some(45);
        let list_msg = format_timeout_message(
            &state,
            Duration::from_millis(250),
            Duration::from_millis(250),
            true,
        );
        assert!(list_msg.contains("phase=list"), "{list_msg}");
        assert!(list_msg.contains("auth_ms=45"), "{list_msg}");
        assert!(list_msg.contains("in_flight=true"), "{list_msg}");
    }

    #[test]
    fn history_summary_marks_timeout_and_deadline_skips_incomplete() {
        let ok = HistorySummary {
            auth_ms: 10,
            list_ms: 20,
            history_ms: 30,
            attempted: 1,
            succeeded: 1,
            failed: 0,
            skipped_deadline: 0,
            timed_out: false,
        };
        assert!(!ok.incomplete());
        let skipped = HistorySummary {
            skipped_deadline: 1,
            ..ok.clone()
        };
        assert!(skipped.incomplete());
        assert!(
            skipped.diagnostic().contains("skipped_deadline=1"),
            "{}",
            skipped.diagnostic()
        );
        let timed_out = HistorySummary {
            timed_out: true,
            ..ok
        };
        assert!(timed_out.incomplete());
        assert!(
            timed_out.diagnostic().contains("timed_out=true"),
            "{}",
            timed_out.diagnostic()
        );
    }
}
