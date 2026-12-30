//! Config value resolvers, split by what they admit: generic primitives, path
//! filters, host/runtime settings and workflow/drain/resident settings.

mod path;
mod primitive;
mod runtime;
mod workflow;

pub(in crate::registry::settings) use path::{
    resolve_generated_paths, resolve_light_delivery_paths, resolve_non_code_paths,
    resolve_non_reviewable_paths, resolve_reclaim, resolve_test_paths,
    resolve_unlocked_context_paths, resolve_unlocked_path_validation_commands,
};
pub(crate) use primitive::resolve_bounded_range;
pub(in crate::registry::settings) use primitive::{
    normalize_logins, resolve_at, resolve_choice, resolve_label, resolve_material_fields,
    resolve_name_list, resolve_non_empty, resolve_optional_choice, resolve_optional_non_empty,
    resolve_required_fields, resolve_step_name_patterns,
};
pub(crate) use runtime::DEFAULT_FINAL_RECOVERY_CREWS;
pub(in crate::registry::settings) use runtime::{
    DEFAULT_RETENTION_DAYS, DEFAULT_WORKER_MEMORY_HIGH, DEFAULT_WORKER_MEMORY_MAX,
    default_pass_list, normalize_login_auth, normalize_pass_list, resolve_branch_template,
    resolve_build_output_env, resolve_commit_email, resolve_commit_subject_template,
    resolve_default_crew, resolve_machine_id, resolve_machine_labels, resolve_machine_name,
    resolve_mcp_role, resolve_mcp_toolsets, resolve_memory_limit,
    resolve_mid_run_steering_max_rounds, resolve_pr_body_template, resolve_retention_days,
    resolve_task_prefix, resolve_text_template, resolve_web_public_url, resolve_web_trusted_hosts,
    resolve_web_trusted_logins, resolve_worker_tasks_max,
};
pub use workflow::parse_resident_shift_start;
pub(in crate::registry::settings) use workflow::{
    DEFAULT_RESIDENT_SHIFT_START, DEFAULT_STANDING_DRAIN_MIN_RESUBMIT_SECONDS,
    DEFAULT_STANDING_DRAIN_WINDOW_SECONDS, resolve_activity_timeouts, resolve_approval_hold_tags,
    resolve_notice_after, resolve_resident_default_rights, resolve_resident_seats,
    resolve_resident_shift_start, resolve_standing_drain_concurrency,
    resolve_standing_drain_duration, resolve_tag_requires_labels, resolve_task_tag_labels,
    resolve_task_type_labels,
};
