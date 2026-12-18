//! [ORB-20157] Jobs with `auto-task:` steps through the public runtime: a
//! disabled definition loads and explains with its targets resolved and
//! cannot be submitted, so no run is recorded and no task is minted; an
//! ill-typed one is refused at load. [ORB-20237] Such a job declares
//! `schemaVersion: 3`, which survives load and explain even when none of its
//! fields remain; any of the fields under `schemaVersion: 2`, even null, is
//! refused. [ORB-20158] An enabled one loads.

mod loading;
mod observation;
#[cfg(unix)]
mod resume;
mod reuse;
mod shared_completion;
mod support;

use loading::{
    a_disabled_auto_task_job_loads_explains_and_is_not_submitted,
    a_schema_version_3_job_keeps_its_version_without_its_fields,
    ill_typed_auto_task_jobs_do_not_load,
};
use observation::{
    nested_parallel_branch_waits_observe_durable_outcomes,
    receipts_respect_step_expiry_after_downtime,
};
#[cfg(unix)]
use resume::resumed_children_keep_their_invocation_and_admit_on_both_routes;
use support::add_auto_task;

#[cfg(unix)]
crate::scenario_table!(
    resumed_child_admission_scenarios,
    resumed_children_keep_their_invocation_and_admit_on_both_routes
);

crate::scenario_table!(
    auto_task_job_steps_scenarios,
    nested_parallel_branch_waits_observe_durable_outcomes,
    receipts_respect_step_expiry_after_downtime,
    a_disabled_auto_task_job_loads_explains_and_is_not_submitted,
    ill_typed_auto_task_jobs_do_not_load,
    a_schema_version_3_job_keeps_its_version_without_its_fields
);
