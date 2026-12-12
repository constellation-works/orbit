//! Pull-request repair: in-run auto-fix admission and out-of-run adoption
//! (including held delivery hand-backs), by a drain pass or for one task.

mod admission;
mod adoption;
mod held;
mod ledger;
mod task_auto_fix;

use adoption::{
    newest_own_delivery_leaf, plan_repair, repair_verdict, skip_detail_with_budget, start_repair,
};
use ledger::record_out_of_run_start;

pub(crate) use admission::{
    admit_ci_rerun, admit_handoff_base_update, admit_pr_auto_fix, admit_pr_base_update,
    admit_pr_infrastructure, pr_auto_fix_spent,
};
#[cfg(feature = "test-support")]
pub use adoption::with_merge_quota_recovery_time;
pub(crate) use adoption::{
    live_out_of_run_auto_fixes, recover_merge_quota_holds, repair_out_of_run_pull_requests,
};
pub(crate) use held::{auto_fix_stopped, handed_back_hold, held_refusal, unrepaired_check_repair};
pub use task_auto_fix::{TaskAutoFixError, TaskAutoFixRefusal};
pub use task_auto_fix::{start_task_pr_auto_fix, task_pr_auto_fix_readiness};
