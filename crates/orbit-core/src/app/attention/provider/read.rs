//! Bounded single-flight GitHub provider reads for `ci_red` attention.
//!
//! Each workspace has at most one active `attention-ci-read` worker at a time,
//! capped process-wide at [`MAX_CI_READ_WORKERS`], and every phase checks
//! active same-target waiters' deadlines before starting its next provider call
//! so timeouts never pile up overlapping work or lose track of which phase
//! stalled while longer-budget joiners keep the read alive.

use orbit_common::OrbitError;
use orbit_common::observability::trace::carry;
use orbit_common::security::redaction::redact_all;
use orbit_types::tool::ToolSessionContext;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::source::{newest_red_candidates, parse_time, value_string};
use crate::app::attention::behind_broker;
use crate::app::task;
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
        self.timed_out || self.failed > 0 || self.skipped_deadline > 0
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
    max_deadline: Instant,
    next_waiter_id: u64,
    active_waiters: HashMap<u64, Instant>,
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
    fn new(started_at: Instant, deadline: Instant) -> (Self, u64) {
        let mut active_waiters = HashMap::new();
        active_waiters.insert(0, deadline);
        (
            Self {
                phase: ProviderPhase::Auth,
                started_at,
                max_deadline: deadline,
                next_waiter_id: 1,
                active_waiters,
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
            },
            0,
        )
    }

    fn has_live_waiter(&self, now: Instant) -> bool {
        self.active_waiters.values().any(|deadline| *deadline > now)
    }

    fn effective_timeout(&self) -> Duration {
        self.max_deadline.saturating_duration_since(self.started_at)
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

    fn register_waiter(&mut self, deadline: Instant) -> u64 {
        let id = self.next_waiter_id;
        self.next_waiter_id = self.next_waiter_id.wrapping_add(1);
        self.active_waiters.insert(id, deadline);
        if deadline > self.max_deadline {
            self.max_deadline = deadline;
        }
        id
    }

    fn unregister_waiter(&mut self, id: u64) {
        self.active_waiters.remove(&id);
    }
}

struct InFlightRead {
    base_branch: String,
    head_sha: String,
    state: Mutex<InFlightState>,
    done: Condvar,
}

struct WaiterGuard {
    entry: Arc<InFlightRead>,
    waiter_id: u64,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        let mut state = self.entry.state.lock().unwrap_or_else(|p| p.into_inner());
        state.unregister_waiter(self.waiter_id);
    }
}

struct InFlightGuard {
    cache_key: String,
    entry: Arc<InFlightRead>,
    worker_slot_held: bool,
}

impl InFlightGuard {
    fn remove_entry(
        map: &mut HashMap<String, Arc<InFlightRead>>,
        cache_key: &str,
        entry: &Arc<InFlightRead>,
    ) {
        if map
            .get(cache_key)
            .is_some_and(|existing| Arc::ptr_eq(existing, entry))
        {
            map.remove(cache_key);
        }
    }

    fn release_entry(&self) {
        let mut map = in_flight_reads().lock().unwrap_or_else(|p| p.into_inner());
        Self::remove_entry(&mut map, &self.cache_key, &self.entry);
    }

