//! Listing, showing and answering human decision requests.
//!
//! Requests are raised on held work by block triage and pilot admission,
//! and on proposed and review tasks by the decision digest in
//! `decision_channel` (see `orbit_types::task::DecisionRequest`). They
//! live in task history, so listing scans task histories — the shape the
//! block readout already has.
//!
//! [`crate::app::task::answer_decision_request_as_human`] is the core apply
//! step every answering surface shares: the operator CLI, the dashboard,
//! and later the delegated channel that submits a human's answer to core.
//! It refuses a stale answer (superseded, expired, or an answer outside
//! the request's allowed set) with the design's named refusals and writes
//! nothing. The request is judged on a fresh read under the task's write
//! lock, which the gate's effect and the `decision_answered` record share,
//! so a task edit cannot land between the check and the effect. An allowed
//! pilot answer that cannot resolve the current duplicate or already-landed
//! hold is refused the same way, before any comment. Every other allowed answer lands through the human funnel
//! (`update_task_as_human`, or the guarded approval / `reject_task` for
//! approvals) and only then records `decision_answered`, which is what
//! makes the request read `answered`. A proposed approval is screened
//! first (`ensure_proposal_admissible`): work a pilot hold or a missing
//! prepared footprint would keep out of the backlog is refused the same
//! way, before any write.

mod act;
mod admissibility;
mod allow_check;
mod allow_settle;
mod answering;
mod approval;
mod backlog_return;
mod candidate_disposition;
mod council;
mod handoff_landing;
mod listing;
mod precedent;
mod query;
pub(super) mod raise;
mod rendering;
pub(crate) mod rules;
mod withdraw;
mod wording;

pub(crate) use act::attention_summary as attention_act_summary;
pub(crate) use act::{
    call_card, checked_write_call, free_form_act_digest, operator_session, script_act_digest,
};
pub(crate) use allow_check::check_allowed_line;
pub(crate) use allow_settle::{ActAllows, ActRaiser, live_allowed_line};
pub use answering::answer_decision_request_as_human;
pub(crate) use answering::option_returns_blocked_task_to_backlog;
pub(crate) use answering::resident_triage_refusal;
pub(crate) use answering::{
    answer_decision_request_as_human_admitted, answer_decision_request_as_human_with_commit_hook,
    answer_final_recovery_triage_as_resident,
};
pub(crate) use answering::{as_dashboard_press, complete_when_every_act_applied, record_act_row};
pub use approval::CouncilStatus;
pub(crate) use approval::{council_status, host_council_settings};
pub(crate) use council::{
    ActCouncils, CouncilCaller, act_councils_sit, council_member_read, singular_field,
};
pub(crate) use listing::DecisionHistoryMatches;
pub use listing::{DecisionListProfile, DecisionListQuery};
pub(crate) use listing::{TaskDecisionRecheck, recheck_task_decision_requests};
pub(crate) use listing::{decision_request_json, find_decision_request};
pub use listing::{
    decision_request_shown, get_decision_request, list_decision_requests,
    list_decision_requests_projected, open_decisions_json,
};
pub(crate) use listing::{
    insert_projected_open_decisions, list_decision_requests_with_warnings,
    list_open_task_decision_requests, listed_open_decisions_json, open_decision_summaries_json,
    open_decisions_compact_json, search_decision_history,
};
pub use precedent::{reverse_decision_answer, set_decision_rule_auto};
pub use query::get_task_decision_requests;
pub(crate) use query::{
    local_task_decision_requests, observe_local_task_decision_requests_in,
    resident_recovery_decision_requests_in, show_task_decision_requests_in,
    task_decision_requests_in,
};
pub(in crate::app::task) use raise::ACT_REQUEST_DECISION_TAG;
pub(crate) use raise::{
    DecisionRaiseInput, archive_ended_act_request_holders, decision_holder_params,
    decision_human_crew, has_open_plugin_decision, is_plugin_decision_holder,
    raise_orbit_decision_request,
};
pub(crate) use withdraw::withdraw_finished_task_acts;
pub(in crate::app::task) use wording::RESUME_PR_LABEL;
pub(crate) use wording::shown_answer;

#[cfg(feature = "test-support")]
pub(crate) use answering::answer_checkpoint;
#[cfg(feature = "test-support")]
pub use raise::raise_agent_decision_request;
