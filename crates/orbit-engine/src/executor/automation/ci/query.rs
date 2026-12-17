//! The GitHub/git reads the CI stages make, behind one seam.
//!
//! Every call here runs on the host, unsandboxed, with whatever credentials
//! the host already has — the same boundary as `automation::vcs::operations`,
//! and for the same reason: these labels are engine-private, are never
//! advertised to agents, and do not pass through tool authorization or an
//! activity allowlist. Nothing in this module is reachable from an activity's
//! tool surface, and nothing it returns carries a credential outward.
//!
//! The argv, the JSON projections, and the log bounding all come from
//! `orbit_tools::github_cli`, so the shape of a `gh` call has exactly one
//! owner in the workspace.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_tools::{github_cli, github_quota};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::executor::automation::github_host::{
    AuthStatus, auth_status, clear_gh_environment, run_gh,
};

/// Which slice of a run's log to read, and the read itself, are owned by
/// `orbit_tools::github_cli` so the stages and the `github.*` tools cannot
/// drift apart on scope, bounding, or fallback.
pub(super) use github_cli::LogScope;

/// One run log, with a bounded human excerpt and separately bounded checkout
/// evidence extracted while the source stream is drained.
/// Deliberately not `Default`: a `RunLog` whose `source` is unset would carry
/// no answer to "where did these bytes come from", which is exactly the
/// question this type now exists to settle.
#[derive(Debug, Clone)]
pub(super) struct RunLog {
    /// Which query produced `text`: the run-scoped log, or one job's own log
    /// after the run-scoped read came back empty.
    pub(super) source: String,
    /// Identity of the job whose log was read, when the fallback supplied it.
    /// Primary reads are bound by the explicit job_id query argument.
    pub(super) source_jobs: Vec<Value>,
    /// Why the fallback recovered nothing. Present only when the read ends
    /// with no text at all, so the run's evidence gap can name its own cause.
    pub(super) fallback_error: Option<String>,
    /// The provider rate-limited the read behind `fallback_error`.
    pub(super) read_throttle: Option<orbit_common::ProviderReadThrottle>,
    pub(super) text: String,
    pub(super) diagnostic: Option<String>,
    pub(super) failure_regions: Option<Value>,
    pub(super) source_complete: bool,
    pub(super) truncated: bool,
    pub(super) total_bytes: usize,
    pub(super) returned_bytes: usize,
    pub(super) checkout_commits: Vec<String>,
    pub(super) checkout_evidence: Vec<String>,
    pub(super) checkout_evidence_complete: bool,
    pub(super) checkout_evidence_scanned_bytes: usize,
    pub(super) checkout_evidence_source_truncated: bool,
    pub(super) checkout_evidence_display_truncated: bool,
}

/// The heads visible on `origin` for one CI sweep.
///
/// Production callers populate `heads` with one repository-wide
/// `ls-remote --heads` result. The per-branch and whole-query error fields let
/// scripted tests retain the old distinction between an absent ref and a
/// transient probe failure while all production lookups remain local.
#[derive(Debug, Default)]
pub(super) struct RemoteBranchHeads {
    heads: BTreeMap<String, String>,
    branch_errors: BTreeMap<String, String>,
    query_error: Option<String>,
}

impl RemoteBranchHeads {
    fn from_heads(heads: BTreeMap<String, String>) -> Self {
        Self {
            heads,
            ..Self::default()
        }
    }

