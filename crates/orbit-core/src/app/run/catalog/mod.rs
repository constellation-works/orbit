mod activity_tool_requirements;
mod delivery;
mod fields;
mod layers;
mod loading;
mod projection;
mod roles;
mod workflow_rule;

/// Shippable default workflow assets. The list lives beside the shipped
/// activities in `runtime::assets` so the runtime kernel can answer "is this a
/// job Orbit ships" — a plugin routine may target one — without reaching up
/// into the application layer.
pub(crate) use crate::runtime::assets::DEFAULT_JOB_FILES;
#[cfg(test)]
pub(crate) use activity_tool_requirements::set_grant_classification_override;
pub(crate) use activity_tool_requirements::{
    DisallowGrant, IMPLEMENTING_ACTIVITY, agent_tool_grant_classification, classify_disallow_grant,
    drops_disallowed_requirements, granted_tool_refusal, implementing_activity_disallow_list,
    unliftable_required_tool_error,
};
pub(crate) use delivery::{
    PrForgeCheck, normalize_delivery_input, pr_forge_refusal, resolve_admitted_delivery_route,
    resolve_delivery_route, tags_route_through_pr_pipeline, task_delivery_job_ids,
};
pub(in crate::app::run) use fields::{
    parse_optional_poll_interval_seconds, parse_optional_string_array_field,
    parse_optional_timeout_seconds, parse_string_array_field, require_object_field,
};
pub use layers::CatalogReferenceLayer;
pub(crate) use layers::catalog_reference_layers;
pub(crate) use loading::{
    V2JobExecutionMembership, V2JobNameCache, check_auto_task_job, is_default_job_name,
    job_default_input, load_v2_job_asset_by_name, load_v2_job_assets,
    load_v2_job_execution_membership, resolve_ci_sweep_input, resolved_job_spec, seed_default_jobs,
    shipped_job_spec, v2_job_by_name_cached,
};
pub use loading::{list_job_catalog_with_last_run, show_job_catalog_entry};
pub use projection::{JobCatalogEntry, JobCatalogFilter, job_catalog_to_json_with_last_run};
pub use roles::JobDefinitionReads;
pub(crate) use roles::job_activity_roles;
pub(crate) use workflow_rule::{
    AUTO_WORKFLOW_ALIAS, MAX_DRAIN_WINDOW_SECONDS, SHIP_WORKFLOW_ALIAS, build_ship_input,
    drain_window_input_error, find_workflow, validate_drain_window,
};
pub use workflow_rule::{CompletionPolicy, ShipMode, resolved_ship_mode};
