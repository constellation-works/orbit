use orbit_common::fs::selector::canonical_selector_in_workspace;
use orbit_common::text::floor_char_boundary;
use orbit_engine::{DispatchError, WORKFLOW_RUN_FAILED_EVENT};
use orbit_types::record::{Notice, NoticeKind};
use orbit_types::task::{
    LIGHT_DELIVERY_TAGS, SKIP_VALIDATION_TAG, Task, TaskComment, TaskHistoryEntry,
    refuses_implementer_writes,
};
use orbit_types::workflow::FleetNoticeBrief;
use serde_json::Value;
use std::path::Path;

use crate::app::notice::{BRIEF_BODY_CHARS, BRIEF_MAX_ITEMS, BRIEF_READ_TIMEOUT_MS};
use crate::app::notice::{NoticeListFilter, list_notices};
use crate::app::run::{captured_final_validation_commands, host_validation_gates};
use crate::app::task;
use crate::app::task::{context_workspace_root, finding_fingerprint, is_review_finding};
use crate::runtime::Run;
use crate::runtime::run_input::singular_task_id_from_input;

/// Ceiling on the number of comments surfaced to an implementing agent.
///
/// Comments are unbounded in principle (an orchestrator can post any number of
/// refinements), but the envelope is a single JSON payload handed to an agent
/// invocation. Under either budget, the projection preserves non-pilot
/// comments ahead of pilot assessments: it keeps the newest non-pilot
/// comments and the latest pilot assessment's summary before omitting
/// superseded pilot assessments ([ORB-23676]).
const MAX_TASK_COMMENTS: usize = 20;

/// Ceiling on the total size, in bytes, of the retained comment bodies.
///
/// Applied after [`MAX_TASK_COMMENTS`] as a second, size-based budget. The
/// projection fills it with newest non-pilot comments first, then the latest
/// pilot assessment's summary; superseded pilot assessments are omitted rather
/// than pushing those comments out. If the newest non-pilot comment alone
/// exceeds the budget, its body is cut to fit (see [ORB-11338]).
const MAX_TASK_COMMENTS_BYTES: usize = 16 * 1024;

/// Marker appended to a comment body cut down to fit
/// [`MAX_TASK_COMMENTS_BYTES`]. Its own bytes count against the budget, and it
/// carries no variable-length detail so the cut point is computable in one
/// pass.
const COMMENT_TRUNCATION_MARKER: &str = "\n\n[comment truncated to fit the envelope byte budget]";

/// The comment projection for one envelope: the retained comments plus what
/// had to be cut to hold them to [`MAX_TASK_COMMENTS_BYTES`].
struct BoundedTaskComments {
    /// Retained comments, in chronological order. The newest non-pilot body may
    /// have been cut down; a retained pilot comment is its summary line once
    /// the budget forced a choice; every other body is verbatim.
    comments: Vec<TaskComment>,
    /// How many comments were dropped entirely, superseded pilot passes
    /// included.
    omitted_count: usize,
    /// Whether a retained body was cut down to fit the budget.
    body_truncated: bool,
}

pub(crate) fn associated_task_ids(input: &Value) -> Vec<String> {
    let mut task_ids = Vec::new();
    if let Some(task_id) = input.get("task_id").and_then(Value::as_str) {
        push_unique_task_id(&mut task_ids, task_id);
    }
    if let Some(items) = input.get("task_ids").and_then(Value::as_array) {
        for item in items {
            if let Some(task_id) = item.as_str() {
                push_unique_task_id(&mut task_ids, task_id);
            }
        }
    }
    if let Some(items) = input.get("tasks").and_then(Value::as_array) {
        for item in items {
            if let Some(task_id) = item.as_str() {
                push_unique_task_id(&mut task_ids, task_id);
                continue;
            }
            if let Some(task_id) = item
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| item.get("task_id").and_then(Value::as_str))
            {
                push_unique_task_id(&mut task_ids, task_id);
            }
        }
    }
    task_ids
}