    pub(super) fn from_query_error(message: String) -> Self {
        Self {
            query_error: Some(message),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn from_scripted(
        heads: BTreeMap<String, String>,
        branch_errors: BTreeMap<String, String>,
    ) -> Self {
        Self {
            heads,
            branch_errors,
            query_error: None,
        }
    }

    pub(super) fn head(&self, branch: &str) -> Result<Option<String>, OrbitError> {
        if let Some(message) = self.branch_errors.get(branch) {
            return Err(OrbitError::Execution(message.clone()));
        }
        if let Some(message) = &self.query_error {
            return Err(OrbitError::Execution(message.clone()));
        }
        Ok(self.heads.get(branch).cloned())
    }
}

/// The reads the CI stages are allowed to make.
///
/// A trait rather than free functions so the stages can be exercised against
/// scripted GitHub state; the production implementation is the only one that
/// spawns a process.
pub(super) trait CiQueries {
    fn auth_status(&self) -> AuthStatus;
    /// `{"name", "full_name", "default_branch"}` — the release branch as
    /// GitHub itself reports it, never inferred from a naming convention.
    fn repo_view(&self) -> Result<Value, OrbitError>;
    fn open_pull_requests(&self, limit: u64) -> Result<Vec<Value>, OrbitError>;
    /// A bounded page of closed pull requests, merged ones included.
    fn closed_pull_requests(&self, limit: u64) -> Result<Vec<Value>, OrbitError>;
    /// Closed pull requests with this head branch, merged ones included.
    fn closed_pull_requests_for_branch(&self, branch: &str) -> Result<Vec<Value>, OrbitError>;
    /// Open pull requests with this head branch.
    fn open_pull_requests_for_branch(&self, branch: &str) -> Result<Vec<Value>, OrbitError>;
    /// Recent runs across the whole repository, without a branch filter.
    fn repository_runs(&self, limit: u64) -> Result<Vec<Value>, OrbitError>;
    fn run_view(&self, run_id: &str) -> Result<Value, OrbitError>;
    /// A run and its job statuses, without auxiliary runner-label requests.
    fn run_job_statuses(&self, run_id: &str) -> Result<Value, OrbitError> {
        self.run_view(run_id)
    }
    /// `cached_view` is the already-verified, projected payload a caller
    /// obtained from [`Self::run_view`] for this exact run, if any. Passing
    /// it lets the per-job log fallback skip re-querying `gh run view` for
    /// metadata the caller already has.
    fn run_logs(
        &self,
        run_id: &str,
        job_id: u64,
        scope: LogScope,
        max_bytes: usize,
        cached_view: Option<&Value>,
    ) -> Result<RunLog, OrbitError>;
    /// The annotation GitHub left on one job when a workflow concurrency
    /// group cancelled it, if any.
    fn job_concurrency_cancellation(&self, job_id: u64) -> Result<Option<String>, OrbitError>;
    /// Read all current heads from `origin` once for this sweep.
    fn remote_branch_heads(&self) -> Result<RemoteBranchHeads, OrbitError>;
    /// Whether commit `ancestor` is reachable from commit `descendant`. An
    /// error means ancestry could not be established either way.
    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, OrbitError>;
}

/// One sweep's reads of run views. Investigation fetches a failing run's view,
/// and the base-job observation then reads the same run; serving that second
/// read from the first keeps GitHub from being asked twice for one run.
pub(super) struct RunViewMemo<'a, Q: ?Sized> {
    inner: &'a Q,
    views: RefCell<BTreeMap<String, Value>>,
}

impl<'a, Q: ?Sized> RunViewMemo<'a, Q> {
    pub(super) fn new(inner: &'a Q) -> Self {
        Self {
            inner,
            views: RefCell::new(BTreeMap::new()),
        }
    }

    fn cached(&self, run_id: &str) -> Option<Value> {
        self.views.borrow().get(run_id).cloned()
    }
}

impl<Q: CiQueries + ?Sized> CiQueries for RunViewMemo<'_, Q> {
    fn auth_status(&self) -> AuthStatus {
        self.inner.auth_status()
    }

    fn repo_view(&self) -> Result<Value, OrbitError> {
        self.inner.repo_view()
    }

    fn open_pull_requests(&self, limit: u64) -> Result<Vec<Value>, OrbitError> {
        self.inner.open_pull_requests(limit)
    }

    fn closed_pull_requests(&self, limit: u64) -> Result<Vec<Value>, OrbitError> {
        self.inner.closed_pull_requests(limit)
    }

    fn closed_pull_requests_for_branch(&self, branch: &str) -> Result<Vec<Value>, OrbitError> {
        self.inner.closed_pull_requests_for_branch(branch)
    }

    fn open_pull_requests_for_branch(&self, branch: &str) -> Result<Vec<Value>, OrbitError> {
        self.inner.open_pull_requests_for_branch(branch)
    }

    fn repository_runs(&self, limit: u64) -> Result<Vec<Value>, OrbitError> {
        self.inner.repository_runs(limit)
    }

