//! The resident cycle's tool boundary: what a cycle's agent may call, and
//! the action ledger that makes a recovery cycle skip what its dead
//! predecessor already did.
//!
//! A run scope naming a `resident_cycle_pipeline` run subjects its calls to
//! the cycle guard. Exercising a resident right on an operator-only operation
//! also requires the broker to authenticate that run. Reads always pass. Every
//! write needs the run to hold its mandate's live cycle and a recorded grant;
//! a right-gated write needs the right in that grant (observe-only grants
//! hold none), and any `workspace` the call names must be the assignment's
//! own workspace or one the grant covers. Moving a task to `done` also needs
//! its recorded pull requests closed: `orbit.workflow.land` is how a cycle lands
//! an open one. Moving a task held in review on its implementer's
//! unmet-criteria report to `done` waives those criteria: it needs the
//! `accept_shortfall` right and the call's acceptance of each held, partly
//! met criterion, judged under the task's write lock. Moving a task to
//! `archived` needs the `archive_superseded` right and no open pull request
//! bound to the task; the task's write lock judges the rest. Each admitted
//! write gets the next
//! `resident:<mandate>:<cycle>:<n>` key and a `started` row before it runs,
//! then one result row. In a recovery cycle, a call identical (tool and
//! canonical input) to one the dead cycle completed under a canonical
//! (`sha256:v2:`) digest returns `already_done` without running, and one the
//! dead cycle left in doubt is refused. A legacy row stores only the old
//! order-sensitive digest, so it replays only on a byte-identical repeat: a
//! reordered retry with the same canonical input is refused with
//! `resident_action_in_doubt` instead of returning `already_done`.

mod action;
mod grant;
mod scope;

pub use action::take_failed_resident_action_key;
pub(crate) use action::{
    ResidentActionTicket, action_rows, clear_failed_resident_action_key, close_resident_action,
};
pub(super) use action::{
    already_done_reply, input_digest, latest_action_rows, ledger_resident_action,
};
pub(crate) use grant::admit_resident_cycle_call;
pub(super) use grant::{refused, require_right, resident_task_update_audit, subject_of};
#[cfg(unix)]
pub(crate) use scope::live_cycle_home_grant;
pub(super) use scope::{
    ResidentCall, canonical_workspace_ids, grant_covers_workspace, live_cycle_home_grant_local,
    resident_cycle_home_target, resident_workspace_ids,
};
pub(crate) use scope::{
    ResidentCallAdmission, ResidentCallClass, is_live_resident_cycle_run,
    resident_cycle_attention_scope, resident_cycle_drain_status_allowed,
    resident_workspace_is_local, resident_write_workspace,
};

#[cfg(feature = "test-support")]
pub use action::with_resident_action_close_failure;

/// The checkpoint tool's name.
const RESIDENT_CHECKPOINT_TOOL: &str = "orbit.resident.checkpoint";
