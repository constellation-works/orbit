use orbit_common::OrbitError;
use orbit_exec::{ExecRequest, NoSandbox, run_process_kill_at_once, run_process_streaming_stdout};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::selection::*;
use crate::builtin::github::log_cache::{LogCache, LogCacheKey, RedactedLog};
use crate::builtin::github::throttle::{check_read_result, throttle_of};
use crate::builtin::github::without_attempt_suffix;
use crate::builtin::github::{LogSelection, StreamedLog, StreamedLogCollector};

/// Why one fallback job read produced no log.
pub(super) enum JobLogFailure {
    /// Quota admission refused the job-log read before any download.
    Admission(OrbitError),
    /// The read ran, or its metadata check did, and failed.
    Read(OrbitError),
}

impl JobLogFailure {
    pub(super) fn into_error(self) -> OrbitError {
        match self {
            Self::Admission(error) | Self::Read(error) => error,
        }
    }
}

impl From<OrbitError> for JobLogFailure {
    fn from(error: OrbitError) -> Self {
        Self::Read(error)
    }
}

// Only completed responses can qualify for caching. Unknown statuses are misses.
#[derive(Deserialize)]
enum CompletedStatus {
    #[serde(rename = "completed")]
    Completed,
}

/// One job as the job API serves it. Parsing refuses any status but
/// `completed`, so a job that is still running is never a `Some`.
#[derive(Deserialize)]
pub(super) struct GitHubCompletedJobMetadata {
    pub(super) id: u64,
    pub(super) run_id: u64,
    status: CompletedStatus,
    url: String,
    /// The job's page, `…/actions/runs/<run>/job/<job>`, when GitHub reports it.
    #[serde(default)]
    pub(super) html_url: Option<String>,
    #[serde(default)]
    pub(super) name: String,
    /// The conclusion GitHub reports; `null` when it reports none.
    #[serde(default)]
    pub(super) conclusion: Value,
}

/// Which run and attempt one job belongs to, whatever its status.
#[derive(Deserialize)]
struct GitHubJobAttemptMetadata {
    id: u64,
    run_id: u64,
    run_attempt: u64,
}

#[derive(Deserialize)]
struct GitHubCompletedRunMetadata {
    id: u64,
    status: CompletedStatus,
    run_attempt: u64,
    url: String,
}

/// The collector one read of `shape` feeds its source bytes into.
fn log_collector(
    bounds: LogReadBounds,
    shape: ExcerptShape,
    selection: Option<LogSelection>,
) -> StreamedLogCollector {
    let LogReadBounds {
        max_bytes,
        max_evidence_lines,
        ..
    } = bounds;
    match (shape, selection) {
        (ExcerptShape::EvenSplit, Some(selection)) => {
            StreamedLogCollector::scoped(max_bytes, max_evidence_lines, selection)
        }
        (ExcerptShape::TailWeighted, Some(selection)) => {
            StreamedLogCollector::tail_weighted_scoped(max_bytes, max_evidence_lines, selection)
        }
        (ExcerptShape::EvenSplit, None) => StreamedLogCollector::new(max_bytes, max_evidence_lines),
        (ExcerptShape::TailWeighted, None) => {
            StreamedLogCollector::tail_weighted(max_bytes, max_evidence_lines)
        }
    }
}

