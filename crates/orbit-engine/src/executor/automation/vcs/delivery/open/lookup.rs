//! Render the delivery step output with its prepared Git freshness facts.

use serde_json::{Value, json};

use crate::executor::automation::vcs::freshness::BranchFreshness;

pub(super) struct PrOutput<'a> {
    pub(super) decision: &'a str,
    pub(super) pr_created: bool,
    pub(super) pr_reused: bool,
    pub(super) pr_number: String,
    pub(super) pr_url: Option<String>,
    pub(super) base: &'a str,
    pub(super) head: &'a str,
    pub(super) base_ref: &'a str,
    pub(super) base_sha: &'a str,
    pub(super) freshness: &'a BranchFreshness,
}

pub(super) fn pr_output(output: PrOutput<'_>) -> Value {
    json!({
        "phase": "pr_open",
        "decision": output.decision,
        "pr_created": output.pr_created,
        "pr_reused": output.pr_reused,
        "pr_number": output.pr_number,
        "pr_url": output.pr_url,
        "base": output.base,
        "head": output.head,
        "base_ref": output.base_ref,
        "base_sha": output.base_sha,
        "commits_behind": output.freshness.commits_behind,
        "commits_ahead": output.freshness.commits_ahead,
    })
}
