//! The GitHub CLI surface, without the tool registry wrapped around it.
//!
//! The `github.*` builtins are how an *agent* reads CI state: they build a
//! `gh` argv, project its JSON into stable field names, and bound and redact
//! anything log-shaped on the way back out. Engine-private deterministic
//! automation needs exactly the same argv, the same projections, and the same
//! bounding — but it runs on the host, outside any agent sandbox, and must not
//! route through `ToolRegistry`, tool authorization, or an activity allowlist.
//!
//! Rather than let a second copy of the GitHub CLI contract grow in
//! `orbit-engine`, this module re-exports the pieces. `orbit-tools` stays the
//! single owner of what a `gh` invocation looks like and of how its output is
//! made safe to carry; callers here own the policy question of when to run it.
//!
//! Every request builder returns an [`ExecRequest`](orbit_exec::ExecRequest) with `current_dir: None`.
//! Set it to the repository the query is about before executing — `gh`
//! otherwise resolves the repository from the caller's working directory.
//! Every request carries a cleared environment that its spawn binds to
//! [`crate::github_auth::gh_environment`].

pub use crate::builtin::github::auth::build_exec_request as auth_status_request;
pub use crate::builtin::github::auth::{AuthProbeFault, classify_probe_error};
pub use crate::builtin::github::check_replacement::{
    CheckRunEvidence, exact_head_check_history, reconcile_skipped_checks,
};
pub use crate::builtin::github::classic_protection::{
    classic_protection_absent, classic_protection_checks, configured_required_checks,
    ruleset_required_checks,
};
pub use crate::builtin::github::dependabot_alerts::{
    build_code_scanning_request as code_scanning_alerts_request,
    build_exec_request as dependabot_alerts_request,
    build_open_pull_requests_request as dependabot_pull_requests_request,
    build_secret_locations_request as secret_scanning_locations_request,
    build_secret_scanning_request as secret_scanning_alerts_request,
    project_alert as project_dependabot_alert, project_code_scanning_alert,
    project_pull_request as project_dependabot_pull_request, project_secret_location,
    project_secret_scanning_alert,
};
pub use crate::builtin::github::landing::{
    commit_pull_requests as commit_pull_requests_request,
    merge_pull_request_at_head as merge_pull_request_at_head_request,
    repository_merge_methods as repository_merge_methods_request,
    update_pull_request_branch as update_pull_request_branch_request,
};
pub use crate::builtin::github::logs::{
    LogReadBounds, LogScope, MAX_EVIDENCE_LINES, RunLogRead, RunLogRequests, SOURCE_JOB_API_LOG,
    SOURCE_RUN_LOG, log_selection_from_input, read_run_log, read_run_log_guarded,
};
pub use crate::builtin::github::pr::{
    build_closed_head_list_request as closed_pr_head_request,
    build_exec_request as pr_list_request, build_open_head_list_request as open_pr_head_request,
    project_pull_request,
};
pub use crate::builtin::github::repo::{
    build_exec_request as repo_view_request, project_repo_view,
};
pub use crate::builtin::github::run::annotations::{
    build_exec_request as job_annotations_request, concurrency_cancellation,
};
pub use crate::builtin::github::run::jobs::{
    build_exec_request as run_jobs_request, project_job_labels,
};
pub use crate::builtin::github::run::list::{
    MAX_LIMIT as RUN_LIST_MAX_LIMIT, build_exec_request as run_list_request, project_run,
};
pub use crate::builtin::github::run::view::{
    build_exec_request as run_view_request, project_run_view,
};
pub use crate::builtin::github::task_prs::{
    add_pull_request_label as add_pull_request_label_request,
    authenticated_login as authenticated_login_request,
    base_check_history as base_check_history_request,
    base_check_rollup as base_check_rollup_request,
    bound_branch_pull_request as bound_branch_pull_request_request,
    branch_classic_protection as branch_classic_protection_request,
    branch_protection_rules as branch_protection_rules_request,
    close_pull_request as close_pull_request_request,
    commit_workflow_runs_api as commit_workflow_runs_api_request,
    merged_pull_request_checks as merged_pull_request_checks_request,
    merged_pull_requests as merged_pull_requests_request,
    open_pull_requests as open_pull_requests_request,
    pull_request_blockers as pull_request_blockers_request,
    remove_pull_request_label as remove_pull_request_label_request,
    rerun_failed_jobs as rerun_failed_jobs_request, review_delivery as review_delivery_request,
    review_delivery_head_activity as review_delivery_head_activity_request,
    view_pull_request as view_pull_request_request,
};
/// A `gh` read's result check that keeps GitHub's authenticated rate limit
/// typed, so a caller's policy can wait for its reset.
pub use crate::builtin::github::throttle::check_read_result as check_gh_read_result;
pub use crate::builtin::github::{
    CheckoutEvidence, LogSelection, StreamedLog, StreamedLogCollector, parse_gh_json,
    strip_ansi_sequences,
};
pub use crate::gh_request::gh_exec_request;

#[cfg(feature = "test-support")]
pub use crate::builtin::github::logs::with_older_cli_log_retry_budget;