/// Keep a single wall-clock budget for the stream and a possible replacement.
/// Each attempt passes the caller's original admission guard.
pub(super) fn guarded_log_read<T>(
    env: &orbit_common::EnvSnapshot,
    request: &ExecRequest,
    guard: &dyn Fn(&ExecRequest) -> Result<ExecRequest, OrbitError>,
    run: impl Fn(&ExecRequest) -> Result<(orbit_exec::ExecutionResult, T), OrbitError>,
) -> Result<(orbit_exec::ExecutionResult, T), JobLogFailure> {
    let deadline = crate::github_quota::gh_request_deadline_now(request);
    let admitted = guard(request).map_err(JobLogFailure::Admission)?;
    let post_guard_deadline = crate::github_quota::gh_request_deadline_now(&admitted);
    let deadline = match (deadline, post_guard_deadline) {
        (Some(existing), Some(clamped)) => Some(existing.min(clamped)),
        (existing, clamped) => existing.or(clamped),
    };
    let execute = |request: &ExecRequest| {
        let (result, data) = run(request)?;
        crate::github_quota::observe_gh_result_by_deadline(env, request, &result, deadline);
        Ok::<_, OrbitError>((result, data))
    };
    let clamp = |mut admitted: ExecRequest| {
        if let Some(end) = deadline {
            let left = crate::github_quota::remaining_deadline_ms(end);
            if left == 0 {
                return Err(JobLogFailure::Admission(OrbitError::ProcessTimeout {
                    timeout_ms: request.timeout_ms.unwrap_or_default(),
                    detail: "GitHub log read expired during admission".into(),
                }));
            }
            admitted.timeout_ms = Some(admitted.timeout_ms.map_or(left, |ms| ms.min(left)));
        }
        Ok(admitted)
    };
    let admitted = clamp(admitted)?;
    let (result, data) = execute(&admitted)?;
    let retry =
        match crate::github_auth::retry_rejected_by_deadline(env, &admitted, &result, deadline) {
            Ok(retry) => retry,
            Err(OrbitError::ProcessTimeout { detail, .. }) => {
                return Err(JobLogFailure::Admission(OrbitError::ProcessTimeout {
                    timeout_ms: request.timeout_ms.unwrap_or_default(),
                    detail,
                }));
            }
            Err(error) => return Err(error.into()),
        };
    let Some(mut retry) = retry else {
        return Ok((result, data));
    };
    if let Some(end) = deadline {
        let left = crate::github_quota::remaining_deadline_ms(end);
        if left == 0 {
            return Err(JobLogFailure::Admission(OrbitError::ProcessTimeout {
                timeout_ms: request.timeout_ms.unwrap_or_default(),
                detail: "GitHub log read expired during authentication".into(),
            }));
        }
        retry.timeout_ms = Some(left);
    }
    let admitted = clamp(guard(&retry).map_err(JobLogFailure::Admission)?)?;
    let (result, data) = execute(&admitted).map_err(JobLogFailure::Read)?;
    crate::github_auth::invalidate_rejected_by_deadline(env, &admitted, &result, deadline)?;
    Ok((result, data))
}

/// Bound the source read and optionally retain bytes for the completed-log cache.
pub(super) fn stream_log_source(
    env: &orbit_common::EnvSnapshot,
    request: &ExecRequest,
    bounds: LogReadBounds,
    (shape, label): (ExcerptShape, &str),
    selection: Option<LogSelection>,
    keep_source: bool,
    guard: &dyn Fn(&ExecRequest) -> Result<ExecRequest, OrbitError>,
) -> Result<(StreamedLog, Vec<u8>), JobLogFailure> {
    let (result, read) = guarded_log_read(env, request, guard, |request| {
        let selection = selection.clone();
        let limit_error =
            format!("{label} exceeded the 8 MiB source read limit; evidence is incomplete");
        run_process_streaming_stdout(env, request, &NoSandbox, move |mut stdout| {
            use std::io::Read;

            let mut collector = log_collector(bounds, shape, selection);
            let mut source = Vec::new();
            let mut chunk = [0_u8; 4096];
            let mut source_bytes = 0usize;
            loop {
                let read = stdout.read(&mut chunk).map_err(|error| {
                    OrbitError::Execution(format!("failed reading gh log stream: {error}"))
                })?;
                if read == 0 {
                    return Ok((collector.finish(), source));
                }
                source_bytes += read;
                if source_bytes > crate::builtin::github::MAX_CHECKOUT_LOG_SCAN_BYTES {
                    return Err(OrbitError::Execution(limit_error));
                }
                collector.push(&chunk[..read]);
                if keep_source {
                    source.extend_from_slice(&chunk[..read]);
                }
            }
        })
    })?;
    // The supervisor's verdict, not the stderr note it appends, says the read
    // was killed; callers bounding the read by a deadline match this variant.
    if result.timed_out {
        return Err(OrbitError::ProcessTimeout {
            timeout_ms: request.timeout_ms.unwrap_or_default(),
            detail: format!("{label}: {}", result.stderr.trim()),
        }
        .into());
    }
    check_read_result(&result, label)?;
    Ok(read)
}

/// Render a cached masked log through the collector one source read of `shape`
/// feeds, so a warm read returns what the cold read that filled the cache did.
pub(super) fn replay_cached_log(
    bounds: LogReadBounds,
    shape: ExcerptShape,
    selection: Option<LogSelection>,
    log: &[u8],
) -> StreamedLog {
    let mut collector = log_collector(bounds, shape, selection);
    for piece in log.chunks(4096) {
        collector.push(piece);
    }
    collector.finish()
}

/// Mask a freshly read completed log, store it, and answer from the stored
/// form so the first read matches every later one. A log that cannot be
/// masked is not stored and answers from the read itself.
pub(super) fn store_completed_log(
    key: &LogCacheKey,
    cache: &LogCache,
    bounds: LogReadBounds,
    shape: ExcerptShape,
    selection: Option<LogSelection>,
    (log, source): (StreamedLog, Vec<u8>),
) -> StreamedLog {
    let Some(masked) = RedactedLog::from_source(&source) else {
        return log;
    };
    cache.put(key, &masked);
    if masked.as_bytes() == source.as_slice() {
        return log;
    }
    replay_cached_log(bounds, shape, selection, masked.as_bytes())
}

