use orbit_common::OrbitError;
use serde_json::{Value, json};

use crate::context::HostEnvironment;
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::pr::lookup::{EarlierDeliveries, Prior};
use crate::executor::automation::vcs::pr::{Publication, publish, read_view};

/// [ORB-15308] Close the pull request an earlier claim opened for the
/// candidate this run resumed (`candidate_resume`'s `prior_pull_request`, on
/// its `prior_pull_request_head` [ORB-15570], else its `source_branch`) when
/// this run published through another one, with a comment naming it, so the
/// task never has two open pull requests. A pull request that is no longer
/// open, or whose head is not that branch, is left alone. The PR this run
/// opened stands either way: a failed close is reported in the output and
/// logged, never a step failure. `Null` when there was no earlier pull
/// request or this run reused it.
pub(super) fn supersede_prior_pull_request<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &std::path::Path,
    input: &Value,
    opened: &Value,
) -> Value {
    let resumed = input.get("candidate_resume").unwrap_or(&Value::Null);
    let Some(prior) = input_string_field(resumed, "prior_pull_request") else {
        return Value::Null;
    };
    let number = opened["pr_number"].as_str().unwrap_or_default();
    if prior == number {
        return Value::Null;
    }
    let outcome = |decision: &str, detail: String| json!({"number": prior, "decision": decision, "detail": detail});
    let prior_branch = input_string_field(resumed, "prior_pull_request_head")
        .or_else(|| input_string_field(resumed, "source_branch"))
        .unwrap_or_default();
    match read_view(host).prior(workspace_path, &prior, &prior_branch) {
        Ok(Prior::Matching) => {}
        Ok(Prior::NotOpen(state)) => {
            return outcome("not_open", format!("pull request #{prior} is {state}"));
        }
        Ok(Prior::OtherBranch(head)) => {
            return outcome(
                "other_branch",
                format!(
                    "pull request #{prior} is on '{head}', not the resumed candidate's branch \
                     '{prior_branch}'"
                ),
            );
        }
        Err(error) => return close_failed(&prior, number, error),
    }
    let new_pr = opened["pr_url"]
        .as_str()
        .map_or_else(|| format!("#{number}"), |url| format!("#{number} ({url})"));
    let comment = format!(
        "Superseded by {new_pr}.\n\nThe task's next run continued this pull request's \
         candidate but could not publish it on `{prior_branch}`, so it published on `{}` \
         instead. Orbit closed this pull request so the task has one open pull request. The \
         branch is kept.",
        opened["head"].as_str().unwrap_or_default()
    );
    match publish(
        host,
        Publication::Close(
            json!({"pr": prior, "comment": comment, "workspace_path": workspace_path}),
        ),
    ) {
        Ok(_) => {
            tracing::info!(
                superseded = %prior,
                pr = number,
                "closed the pull request this run superseded"
            );
            outcome("closed", format!("superseded by {new_pr}"))
        }
        Err(error) => close_failed(&prior, number, error),
    }
}

/// Close every other open delivery pull request of the tasks this run
/// published, once it created its own, so each task keeps only that one.
///
/// A fresh attempt of a re-admitted task opens its own pull request on a new
/// branch, and the earlier attempt's, a `[BLOCKED]` failure-handoff one
/// included, would otherwise stay open beside it with nothing watching it.
/// Re-admission is what ends the failure handoff's hold on its pull request,
/// so it is closed here too. A pull request qualifies only on the same terms
/// a terminal decision closes one by: an `orbit/<TASK-ID>-…` head branch, a
/// body naming the task, and an author among `pr.delivery_authors` (when
/// that is empty, the author of the pull request this run published). Only
/// open pull requests are listed, so a merged one is never touched, and
/// branches are kept. The provider listing is capped at
/// [`crate::executor::automation::vcs::operations::PR_LIST_OPEN_LIMIT`]
/// (500) open pull requests. In larger repositories an earlier delivery PR
/// can be omitted from the scan. When the cap is reached, qualifying PRs that were
/// returned are still processed and a `lookup_incomplete` entry (with `limit`,
/// `returned`, and `detail`) is appended and logged so callers know earlier
/// PRs may remain open. A host bound to no workspace configuration skips it.
/// Best effort: a failed, incomplete, or partially failed lookup or close is
/// reported and logged, never a step failure.
pub(in crate::executor::automation::vcs) fn close_earlier_task_pull_requests<
    H: HostEnvironment + ?Sized,
