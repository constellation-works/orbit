mod layers;
mod loading;
mod projection;
mod roles;

/// Shippable default workflow assets. The list lives beside the shipped
/// activities in `runtime::assets` so the runtime kernel can answer "is this a
/// job Orbit ships" — a plugin routine may target one — without reaching up
/// into the application layer.
pub(crate) use crate::runtime::assets::DEFAULT_JOB_FILES;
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
