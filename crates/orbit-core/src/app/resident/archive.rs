//! A resident's archive of a queued task the workspace's base branch already
//! resolved, judged under the task's write lock. Only the
//! `archive_superseded` right admits it, and only for a `proposed`,
//! `backlog` or `blocked` task no run owns, carrying no hold, no human crew
//! and no excluded tag, that no human, named program or ambiguous label
//! (`agent`, `workflow`, `human:`) created, with
//! the superseding commit on the base branch or `done` task named beside a one-line reason.

use orbit_common::OrbitError;
use orbit_common::fs::git::{GitAncestry, git_ancestry, run_git};
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_types::identity::is_program_actor;
use orbit_types::task::{
    NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG, Task, TaskOrigin, TaskStatus, is_human_attributed_task_actor,
};
use orbit_types::workflow::ResidentRight;
use serde_json::Value;

use super::guard::{
    ResidentActionTicket, grant_covers_workspace, refused, require_right, subject_of,
};
use crate::app::task;
use crate::app::task::pilot::configured_hold_tag;
use crate::runtime::{Base, Host};

/// The `orbit.task.update` field that names the evidence a resident archives
/// superseded work on.
pub(crate) const ARCHIVE_SUPERSEDED_FIELD: &str = "archive_superseded";

/// Tags that keep a task's archive with the operator whatever the mandate's
/// rights. The workspace's `workflow.approval_hold_tags` add to them, and an
/// emptied setting takes none of them away.
const ARCHIVE_EXCLUDED_TAGS: [&str; 4] =
    [NO_AUTO_APPROVE_TAG, "breaking-change", "security", "design"];

/// Longest archive reason, in characters.
const MAX_REASON_CHARS: usize = 240;

/// The refusal code of every failed archive condition.
const REFUSED: &str = "resident_right_refused";

/// What resolved the task.
enum Superseding {
    /// A commit, by the revision the call named.
    Commit(String),
    /// A `done` task in this workspace.
    DoneTask(String),
}

/// The call's evidence and reason: `archive_superseded` names a commit
/// revision (7 to 40 hexadecimal characters) or a task ID, and the update's
/// `note` is the reason.
struct ArchiveRequest {
    evidence: Superseding,
    reason: String,
}

impl ArchiveRequest {
    fn from_input(evidence: Option<&str>, reason: Option<&str>) -> Result<Self, String> {
        let evidence = evidence
            .map(str::trim)
            .filter(|evidence| !evidence.is_empty())
            .ok_or_else(|| {
                format!(
                    "the call names no superseding evidence: send `{ARCHIVE_SUPERSEDED_FIELD}` \
                     with a commit on the base branch or a `done` task ID, and the reason as \
                     `note`"
                )
            })?;
        let evidence = if is_commit_revision(evidence) {
            Superseding::Commit(evidence.to_string())
        } else {
            Superseding::DoneTask(evidence.to_string())
        };
        let reason = reason
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .ok_or_else(|| "the call gives no reason: send a one-line `note`".to_string())?;
        if reason.lines().count() > 1 {
            return Err("the reason (`note`) must be one line".to_string());
        }
        if reason.chars().count() > MAX_REASON_CHARS {
            return Err(format!(
                "the reason (`note`) exceeds {MAX_REASON_CHARS} characters"
            ));
        }
        Ok(Self {
            evidence,
            reason: reason.to_string(),
        })
    }
}

/// Pre-resolve `archive_superseded` commit evidence against the workspace's
/// base branch before acquiring the task write lock, so no `git` subprocess
/// executes while the lock is held.
pub(super) fn resolve_archive_commit(
    rt: &Base,
    evidence: Option<&str>,
) -> Option<Result<String, String>> {
    let revision = evidence
        .map(str::trim)
        .filter(|evidence| !evidence.is_empty())?;
    if !is_commit_revision(revision) {
        return None;
    }
    Some(commit_on_base_branch(
        rt,
        revision,
        rt.workspace_base_branch(),
    ))
}

