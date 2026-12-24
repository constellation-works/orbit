//! Resident authority at the tool boundary: only the human widens. A
//! widening from an agent or orchestrator session changes nothing and raises
//! one `resident_authority` decision request quoting the relay verbatim; the
//! human's `grant` applies it with the request as provenance, `reject` or an
//! intervening change leaves it unapplied, and any task writer narrows.

mod authority;
mod checkpoint;
mod dashboard;
mod default_right;
mod request;
mod support;

use authority::{
    agent_widening_is_a_request_the_human_answers, any_task_writer_narrows_and_is_recorded,
    losing_the_resident_tag_clears_effective_authority_but_keeps_history,
    relay_returns_comment_and_answer_matching_the_advertised_output,
    resident_tagged_feature_tasks_warn_without_mandate_and_stay_out_of_resident_lists,
    stopped_mandate_refuses_new_widening_and_allows_narrowing,
};
use checkpoint::{
    resident_checkpoint_admits_conversation_ref_exported_as_codex_session_id,
    resident_sensitive_checkpoint_is_refused_without_writes,
    resident_stale_comment_is_refused_without_writes,
};
use dashboard::dashboard_grant_splits_a_mixed_form_and_answers_its_request;
use default_right::default_rights_enforces_widening_rule_and_grants_mandates;
use request::{
    grant_answer_keeps_workspace_refusal_expected_and_propagates_io_error,
    grant_request_reuse_ignores_workspace_order, rejected_or_superseded_requests_change_nothing,
    stopped_mandate_refuses_pending_grant_but_allows_rejection,
    widening_request_shows_all_newly_effective_combinations,
};

crate::scenario_table!(
    resident_authority,
    relay_returns_comment_and_answer_matching_the_advertised_output,
    stopped_mandate_refuses_pending_grant_but_allows_rejection,
    stopped_mandate_refuses_new_widening_and_allows_narrowing,
    resident_sensitive_checkpoint_is_refused_without_writes,
    resident_checkpoint_admits_conversation_ref_exported_as_codex_session_id,
    resident_stale_comment_is_refused_without_writes,
    agent_widening_is_a_request_the_human_answers,
    dashboard_grant_splits_a_mixed_form_and_answers_its_request,
    rejected_or_superseded_requests_change_nothing,
    any_task_writer_narrows_and_is_recorded,
    losing_the_resident_tag_clears_effective_authority_but_keeps_history,
    resident_tagged_feature_tasks_warn_without_mandate_and_stay_out_of_resident_lists,
    default_rights_enforces_widening_rule_and_grants_mandates,
    widening_request_shows_all_newly_effective_combinations,
    grant_request_reuse_ignores_workspace_order,
    grant_answer_keeps_workspace_refusal_expected_and_propagates_io_error,
);
