use orbit_common::OrbitError;
use orbit_common::protocol::tool_input;
use serde_json::{Value, json};

use crate::Tool;
use crate::builtin::github;
use crate::builtin::github::log_cache::LogCache;
use crate::builtin::github::logs::{LogReadBounds, RunLogRequests, read_run_log_guarded};
use crate::builtin::github::tool_param;

/// Default excerpt size. Small enough that a routine failed-step read costs an
/// executing agent a few thousand tokens rather than its whole context.
const DEFAULT_MAX_BYTES: u64 = 16_384;

/// Hard ceiling on one call's excerpt, regardless of what the caller asked for.
/// A single unbounded runner log can run to tens of megabytes; that is more
/// than any agent context can hold, so the tool refuses to return it.
const MAX_MAX_BYTES: u64 = 262_144;

pub struct GithubRunLogsTool;

impl GithubRunLogsTool {
    /// The `gh` requests this tool reads for `input` under `ctx`. Fallback
    /// job-log reads derive from these, so they share the same checkout.
    pub(crate) fn requests(
        &self,
        ctx: &crate::ToolContext,
        input: &Value,
    ) -> Result<RunLogRequests, OrbitError> {
        let schema = self.schema();
        let fields = schema
            .parameters
            .iter()
            .map(|param| param.name.as_str())
            .collect::<Vec<_>>();
        tool_input::reject_unknown_tool_fields(input, &fields)?;
        let requests =
            RunLogRequests::from_input(input)?.with_log_cache(LogCache::in_data_root(&ctx.env));
        Ok(match github::tool_workspace_dir(ctx) {
            Some(dir) => requests.in_directory(&dir),
            None => requests,
        })
    }
}

impl Tool for GithubRunLogsTool {
    fn schema(&self) -> orbit_types::tool::ToolSchema {
        github::gh_schema(
            "github.run.logs",
            "Read a bounded excerpt of one GitHub Actions run's logs — failed steps by default, or the full log; latest attempt or `attempt` — plus runner checkout evidence. Source limits, step mapping and job-log recovery: the orbit skill's tool-surface-registry.md reference, section `GitHub run logs`.",
            vec![
                tool_param(
                    "run",
                    "Numeric workflow-run ID; pass the `run_id` returned by `github.run.list` or `github.run.view` as `run`",
                    "string",
                    true,
                ),
                tool_param(
                    "job",
                    "Numeric job ID to narrow the log to one job; pass the `job_id` returned by `github.run.view` as `job`",
                    "string",
                    false,
                ),
                tool_param(
                    "attempt",
                    "Run attempt to read, a positive integer; omit for the latest attempt. With `job`, the job must belong to that attempt",
                    "integer",
                    false,
                ),
                tool_param(
                    "scope",
                    "\"failed\" (default) for failed-step logs, or \"all\" for the full run log — use \"all\" to evidence the checked-out commit, since the checkout step usually succeeds",
                    "string",
                    false,
                ),
                tool_param(
                    "max_bytes",
                    "Maximum head/tail excerpt bytes (default 16384, capped at 262144), plus omission markers and up to 64 KiB of nextest failure blocks (16 KiB per block, at most 128 blocks). failure_regions includes original byte ranges; selection_complete is false if the scan or block-count limit is reached. The separate complete diagnostic_unit is capped at 262144 bytes.",
                    "integer",
                    false,
                ),
                tool_param(
                    "repo",
                    "Repository in owner/name format (uses current directory if omitted)",
                    "string",
                    false,
                ),
                tool_param(
                    "step",
                    "Exact workflow step name to return only that step's log section (usually with job); fails if absent. A workflow `name:` differing from the raw-log `Run <command>` cannot be mapped: omit `step` and pass `job` with `scope` or a byte/line window.",
                    "string",
                    false,
                ),
                tool_param(
                    "byte_start",
                    "Start of a byte window (0-based, inclusive); with byte_end returns exactly those bytes, bounded by max_bytes",
                    "integer",
                    false,
                ),
                tool_param(
                    "byte_end",
                    "End of a byte window (0-based, exclusive); must be greater than byte_start",
                    "integer",
                    false,
                ),
                tool_param(
                    "line_start",
                    "Start of a line window (1-based, inclusive); with line_end returns exactly those lines, bounded by max_bytes",
                    "integer",
                    false,
                ),
                tool_param(
                    "line_end",
                    "End of a line window (1-based, exclusive); must be greater than line_start",
                    "integer",
                    false,
                ),
            ],
        )
    }

    /// Reads GitHub. Its one write is a masked, atomically published copy of a
    /// completed log under the data root, which only this tool reads
    /// (`log_cache.rs`): an interrupted call leaves no change to reconcile.
    fn execution_kind(&self) -> crate::ToolExecutionKind {
        crate::ToolExecutionKind::ReadOnly
    }

    fn execute(&self, ctx: &crate::ToolContext, input: Value) -> Result<Value, OrbitError> {
        let requests = self.requests(ctx, &input)?;
        let max_bytes =
            github::bounded_limit(&input, "max_bytes", DEFAULT_MAX_BYTES, MAX_MAX_BYTES)? as usize;
        let scope = requests.scope;
        let admission = github::quota_admission(ctx);
        let read = match read_run_log_guarded(
            &ctx.env,
            &requests,
            LogReadBounds::new(max_bytes),
            None,
            &admission,
        ) {
            Ok(read) => read,
            Err(error) => {
                // Only an untyped execution failure can be the missing-remote
                // refusal. A typed throttle (`PrivateVcs`), timeout or invalid
                // input already names its own cause; rewriting it from text
                // that happens to mention the refusal would drop that class.
                if let OrbitError::Execution(diagnostic) = &error
                    && let Some(repo_error) =
                        github::base_repo_refusal_error(ctx, &input, diagnostic)
                {
                    return Err(repo_error);
                }
                return Err(error);
            }
        };
        if let Some(refusal) = read.throttle_refusal() {
            return Err(refusal);
        }
        let log = read.log;
        let selection = log
            .selection
            .as_ref()
            .map(|selection| selection.describe(log.selected_bytes, log.selected_lines));
        let evidence = log.checkout_evidence;

        let mut output = json!({
            "run_id": input.get("run"),
            "scope": scope.as_str(),
            "log": log.text,
            "diagnostic_unit": log.diagnostic,
            "failure_regions": log.failure_regions,
            "source_complete": log.source_complete,
            "truncated": log.truncated,
            "returned_bytes": log.returned_bytes,
            "total_bytes": log.total_bytes,
            // Which query the excerpt above came from, and — when the
            // run-scoped read hit its empty, readiness or invalid-zip blind
            // spot — the job whose own log stood in for it, so a reader is
            // never left guessing what these bytes describe.
            "source": read.source,
            "source_jobs": read.source_jobs,
            "fallback_error": read.fallback_error,
            // Distinct from any run's `reported_head_sha`: this is what the
            // runner checked out, read from the runner's own output.
            "checkout_commits": evidence.commits,
            "checkout_evidence": evidence.lines,
            "checkout_evidence_complete": evidence.complete,
            "checkout_evidence_scanned_bytes": evidence.scanned_bytes,
            "checkout_evidence_source_truncated": evidence.source_truncated,
        });
        if let Some(selection) = selection {
            output["selection"] = selection;
        }
        Ok(output)
    }
}
