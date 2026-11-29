//! Script step admission, execution, grants and file transfer.

mod attach;
mod execution;
mod grant_request;
mod input;
mod output;
mod step;

pub(crate) use attach::attach_script_files;
#[cfg(test)]
pub(super) use execution::{script_env, script_launcher_env_from};
pub use grant_request::ScriptGrantOverview;
pub(crate) use grant_request::{apply_script_grant_answer, raise_script_grant_request};
pub use grant_request::{grant_script_from_dashboard, script_grant_overview};
#[cfg(test)]
pub(super) use output::keep_declared_outputs;
pub(crate) use output::verify_script_output_set;
pub(crate) use step::run_script_step;
pub use step::script_sandbox_report;

#[cfg(feature = "test-support")]
pub use grant_request::open_script_grant_requests;
