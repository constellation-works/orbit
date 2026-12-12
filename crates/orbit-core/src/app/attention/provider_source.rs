//! Provider and record sources: `ci_red` from the provider read behind
//! `github.run.list`, cached per workspace and bounded by the source timeout.

use chrono::{DateTime, Utc};
use orbit_common::governance::attention::cursor;
use orbit_types::tool::{
    AttentionItem, AttentionKind, AttentionNext, AttentionSeverity, AttentionTask,
    ToolSessionContext,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::source::{
    AttentionCandidates, AttentionSourceContext, SharedOpenTasks, attention_reason, attention_task,
    workspace_degraded,
};
use super::stranded_repair::{StrandedRepair, stranded_repair};
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Base;
use crate::runtime::Stored;
use crate::unit::host_label::fleet_label_hosts;

const CI_BRANCH_RUN_LIMIT: usize = 100;

struct CachedRuns {
    fetched_at: Instant,
    base_branch: String,
    head_sha: String,
    runs: Vec<Value>,
}

/// An open CI repair task as the `ci_red` item reads it.
#[derive(Clone)]
struct RepairTask {
    id: String,
    meta: AttentionTask,
    /// Set when no live host of the task's required OS can start it.
    stranded: Option<StrandedRepair>,
}

/// The repair tasks for one query, found by the failing run's id or, when
/// no task names that run, by its branch and workflow.
///
/// A creation identity is immutable and `ci-failure-sweep` folds a recurring
/// failure into the open task without rewriting it, so a base that keeps
/// landing fails under run ids the task never recorded. The branch and
/// workflow its checks recorded still name the failing workflow.
#[derive(Default)]
struct RepairLookup {
    by_run: BTreeMap<String, RepairTask>,
    by_workflow: BTreeMap<(String, String), RepairTask>,
}

impl RepairLookup {
    /// The task whose identity names `run_id`, else the first open task whose
    /// checks failed `workflow` on `branch` — except that an OS-stranded
    /// repair for the workflow outranks a non-stranded `run_id` match, so a
    /// newer non-stranded repair cannot shadow the stranded alert.
    fn find(&self, run_id: &str, branch: &str, workflow: &str) -> Option<&RepairTask> {
        let by_run = self.by_run.get(run_id);
        let by_workflow = self
            .by_workflow
            .get(&(branch.to_string(), workflow.to_string()));
        match (by_run, by_workflow) {
            (Some(run), Some(workflow))
                if run.stranded.is_none() && workflow.stranded.is_some() =>
            {
                Some(workflow)
            }
            (Some(run), _) => Some(run),
            (None, workflow) => workflow,
        }
    }
}

fn ci_cache() -> &'static Mutex<HashMap<String, CachedRuns>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedRuns>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn value_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

fn parse_time(value: &Value) -> Option<DateTime<Utc>> {
    value
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|time| time.with_timezone(&Utc))
}

/// The workspace's git remote, when one is recognisable. A workspace with
/// no remote (or no repository) contributes no `ci_red` and no degradation.
fn workspace_remote(runtime: &Base) -> Option<String> {
    let repo = git2::Repository::open(runtime.paths().repo_root.as_path()).ok()?;
    let remote = repo.config().ok()?.get_string("remote.origin.url").ok()?;
    let remote = remote.trim().to_string();
    if remote.is_empty() {
        return None;
    }
    // Recognisable: a URL, an scp-like remote, or a path-like remote.
    if remote.contains("://") || remote.contains('@') || remote.contains('/') {
        Some(remote)
    } else {
        None
    }
}

/// Current head SHA of the base branch, from the fetched remote-tracking
/// ref `refs/remotes/origin/<base_branch>`. The caller only reaches here
/// when an origin remote is configured, so that ref is the authoritative
/// observation of the branch head: a local development branch can lag
/// behind it and must not shadow it. Empty when the remote-tracking ref
/// has not been fetched; the caller degrades explicitly instead of
/// treating a local or checked-out head as the current base head.
fn base_head_sha(runtime: &Base, base_branch: &str) -> String {
    let Ok(repo) = git2::Repository::open(runtime.paths().repo_root.as_path()) else {
        return String::new();
    };
    repo.find_reference(&format!("refs/remotes/origin/{base_branch}"))
        .ok()
        .and_then(|reference| reference.target())
        .map(|oid| oid.to_string())
        .unwrap_or_default()
}