/// The run-scoped `gh run view --log*` read, served from the log cache when
/// a current status request shows the job or run it names completed under the
/// caller's access and its log is already held for the resolved repository.
///
/// The cache holds a masked copy of the source (see `log_cache.rs`) with the
/// source's lengths, and every read of a cacheable log, the one that fills the
/// cache included, replays that copy through the collector, so a cold and a
/// warm read return the same result in source coordinates. Every cache or
/// metadata failure falls back to the plain read: the cache can make a read
/// cheaper, never fail it.
pub(super) fn run_scoped_log(
    env: &orbit_common::EnvSnapshot,
    requests: &RunLogRequests,
    bounds: LogReadBounds,
    guard: &dyn Fn(&ExecRequest) -> Result<ExecRequest, OrbitError>,
) -> Result<StreamedLog, OrbitError> {
    const LABEL: &str = "gh run view --log";
    let read_from =
        |request: &ExecRequest, keep_source: bool| -> Result<(StreamedLog, Vec<u8>), OrbitError> {
            stream_log_source(
                env,
                request,
                bounds,
                (ExcerptShape::EvenSplit, LABEL),
                requests.selection.clone(),
                keep_source,
                guard,
            )
            .map_err(JobLogFailure::into_error)
        };
    let read = |keep_source: bool| read_from(&requests.run_log, keep_source);
    let replay = |log: &[u8]| {
        replay_cached_log(
            bounds,
            ExcerptShape::EvenSplit,
            requests.selection.clone(),
            log,
        )
    };
    let store = |key: &LogCacheKey, cache: &LogCache, fetched: (StreamedLog, Vec<u8>)| {
        store_completed_log(
            key,
            cache,
            bounds,
            ExcerptShape::EvenSplit,
            requests.selection.clone(),
            fetched,
        )
    };
    let Some(cache) = &requests.cache else {
        return read(false).map(|(log, _)| log);
    };
    let scope = requests.scope.as_str();

    // A completed job id names one immutable log, so a hit needs no download.
    // It still needs the status request: that request runs under the current
    // credential and checkout, so it is what proves this caller may read the
    // job today, and what resolves the host and repository the entry belongs
    // to (the request's own `{owner}/{repo}` placeholders resolve to whatever
    // the checkout points at). A refused or unreadable status request is a
    // plain read, which reports the provider's own error.
    if let Some(job) = &requests.job {
        let Some(source) = completed_job_source(env, requests, job, guard) else {
            return read(false).map(|(log, _)| log);
        };
        let key = LogCacheKey::job(&source, &requests.run_id, job, scope, requests.attempt);
        if let Some(cached) = cache.get(&key) {
            return Ok(replay(&cached));
        }
        return Ok(store(&key, cache, read(true)?));
    }

    // A rerun keeps the run id and puts the run back in progress, so each read
    // first asks which attempt it is reading (the run's current one unless the
    // caller chose) and whether that attempt has completed.
    let Some((source, attempt)) = completed_run_attempt(env, requests, guard) else {
        return read(false).map(|(log, _)| log);
    };
    let key = LogCacheKey::run_attempt(&source, &requests.run_id, attempt, scope);
    if let Some(cached) = cache.get(&key) {
        return Ok(replay(&cached));
    }
    // Bind the download to `attempt` and re-verify the completed attempt
    // afterwards before caching, so a rerun between metadata and download
    // never writes another attempt's bytes under `key`.
    // A chosen attempt is already part of the request.
    let attempt_request = match requests.attempt {
        Some(_) => requests.run_log.clone(),
        None => attempt_bound_run_log_request(&requests.run_log, attempt),
    };
    let (log, downloaded) = read_from(&attempt_request, true)?;
    if downloaded.is_empty()
        || completed_run_attempt(env, requests, guard).as_ref() != Some(&(source, attempt))
    {
        return Ok(log);
    }
    Ok(store(&key, cache, (log, downloaded)))
}