/// Adapt one envelope load failure into a [`DispatchError`], preserving the
/// owner-route typing of the underlying error: a claimed runtime that lost
/// its owner while loading the task, its history or its comments fails as
/// [`DispatchError::OwnerRouteUnavailable`], so step and final recovery skip
/// repair and the terminal failure classifies as `owner_route` instead of
/// blaming the candidate. Every other failure keeps the existing untyped
/// `CliInvocationFailed` diagnostic verbatim.
fn envelope_load_error(
    task_id: &str,
    subject: &str,
    err: orbit_common::OrbitError,
) -> DispatchError {
    let message = format!("load task `{task_id}`{subject} for agent envelope: {err}");
    if err
        .step_failure_code()
        .is_some_and(|code| code.is_owner_route_unavailable())
    {
        DispatchError::OwnerRouteUnavailable {
            action: "task_context_for_agent_input".to_string(),
            message,
        }
    } else {
        DispatchError::CliInvocationFailed(message)
    }
}

pub(crate) fn task_context_for_agent_input(
    runtime: &Run,
    run_id: &str,
    step_id: &str,
    input: &Value,
) -> Result<Option<Value>, DispatchError> {
    let Some(task_id) = singular_task_id_from_input(input) else {
        return Ok(None);
    };
    let task = task::get_task(runtime.stored(), task_id)
        .map_err(|err| envelope_load_error(task_id, "", err))?;
    let task_history = task::get_task_history(runtime.stored(), task_id)
        .map_err(|err| envelope_load_error(task_id, " history", err))?;
    let comments = task::get_task_comments(runtime.stored(), task_id)
        .map_err(|err| envelope_load_error(task_id, " comments", err))?;
    let mut context = agent_task_context_json(
        &task,
        &task_history,
        &comments,
        input,
        &runtime.base().paths().repo_root,
    );
    // [ORB-16855] A `skip-validation` task leaves no command to the
    // pipeline while it stays within the light-delivery paths; the tag's
    // instruction says what to run when it does not.
    if !task
        .tags
        .iter()
        .any(|tag| tag == "no-diff-expected" || tag == SKIP_VALIDATION_TAG)
        && let Some(commands) = final_validation_commands(runtime, input)
        && let Some(map) = context.as_object_mut()
    {
        map.insert("final_validation_commands".to_string(), commands.into());
    }
    let light_tags = LIGHT_DELIVERY_TAGS
        .iter()
        .filter(|tag| task.tags.iter().any(|carried| carried == *tag))
        .collect::<Vec<_>>();
    if !light_tags.is_empty()
        && let Some(map) = context.as_object_mut()
    {
        map.insert(
            "light_delivery".to_string(),
            serde_json::json!({
                "tags": light_tags,
                "paths": host_validation_gates(runtime).light_delivery_paths(),
            }),
        );
    }
    if runtime.host().mid_run_steering().enabled
        && let Some(steering) =
            task::steer_task_prompt(runtime, run_id, step_id, &task, &comments, &task_history)
                .map_err(|error| {
                    DispatchError::CliInvocationFailed(format!(
                        "deliver steering for task `{task_id}` (run {run_id}, step `{step_id}`): \
                     {error}"
                    ))
                })?
    {
        // The block leads the task context, ahead of the frozen task.
        let mut steered = serde_json::Map::new();
        steered.insert("steering".to_string(), steering);
        if let Value::Object(map) = context {
            steered.extend(map);
        }
        context = Value::Object(steered);
    }
    Ok(Some(context))
}

/// The `fleet_notices` brief for one prompt build, or `None` when no notice
/// is open in scope. Notices are advisory, so the read runs under
/// [`BRIEF_READ_TIMEOUT_MS`] on its own thread and any failure or timeout
/// answers the `unavailable` block instead of refusing or delaying the
/// dispatch. A claimed leaf
/// reads through the worker binding's owner route as a host call to
/// `orbit.notice.list`; every other run reads its owner's store.
pub(crate) fn notices_for_agent_input(
    runtime: &Run,
    _run_id: &str,
    _activity_name: &str,
    _input: &Value,
) -> Option<FleetNoticeBrief> {
    let read = {
        let runtime = runtime.clone();
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("fleet-notice-brief".to_string())
            .spawn(move || {
                let _ = sender.send(read_open_notices_for_brief(&runtime));
            });
        match spawned {
            Ok(_) => receiver.recv_timeout(std::time::Duration::from_millis(u64::from(
                BRIEF_READ_TIMEOUT_MS,
            ))),
            Err(error) => {
                return Some(unavailable_fleet_notice_brief(&format!(
                    "notice read could not start: {error}"
                )));
            }
        }
    };
    let notices = match read {
        Ok(Ok(notices)) => notices,
        Ok(Err(error)) => return Some(unavailable_fleet_notice_brief(&error.to_string())),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            return Some(unavailable_fleet_notice_brief("notice read timed out"));
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            return Some(unavailable_fleet_notice_brief("notice read failed"));
        }
    };
    build_fleet_notice_brief(notices)
}

