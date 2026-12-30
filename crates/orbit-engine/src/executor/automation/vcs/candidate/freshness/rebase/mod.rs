//! PR handoff preparation and deterministic branch rebasing.

mod branch;
mod chase;
mod handoff;
mod replay;

use serde_json::{Value, json};

use crate::executor::automation::input::input_string_field;
use replay::{OntoBase, discard_rewrite, perform_rebase_onto_base};

pub(in crate::executor::automation) use branch::rebase_pr_branch;
pub(in crate::executor::automation) use handoff::prepare_pr_handoff;
pub(super) use handoff::prepare_pr_handoff_inner;

struct RebaseStep<'a> {
    decision: &'a str,
    head: &'a str,
    head_sha: &'a str,
    head_sha_before: &'a str,
    base: &'a str,
    base_ref: &'a str,
    base_sha: &'a str,
    rewritten: bool,
}

impl RebaseStep<'_> {
    fn into_output(self, input: &Value) -> Value {
        json!({
            "phase": "rebase",
            "decision": self.decision,
            "head": self.head,
            "head_sha": self.head_sha,
            "head_sha_before": self.head_sha_before,
            "base": self.base,
            "base_ref": self.base_ref,
            "base_sha": self.base_sha,
            "remote_sha_before": input_string_field(input, "remote_sha"),
            "rewritten": self.rewritten,
        })
    }
}