    fn run_view(&self, run_id: &str) -> Result<Value, OrbitError> {
        if let Some(view) = self.cached(run_id) {
            return Ok(view);
        }
        let view = self.inner.run_view(run_id)?;
        self.views
            .borrow_mut()
            .insert(run_id.to_string(), view.clone());
        Ok(view)
    }

    fn run_job_statuses(&self, run_id: &str) -> Result<Value, OrbitError> {
        match self.cached(run_id) {
            Some(view) => Ok(view),
            None => self.inner.run_job_statuses(run_id),
        }
    }

    fn run_logs(
        &self,
        run_id: &str,
        job_id: u64,
        scope: LogScope,
        max_bytes: usize,
        cached_view: Option<&Value>,
    ) -> Result<RunLog, OrbitError> {
        self.inner
            .run_logs(run_id, job_id, scope, max_bytes, cached_view)
    }

    fn job_concurrency_cancellation(&self, job_id: u64) -> Result<Option<String>, OrbitError> {
        self.inner.job_concurrency_cancellation(job_id)
    }

    fn remote_branch_heads(&self) -> Result<RemoteBranchHeads, OrbitError> {
        self.inner.remote_branch_heads()
    }

    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, OrbitError> {
        self.inner.is_ancestor(ancestor, descendant)
    }
}

/// The production implementation: `gh` and `git`, run on the host.
pub(super) struct HostCiQueries {
    process_env: crate::context::DeliverySettings,
    repo_root: PathBuf,
}

impl HostCiQueries {
    pub(super) fn new(process_env: crate::context::DeliverySettings, repo_root: &Path) -> Self {
        Self {
            process_env,
            repo_root: repo_root.to_path_buf(),
        }
    }
}

