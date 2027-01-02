//! Acts on a decision option: what the raise checks and binds, what an
//! approval reads again, and what the approver's card says about each call.
//!
//! An act is one registered tool call, one run of a granted script, or one
//! command line, that the operator approves with the option that carries
//! it. The raise refuses an act that cannot run as written, and stores a
//! digest of the call and what its targets looked like. The approval
//! (`answering::act`) reads the targets again and makes the calls. What a
//! `script` or `free_form` act checks on the host, shows and starts is the
//! script step's own (`app::run`), reached through
//! [`TaskDispatchPort`](crate::app::task::TaskDispatchPort).

mod bind;
mod card;
mod preview;
mod summary;

use bind::hides_or_reorders_text;

pub(super) use bind::{
    act_digests, acts_match_with_bindings, bind_option_acts, mark_abandoned_act_rows,
    moved_bindings,
};
pub(crate) use bind::{
    checked_write_call, free_form_act_digest, operator_session, script_act_digest,
};
pub(super) use card::attach_act_cards;
pub(crate) use card::call_card;
pub(crate) use summary::attention_summary;
