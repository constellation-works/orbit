//! Provider and record sources: `ci_red` from the provider read behind
//! `github.run.list`, cached per workspace and bounded by the source timeout.

use chrono::{DateTime, Utc};
use orbit_common::governance::attention::cursor;
use orbit_types::tool::{
    AttentionItem, AttentionKind, AttentionNext, AttentionSeverity, AttentionTask,
    AttentionWorkspace, ToolSessionContext,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::read::{CI_BRANCH_RUN_LIMIT, HistorySummary, call_provider};
use crate::app::attention::source::{
    AttentionCandidates, AttentionSourceContext, SharedOpenTasks, attention_reason_parts,
    attention_task, pending_commit_message, workspace_degraded,
};
use crate::app::attention::stranded_repair::{StrandedRepair, stranded_repair};
use crate::app::attention::{ATTENTION_AGE_BUMP_HOURS, ATTENTION_CI_CACHE_SECONDS};
use crate::app::task;
use crate::runtime::Base;
use crate::runtime::Stored;
use crate::unit::host_label::fleet_label_hosts;

struct CachedRuns {
    fetched_at: Instant,
    fetched_at_utc: DateTime<Utc>,
    base_branch: String,
    head_sha: String,
    runs: Vec<Value>,
    #[cfg(feature = "test-support")]
    force_expired: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunFreshness {
    Live,
    Cached {
        fetched_at_utc: DateTime<Utc>,
        age_seconds: u64,
    },
    StaleCached {
        fetched_at_utc: DateTime<Utc>,
        age_seconds: u64,
        refresh_incomplete: bool,
    },
}

impl RunFreshness {
    fn apply(self, detail: &mut Value) {
        match self {
            Self::Live => {
                detail["freshness"] = json!("live");
            }
            Self::Cached {
                fetched_at_utc,
                age_seconds,
            } => {
                detail["freshness"] = json!("cached");
                detail["cached_at"] = json!(fetched_at_utc.to_rfc3339());
                detail["cache_age_seconds"] = json!(age_seconds);
            }
            Self::StaleCached {
                fetched_at_utc,
                age_seconds,
                refresh_incomplete,
            } => {
                detail["freshness"] = json!("stale_cached");
                detail["cached_at"] = json!(fetched_at_utc.to_rfc3339());
                detail["cache_age_seconds"] = json!(age_seconds);
                detail["refresh_incomplete"] = json!(refresh_incomplete);
            }
        }
    }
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

/// The base-branch runs one query decides `ci_red` from.
struct RunEvidence {
    runs: Vec<Value>,
    freshness: RunFreshness,
    /// Set only on a live provider read.
    history_summary: Option<HistorySummary>,
}

/// One query's repair-task association for red runs. It is unavailable while a
/// task commit is pending, because the history reads would settle it.
struct RepairAssociation<'a> {
    runtime: &'a Stored,
    open_tasks: &'a SharedOpenTasks,
    now: DateTime<Utc>,
    pending_commit: Option<String>,
    degradation_reported: bool,
    /// Built by the first red run that needs it.
    lookup: Option<RepairLookup>,
}

impl<'a> RepairAssociation<'a> {
    fn new(runtime: &'a Stored, open_tasks: &'a SharedOpenTasks, now: DateTime<Utc>) -> Self {
        Self {
            runtime,
            open_tasks,
            now,
            pending_commit: pending_commit_message(runtime),
            degradation_reported: false,
            lookup: None,
        }
    }

    /// Degrade, once per query, when the association is unavailable. The CI
    /// evidence itself is still safe to report.
    fn report_unavailable(
        &mut self,
        workspace: &AttentionWorkspace,
        candidates: &mut AttentionCandidates,
    ) {
        if !self.degradation_reported
            && let Some(message) = &self.pending_commit
        {
            self.degradation_reported = true;
            candidates.degraded.push(workspace_degraded(
                workspace,
                AttentionKind::CiRed.as_str(),
                "source_unavailable",
                format!("CI repair-task lookup unavailable: {message}"),
            ));
        }
    }

    fn find(&mut self, run_id: &str, branch: &str, workflow: &str) -> Option<RepairTask> {
        if run_id.is_empty() || self.pending_commit.is_some() {
            return None;
        }
        let lookup = self
            .lookup
            .get_or_insert_with(|| build_repair_lookup(self.runtime, self.open_tasks, self.now));
        lookup.find(run_id, branch, workflow).cloned()
    }
}

pub(in crate::app::attention) fn read_ci_attention(
    context: &AttentionSourceContext<'_>,
    session: &ToolSessionContext,
    candidates: &mut AttentionCandidates,
    open_tasks: &SharedOpenTasks,
    ci_cache_only: bool,
    provider_timeout: Duration,
) {
    let runtime = context.runtime;
    let workspace = context.workspace;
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
    let base_branch = runtime.base().workspace_base_branch().to_string();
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
    let Some(RunEvidence {
        runs,
        freshness,
        history_summary,
    }) = read_run_evidence(
        context,
        session,
        candidates,
        &base_branch,
        &head_sha,
        ci_cache_only,
        provider_timeout,
    )
    else {
        candidates
            .timings
            .insert("ci_red".into(), started.elapsed().as_micros());
        return;
    };
    let (newest_by_workflow, missing_history) =
        newest_red_candidates(&runs, &base_branch, &head_sha);
    let history_suffix = history_summary
        .as_ref()
        .filter(|summary| summary.attempted > 0 || summary.incomplete())
        .map(|summary| format!(" ({})", summary.diagnostic()))
        .unwrap_or_default();
    for (workflow_key, workflow) in missing_history {
        let mut entry = workspace_degraded(
            workspace,
            AttentionKind::CiRed.as_str(),
            "source_unavailable",
            format!(
                "CI workflow {workflow} is pending; its latest completed result may be outside the branch run listing{history_suffix}"
            ),
        );
        entry.subject = Some(workflow_key);
        candidates.degraded.push(entry);
    }
    let mut repairs = RepairAssociation::new(runtime.stored(), open_tasks, now);
    for (workflow_key, run) in newest_by_workflow {
        let conclusion = value_string(&run["conclusion"]);
        if conclusion != "failure" && conclusion != "timed_out" {
            continue;
        }
        repairs.report_unavailable(workspace, candidates);
        candidates.items.extend(ci_red_item(
            context,
            &base_branch,
            &head_sha,
            freshness,
            &workflow_key,
            &run,
            &mut repairs,
        ));
    }
    candidates
        .timings
        .insert("ci_red".into(), started.elapsed().as_micros());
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

/// The runs for `base_branch` at `head_sha`, from the per-workspace cache or
/// the provider. `None` stops the source: a cache-only read missed, or the
/// provider failed with no same-head evidence to fall back on.
fn read_run_evidence(
    context: &AttentionSourceContext<'_>,
    session: &ToolSessionContext,
    candidates: &mut AttentionCandidates,
    base_branch: &str,
    head_sha: &str,
    ci_cache_only: bool,
    provider_timeout: Duration,
) -> Option<RunEvidence> {
    let workspace = context.workspace;
    // Cache per workspace, keyed by the freshness inputs. A same-head entry
    // past its TTL is retained only so a failed live refresh can keep prior
    // current-head evidence visible with explicit stale freshness semantics;
    // it never substitutes for a different head or suppresses degradation.
    let cache_key = workspace.id.clone();
    let cache_ttl = Duration::from_secs(ATTENTION_CI_CACHE_SECONDS);
    let (fresh_cached, stale_same_head) = {
        let cache = ci_cache().lock().unwrap_or_else(|p| p.into_inner());
        match cache.get(&cache_key) {
            Some(entry) if entry.base_branch == base_branch && entry.head_sha == head_sha => {
                let elapsed = entry.fetched_at.elapsed();
                #[cfg(feature = "test-support")]
                let is_fresh = !entry.force_expired && elapsed < cache_ttl;
                #[cfg(not(feature = "test-support"))]
                let is_fresh = elapsed < cache_ttl;
                let age_seconds = if is_fresh {
                    elapsed.as_secs()
                } else {
                    #[cfg(feature = "test-support")]
                    let age = if entry.force_expired {
                        elapsed.as_secs().max(ATTENTION_CI_CACHE_SECONDS)
                    } else {
                        elapsed.as_secs()
                    };
                    #[cfg(not(feature = "test-support"))]
                    let age = elapsed.as_secs();
                    age
                };
                if is_fresh {
                    (
                        Some((
                            entry.runs.clone(),
                            RunFreshness::Cached {
                                fetched_at_utc: entry.fetched_at_utc,
                                age_seconds,
                            },
                        )),
                        None,
                    )
                } else if ci_cache_only {
                    (
                        Some((
                            entry.runs.clone(),
                            RunFreshness::StaleCached {
                                fetched_at_utc: entry.fetched_at_utc,
                                age_seconds,
                                refresh_incomplete: false,
                            },
                        )),
                        None,
                    )
                } else {
                    (
                        None,
                        Some((entry.runs.clone(), entry.fetched_at_utc, age_seconds)),
                    )
                }
            }
            _ => (None, None),
        }
    };
    match fresh_cached {
        Some((runs, freshness)) => Some(RunEvidence {
            runs,
            freshness,
            history_summary: None,
        }),
        None if ci_cache_only => None,
        None => match call_provider(
            &cache_key,
            context.runtime,
            session,
            base_branch,
            head_sha,
            provider_timeout,
        ) {
            Ok(outcome) => {
                // Only cache complete history passes so a history failure or
                // timeout recovers on the next healthy read instead of
                // sticking for the full cache TTL.
                if !outcome.history.incomplete()
                    && let Ok(mut cache) = ci_cache().lock()
                {
                    cache.insert(
                        cache_key,
                        CachedRuns {
                            fetched_at: Instant::now(),
                            fetched_at_utc: context.now,
                            base_branch: base_branch.to_string(),
                            head_sha: head_sha.to_string(),
                            runs: outcome.runs.clone(),
                            #[cfg(feature = "test-support")]
                            force_expired: false,
                        },
                    );
                }
                Some(RunEvidence {
                    runs: outcome.runs,
                    freshness: RunFreshness::Live,
                    history_summary: Some(outcome.history),
                })
            }
            Err(message) => {
                if let Some((stale_runs, fetched_at_utc, age_seconds)) = stale_same_head {
                    candidates.degraded.push(workspace_degraded(
                        workspace,
                        AttentionKind::CiRed.as_str(),
                        "source_unavailable",
                        format!(
                            "{message}; preserved stale cached evidence for current head (cache_age_seconds={age_seconds})"
                        ),
                    ));
                    Some(RunEvidence {
                        runs: stale_runs,
                        freshness: RunFreshness::StaleCached {
                            fetched_at_utc,
                            age_seconds,
                            refresh_incomplete: true,
                        },
                        history_summary: None,
                    })
                } else {
                    candidates.degraded.push(workspace_degraded(
                        workspace,
                        AttentionKind::CiRed.as_str(),
                        "source_unavailable",
                        message,
                    ));
                    None
                }
            }
        },
    }
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn expire_ci_cache_for_test(workspace_id: &str) {
    let mut cache = ci_cache().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(entry) = cache.get_mut(workspace_id) {
        entry.force_expired = true;
    }
}

fn ci_cache() -> &'static Mutex<HashMap<String, CachedRuns>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedRuns>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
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
pub(super) fn newest_red_candidates(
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

/// The `ci_red` item for one red run, or `None` when the run has no usable
/// time.
fn ci_red_item(
    context: &AttentionSourceContext<'_>,
    base_branch: &str,
    head_sha: &str,
    freshness: RunFreshness,
    workflow_key: &str,
    run: &Value,
    repairs: &mut RepairAssociation<'_>,
) -> Option<AttentionItem> {
    let workspace = context.workspace;
    let host = context.host;
    let conclusion = value_string(&run["conclusion"]);
    let run_id = value_string(&run["run_id"]);
    // `since` is the failing run's `updated_at`, the nearest
    // completion-time proxy the provider projection supplies. When that
    // is unusable it falls back to `created_at`, and `since_source`
    // reports the field actually used.
    let (since, since_source) = if let Some(time) = parse_time(&run["updated_at"]) {
        (time, "updated_at")
    } else {
        (parse_time(&run["created_at"])?, "created_at")
    };
    let age = (context.now - since).num_seconds().max(0) as u64;
    let critical = age >= u64::from(ATTENTION_AGE_BUMP_HOURS[1]) * 3600;
    let severity = if critical {
        AttentionSeverity::Critical
    } else {
        AttentionSeverity::High
    };
    let workflow = workflow_label(run);
    let repair = repairs.find(&run_id, base_branch, &workflow);
    let stranded = repair.as_ref().and_then(|repair| repair.stranded.clone());
    let next = ci_red_next_step(&workspace.id, &run_id, repair.as_ref());
    let mut refs = json!({"run_id": run_id});
    if let Some(repair) = &repair {
        refs["task_id"] = json!(repair.id);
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
    let (reason, reason_full) = attention_reason_parts(&reason);
    let mut item = AttentionItem {
        id: cursor::attention_item_id(
            AttentionKind::CiRed,
            &host.machine_id,
            &workspace.id,
            &json!(workflow_key),
        ),
        kind: AttentionKind::CiRed,
        awaits: Default::default(),
        severity,
        workspace: workspace.clone(),
        host: host.clone(),
        refs,
        task: repair.map(|repair| repair.meta),
        since: Some(since),
        age_seconds: Some(age),
        expires_at: None,
        reason,
        reason_full,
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
        cause: None,
        answers: Vec::new(),
        fingerprint: String::new(),
    };
    freshness.apply(&mut item.detail);
    let mut fingerprint_state =
        json!({"workflow": workflow, "run_id": run_id, "conclusion": conclusion});
    if let Some(stranded) = &stranded {
        // The task id, not its age: the item re-surfaces when a stranded
        // repair appears or changes, not on every read as the wait grows.
        item.detail["os_stranded_repair"] = stranded.detail();
        fingerprint_state["os_stranded_repair"] = json!(stranded.task_id);
    }
    item.fingerprint = cursor::attention_fingerprint(&item, fingerprint_state);
    Some(item)
}

/// What to do about a red run: start a drain for a stranded repair, else
/// inspect the open repair task, else inspect the run.
fn ci_red_next_step(
    workspace_id: &str,
    run_id: &str,
    repair: Option<&RepairTask>,
) -> AttentionNext {
    let Some(repair) = repair else {
        return AttentionNext {
            summary: "Inspect the failing run".into(),
            tool: Some("github.run.view".into()),
            input: Some(json!({"run": run_id})),
            command: format!("orbit tool run github.run.view --input '{{\"run\":\"{run_id}\"}}'"),
            needs: Vec::new(),
            also: Vec::new(),
        };
    };
    let task_id = &repair.id;
    let show = AttentionNext {
        summary: "Inspect the CI repair task".into(),
        tool: Some("orbit.task.show".into()),
        input: Some(json!({"id": task_id, "workspace": workspace_id})),
        command: format!(
            "orbit --workspace '{}' task show {}",
            workspace_id.replace('\'', "'\\''"),
            task_id
        ),
        needs: Vec::new(),
        also: Vec::new(),
    };
    match &repair.stranded {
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
                "workspace": workspace_id,
            })),
            command: "orbit run auto --for 24h".into(),
            needs: Vec::new(),
            also: vec![show],
        },
        None => show,
    }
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

pub(super) fn value_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

pub(super) fn parse_time(value: &Value) -> Option<DateTime<Utc>> {
    value
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|time| time.with_timezone(&Utc))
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