/// Check a resident's move of the locked `task` to `archived`, on the
/// call's `evidence` and `reason` (with commit evidence pre-resolved outside
/// the task write lock via [`resolve_archive_commit`]), and return the archive
/// note: the verified evidence, the reason and the cycle's action key. Every
/// refusal is `resident_right_refused` naming the failed condition.
pub(super) fn resident_task_archive_audit(
    ticket: &ResidentActionTicket,
    rt: &Host,
    task: &Task,
    evidence: Option<&str>,
    reason: Option<&str>,
    resolved_commit: Option<Result<String, String>>,
) -> Result<String, OrbitError> {
    let grant = ticket.update_grant().ok_or_else(|| {
        OrbitError::Execution("resident task update is missing its admission grant".into())
    })?;
    require_right(
        grant,
        TaskVerb::Update.tool_name(),
        ResidentRight::ArchiveSuperseded,
    )?;
    let id = task.id.as_str();
    let refuse = |condition: String| {
        refused(
            REFUSED,
            format!("`archive_superseded` refused for task `{id}`: {condition}"),
        )
    };
    let request = ArchiveRequest::from_input(evidence, reason).map_err(&refuse)?;
    if !matches!(
        task.status,
        TaskStatus::Proposed | TaskStatus::Backlog | TaskStatus::Blocked
    ) {
        return Err(refuse(format!(
            "it is `{}`, not `proposed`, `backlog` or `blocked`",
            task.status
        )));
    }
    if let Some(tag) = ARCHIVE_EXCLUDED_TAGS
        .into_iter()
        .find(|excluded| task.tags.iter().any(|tag| tag.trim() == *excluded))
        .or_else(|| configured_hold_tag(rt.base().approval_hold_tags(), &task.tags))
    {
        return Err(refuse(format!(
            "it carries the `{tag}` tag, which keeps its archive with the operator"
        )));
    }
    if task.hold.is_some() || task.tags.iter().any(|tag| tag.trim() == NO_DRAIN_TAG) {
        return Err(refuse(
            "it carries a hold, which keeps its archive with the operator".to_string(),
        ));
    }
    if rt.is_human_crew(task.crew.as_deref()) {
        return Err(refuse(format!(
            "it is assigned to the human crew `{}`",
            task.crew.as_deref().unwrap_or_default()
        )));
    }
    match task.created_by.as_deref().map(str::trim) {
        None | Some("") => {
            return Err(refuse(
                "its creator is not recorded, so it may be the operator's".to_string(),
            ));
        }
        Some(creator) if orbit_types::identity::is_unattributed_actor(creator) => {
            return Err(refuse(format!(
                "it was created by `{creator}`, a human may have created it; its creator is not recorded as a person, so it may be the operator's"
            )));
        }
        Some(creator) if is_human_attributed_task_actor(creator) => {
            return Err(refuse(format!(
                "it was created by `{creator}`, a human; the operator archives it"
            )));
        }
        // A program name was once recorded as a person's, and a stored creator
        // does not say which rule wrote it.
        Some(creator) if is_program_actor(creator) => {
            return Err(refuse(format!(
                "it was created by `{creator}`, a named program that a person may have run \
                 under that name; the operator archives it"
            )));
        }
        // `agent`, `workflow` and bare `human:` name nobody, so they are no
        // longer read as a person's, yet a stored creator does not say what
        // wrote it.
        Some(creator) if matches!(creator, "agent" | "workflow" | "human:") => {
            return Err(refuse(format!(
                "it was created by `{creator}`, an ambiguous label that may have been \
                 written by a person; the operator archives it"
            )));
        }
        Some(_) if task.origin == Some(TaskOrigin::OperatorRequest) => {
            return Err(refuse(
                "it was filed on an operator's request; the operator archives it".to_string(),
            ));
        }
        Some(_) => {}
    }
    if !grant_covers_workspace(rt.stored(), grant)? {
        return Err(refuse(format!(
            "workspace `{}` is not one the cycle's grant covers",
            rt.base().workspace_label()
        )));
    }
    if let Some((run_id, state)) = task::live_local_run_owning(rt.stored(), id)? {
        return Err(refuse(format!("run `{run_id}` still owns it ({state})")));
    }
    let evidence = match &request.evidence {
        Superseding::Commit(revision) => {
            let branch = rt.base().workspace_base_branch();
            let commit = match resolved_commit {
                Some(Ok(commit)) => commit,
                Some(Err(reason)) => return Err(refuse(reason)),
                None => {
                    return Err(OrbitError::Execution(format!(
                        "archive commit `{revision}` was not resolved before locking task `{id}`"
                    )));
                }
            };
            format!("commit `{commit}` on `{branch}`")
        }
        Superseding::DoneTask(done) => {
            if done == id {
                return Err(refuse(
                    "it names itself as the superseding task".to_string(),
                ));
            }
            match task::get_task(rt.stored(), done) {
                Ok(superseding) if superseding.status == TaskStatus::Done => {
                    format!("done task `{done}`")
                }
                Ok(superseding) => {
                    return Err(refuse(format!(
                        "superseding task `{done}` is `{}`, not `done`",
                        superseding.status
                    )));
                }
                Err(OrbitError::NotFound { .. }) => {
                    return Err(refuse(format!("superseding task `{done}` does not exist")));
                }
                Err(error) => return Err(error),
            }
        }
    };
    Ok(format!(
        "Superseded by {evidence}: {} (resident action {})",
        request.reason,
        ticket.resident_action_key()
    ))
}

