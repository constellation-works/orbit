use crate::ToolRegistry;
use crate::builtin::github::{auth, pr_delivery, pr_list, pr_state, ref_check, run, tag_list};

/// The read-only GitHub discovery surface.
///
/// These tools are the only sanctioned way for a task body to enumerate CI,
/// pull-request and tag state: `gh` runs here, as a child of whichever process
/// executes the tool, and its output is redacted and bounded on the way back
/// out. A body that shells out to `gh` itself gets none of that.
///
/// Nothing that mutates GitHub is registered: the PR pipeline drives those
/// operations directly from `orbit-engine`.
pub fn register(registry: &mut ToolRegistry) {
    registry.register(auth::GithubAuthStatusTool);
    registry.register(pr_list::GithubPrListTool);
    registry.register(pr_state::GithubPrStateTool);
    registry.register(pr_delivery::GithubPrDeliveryTool);
    registry.register(ref_check::GithubRefChecksTool);
    registry.register(tag_list::GithubTagListTool);
    registry.register(run::list::GithubRunListTool);
    registry.register(run::logs::GithubRunLogsTool);
    registry.register(run::view::GithubRunViewTool);
}