impl HostCiQueries {
    fn pull_requests(&self, state: &str, limit: u64) -> Result<Vec<Value>, OrbitError> {
        let request = github_cli::pr_list_request(&json!({"state": state, "limit": limit}))?;
        let stdout = run_gh(&self.process_env, &self.repo_root, request, "gh pr list")?;
        let parsed = github_cli::parse_gh_json(&stdout, "gh pr list")?;
        Ok(parsed
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .map(github_cli::project_pull_request)
                    .collect()
            })
            .unwrap_or_default())
    }

    fn pull_requests_for_branch(
        &self,
        branch: &str,
        state: &str,
    ) -> Result<Vec<Value>, OrbitError> {
        let input = json!({"head": branch, "limit": 100});
        let request = match state {
            "closed" => github_cli::closed_pr_head_request(&input)?,
            "open" => github_cli::open_pr_head_request(&input)?,
            _ => {
                return Err(OrbitError::InvalidInput(
                    "unsupported pull request state for head query".to_string(),
                ));
            }
        };
        let label = format!("gh pr list {state} head");
        let stdout = run_gh(&self.process_env, &self.repo_root, request, &label)?;
        let parsed = github_cli::parse_gh_json(&stdout, &label)?;
        Ok(parsed
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .map(github_cli::project_pull_request)
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Attach each failed job's runner labels from the jobs API, the evidence
    /// a filed repair's `os:` tag comes from. Best effort: the labels only
    /// route the repair, so a failed read is recorded on the view and the
    /// failure is still filed, untagged.
    fn with_runner_labels(&self, mut view: Value, run_id: &str) -> Value {
        let labels = github_cli::run_jobs_request(&json!({"run": run_id}))
            .and_then(|request| {
                run_gh(
                    &self.process_env,
                    &self.repo_root,
                    request,
                    "gh api run jobs",
                )
            })
            .and_then(|stdout| github_cli::parse_gh_json(&stdout, "gh api run jobs"))
            .map(|listing| github_cli::project_job_labels(&listing));
        let labels = match labels {
            Ok(labels) => labels,
            Err(error) => {
                view["runner_labels_error"] = json!(redact_all(&error.to_string()));
                return view;
            }
        };
        for jobs in ["jobs", "failed_jobs"] {
            for job in view[jobs].as_array_mut().into_iter().flatten() {
                if let Some(job_labels) = job["job_id"].as_u64().and_then(|id| labels.get(&id)) {
                    job["runner_labels"] = json!(job_labels);
                }
            }
        }
        view
    }
}

impl CiQueries for HostCiQueries {
    fn auth_status(&self) -> AuthStatus {
        auth_status(&self.process_env, &self.repo_root, "")
    }

    fn repo_view(&self) -> Result<Value, OrbitError> {
        let stdout = run_gh(
            &self.process_env,
            &self.repo_root,
            github_cli::repo_view_request(&json!({}))?,
            "gh repo view",
        )?;
        Ok(github_cli::project_repo_view(&github_cli::parse_gh_json(
            &stdout,
            "gh repo view",
        )?))
    }

    fn open_pull_requests(&self, limit: u64) -> Result<Vec<Value>, OrbitError> {
        self.pull_requests("open", limit)
    }

    fn closed_pull_requests(&self, limit: u64) -> Result<Vec<Value>, OrbitError> {
        self.pull_requests("closed", limit)
    }

    fn closed_pull_requests_for_branch(&self, branch: &str) -> Result<Vec<Value>, OrbitError> {
        self.pull_requests_for_branch(branch, "closed")
    }

    fn open_pull_requests_for_branch(&self, branch: &str) -> Result<Vec<Value>, OrbitError> {
        self.pull_requests_for_branch(branch, "open")
    }

    fn repository_runs(&self, limit: u64) -> Result<Vec<Value>, OrbitError> {
        let request = github_cli::run_list_request(&json!({"limit": limit}))?;
        let stdout = run_gh(&self.process_env, &self.repo_root, request, "gh run list")?;
        let parsed = github_cli::parse_gh_json(&stdout, "gh run list")?;
        Ok(parsed
            .as_array()
            .map(|entries| entries.iter().map(github_cli::project_run).collect())
            .unwrap_or_default())
    }

    fn run_view(&self, run_id: &str) -> Result<Value, OrbitError> {
        self.run_job_statuses(run_id)
            .map(|view| self.with_runner_labels(view, run_id))
    }

    fn run_job_statuses(&self, run_id: &str) -> Result<Value, OrbitError> {
        let request = github_cli::run_view_request(&json!({"run": run_id}))?;
        let stdout = run_gh(&self.process_env, &self.repo_root, request, "gh run view")?;
        let view =
            github_cli::project_run_view(&github_cli::parse_gh_json(&stdout, "gh run view")?);
        if view
            .get("run_id")
            .and_then(Value::as_u64)
            .map(|id| id.to_string())
            .as_deref()
            != Some(run_id)
        {
            return Err(OrbitError::Execution(
                "gh run view returned a different or missing run identity".to_string(),
            ));
        }
        Ok(view)
    }

    fn run_logs(
        &self,
        run_id: &str,
        job_id: u64,
        scope: LogScope,
        max_bytes: usize,
        cached_view: Option<&Value>,
    ) -> Result<RunLog, OrbitError> {
        let requests = github_cli::RunLogRequests::from_input(
            &json!({"run": run_id, "job": job_id, "scope": scope.as_str()}),
        )?
        .in_directory(&self.repo_root.to_string_lossy());
        let read = github_cli::read_run_log_guarded(
            self.process_env.command_inputs(),
            &requests,
            github_cli::LogReadBounds::new(max_bytes),
            cached_view,
            &|request| {
                clear_gh_environment(
                    &self.process_env,
                    request,
                    github_quota::GithubCaller::Background,
                )
            },
        )?;

        Ok(RunLog {
            source: read.source.to_string(),
            source_jobs: read.source_jobs,
            fallback_error: read.fallback_error,
            read_throttle: read.fallback_throttle,
            text: read.log.text,
            diagnostic: read.log.diagnostic,
            failure_regions: read.log.failure_regions,
            source_complete: read.log.source_complete,
            truncated: read.log.truncated,
            total_bytes: read.log.total_bytes,
            returned_bytes: read.log.returned_bytes,
            checkout_commits: read.log.checkout_evidence.commits,
            checkout_evidence: read.log.checkout_evidence.lines,
            checkout_evidence_complete: read.log.checkout_evidence.complete,
            checkout_evidence_scanned_bytes: read.log.checkout_evidence.scanned_bytes,
            checkout_evidence_source_truncated: read.log.checkout_evidence.source_truncated,
            checkout_evidence_display_truncated: read.log.checkout_evidence.display_truncated,
        })
    }

    fn job_concurrency_cancellation(&self, job_id: u64) -> Result<Option<String>, OrbitError> {
        let request = github_cli::job_annotations_request(&json!({"job": job_id.to_string()}))?;
        let stdout = run_gh(
            &self.process_env,
            &self.repo_root,
            request,
            "gh api check-run annotations",
        )?;
        let listing = github_cli::parse_gh_json(&stdout, "gh api check-run annotations")?;
        Ok(github_cli::concurrency_cancellation(&listing).map(|message| redact_all(&message)))
    }

    fn remote_branch_heads(&self) -> Result<RemoteBranchHeads, OrbitError> {
        let output = crate::executor::automation::vcs::git::git_output(
            &self.process_env,
            &self.repo_root,
            &["ls-remote", "--heads", "origin"],
        )?;
        Ok(RemoteBranchHeads::from_heads(parse_remote_branch_heads(
            &output,
        )))
    }

    /// Answered from the host checkout. A run commit this checkout has not
    /// fetched yet is fetched by object id first; that writes no ref.
    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, OrbitError> {
        use crate::executor::automation::vcs::git::{git_command_success, git_success};

        for sha in [ancestor, descendant] {
            if sha.len() != 40 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(OrbitError::InvalidInput(format!(
                    "run commit '{sha}' is not a full commit id"
                )));
            }
        }
        let mut missing = Vec::new();
        for sha in [ancestor, descendant] {
            let object = format!("{sha}^{{commit}}");
            if !git_command_success(
                &self.process_env,
                &self.repo_root,
                &["cat-file", "-e", &object],
            )? {
                missing.push(sha);
            }
        }
        if !missing.is_empty() {
            let mut args = vec!["fetch", "--no-tags", "--quiet", "origin"];
            args.extend(missing);
            git_success(&self.process_env, &self.repo_root, &args)?;
        }
        crate::executor::automation::vcs::git::is_ancestor(
            &self.process_env,
            &self.repo_root,
            ancestor,
            descendant,
        )
    }
}