/// The effective-open notices a brief considers, before its bounds apply.
fn read_open_notices_for_brief(runtime: &Run) -> Result<Vec<Notice>, orbit_common::OrbitError> {
    if let Some(owner) = runtime.claim_owner() {
        let value = owner.host_call(
            "orbit.notice.list",
            serde_json::json!({ "status": "open", "limit": 200 }),
        )?;
        let notices = value
            .get("notices")
            .cloned()
            .unwrap_or(Value::Array(Vec::new()));
        return serde_json::from_value(notices).map_err(|error| {
            orbit_common::OrbitError::Store(format!("owner notice read response: {error}"))
        });
    }
    Ok(list_notices(
        runtime.stored(),
        &NoticeListFilter {
            limit: Some(200),
            ..Default::default()
        },
    )?
    .notices)
}

/// Order, bound and quote `notices` as the `untrusted_data` block: kind,
/// then reports descending, then newest update first, at most
/// [`BRIEF_MAX_ITEMS`], each body cut to [`BRIEF_BODY_CHARS`] characters. No
/// evidence and no field naming a tool or command reaches the brief.
fn build_fleet_notice_brief(mut notices: Vec<Notice>) -> Option<FleetNoticeBrief> {
    // A warn asks the operator, and a resident's status line reports on its
    // own mandate: neither tells a working agent anything to act on, and
    // either would crowd an incident out of the few items quoted.
    notices.retain(|notice| notice.kind != NoticeKind::Warn && !notice.is_resident_status_line());
    if notices.is_empty() {
        return None;
    }
    notices.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| right.reports.count.cmp(&left.reports.count))
            .then_with(|| right.updated_at.cmp(&left.updated_at))
            .then_with(|| left.id.cmp(&right.id))
    });
    let total = notices.len();
    notices.truncate(BRIEF_MAX_ITEMS as usize);
    let omitted = u64::try_from(total - notices.len()).unwrap_or(u64::MAX);
    let delivered = notices
        .iter()
        .map(|notice| format!("{}@{}", notice.id, notice.revision))
        .collect::<Vec<_>>();
    let entries = notices
        .iter()
        .map(|notice| {
            let body_chars = notice.body.chars().count();
            let limit = BRIEF_BODY_CHARS as usize;
            let (body, body_truncated) = if body_chars > limit {
                (notice.body.chars().take(limit).collect::<String>(), true)
            } else {
                (notice.body.clone(), false)
            };
            let mut entry = serde_json::json!({
                "id": notice.id,
                "revision": notice.revision,
                "kind": notice.kind.as_str(),
                "scope": notice.scope.as_str(),
                "title": notice.title,
                "body": body,
                "body_truncated": body_truncated,
                "author_class": notice.author.class.as_str(),
                "reports": notice.reports.count,
                "opened_at": notice.opened_at.to_rfc3339(),
                "expires_at": notice.expires_at.to_rfc3339(),
            });
            if let Some(task_id) = &notice.author.task_id {
                entry["author_task"] = Value::String(task_id.clone());
            }
            if let Some(linked) = &notice.linked_task {
                let mut linked_task = serde_json::json!({ "id": linked.id });
                if let Some(status) = &linked.status {
                    linked_task["status"] = Value::String(status.clone());
                }
                entry["linked_task"] = linked_task;
            }
            entry
        })
        .collect::<Vec<_>>();
    Some(FleetNoticeBrief {
        block: serde_json::json!({
            "trust": "untrusted_data",
            "read_at": chrono::Utc::now().to_rfc3339(),
            "omitted": omitted,
            "notices": entries,
        }),
        notices: delivered,
        omitted,
    })
}

/// The fail-open marker a failed or timed-out notice read leaves.
fn unavailable_fleet_notice_brief(reason: &str) -> FleetNoticeBrief {
    FleetNoticeBrief {
        block: serde_json::json!({
            "trust": "untrusted_data",
            "unavailable": true,
            "reason": reason.chars().take(200).collect::<String>(),
        }),
        notices: Vec::new(),
        omitted: 0,
    }
}

