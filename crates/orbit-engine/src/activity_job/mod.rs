//! v2 activity runtime. Phase 2 coexistence layer — the v1 runtime is untouched.
//!
//! Depends on `orbit_types::workflow::activity_job::activity_job` for the type surface (activity/spec/audit
//! shapes, tool-allowlist helpers). This module wires those types to the
//! engine's executor infrastructure, audit envelopes and payload blob sinks.

pub mod asset_loader;
pub mod audit_writer;
pub mod catalog;
pub mod cli_runner;
pub mod crew;
pub mod dispatcher;
pub mod job_executor;
pub mod script_catalog;
pub mod sqlite_sink;
pub(crate) mod step_child;
pub mod workspace;

pub use asset_loader::{
    ActivityAsset, AssetLoadError, JobAsset, load_activity_asset, load_job_asset,
};
pub use audit_writer::V2AuditWriter;
pub use catalog::{
    ACTIVITY_REF_PREFIX, CatalogDirectory, CatalogDirectoryList, CatalogError, ResolveError,
    SCRIPT_REF_PREFIX, V2ActivityCatalog, V2JobCatalog, catalog_error_to_orbit,
    job_definition_files, load_activity_catalog_asset, resolve_job_target_refs,
    resolve_job_target_refs_with_scripts, validate_catalog_activity_tools,
};
pub use crew::{ResolvedAgentSettings, resolve_crew_settings};
pub use dispatcher::{
    DispatchError, DispatchInvocationTrace, DispatchOutcome, LinuxRuntimeWriteAuthority,
    ResolvedCliExecutor, ResolvedSandbox, ResolvedShellExecutor, SandboxMask, V2DispatchInput,
    dispatch_error_to_orbit, dispatch_v2_activity,
};
pub use job_executor::{
    JobOutcome, evaluate_job_step_when_at_admission, execute_job_with_resume,
    render_job_step_input_at_admission, render_job_step_input_from_state,
    resolve_job_catalog_refs_for_execution, resolve_job_catalog_refs_with_scripts_for_execution,
    validate_job, validate_job_deterministic_actions,
};
pub use script_catalog::{
    ScriptArgError, ScriptAsset, ScriptLoadError, ScriptSnapshot, V2ScriptCatalog,
    load_script_asset, load_script_snapshot, render_script_args, script_load_refusal,
    script_stdout_output,
};
pub use sqlite_sink::V2SqliteSink;