    fn finish_with_locked_map(
        &mut self,
        map: &mut HashMap<String, Arc<InFlightRead>>,
        state: &mut InFlightState,
        result: Result<ProviderReadOutcome, String>,
    ) {
        Self::remove_entry(map, &self.cache_key, &self.entry);
        if state.finished.is_none() {
            state.finished = Some(result);
        }
        self.entry.done.notify_all();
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

struct ProviderWorkerArgs {
    guard: InFlightGuard,
    cache_key: String,
    entry: Arc<InFlightRead>,
    runtime: Run,
    session: ToolSessionContext,
    branch: String,
    head: String,
}

#[cfg(feature = "test-support")]
pub fn ci_in_flight_waiter_count_for_test(workspace_id: &str) -> usize {
    let map = in_flight_reads().lock().unwrap_or_else(|p| p.into_inner());
    let Some(entry) = map.get(workspace_id) else {
        return 0;
    };
    let state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
    state.active_waiters.len()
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
        // overlapping provider workers after a timeout. Only same-target
        // callers register as active waiters so they extend the worker across
        // phase boundaries without prolonging reads for a stale head/branch.
        let (entry, joined_existing, same_target, waiter_id) = {
            let mut map = in_flight_reads().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = map.get(cache_key) {
                let same_target =
                    existing.base_branch == base_branch && existing.head_sha == head_sha;
                let waiter_id = if same_target {
                    let mut state = existing.state.lock().unwrap_or_else(|p| p.into_inner());
                    if state.finished.is_none() {
                        Some(state.register_waiter(deadline))
                    } else {
                        None
                    }
                } else {
                    None
                };
                (Arc::clone(existing), true, same_target, waiter_id)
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
                let (initial_state, waiter_id) = InFlightState::new(now, deadline);
                let created = Arc::new(InFlightRead {
                    base_branch: base_branch.to_string(),
                    head_sha: head_sha.to_string(),
                    state: Mutex::new(initial_state),
                    done: Condvar::new(),
                });
                map.insert(cache_key.to_string(), Arc::clone(&created));
                (created, false, true, Some(waiter_id))
            }
        };
        let _waiter_guard = waiter_id.map(|id| WaiterGuard {
            entry: Arc::clone(&entry),
            waiter_id: id,
        });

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
                .spawn(carry(move || {
                    run_provider_worker(ProviderWorkerArgs {
                        guard,
                        cache_key: worker_key,
                        entry: worker_entry,
                        runtime: worker_runtime,
                        session: worker_session,
                        branch: worker_branch,
                        head: worker_head,
                    });
                }));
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

/// One `github.*` read for a workspace's CI. `repository` is that workspace's,
/// set behind a plugin broker: the host then runs `gh`, so the read is
/// forwarded as one of a named repository, whichever workspace was opened.
/// Without it `gh` runs from the workspace's own checkout.
fn forge_read(
    tools: &impl ToolInvocationPort,
    session: &ToolSessionContext,
    repository: Option<&str>,
    name: &str,
    input: Value,
) -> Result<Value, OrbitError> {
    match repository {
        Some(_) => tools.run_named_repository_read(name, input, session.clone()),
        None => tools.run_tool_command_with_session(name, input, None, None, session.clone()),
    }
}

/// One `github.run.list` page. A named `repository` is pinned to github.com,
/// so the broker never infers one from its own checkout, and an answer
/// holding any other repository's run is refused.
fn list_runs(
    tools: &impl ToolInvocationPort,
    session: &ToolSessionContext,
    repository: Option<&str>,
    mut input: Value,
) -> Result<Value, OrbitError> {
    if let Some(repository) = repository {
        input["repo"] = json!(format!("github.com/{repository}"));
    }
    let listed = forge_read(tools, session, repository, "github.run.list", input)?;
    if let Some(repository) = repository {
        let own = format!("https://github.com/{repository}/");
        let foreign = listed["runs"].as_array().into_iter().flatten().any(|run| {
            !run["url"]
                .as_str()
                .and_then(|url| url.get(..own.len()))
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&own))
        });
        if foreign {
            return Err(OrbitError::Execution(
                "CI run repository mismatch or unavailable".into(),
            ));
        }
    }
    Ok(listed)
}

fn run_provider_worker(args: ProviderWorkerArgs) {
    let ProviderWorkerArgs {
        mut guard,
        cache_key,
        entry,
        runtime,
        session,
        branch,
        head,
    } = args;
    let repository = if behind_broker(runtime.base()) {
        let Some(repository) = task::origin_repository(&runtime.base().paths().repo_root) else {
            guard.finish(Err(
                "Cannot identify the workspace GitHub repository (phase=auth)".to_string(),
            ));
            return;
        };
        Some(repository)
    } else {
        None
    };
    let repository = repository.as_deref();
    let auth_started = Instant::now();
    let auth = match forge_read(
        &runtime,
        &session,
        repository,
        "github.auth.status",
        json!({}),
    ) {
        Ok(auth) => auth,
        Err(error) => {
            let auth_ms = millis_u64(auth_started.elapsed());
            guard.finish(Err(format!(
                "GitHub provider auth check failed after {auth_ms}ms (phase=auth): {}",
                sanitize_provider_error(&error.to_string())
            )));
            return;
        }
    };
    let auth_ms = millis_u64(auth_started.elapsed());
    {
        let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
        state.auth_ms = Some(auth_ms);
    }
    if auth["available"] != json!(true) || auth["authenticated"] != json!(true) {
        guard.finish(Err(format!(
            "GitHub authentication missing (phase=auth; auth_ms={auth_ms})"
        )));
        return;
    }

    // Stop at the phase boundary if no active same-target waiter still has
    // budget: do not launch an initial listing that every caller abandoned.
    // Holding the map lock before `entry.state` guarantees a concurrent joiner
    // either extends the worker before this check or misses the removed entry
    // and starts a fresh read.
    {
        let mut map = in_flight_reads().lock().unwrap_or_else(|p| p.into_inner());
        let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.has_live_waiter(Instant::now()) {
            let message = format_timeout_message(
                &state,
                state.started_at.elapsed(),
                state.effective_timeout(),
                false,
            );
            guard.finish_with_locked_map(&mut map, &mut state, Err(message));
            return;
        }
        state.phase = ProviderPhase::List;
    }

    let list_started = Instant::now();
    let listed = match list_runs(
        &runtime,
        &session,
        repository,
        json!({"branch": branch, "limit": CI_BRANCH_RUN_LIMIT}),
    ) {
        Ok(listed) => listed,
        Err(error) => {
            let list_ms = millis_u64(list_started.elapsed());
            guard.finish(Err(format!(
                "GitHub provider initial run listing failed after {list_ms}ms (phase=list; auth_ms={auth_ms}): {}",
                sanitize_provider_error(&error.to_string())
            )));
            return;
        }
    };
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
    let valid_ids: Vec<String> = missing
        .into_iter()
        .filter_map(|(key, _)| {
            let id = key.strip_prefix("id:")?;
            id.parse::<u64>().ok()?;
            Some(id.to_string())
        })
        .collect();
    for (index, id) in valid_ids.iter().enumerate() {
        let still_live = {
            let state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            state.has_live_waiter(Instant::now())
        };
        if !still_live {
            let mut map = in_flight_reads().lock().unwrap_or_else(|p| p.into_inner());
            let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            if !state.has_live_waiter(Instant::now()) {
                history.skipped_deadline += valid_ids.len() - index;
                state.history_skipped_deadline = history.skipped_deadline;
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
                    "ci_red provider read stopped before history: no live waiters"
                );
                guard.finish_with_locked_map(
                    &mut map,
                    &mut state,
                    Ok(ProviderReadOutcome { runs, history }),
                );
                return;
            }
        }
        history.attempted += 1;
        let step_started = Instant::now();
        {
            let mut state = entry.state.lock().unwrap_or_else(|p| p.into_inner());
            state.history_started_at = Some(step_started);
            state.history_attempted = history.attempted;
        }
        let step_result = list_runs(
            &runtime,
            &session,
            repository,
            json!({
                "branch": branch,
                "workflow": id,
                "status": "completed",
                "limit": CI_BRANCH_RUN_LIMIT,
            }),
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
                                value_string(&run["workflow_id"]) == id.as_str()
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
    guard.finish(Ok(ProviderReadOutcome { runs, history }));
}
