//! Script step admission, execution, grants and file transfer.

mod act;
mod attach;
mod council_line;
mod execution;
mod grant_request;
mod input;
mod line;
mod output;
mod step;

pub(crate) use act::{
    check_script_act, load_script_act, prepare_script_act, record_script_act, script_act_card,
};
pub(crate) use attach::attach_script_files;
#[cfg(test)]
pub(in crate::app::run) use council_line::{ceiling_write_roots_or_message, council_masked_trees};
#[cfg(test)]
pub(in crate::app::run) use execution::{script_env, script_launcher_env_from};
pub use grant_request::ScriptGrantOverview;
pub(crate) use grant_request::{apply_script_grant_answer, raise_script_grant_request};
pub use grant_request::{grant_script_from_dashboard, script_grant_overview};
pub(crate) use line::{
    check_free_form_act, free_form_act_card, free_form_checkout_git, free_form_cwd_in_own_checkout,
    prepare_free_form_act, run_script_line,
};
#[cfg(test)]
pub(in crate::app::run) use output::keep_declared_outputs;
pub(crate) use output::verify_script_output_set;
pub(crate) use step::run_script_step;
pub use step::script_sandbox_report;

#[cfg(feature = "test-support")]
pub use grant_request::open_script_grant_requests;
