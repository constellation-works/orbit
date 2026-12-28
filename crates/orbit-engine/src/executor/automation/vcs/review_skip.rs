//! Observe a mapped tag's tasks and paths, then run its guard only on
//! request. The guard is always read from the base of the judged candidate.

use orbit_common::OrbitError;
use orbit_types::task::{GuardOutcome, LightDeliveryDecision, ReviewSkipProfile};
use std::path::Path;

use super::candidate::light_delivery::{self, TaggedTasks};
use super::git::{git_run_bytes, in_detached_worktree, scratch_checkout_path};
use super::review::light_delivery::{Evaluation, LightDelivery};
use super::validation::{Command, ScratchHostTarget, lease_scratch_host_target};
use crate::context::{HostEnvironment, RunLifecycle};

/// Ceiling for one review-skip guard run.
const GUARD_TIMEOUT_MS: u64 = 5 * 60 * 1000;

/// Name prefix of a guard's candidate checkout under the managed worktree root.
const GUARD_WORKTREE_DIR: &str = "orbit-review-skip-guard";

/// The decision for a mapped review-skip `tag` with `profile` over
/// `task_ids` and the candidate `head` on `base`, or `None` when no
/// delivered task carries the tag. The guard, when set, runs only when
/// every task carries the tag and every changed path matches `profile.paths`.
///
/// # Errors
/// Returns an error when a task cannot be read or Git cannot diff.
pub fn review_skip_decision<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    base: &str,
    head: &str,
    task_ids: &[String],
    tag: &str,
    profile: &ReviewSkipProfile,
) -> Result<Option<LightDeliveryDecision>, OrbitError> {
    let Some(tasks) = TaggedTasks::read(host, task_ids, tag)? else {
        return Ok(None);
    };
    let profile_key = ReviewSkipProfile::paths_key(tag);
    let judgement = light_delivery::judge_light_delivery_with_key(
        &host.run_settings().execution.delivery,
        workspace,
        base,
        head,
        &profile.paths,
        &profile_key,
    )?;
    let delivery = LightDelivery {
        base,
        head,
        tag,
        profile_key: &profile_key,
        guard: profile.guard.as_deref(),
    };
    Ok(match delivery.evaluate(&tasks.pairs(), judgement) {
        None => None,
        Some(Evaluation::Decided(decision)) => Some(decision),
        Some(Evaluation::NeedsGuard(request)) => {
            let outcome = run_review_skip_guard(
                host,
                workspace,
                request.base,
                request.head(),
                request.tag(),
                request.path,
            )?;
            Some(request.resolve(outcome))
        }
    })
}

/// Run `guard` as read from `base` (never the worktree) the way a required
/// validation command runs: same validation environment and sandbox rules,
/// in a fresh detached checkout of `head` taken from `workspace` (so the
/// guard sees the judged candidate's `HEAD` and files, whatever `workspace`
/// has checked out, and leaves its branch and edits alone), with `base` and
/// `head` as its first two arguments and as `ORBIT_REVIEW_SKIP_BASE` /
/// `ORBIT_REVIEW_SKIP_HEAD` (the tag as `ORBIT_REVIEW_SKIP_TAG`). Exit 0
/// permits the skip.
///
/// # Errors
/// Returns an error only when the guard cannot be materialized outside
/// the checkout or `head` cannot be checked out; a missing or failing
/// guard is a [`GuardOutcome`].
pub fn run_review_skip_guard<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    base: &str,
    head: &str,
    tag: &str,
    guard: &str,
) -> Result<GuardOutcome, OrbitError> {
    let spec = format!("{base}:{guard}");
    let outcome = git_run_bytes(
        &host.run_settings().execution.delivery,
        workspace,
        &["cat-file", "-p", "--end-of-options", &spec],
        None,
    )?;
    if !outcome.success {
        return Ok(GuardOutcome::MissingAtBase {
            guard: guard.to_string(),
        });
    }
    let dir = tempfile::Builder::new()
        .prefix("orbit-review-skip-guard-")
        .tempdir()
        .map_err(|error| {
            OrbitError::Execution(format!("create the review-skip guard directory: {error}"))
        })?;
    let file_name = Path::new(guard)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "guard".to_string());
    let path = dir.path().join(file_name);
    orbit_common::fs::io::atomic_write_bytes(&path, &outcome.stdout).map_err(|error| {
        OrbitError::Execution(format!("write the review-skip guard from base: {error}"))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).map_err(
            |error| {
                OrbitError::Execution(format!("make the review-skip guard executable: {error}"))
            },
        )?;
    }
    let command = format!(
        "ORBIT_REVIEW_SKIP_BASE={} ORBIT_REVIEW_SKIP_HEAD={} ORBIT_REVIEW_SKIP_TAG={} {} {} {}",
        shell_quote(base),
        shell_quote(head),
        shell_quote(tag),
        shell_quote(&path.to_string_lossy()),
        shell_quote(base),
        shell_quote(head),
    );
    let key = orbit_common::security::release::sha256_hex(
        format!("{}\0{head}\0{tag}", std::process::id()).as_bytes(),
    );
    let worktree = scratch_checkout_path(
        &host.run_settings().execution.delivery,
        workspace,
        &format!("{GUARD_WORKTREE_DIR}-{}", &key[..16]),
    )?;
    let run = in_detached_worktree(
        &host.run_settings().execution.delivery,
        workspace,
        &worktree,
        head,
        |checkout| {
            // Held until the run ends, so worktree GC cannot reclaim the host
            // target underneath it and can once the checkout is gone.
            let _lease = if host
                .validation_subprocess_environment()
                .build_output_env
                .is_empty()
            {
                None
            } else {
                Some(lease_scratch_host_target(
                    &host.run_settings().execution.delivery,
                    checkout,
                    ScratchHostTarget::HostEvidence,
                )?)
            };
            Command::bind(host).run_required_command(checkout, &command, None, GUARD_TIMEOUT_MS)
        },
    )??;
    if run.passed {
        Ok(GuardOutcome::Passed)
    } else if run.timed_out {
        Ok(GuardOutcome::Failed {
            detail: format!("guard `{guard}` timed out"),
        })
    } else {
        Ok(GuardOutcome::Failed {
            detail: format!("guard `{guard}` exited {}", run.exit_code),
        })
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