fn call_provider(
    runtime: &OrbitRuntime,
    session: &ToolSessionContext,
    base_branch: &str,
    head_sha: &str,
    timeout: Duration,
) -> Result<Vec<Value>, String> {
    // Bound the whole provider read by the source timeout: run it on a
    // worker and stop waiting at the deadline. The underlying `gh` call
    // has its own 15s ceiling and finishes on its own afterwards.
    let runtime = runtime.clone();
    let session = session.clone();
    let branch = base_branch.to_string();
    let head = head_sha.to_string();
    let deadline = Instant::now() + timeout;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("attention-ci-read".into())
        .spawn(move || {
            let result = (|| -> Result<Vec<Value>, String> {
                let auth = runtime
                    .run_tool_command_with_session(
                        "github.auth.status",
                        json!({}),
                        None,
                        None,
                        session.clone(),
                    )
                    .map_err(|error| error.to_string())?;
                if auth["available"] != json!(true) || auth["authenticated"] != json!(true) {
                    return Err("GitHub authentication missing".to_string());
                }
                let listed = runtime
                    .run_tool_command_with_session(
                        "github.run.list",
                        json!({"branch": branch, "limit": CI_BRANCH_RUN_LIMIT}),
                        None,
                        None,
                        session.clone(),
                    )
                    .map_err(|error| error.to_string())?;
                let mut runs = listed["runs"].as_array().cloned().unwrap_or_default();
                let missing = newest_red_candidates(&runs, &branch, &head).1;
                let _ = sender.send(Ok(runs.clone()));
                for (key, _) in missing {
                    let Some(id) = key.strip_prefix("id:") else {
                        continue;
                    };
                    if id.parse::<u64>().is_err() || Instant::now() >= deadline {
                        continue;
                    }
                    let Ok(history) = runtime.run_tool_command_with_session(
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
                    ) else {
                        continue;
                    };
                    if let Some(entries) = history["runs"].as_array() {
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
                    let _ = sender.send(Ok(runs.clone()));
                }
                Ok(runs)
            })();
            let _ = sender.send(result);
        });
    match spawned {
        Ok(_) => {
            let mut latest = None;
            loop {
                match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Ok(runs)) => latest = Some(runs),
                    Ok(Err(error)) => return Err(error),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                }
            }
            latest.ok_or_else(|| "GitHub provider read timed out".to_string())
        }
        Err(error) => Err(error.to_string()),
    }
}

/// The repair-task lookup for one query, in task listing order: the first
/// open task wins each key, unless a later OS-stranded repair displaces a
/// non-stranded one. Built once — one event-log read per open task —
/// and reused for every red workflow, replacing the former per-workflow scan
/// (R × M history reads). History reads settle a pending task commit, so the
/// caller never builds this while one is pending; a shared-listing failure
/// yields an empty lookup, as the former per-workflow read's failure yielded
/// no repair.
fn build_repair_lookup(
    runtime: &Stored,
    open_tasks: &SharedOpenTasks,
    now: DateTime<Utc>,
) -> RepairLookup {
    use orbit_types::task::CiFailureIdentity;
    let mut lookup = RepairLookup::default();
    let Ok(tasks) = open_tasks.get(runtime) else {
        return lookup;
    };
    for task in tasks {
        if task.status.is_terminal() {
            continue;
        }
        let Ok(history) = task::get_task_history(runtime, &task.id) else {
            continue;
        };
        let Ok(Some(identity)) = CiFailureIdentity::from_history(&history) else {
            continue;
        };
        let repair = RepairTask {
            id: task.id.to_string(),
            meta: attention_task(task),
            stranded: stranded_repair(task, || fleet_label_hosts(runtime), now),
        };
        // One open task wins each key, in listing (newest-first) order —
        // except that an OS-stranded repair displaces a non-stranded one,
        // so a newer non-stranded repair cannot shadow the stranded alert.
        for source in &identity.sources {
            let displaces = match lookup.by_run.get(&source.run_id) {
                Some(existing) => existing.stranded.is_none() && repair.stranded.is_some(),
                None => true,
            };
            if displaces {
                lookup.by_run.insert(source.run_id.clone(), repair.clone());
            }
        }
        for check in &identity.checks {
            let key = (check.branch.clone(), check.workflow.clone());
            let displaces = match lookup.by_workflow.get(&key) {
                Some(existing) => existing.stranded.is_none() && repair.stranded.is_some(),
                None => true,
            };
            if displaces {
                lookup.by_workflow.insert(key, repair.clone());
            }
        }
    }
    lookup
}

