//! Which GitHub quota class a private VCS operation spends as.
//!
//! Delivery's polling reads stop at the host's delivery reserve; the calls that
//! finish a delivery (the merge and auto-merge request, the merge-capability
//! read before it, the final-pass reads and a CI rerun request) spend as
//! [`GithubCaller::DeliveryMutation`] and may use that reserve. [`run`] scopes
//! one operation's class on the calling thread, and every `gh` call the
//! operation makes on that thread reads it through [`delivery_caller`].

use orbit_tools::github_quota::GithubCaller;
use serde_json::Value;
use std::cell::Cell;

use super::{
    CI_RERUN_FAILED, FINAL_PASS_FIELD, PR_MERGE, PR_MERGE_CAPABILITIES, PR_REQUIRED_CHECKS,
    PR_STATUS, PR_VIEW,
};

thread_local! {
    static CALLER: Cell<GithubCaller> = const { Cell::new(GithubCaller::Delivery) };
}

/// The class of the operation running on this thread: delivery polling unless
/// [`run`] scoped a delivery mutation.
pub(in crate::executor::automation::vcs) fn delivery_caller() -> GithubCaller {
    CALLER.with(Cell::get)
}

/// Whether `operation` with `input` finishes a delivery: a merge request, the
/// merge-capability read, a CI rerun request, or a read the caller marked as
/// part of completion's final pass.
pub(super) fn is_delivery_mutation(operation: &str, input: &Value) -> bool {
    match operation {
        PR_MERGE | PR_MERGE_CAPABILITIES | CI_RERUN_FAILED => true,
        PR_STATUS | PR_REQUIRED_CHECKS | PR_VIEW => input
            .get(FINAL_PASS_FIELD)
            .and_then(Value::as_bool)
            .unwrap_or(false),
        _ => false,
    }
}

/// Run `body` as `operation` with `input`, spending as its quota class.
pub(super) fn run<T>(operation: &str, input: &Value, body: impl FnOnce() -> T) -> T {
    let caller = if is_delivery_mutation(operation, input) {
        GithubCaller::DeliveryMutation
    } else {
        GithubCaller::Delivery
    };
    let previous = CALLER.with(|slot| slot.replace(caller));
    struct Restore(GithubCaller);
    impl Drop for Restore {
        fn drop(&mut self) {
            CALLER.with(|slot| slot.set(self.0));
        }
    }
    let _restore = Restore(previous);
    body()
}