fn is_commit_revision(evidence: &str) -> bool {
    (7..=40).contains(&evidence.len()) && evidence.chars().all(|c| c.is_ascii_hexdigit())
}

/// The full commit `revision` (hexadecimal) names, when the workspace's base
/// branch contains it, locally or on `origin`.
fn commit_on_base_branch(rt: &Base, revision: &str, branch: &str) -> Result<String, String> {
    let repo = &rt.paths().repo_root;
    let git = |args: &[&str]| {
        run_git(rt.env(), repo, args)
            .map_err(|error| format!("could not read the workspace checkout: {error}"))
    };
    let object = format!("{revision}^{{commit}}");
    let resolved = git(&[
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &object,
    ])?;
    let commit = resolved.stdout.trim();
    if !resolved.success || commit.is_empty() {
        return Err(format!(
            "commit `{revision}` does not resolve in the workspace checkout"
        ));
    }
    for base in [
        format!("refs/remotes/origin/{branch}"),
        format!("refs/heads/{branch}"),
    ] {
        let exists = git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &base,
        ])?;
        if !exists.success {
            continue;
        }
        if matches!(
            git_ancestry(rt.env(), repo, commit, &base)
                .map_err(|error| format!("could not read the workspace checkout: {error}"))?,
            GitAncestry::Ancestor
        ) {
            return Ok(commit.to_string());
        }
    }
    Err(format!(
        "commit `{revision}` is not on the base branch `{branch}`"
    ))
}

/// Refuse a resident's archive while a pull request recorded for the task is
/// open: its delivery may still land. A forge that cannot answer refuses
/// too. An unknown task is the update's own error to report.
pub(super) fn refuse_archive_with_open_pull_request(
    rt: &Host,
    input: &Value,
) -> Result<(), OrbitError> {
    let Some(id) = subject_of(input) else {
        return Ok(());
    };
    let task = match task::get_task(rt.stored(), &id) {
        Ok(task) => task,
        Err(OrbitError::NotFound { .. }) => return Ok(()),
        Err(error) => return Err(error),
    };
    let open = task::open_recorded_pull_requests(rt, &task).map_err(|error| {
        refused(
            "resident_lookup_refused",
            format!("could not verify that task `{id}` has no open pull request: {error}"),
        )
    })?;
    match open.as_slice() {
        [] => Ok(()),
        open => Err(refused(
            REFUSED,
            format!(
                "`archive_superseded` refused for task `{id}`: open pull requests {open:?} are \
                 bound to it"
            ),
        )),
    }
}