/// A run's timestamp from `primary`, falling back to `secondary`, else the
/// epoch so an undated run never outranks a dated one.
fn run_time(run: &Value, primary: &str, secondary: &str) -> DateTime<Utc> {
    parse_time(&run[primary])
        .or_else(|| parse_time(&run[secondary]))
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

/// A run's per-workflow sequence number (`run_number`), defaulting to `0`
/// when absent so unnumbered runs do not outrank numbered ones.
fn run_number(run: &Value) -> u64 {
    run["run_number"]
        .as_u64()
        .or_else(|| run["run_number"].as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}

/// The operator-facing workflow name: the display name, else the run id.
fn workflow_label(run: &Value) -> String {
    let workflow = value_string(&run["workflow"]);
    if workflow.is_empty() {
        value_string(&run["run_id"])
    } else {
        workflow
    }
}

/// The run that decides each workflow's CI state on the base branch, keyed
/// by the provider's workflow id (else the workflow name, else the run id).
///
/// A workflow with a completed run on the current base head is decided by
/// its newest such run (by `updated_at`, then `run_number`). A workflow
/// whose only runs on the current head are still pending is decided by its
/// newest completed run on the base branch (by `created_at` push order,
/// then `run_number`, then `updated_at`), whatever head it ran on: a base
/// that keeps landing always has a pending run on its newest head, and a
/// red result must not vanish behind it, while a newer green completion
/// still clears it. A workflow with no run on the current head is not
/// decided: an older head's result alone is not current.
fn newest_red_candidates(
    runs: &[Value],
    base_branch: &str,
    head_sha: &str,
) -> (BTreeMap<String, Value>, Vec<(String, String)>) {
    // A run number belongs to its underlying workflow, and distinct workflows
    // can share a display name, so the provider's workflow id (when it gives
    // one) is the identity; the display name is the fallback. Each source has
    // its own prefix, so a display name can never spell another workflow's
    // key: a workflow named `id:7` is not workflow id 7.
    let workflow_key = |run: &Value| {
        let workflow_id = value_string(&run["workflow_id"]);
        if !workflow_id.is_empty() {
            return format!("id:{workflow_id}");
        }
        let workflow = value_string(&run["workflow"]);
        if workflow.is_empty() {
            format!("run:{}", value_string(&run["run_id"]))
        } else {
            format!("name:{workflow}")
        }
    };
    let head_order = |run: &Value| (run_time(run, "updated_at", "created_at"), run_number(run));
    let branch_order = |run: &Value| {
        (
            run_time(run, "created_at", "updated_at"),
            run_number(run),
            run_time(run, "updated_at", "created_at"),
        )
    };
    let mut on_head: BTreeMap<String, Value> = BTreeMap::new();
    let mut pending_on_head: BTreeMap<String, String> = BTreeMap::new();
    let mut on_branch: BTreeMap<String, Value> = BTreeMap::new();
    for run in runs {
        if value_string(&run["head_branch"]) != base_branch {
            continue;
        }
        let reported = value_string(&run["reported_head_sha"]);
        let current = !reported.is_empty() && reported == head_sha;
        let status = value_string(&run["status"]);
        let key = workflow_key(run);
        if status != "completed" {
            if current && !status.is_empty() {
                pending_on_head.insert(key, workflow_label(run));
            }
            continue;
        }
        if value_string(&run["conclusion"]).is_empty() {
            continue;
        }
        if current {
            let newer = on_head
                .get(&key)
                .is_none_or(|existing| head_order(run) > head_order(existing));
            if newer {
                on_head.insert(key.clone(), run.clone());
            }
        }
        let newer = on_branch
            .get(&key)
            .is_none_or(|existing| branch_order(run) > branch_order(existing));
        if newer {
            on_branch.insert(key, run.clone());
        }
    }
    let mut missing_history = Vec::new();
    for (key, label) in pending_on_head {
        if on_head.contains_key(&key) {
            continue;
        }
        if let Some(run) = on_branch.remove(&key) {
            on_head.insert(key, run);
        } else if runs.len() >= CI_BRANCH_RUN_LIMIT {
            missing_history.push((key, label));
        }
    }
    (on_head, missing_history)
}

pub(super) fn read_ci_attention(
    context: &AttentionSourceContext<'_>,
    session: &ToolSessionContext,
    candidates: &mut AttentionCandidates,
    open_tasks: &SharedOpenTasks,
    ci_cache_only: bool,
) {
    let runtime = context.runtime;
    let workspace = context.workspace;
    let host = context.host;
    let filter = context.filter;
    let now = context.now;
    if !filter.selected(AttentionKind::CiRed) {
        return;
    }
    let started = Instant::now();
    // ci_red is derived only on the home owner: a replica must not read the
    // provider, and its local CI state is not authoritative.
    if !runtime.stored().task().reads_visible() {
        if !ci_cache_only && !filter.candidate_read {
            candidates.degraded.push(workspace_degraded(
                workspace,
                AttentionKind::CiRed.as_str(),
                "source_unavailable",
                "CI results on a replica are not authoritative; read the workspace owner",
            ));
        }
        candidates
            .timings
            .insert("ci_red".into(), started.elapsed().as_micros());
        return;
    }
    if workspace_remote(runtime.base()).is_none() {
        return;
    }
    let base_branch = runtime.workspace_base_branch().to_string();
    let head_sha = base_head_sha(runtime.base(), &base_branch);
    if head_sha.is_empty() {
        // No fetched remote-tracking head: freshness is unknown, so no
        // run can be shown to be on the current base head. Degrade
        // explicitly rather than treating any reported head as current.
        if !ci_cache_only {
            candidates.degraded.push(workspace_degraded(
                workspace,
                AttentionKind::CiRed.as_str(),
                "source_unavailable",
                format!(
                    "Current head of base branch '{base_branch}' is unavailable; fetch the branch and retry"
                ),
            ));
        }
        candidates
            .timings
            .insert("ci_red".into(), started.elapsed().as_micros());
        return;
    }
    // Cache per workspace, keyed by the freshness inputs.
    let cache_key = workspace.id.clone();
    let cached_runs = {
        let cache = ci_cache().lock().unwrap_or_else(|p| p.into_inner());
        cache.get(&cache_key).and_then(|entry| {
            if entry.base_branch == base_branch
                && entry.head_sha == head_sha
                && (ci_cache_only
                    || entry.fetched_at.elapsed()
                        < Duration::from_secs(super::ATTENTION_CI_CACHE_SECONDS))
            {
                Some(entry.runs.clone())
            } else {
                None
            }
        })
    };
    let runs = match cached_runs {
        Some(runs) => runs,
        None if ci_cache_only => {
            candidates
                .timings
                .insert("ci_red".into(), started.elapsed().as_micros());
            return;
        }
        None => {
            let timeout = Duration::from_secs(super::ATTENTION_SOURCE_TIMEOUT_SECONDS);
            match call_provider(runtime, session, &base_branch, &head_sha, timeout) {
                Ok(runs) => {
                    if let Ok(mut cache) = ci_cache().lock() {
                        cache.insert(
                            cache_key,
                            CachedRuns {
                                fetched_at: Instant::now(),
                                base_branch: base_branch.clone(),
                                head_sha: head_sha.clone(),
                                runs: runs.clone(),
                            },
                        );
                    }
                    runs
                }
                Err(message) => {
                    candidates.degraded.push(workspace_degraded(
                        workspace,
                        AttentionKind::CiRed.as_str(),
                        "source_unavailable",
                        message,
                    ));
                    candidates
                        .timings
                        .insert("ci_red".into(), started.elapsed().as_micros());
                    return;
                }
            }
        }
    };
    let (newest_by_workflow, missing_history) =
        newest_red_candidates(&runs, &base_branch, &head_sha);
    for (workflow_key, workflow) in missing_history {
        let mut entry = workspace_degraded(
            workspace,
            AttentionKind::CiRed.as_str(),
            "source_unavailable",
            format!(
                "CI workflow {workflow} is pending; its latest completed result may be outside the branch run listing"
            ),
        );
        entry.subject = Some(workflow_key);
        candidates.degraded.push(entry);
    }
    // A pending task commit makes the repair-task association
    // unavailable: history reads would settle it. The CI evidence itself
    // is still safe to report, degraded explicitly below.
    let pending_commit = super::source::pending_commit_message(runtime.stored());
    let mut repair_lookup_degraded = false;
    let mut repair_lookup: Option<RepairLookup> = None;
    for (workflow_key, run) in newest_by_workflow {
        let conclusion = value_string(&run["conclusion"]);
        if conclusion != "failure" && conclusion != "timed_out" {
            continue;
        }
        if !repair_lookup_degraded && let Some(message) = &pending_commit {
            repair_lookup_degraded = true;
            candidates.degraded.push(workspace_degraded(
                workspace,
                AttentionKind::CiRed.as_str(),
                "source_unavailable",
                format!("CI repair-task lookup unavailable: {message}"),
            ));
        }
        let run_id = value_string(&run["run_id"]);
        // `since` is the failing run's `updated_at`, the nearest
        // completion-time proxy the provider projection supplies. When that
        // is unusable it falls back to `created_at`, and `since_source`
        // reports the field actually used.
        let (since, since_source) = if let Some(time) = parse_time(&run["updated_at"]) {
            (time, "updated_at")
        } else if let Some(time) = parse_time(&run["created_at"]) {
            (time, "created_at")
        } else {
            continue;
        };
        let age = (now - since).num_seconds().max(0) as u64;
        let critical = age >= u64::from(super::ATTENTION_AGE_BUMP_HOURS[1]) * 3600;
        let severity = if critical {
            AttentionSeverity::Critical
        } else {
            AttentionSeverity::High
        };
        let workflow = workflow_label(&run);
        let repair = if run_id.is_empty() || pending_commit.is_some() {
            None
        } else {
            let lookup = repair_lookup
                .get_or_insert_with(|| build_repair_lookup(runtime.stored(), open_tasks, now));
            lookup.find(&run_id, &base_branch, &workflow).cloned()
        };
        let stranded = repair.as_ref().and_then(|repair| repair.stranded.clone());
        let (next, refs_task, task_meta) = if let Some(repair) = &repair {
            let task_id = &repair.id;
            let show = AttentionNext {
                summary: "Inspect the CI repair task".into(),
                tool: Some("orbit.task.show".into()),
                input: Some(json!({"id": task_id, "workspace": workspace.id})),
                command: format!(
                    "orbit --workspace '{}' task show {}",
                    workspace.id.replace('\'', "'\\''"),
                    task_id
                ),
                needs: Vec::new(),
                also: Vec::new(),
            };
            let next = match &stranded {
                Some(stranded) => AttentionNext {
                    summary: format!(
                        "Start a drain on a {} host to run the stranded repair task {task_id}, or escalate it",
                        stranded.required_os_label()
                    ),
                    tool: Some("orbit.workflow".into()),
                    input: Some(json!({
                        "action": "auto",
                        "mode": "start",
                        "for_seconds": 86_400,
                        "workspace": workspace.id,
                    })),
                    command: "orbit run auto --for 24h".into(),
                    needs: Vec::new(),
                    also: vec![show],
                },
                None => show,
            };
            (next, Some(task_id.clone()), Some(repair.meta.clone()))
        } else {
            (
                AttentionNext {
                    summary: "Inspect the failing run".into(),
                    tool: Some("github.run.view".into()),
                    input: Some(json!({"run": run_id})),
                    command: format!(
                        "orbit tool run github.run.view --input '{{\"run\":\"{run_id}\"}}'"
                    ),
                    needs: Vec::new(),
                    also: Vec::new(),
                },
                None,
                None,
            )
        };
        let mut refs = json!({"run_id": run_id});
        if let Some(task_id) = refs_task {
            refs["task_id"] = json!(task_id);
        }
        let title = value_string(&run["title"]);
        let reason = if title.is_empty() {
            format!("CI workflow {workflow} failed on {base_branch}")
        } else {
            title
        };
        let reason = match &stranded {
            Some(stranded) => format!(
                "{reason}; repair {} waits for {} and none is serving",
                stranded.task_id, stranded.waits_for
            ),
            None => reason,
        };
        let mut item = AttentionItem {
            id: cursor::attention_item_id(
                AttentionKind::CiRed,
                &host.machine_id,
                &workspace.id,
                &json!(workflow_key),
            ),
            kind: AttentionKind::CiRed,
            severity,
            workspace: workspace.clone(),
            host: host.clone(),
            refs,
            task: task_meta,
            since: Some(since),
            age_seconds: Some(age),
            expires_at: None,
            reason: attention_reason(&reason),
            detail: json!({
                "workflow": workflow,
                "conclusion": conclusion,
                "branch": base_branch,
                "reported_head_sha": value_string(&run["reported_head_sha"]),
                "base_head_sha": head_sha,
                "url": run["url"],
                "since_source": since_source,
                "since_is_proxy": true,
            }),
            next,
            fingerprint: String::new(),
        };
        let mut fingerprint_state =
            json!({"workflow": workflow, "run_id": run_id, "conclusion": conclusion});
        if let Some(stranded) = &stranded {
            // The task id, not its age: the item re-surfaces when a stranded
            // repair appears or changes, not on every read as the wait grows.
            item.detail["os_stranded_repair"] = stranded.detail();
            fingerprint_state["os_stranded_repair"] = json!(stranded.task_id);
        }
        item.fingerprint = cursor::attention_fingerprint(&item, fingerprint_state);
        candidates.items.push(item);
    }
    candidates
        .timings
        .insert("ci_red".into(), started.elapsed().as_micros());
}