// pub(super) widened for sibling-layout tests in ci/tests/query.rs
fn parse_remote_branch_heads(output: &str) -> BTreeMap<String, String> {
    output
        .lines()
        .filter_map(|line| {
            let (sha, reference) = line.split_once('\t')?;
            let branch = reference.strip_prefix("refs/heads/")?;
            let sha = sha.trim();
            if sha.is_empty() || branch.is_empty() {
                return None;
            }
            Some((branch.to_string(), sha.to_string()))
        })
        .collect()
}

/// Bound and redact one test fixture log, scanning it before truncation.
/// Production log collection uses [`github_cli::StreamedLogCollector`] so it
/// does not retain an unbounded `gh` stdout value.
#[cfg(test)]
pub(super) fn bounded_run_log(raw: &str, max_bytes: usize) -> RunLog {
    let mut collector =
        github_cli::StreamedLogCollector::new(max_bytes, github_cli::MAX_EVIDENCE_LINES);
    collector.push(raw.as_bytes());
    let bounded = collector.finish();
    let evidence = bounded.checkout_evidence;
    RunLog {
        source: github_cli::SOURCE_RUN_LOG.to_string(),
        source_jobs: Vec::new(),
        fallback_error: None,
        read_throttle: None,
        text: bounded.text,
        diagnostic: bounded.diagnostic,
        failure_regions: bounded.failure_regions,
        source_complete: bounded.source_complete,
        truncated: bounded.truncated,
        total_bytes: bounded.total_bytes,
        returned_bytes: bounded.returned_bytes,
        checkout_commits: evidence.commits,
        checkout_evidence: evidence.lines,
        checkout_evidence_complete: evidence.complete,
        checkout_evidence_scanned_bytes: evidence.scanned_bytes,
        checkout_evidence_source_truncated: evidence.source_truncated,
        checkout_evidence_display_truncated: evidence.display_truncated,
    }
}