>(
    host: &H,
    workspace_path: &std::path::Path,
    tasks: &[orbit_types::task::Task],
    kept: &str,
    kept_url: Option<&str>,
    head: &str,
) -> Value {
    let config = &host.run_settings().pr_config;
    if !config.close_superseded || kept.is_empty() || tasks.is_empty() {
        return json!([]);
    }
    let EarlierDeliveries {
        matches,
        limit,
        returned,
        limit_reached,
    } = match read_view(host).earlier_deliveries(
        workspace_path,
        kept,
        &config.delivery_authors,
        &config.conventions.branch_name,
        tasks.iter().map(|task| task.id.as_str()),
    ) {
        Ok(deliveries) => deliveries,
        Err(error) => {
            tracing::warn!(
                pr = kept,
                error = %error,
                "could not list open pull requests to close the tasks' earlier ones"
            );
            return json!([{
                "decision": "lookup_failed",
                "detail": format!(
                    "the tasks' earlier pull requests may still be open beside #{kept}: {error}"
                ),
            }]);
        }
    };
    let new_pr = kept_url.map_or_else(|| format!("#{kept}"), |url| format!("#{kept} ({url})"));
    let mut outcomes = Vec::new();
    for (number, task_id) in matches {
        let comment = format!(
            "Superseded by {new_pr}.\n\nA newer delivery attempt of task {task_id} published on \
             `{head}`. Orbit closed this pull request so the task has one open pull request. \
             The branch is kept."
        );
        let (decision, detail) = match publish(
            host,
            Publication::Close(
                json!({"pr": number, "comment": comment, "workspace_path": workspace_path}),
            ),
        ) {
            Ok(_) => {
                tracing::info!(
                    %task_id,
                    closed = number,
                    pr = kept,
                    "closed a task's earlier delivery pull request for this run's"
                );
                ("closed", format!("superseded by {new_pr}"))
            }
            Err(error) => {
                tracing::warn!(
                    %task_id,
                    stale = number,
                    pr = kept,
                    error = %error,
                    "could not close a task's earlier delivery pull request"
                );
                (
                    "close_failed",
                    format!(
                        "pull request #{number} is still open beside #{kept}; close it by hand: \
                         {error}"
                    ),
                )
            }
        };
        outcomes.push(json!({
            "number": number,
            "task_id": task_id,
            "decision": decision,
            "detail": detail,
        }));
    }
    if limit_reached {
        tracing::warn!(
            pr = kept,
            limit,
            returned,
            "open pull request listing reached its limit; earlier delivery pull requests may still be open"
        );
        outcomes.push(json!({
            "decision": "lookup_incomplete",
            "limit": limit,
            "returned": returned,
            "detail": format!(
                "open pull request listing reached its {limit}-result limit ({returned} returned); \
                 earlier pull requests may still be open beside #{kept} because the scan may be incomplete"
            ),
        }));
    }
    Value::Array(outcomes)
}

fn close_failed(prior: &str, number: &str, error: OrbitError) -> Value {
    tracing::warn!(
        superseded = %prior,
        pr = number,
        error = %error,
        "could not close the pull request this run superseded; two pull requests are open"
    );
    json!({
        "number": prior,
        "decision": "close_failed",
        "detail": format!(
            "pull request #{prior} is still open beside #{number}; close it by hand: {error}"
        ),
    })
}