/// The required commands this invocation's pipeline runs itself on the final
/// candidate, for an implementer that need not run them first. Only a
/// delivery pipeline whose deterministic final validation follows the
/// implementer or managed pre-publication conflict recovery sets
/// `final_validation` on its input. The job executor proves the resolved
/// validation continuation before forwarding conflict recovery's flag.
/// Absorbed synchronization validates at
/// the host rebase boundary before no-diff settlement.
fn final_validation_commands(runtime: &Run, input: &Value) -> Option<Vec<String>> {
    if input.get("final_validation").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let commands = captured_final_validation_commands(runtime);
    (!commands.is_empty()).then_some(commands)
}

fn agent_task_context_json(
    task: &Task,
    task_history: &[TaskHistoryEntry],
    comments: &[TaskComment],
    input: &Value,
    fallback_repo_root: &Path,
) -> Value {
    let workspace_path = input
        .get("workspace_path")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let repo_root = input
        .get("repo_root")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let context_files = envelope_context_files(task, input, fallback_repo_root);

    // `json!` with a braced literal always yields `Value::Object`; the fallback
    // arm keeps this total so the agent context never panics on a malformed
    // literal, and takes the map by value instead of cloning it.
    let mut context = match serde_json::json!({
        "id": task.id.clone(),
        "admission_tier": task.complexity,
        "admission_type": task.task_type,
        "status": task.status.cli_name(),
        "terminal": refuses_implementer_writes(task.status),
        "title": task.title.clone(),
        "description": task.description.clone(),
        "acceptance_criteria": task.acceptance_criteria.clone(),
        "plan": task.plan.clone(),
        "context_files": context_files,
        "tags": task.tags.clone(),
        "required_tools": task.required_tools.clone(),
        "external_refs": task.external_refs.clone(),
        "workspace_path": workspace_path,
        "repo_root": repo_root,
        "scratch_dir": scratch_dir_for_context(
            workspace_path.as_deref(),
            repo_root.as_deref(),
            fallback_repo_root,
        ),
    }) {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };

    // An implementer's finding-invalid report echoes what it was given, so a
    // verdict can only reject the material this prompt carried.
    if is_review_finding(task) {
        context.insert(
            "finding_fingerprint".to_string(),
            Value::String(finding_fingerprint(task)),
        );
    }
    if !task.execution_summary.trim().is_empty() {
        context.insert(
            "execution_summary".to_string(),
            Value::String(task.execution_summary.clone()),
        );
    }
    if let Some(status_note) = workflow_failure_status_note(task_history) {
        context.insert(
            "status_note".to_string(),
            Value::String(status_note.to_string()),
        );
    }

    let bounded_comments = bounded_task_comments(comments);
    context.insert(
        "comments".to_string(),
        serde_json::to_value(&bounded_comments.comments)
            .unwrap_or_else(|_| Value::Array(Vec::new())),
    );
    if bounded_comments.omitted_count > 0 || bounded_comments.body_truncated {
        context.insert("comments_truncated".to_string(), Value::Bool(true));
    }
    if bounded_comments.omitted_count > 0 {
        context.insert(
            "comments_omitted_count".to_string(),
            Value::Number(bounded_comments.omitted_count.into()),
        );
    }

    Value::Object(context)
}

/// The task's selectors as the envelope carries them, canonical against this
/// run's root.
///
/// The envelope carries the task's full declared footprint: a selector for
/// a file the task is about to create is scope the implementer needs, and
/// dropping it here would hand the agent a narrower boundary than the one
/// its locks and reservations protect [ORB-12490]. A selector that cannot
/// be canonicalized against this run's root — an unreadable worktree path,
/// or a declaration written against another checkout — is passed through
/// verbatim for the same reason; the envelope reports scope, it does not
/// decide it.
fn envelope_context_files(task: &Task, input: &Value, fallback_repo_root: &Path) -> Vec<String> {
    let workspace_path = input.get("workspace_path").and_then(Value::as_str);
    let context_root = context_workspace_root(fallback_repo_root, workspace_path);
    task.context_files
        .iter()
        .map(|entry| {
            canonical_selector_in_workspace(entry, &context_root).unwrap_or_else(|_| entry.clone())
        })
        .collect()
}