/// One lightweight metadata read. `Ok(None)` when it cannot be made, fails for
/// a reason no caller acts on, or does not parse; `Err` carries the quota
/// refusal or provider throttle a caller reports. The child is killed at its
/// budget, even one that ignores SIGTERM.
pub(super) fn read_api_json<T: DeserializeOwned>(
    env: &orbit_common::EnvSnapshot,
    request: ExecRequest,
    guard: &dyn Fn(&ExecRequest) -> Result<ExecRequest, OrbitError>,
) -> Result<Option<T>, OrbitError> {
    let result = match guarded_log_read(env, &request, guard, |request| {
        run_process_kill_at_once(env, request, &NoSandbox).map(|result| (result, ()))
    }) {
        Ok((result, _)) => result,
        Err(JobLogFailure::Admission(error)) => return Err(error),
        Err(JobLogFailure::Read(_)) => return Ok(None),
    };
    match check_read_result(&result, "gh api metadata") {
        Ok(()) => Ok(serde_json::from_str(&result.stdout).ok()),
        Err(error) if throttle_of(&error).is_some() => Err(error),
        Err(_) => Ok(None),
    }
}

/// The resolved source of a completed job of this run: the host and repository
/// GitHub itself reports for the job (its `url`, minus the job endpoint), or
/// `None` when the job is not reported completed, is not this run's job, or
/// the status request failed or named no source.
pub(super) fn completed_job_source(
    env: &orbit_common::EnvSnapshot,
    requests: &RunLogRequests,
    job: &str,
    guard: &dyn Fn(&ExecRequest) -> Result<ExecRequest, OrbitError>,
) -> Option<String> {
    let request = requests.api_request(format!("repos/{}/actions/jobs/{job}", requests.repository));
    let view: GitHubCompletedJobMetadata = read_api_json(env, request, guard).ok().flatten()?;
    let CompletedStatus::Completed = view.status;
    if view.id.to_string() != job || view.run_id.to_string() != requests.run_id {
        return None;
    }
    resolved_source(&view.url, &format!("/actions/jobs/{job}"))
}

/// Refuse a `job` that is not part of the chosen `attempt` of this run.
///
/// A job id belongs to one attempt, while `gh run view --job --attempt` picks
/// that attempt's log archive by job name, so a mismatched pair would return
/// another job's log. An unreadable job status is refused too.
pub(super) fn require_job_in_attempt(
    env: &orbit_common::EnvSnapshot,
    requests: &RunLogRequests,
    job: &str,
    attempt: u64,
    guard: &dyn Fn(&ExecRequest) -> Result<ExecRequest, OrbitError>,
) -> Result<(), OrbitError> {
    let run = &requests.run_id;
    let request = requests.api_request(format!("repos/{}/actions/jobs/{job}", requests.repository));
    let view: GitHubJobAttemptMetadata =
        read_api_json(env, request, guard)?.ok_or_else(|| {
            OrbitError::Execution(format!(
                "could not verify that job {job} belongs to attempt {attempt} of run {run}: reading the job's metadata failed; no log bytes returned"
            ))
        })?;
    if view.id.to_string() != job || view.run_id.to_string() != *run || view.run_attempt != attempt
    {
        return Err(OrbitError::InvalidInput(format!(
            "job {job} is not a job of attempt {attempt} of run {run}; list that attempt's jobs with `github.run.view` and the same `attempt`"
        )));
    }
    Ok(())
}

/// The resolved source and attempt number of the run attempt being read (the
/// chosen one, else the current one) when GitHub reports it completed.
fn completed_run_attempt(
    env: &orbit_common::EnvSnapshot,
    requests: &RunLogRequests,
    guard: &dyn Fn(&ExecRequest) -> Result<ExecRequest, OrbitError>,
) -> Option<(String, u64)> {
    let mut endpoint = format!(
        "repos/{}/actions/runs/{}",
        requests.repository, requests.run_id
    );
    if let Some(attempt) = requests.attempt {
        endpoint.push_str(&format!("/attempts/{attempt}"));
    }
    let request = requests.api_request(endpoint);
    let view: GitHubCompletedRunMetadata = read_api_json(env, request, guard).ok().flatten()?;
    let CompletedStatus::Completed = view.status;
    if view.id.to_string() != requests.run_id
        || requests
            .attempt
            .is_some_and(|attempt| attempt != view.run_attempt)
    {
        return None;
    }
    let source = resolved_source(
        without_attempt_suffix(&view.url),
        &format!("/actions/runs/{}", requests.run_id),
    )?;
    Some((source, view.run_attempt))
}

/// The host and repository a status payload names: its API `url` with the
/// `endpoint` it must end in removed (`https://api.github.com/repos/o/n`).
/// `None` when the payload carries no such URL, so an entry is never filed
/// under a source nobody resolved.
fn resolved_source(url: &str, endpoint: &str) -> Option<String> {
    let source = url.strip_suffix(endpoint)?;
    (source.starts_with("https://") || source.starts_with("http://")).then(|| source.to_string())
}
