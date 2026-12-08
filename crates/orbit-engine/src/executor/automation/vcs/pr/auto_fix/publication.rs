use orbit_common::OrbitError;
use orbit_types::workflow::{
    DeliveryRefusal, PrAutoFixBlocker, pr_auto_fix_attempts, pr_base_update_reservations,
};
use serde_json::{Value, json};
use std::path::Path;

use super::{admission, ledger, verdict};
use crate::context::{
    HostEnvironment, Recovery, ReviewGate, RunLifecycle,
    RuntimeHostProcessEnvironment as ProcessEnvironment,
};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate_resume::source_repair::published_head_in_run;
use crate::executor::automation::vcs::candidate_validate::candidate_validate;
use crate::executor::automation::vcs::freshness::remote_branch_sha;
use crate::executor::automation::vcs::git::commit_sha;
use crate::executor::automation::vcs::git::{
    base_sync_mode_from_input, git_output, resolve_worktree_start_point,
};
use crate::executor::automation::vcs::pr_answers::DeliveryPin;
use crate::executor::automation::vcs::push::push_batch_changes;

/// What completion found on the branch before it read the pull request.
pub(in crate::executor::automation::vcs::pr) enum LocalRepair {
    /// Nothing to publish.
    None,
    /// The repair was validated and published as this head.
    Published(String),
    /// The repair sits on a reviewed head: validated, unpublished, and
    /// handed to the re-review round as this checkpoint.
    ForReview(Value),
}

/// Publish a check repair the executor committed on top of the pinned head.
///
/// Acts only when this execution or a retry ancestor holds an admitted
/// check repair of exactly the pinned head and the checkout is that branch,
/// strictly ahead of it.
/// Anything else (an interrupted rebase, a detached checkout, another
/// writer's commit) is left to the ordinary completion path, which refuses
/// what it does not pin. The repair passes the workspace's required
/// validation before it moves anything, and the push is a fast-forward of
/// the exact published head.
pub(in crate::executor::automation::vcs::pr) fn publish_local_repair<H>(
    host: &H,
    input: &Value,
    auto_fix: &admission::AutoFix,
    workspace_path: &str,
    pr_number: &str,
    pin: &DeliveryPin,
    reviewed: bool,
) -> Result<LocalRepair, OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ProcessEnvironment + ?Sized,
{
    let (Some(authorized), Some(head)) = (pin.candidate_sha(), input_string_field(input, "head"))
    else {
        return Ok(LocalRepair::None);
    };
    let workspace = Path::new(workspace_path);
    let history = host.get_task_history(auto_fix.primary_task()?)?;
    let holds_repair = pr_auto_fix_attempts(&history, pr_number)
        .iter()
        .any(|attempt| {
            auto_fix.ledger_runs.contains(&attempt.run_id)
                && attempt.head_sha == authorized
                && attempt.blocker == PrAutoFixBlocker::FailedChecks
        });
    if !holds_repair {
        return Ok(LocalRepair::None);
    }
    let env = host.process_env();
    let local = commit_sha(&env, workspace, "HEAD")?;
    let branch = git_output(
        &env,
        workspace,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .ok();
    if local == authorized
        || branch.as_deref() != Some(head.as_str())
        || !crate::executor::automation::vcs::git::is_ancestor(&env, workspace, authorized, &local)?
    {
        return Ok(LocalRepair::None);
    }
    // A reserved base merge is prepared by completion against its diagnosed
    // base. Ordinary source-repair admission cannot publish that local merge
    // after completion stopped before validation or publication.
    let reservations = pr_base_update_reservations(&history).map_err(OrbitError::Execution)?;
    if let Some(refresh) = reservations.iter().find(|row| {
        row.pr_number == pr_number
            && row.head_branch == head
            && row.head_sha == authorized
            && row.evidence["cause"] == "auto_fix_landed"
    }) {
        let parents = git_output(
            &env,
            workspace,
            &["rev-list", "--parents", "-n", "1", &local],
        )?;
        if parents
            .split_whitespace()
            .eq([local.as_str(), authorized, refresh.base_sha.as_str()])
        {
            return Ok(LocalRepair::None);
        }
    }
    let remote = remote_branch_sha(&env, workspace, &head)?;
    if remote.as_deref() != Some(authorized) {
        return Err(verdict::hold_auto_fix_stop(
            verdict::stopped(
                pr_number,
                &format!(
                    "published branch 'origin/{head}' moved away from {authorized} while its repair \
                     ran, so the repair is not published over it"
                ),
            ),
            DeliveryRefusal::HeadChanged,
        ));
    }
    let base = input_string_field(input, "base").ok_or_else(|| {
        verdict::stopped(
            pr_number,
            "the completion step carries no base to validate against",
        )
    })?;
    let base_ref =
        resolve_worktree_start_point(&env, workspace, &base, base_sync_mode_from_input(input)?)?;
    let base_sha = git_output(&env, workspace, &["merge-base", authorized, &base_ref])?;
    candidate_validate(
        host,
        &json!({
            "job_run_id": input.get("job_run_id").cloned().unwrap_or(Value::Null),
            "completed_task_ids": input.get("completed_task_ids").cloned().unwrap_or(Value::Null),
            "workspace_path": workspace_path,
            "base_sha": base_sha,
            "base_ref": base_ref,
        }),
    )?;
    if reviewed {
        return Ok(LocalRepair::ForReview(json!({
            "head": head,
            "head_sha": local,
            "head_sha_before": authorized,
            "remote_sha_before": authorized,
            "base": base,
            "base_ref": base_ref,
            "base_sha": base_sha,
            "rewritten": false,
            "auto_fix": true,
        })));
    }
    let mut push = json!({
        "job_run_id": input.get("job_run_id").cloned().unwrap_or(Value::Null),
        "completed_task_ids": input.get("completed_task_ids").cloned().unwrap_or(Value::Null),
        "workspace_path": workspace_path,
        "branch": head,
        "expected_remote_sha": authorized,
    });
    // A head this run itself published, or reached through its recorded
    // repair publications, leases the repair's push. Without it an adopted
    // source head would stand in for the run's own newer head.
    if published_head_in_run(host, input, &head, pr_number, authorized)? {
        push["lease_remote_sha"] = json!(authorized);
    }
    push_batch_changes(host, &push)?;
    ledger::record_published_repair(
        host,
        auto_fix,
        pr_number,
        authorized,
        &local,
        PrAutoFixBlocker::FailedChecks,
    )?;
    Ok(LocalRepair::Published(local))
}