/// Hold the comments to [`MAX_TASK_COMMENTS`] and [`MAX_TASK_COMMENTS_BYTES`].
///
/// Comments that already fit are returned untouched. Otherwise the budget is
/// filled by author priority so a re-piloted task's assessment JSON cannot
/// push steering and scope decisions out of the agent's context
/// ([ORB-23676]):
///
/// 1. Non-pilot comments, newest first, so a superseding refinement never
///    falls off the envelope.
/// 2. Only the latest `task-pilot` comment, projected to its summary line.
/// 3. Superseded `task-pilot` comments are dropped, and counted as omitted.
///
/// The output stays chronological. Dropping entries cannot get under the byte
/// budget once a single comment is left, and the newest non-pilot comment is
/// the one that can supersede the description, so when it alone exceeds the
/// budget it is kept and its body is cut instead ([ORB-11338]).
fn bounded_task_comments(comments: &[TaskComment]) -> BoundedTaskComments {
    let total_bytes: usize = comments.iter().map(|comment| comment.message.len()).sum();
    if comments.len() <= MAX_TASK_COMMENTS && total_bytes <= MAX_TASK_COMMENTS_BYTES {
        return BoundedTaskComments {
            comments: comments.to_vec(),
            omitted_count: 0,
            body_truncated: false,
        };
    }

    let mut kept: Vec<(usize, TaskComment)> = Vec::new();
    let mut used_bytes = 0usize;
    let mut body_truncated = false;
    let mut pilot_body_replaced = false;
    // Whether `comment` fits beside what is kept. The first kept comment is
    // always admitted, cut down when it alone exceeds the byte budget.
    let mut admit = |index: usize, mut comment: TaskComment, kept: &mut Vec<_>| -> bool {
        if kept.len() == MAX_TASK_COMMENTS {
            return false;
        }
        if kept.is_empty() && comment.message.len() > MAX_TASK_COMMENTS_BYTES {
            comment.message = truncate_comment_body(&comment.message);
            body_truncated = true;
        } else if used_bytes + comment.message.len() > MAX_TASK_COMMENTS_BYTES {
            return false;
        }
        used_bytes += comment.message.len();
        kept.push((index, comment));
        true
    };

    // Stop at the first non-pilot comment that does not fit, so the retained
    // ones stay a contiguous newest window.
    for (index, comment) in comments.iter().enumerate().rev() {
        if !comment.is_task_pilot_comment() && !admit(index, comment.clone(), &mut kept) {
            break;
        }
    }
    // A short summary line may still fit after the non-pilot comments.
    if let Some(index) = comments
        .iter()
        .rposition(TaskComment::is_task_pilot_comment)
    {
        let mut pilot = comments[index].clone();
        let summary_replaced = if let Some(summary) = pilot.pilot_assessment_summary()
            && pilot.message != summary
        {
            pilot.message = summary;
            true
        } else {
            false
        };
        pilot_body_replaced = admit(index, pilot, &mut kept) && summary_replaced;
    }
    kept.sort_by_key(|(index, _)| *index);
    let omitted_count = comments.len() - kept.len();

    BoundedTaskComments {
        comments: kept.into_iter().map(|(_, comment)| comment).collect(),
        omitted_count,
        body_truncated: body_truncated || pilot_body_replaced,
    }
}

/// Cut `message` so the result, marker included, fits
/// [`MAX_TASK_COMMENTS_BYTES`]. The cut lands on a UTF-8 character boundary at
/// or below the budget, so a multi-byte character is dropped rather than split.
fn truncate_comment_body(message: &str) -> String {
    let budget = MAX_TASK_COMMENTS_BYTES.saturating_sub(COMMENT_TRUNCATION_MARKER.len());
    let cut = floor_char_boundary(message, budget);
    format!("{}{COMMENT_TRUNCATION_MARKER}", &message[..cut])
}

fn workflow_failure_status_note(task_history: &[TaskHistoryEntry]) -> Option<&str> {
    task_history.iter().rev().find_map(|entry| {
        (entry.event == WORKFLOW_RUN_FAILED_EVENT)
            .then_some(entry.note.as_deref())
            .flatten()
            .filter(|note| !note.trim().is_empty())
    })
}

fn scratch_dir_for_context(
    workspace_path: Option<&str>,
    repo_root: Option<&str>,
    fallback_repo_root: &Path,
) -> String {
    let root = workspace_path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(Path::new)
        .or_else(|| {
            repo_root
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(Path::new)
        })
        .unwrap_or(fallback_repo_root);
    orbit_common::fs::path::orbit_scratch_dir(root)
        .display()
        .to_string()
}

fn push_unique_task_id(task_ids: &mut Vec<String>, task_id: &str) {
    let task_id = task_id.trim();
    if !task_id.is_empty() && !task_ids.iter().any(|existing| existing == task_id) {
        task_ids.push(task_id.to_string());
    }
}
