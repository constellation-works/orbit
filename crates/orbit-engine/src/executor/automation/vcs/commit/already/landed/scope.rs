//! Covering-commit scope verification for an already-landed claim.

use orbit_common::OrbitError;
use orbit_common::fs::selector::{anchor_path, overlaps};
use orbit_types::task::{
    CONTEXT_FILES_WIDENED_EVENT, ContextFilesWidening, ContextWideningStep, Task,
};
use orbit_types::workflow::handoff::already_landed_scope_matches;
use orbit_types::workflow::{ValidationOutcome, ValidationRole};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

use super::covering_hunk;
use super::verifier::AlreadyLanded;
use crate::context::RuntimeHostRunSettings;
use crate::context::{RunLifecycle, VcsEnvironment};
use crate::executor::automation::vcs::commit::checkpoint::pinned_object_id;
use crate::executor::automation::vcs::commit::clean_tree::Verifier;
use crate::executor::automation::vcs::commit::no_diff;
use crate::executor::automation::vcs::commit::scope::{self as commit_scope, WideningProvenance};
use crate::executor::automation::vcs::git;

/// What a task scope that differs from the recorded evidence's scope raises.
#[derive(Clone, Copy)]
pub(super) enum ScopeChange {
    /// The implement-side commit step: the agent's evidence is wrong, so the
    /// step fails. Comments appended after capture are the exception: they
    /// make the evidence stale, see [`comments_appended_since`].
    Fails,
    /// The owner's recheck at acceptance or landing: the evidence went stale,
    /// a refusal that parks the run.
    StaleEvidence,
}

/// The task `verify_covering_scope` should see, and the candidate paths to
/// record on the owner's task once the evidence is fully verified.
pub(super) struct AbsorbedAnchors {
    pub(super) task: Task,
    paths: BTreeSet<String>,
}

impl AbsorbedAnchors {
    fn unchanged(task: &Task) -> Self {
        Self {
            task: task.clone(),
            paths: BTreeSet::new(),
        }
    }

    /// Persists the anchors through the delivery commit's governed widening.
    /// A claim host that persists nothing keeps verifying against the local
    /// anchors alone.
    pub(super) fn record<H: RunLifecycle + ?Sized>(
        &self,
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
    ) {
        if self.paths.is_empty() {
            return;
        }
        commit_scope::attribute_candidate_paths(
            host,
            WideningProvenance {
                run_id,
                step: ContextWideningStep::Implement,
                activity: "git_commit",
            },
            &self.paths,
            workspace,
            std::slice::from_ref(task),
            true,
        );
    }
}

/// `None` when the reported scope matches the task, or matches it once the
/// selectors this run's `git_commit` widening appended are removed. `Some`
/// is the task those selectors were removed from, for the scope diagnostic.
///
/// Exact equality is tried first, so a declaration whose evidence already
/// names its files is unchanged. The evidence artifact itself is not rewritten.
pub(super) fn scope_mismatch_after_run_widening<H: RunLifecycle + ?Sized>(
    host: &H,
    reported: &Value,
    task: &Task,
    comments: &[orbit_types::task::TaskComment],
    supplied_regression_from: &[String],
    run_id: &str,
) -> Result<Option<Task>, OrbitError> {
    if already_landed_scope_matches(reported, task, comments, supplied_regression_from) {
        return Ok(None);
    }
    let restored = task_without_run_widening(host, task, run_id)?;
    if already_landed_scope_matches(reported, &restored, comments, supplied_regression_from) {
        return Ok(None);
    }
    Ok(Some(restored))
}

/// Whether `reported` is the scope `task` had when only comments were appended
/// after it was captured: every other key matches, and the reported comments
/// are exactly the first comments of `comments`, with at least one more. A
/// changed, summarized or reordered comment is not an append.
pub(super) fn comments_appended_since(
    reported: &Value,
    task: &Task,
    comments: &[orbit_types::task::TaskComment],
    supplied_regression_from: &[String],
) -> bool {
    let Some(recorded) = reported.get("comments").and_then(Value::as_array) else {
        return false;
    };
    if recorded.len() >= comments.len() {
        return false;
    }
    already_landed_scope_matches(
        reported,
        task,
        &comments[..recorded.len()],
        supplied_regression_from,
    )
}

/// The task with this run's `git_commit` widening selectors removed.
fn task_without_run_widening<H: RunLifecycle + ?Sized>(
    host: &H,
    task: &Task,
    run_id: &str,
) -> Result<Task, OrbitError> {
    let widened = run_widened_selectors(host, &task.id, run_id)?;
    let mut restored = task.clone();
    if !widened.is_empty() {
        restored
            .context_files
            .retain(|selector| !widened.contains(selector));
    }
    Ok(restored)
}

/// Selectors this run appended while committing, from its widening history.
fn run_widened_selectors<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    run_id: &str,
) -> Result<BTreeSet<String>, OrbitError> {
    let history = host.get_task_history(task_id)?;
    let mut selectors = BTreeSet::new();
    for entry in history {
        if entry.event != CONTEXT_FILES_WIDENED_EVENT {
            continue;
        }
        let Some(widening) = ContextFilesWidening::from_entry(&entry) else {
            continue;
        };
        if widening.run_id != run_id || widening.activity != "git_commit" {
            continue;
        }
        selectors.extend(widening.selectors);
    }
    Ok(selectors)
}

/// Anchors for an empty declaration whose resumed candidate is absorbed by
/// `covering`. The task carries them in memory only; any declaration that
/// already has selectors is left unchanged, so a mixed or stale scope keeps
/// today's refusal.
pub(super) fn task_with_absorbed_anchors<H: RunLifecycle + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    task: &Task,
    workspace: &Path,
    run_id: &str,
    tested_head: &str,
    covering: &str,
) -> Result<AbsorbedAnchors, OrbitError> {
    let Some(candidate) = resumed_absorbed_candidate(host, run_id, tested_head)? else {
        return Ok(AbsorbedAnchors::unchanged(task));
    };
    let Some(paths) = commit_scope::absorbed_candidate_anchors(
        &host.run_settings().execution.delivery,
        workspace,
        &candidate,
        covering,
    )?
    else {
        return Ok(AbsorbedAnchors::unchanged(task));
    };
    if !task.context_files.is_empty() {
        return Ok(AbsorbedAnchors::unchanged(task));
    }
    let mut anchored = task.clone();
    anchored.context_files = anchor_selectors(&paths).into_iter().collect();
    Ok(AbsorbedAnchors {
        task: anchored,
        paths: paths.into_iter().collect(),
    })
}

/// Sorted `file:` selectors for repository-relative candidate paths.
fn anchor_selectors(paths: &[String]) -> BTreeSet<String> {
    let mut selectors = BTreeSet::new();
    for path in paths {
        let relative = path.strip_prefix("./").unwrap_or(path.as_str());
        if relative.is_empty() {
            continue;
        }
        selectors.insert(format!("file:{relative}"));
    }
    selectors
}

/// This run's resumed candidate when resumption found it already on the
/// tested head. Any other resume, including a note in task history, is not
/// a candidate.
fn resumed_absorbed_candidate<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    tested_head: &str,
) -> Result<Option<String>, OrbitError> {
    let Some(state) = host.read_run_state(run_id)? else {
        return Ok(None);
    };
    if state.run_id != run_id {
        return Ok(None);
    }
    let Some(resume) = state
        .pipeline
        .get("resume_candidate")
        .filter(|value| value.is_object())
    else {
        return Ok(None);
    };
    if resume.get("reason_code").and_then(Value::as_str) != Some("already_on_base") {
        return Ok(None);
    }
    if resume.get("base_sha").and_then(Value::as_str) != Some(tested_head) {
        return Ok(None);
    }
    let Some(source_sha) = resume.get("source_sha").and_then(Value::as_str) else {
        return Ok(None);
    };
    Ok(pinned_object_id(source_sha).ok())
}

/// Refusal for a report whose `scope` is not the task's current scope. It
/// names the first differing key (sorted) so a report copied from `task.show`
/// is not mistaken for a substantive task edit. Only key names appear; task
/// content never does.
pub(super) fn scope_changed(reported: &Value, expected: &Value) -> String {
    let (reported, expected) = (reported.as_object(), expected.as_object());
    let mut keys: Vec<&String> = reported
        .into_iter()
        .chain(expected)
        .flat_map(|scope| scope.keys())
        .collect();
    keys.sort();
    keys.dedup();
    let differing = keys
        .into_iter()
        .find(|key| reported.and_then(|s| s.get(*key)) != expected.and_then(|s| s.get(*key)));
    let mut message = String::from("task scope changed");
    match differing {
        Some(key) => message.push_str(&format!(" at scope.{key}")),
        None => message.push_str("; scope must be a JSON object"),
    }
    message.push_str("; revalidate the current requirements, selectors and comments");
    if differing.is_some_and(|key| key == "comments") {
        message.push_str(
            "; scope.comments must list the task's comments with only `at`, `by` and `message` per comment (drop receipt fields such as `operation_id` that task.show adds, and copy each `message` from a `fields: [\"comments\"]` read)",
        );
    }
    message
}

/// Field-contract reminders for a report that failed to decode. Type and role
/// mistakes are located structurally, since serde's message names neither the
/// field nor, under `flatten`, the accepted role vocabulary.
pub(super) fn shape_hints(diagnostic: &str, content: &[u8]) -> String {
    let mut hints = String::new();
    if diagnostic.contains("missing field `command`") {
        hints.push_str("; each validation[] element must flatten command, outcome, role, and log_artifact as sibling fields");
    }
    let Ok(report) = serde_json::from_slice::<Value>(content) else {
        return hints;
    };
    if report["criteria_evidence"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| !item.is_string()))
    {
        hints.push_str("; criteria_evidence must be an array of non-empty strings, one per acceptance criterion in order");
    }
    let unknown_role = report["validation"].as_array().is_some_and(|checks| {
        checks.iter().any(|check| {
            check
                .get("role")
                .is_some_and(|role| serde_json::from_value::<ValidationRole>(role.clone()).is_err())
        })
    });
    if unknown_role {
        hints.push_str("; validation[] role must be one of required, expected_failure, excluded, superseded, diagnostic (a workspace-required command is covered by a passed, exit-0 entry labelled required or diagnostic)");
    }
    let unknown_outcome = report["validation"].as_array().is_some_and(|checks| {
        checks.iter().any(|check| {
            check.get("outcome").is_some_and(|outcome| {
                serde_json::from_value::<ValidationOutcome>(outcome.clone()).is_err()
            })
        })
    });
    if unknown_outcome {
        hints.push_str("; validation[] outcome must be one of passed, failed, denied, not_run (use failed, with role expected_failure, for a negative control)");
    }
    hints
}

pub(super) fn verify_covering_scope(
    process_env: &dyn VcsEnvironment,
    task: &Task,
    workspace: &Path,
    covering: &str,
    head: &str,
) -> Result<(), OrbitError> {
    let canonical_workspace = workspace
        .canonicalize()
        .map_err(|_| AlreadyLanded::refused("workspace is unavailable"))?;
    // An anchor absent from the filesystem is held until the covering
    // commit's own diff is read: a regular file that commit deleted is
    // legitimately absent.
    let mut absent_anchors = Vec::new();
    for selector in &task.context_files {
        let anchor =
            anchor_path(selector).map_err(|error| AlreadyLanded::refused(error.to_string()))?;
        match canonical_workspace.join(&anchor).canonicalize() {
            Ok(resolved) if resolved.starts_with(&canonical_workspace) => {}
            Ok(_) => {
                return Err(AlreadyLanded::refused(
                    "scope anchor is outside the tested workspace",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                absent_anchors.push((selector, anchor, error));
            }
            Err(error) => return Err(unavailable_anchor_refused(selector, &anchor, error)),
        }
    }
    if task.context_files.is_empty() {
        return Err(AlreadyLanded::refused(
            "covering scope is empty or changed since landing; reconcile and revalidate before delivery",
        ));
    }
    let changed = git::git_output_exact_paths(
        process_env,
        workspace,
        &[
            "--no-replace-objects",
            "diff",
            "--name-only",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=none",
            "-z",
            covering,
            head,
            "--",
        ],
    )?;
    let delivered = git::git_output_exact_paths(
        process_env,
        workspace,
        &[
            "--no-replace-objects",
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=none",
            "-r",
            "--first-parent",
            "-m",
            "-z",
            covering,
            "--",
        ],
    )?;
    if let Some(path) = changed
        .unrepresentable
        .first()
        .or(delivered.unrepresentable.first())
    {
        return Err(covering_path_refused(path, "Git path is not UTF-8"));
    }
    for (selector, anchor, error) in absent_anchors {
        if !deleted_by_covering(
            process_env,
            workspace,
            &canonical_workspace,
            &anchor,
            covering,
            head,
            &delivered.paths,
        )? {
            return Err(unavailable_anchor_refused(selector, &anchor, error));
        }
    }
    let in_scope = |path: &str| {
        task.context_files
            .iter()
            .any(|selector| overlaps(selector, path))
    };
    if let Some(path) = changed
        .paths
        .iter()
        .find(|path| in_scope(path) && !delivered.paths.contains(path))
    {
        return Err(covering_path_refused(
            path,
            "the file changed after landing",
        ));
    }
    let mut scoped_delivery = delivered
        .paths
        .iter()
        .filter(|path| in_scope(path))
        .peekable();
    if scoped_delivery.peek().is_none() {
        return Err(AlreadyLanded::refused(
            "covering commit did not change the task's declared scope",
        ));
    }
    if head != covering {
        for path in scoped_delivery {
            let head_changed = changed.paths.contains(path);
            if !covering_hunk::covering_hunks_survive(
                process_env,
                workspace,
                covering,
                head,
                path,
                head_changed,
            )
            .map_err(|error| covering_path_refused(path, error))?
            {
                return Err(covering_path_refused(
                    path,
                    "the file changed after landing",
                ));
            }
        }
    }
    Ok(())
}

/// Whether an anchor missing from the workspace is a regular file the
/// covering commit deleted and neither the covering tree nor `head` has.
///
/// The anchor must be a relative, lexically contained path whose nearest
/// existing ancestor resolves inside the workspace, and it must be named
/// exactly by the covering commit's own delivered paths. A moved file, a
/// directory or an anchor the covering commit never touched is not evidence.
/// A path the covering commit renamed away is a move, which stays refused, and
/// so is an incomplete rename check (Git skipped detection past its limit).
fn deleted_by_covering(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    canonical_workspace: &Path,
    anchor: &Path,
    covering: &str,
    head: &str,
    delivered: &[String],
) -> Result<bool, OrbitError> {
    let contained = anchor.is_relative()
        && anchor
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
    let Some(path) = anchor.to_str().filter(|_| contained) else {
        return Ok(false);
    };
    if !delivered.iter().any(|delivered| delivered == path) {
        return Ok(false);
    }
    let existing_ancestor = canonical_workspace
        .join(anchor)
        .ancestors()
        .skip(1)
        .find_map(|ancestor| ancestor.canonicalize().ok());
    if !existing_ancestor.is_some_and(|ancestor| ancestor.starts_with(canonical_workspace)) {
        return Ok(false);
    }
    if !commit_scope::regular_preimage(process_env, workspace, covering, path)? {
        return Ok(false);
    }
    // Delete-and-add is how Git reports a move once renames are off, so a
    // rename source is a move, not a deletion. With `--name-status -z`, Git
    // emits status, source, destination records; parse the status separately
    // so a filename such as `R100` cannot be mistaken for a status field.
    let rename_args = [
        "--no-replace-objects",
        "diff-tree",
        "--root",
        "--no-commit-id",
        "--name-status",
        "--find-renames",
        "--diff-filter=R",
        "--no-relative",
        "--ignore-submodules=none",
        "-r",
        "--first-parent",
        "-m",
        "-z",
        covering,
    ];
    let renames = git::git_run_bytes(process_env, workspace, &rename_args, None)?;
    if renames.timed_out {
        return Err(git::git_timeout_error(
            workspace,
            &rename_args,
            renames.timeout_ms,
            &renames.stderr,
        ));
    }
    if !renames.success {
        return Err(git::git_failure_error(
            workspace,
            &rename_args,
            renames.exit_code,
            &renames.stderr,
        ));
    }
    // Past `diff.renameLimit` Git exits zero with partial or empty stdout and
    // only warns on stderr, so an empty answer would read as "no rename".
    // The runner pins `LC_ALL=C`, which keeps the warning text stable.
    if rename_detection_skipped(&renames.stderr) {
        return Ok(false);
    }
    let renames = renames.stdout;
    if rename_output_contains_path(&renames, path.as_bytes()) != Some(false) {
        return Ok(false);
    }
    for revision in [covering, head] {
        let entry = git::git_output(
            process_env,
            workspace,
            &[
                "--no-replace-objects",
                "--literal-pathspecs",
                "ls-tree",
                revision,
                "--",
                path,
            ],
        )?;
        if !entry.trim().is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether Git's stderr says it skipped exhaustive rename detection, which
/// leaves the rename answer incomplete.
fn rename_detection_skipped(stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    stderr.contains("rename detection was skipped") || stderr.contains("diff.renamelimit")
}

/// Whether a NUL-delimited `diff-tree --name-status -z --diff-filter=R`
/// response names `path` as either side of a rename. Malformed records are
/// ambiguous and return `None`, which keeps deletion proof conservative. A
/// non-empty response must end with Git's terminating NUL; a destination
/// present without that terminator is truncated and returns `None`.
fn rename_output_contains_path(output: &[u8], path: &[u8]) -> Option<bool> {
    if output.is_empty() {
        return Some(false);
    }
    if !output.ends_with(&[0]) {
        return None;
    }

    let mut fields = output.split(|byte| *byte == 0).peekable();
    let mut saw_record = false;
    let mut found = false;
    while let Some(status) = fields.next() {
        if status.is_empty() {
            return (saw_record && fields.next().is_none()).then_some(found);
        }
        saw_record = true;

        let score = status.strip_prefix(b"R")?;
        if score.is_empty() || score.len() > 3 || !score.iter().all(u8::is_ascii_digit) {
            return None;
        }
        let score = std::str::from_utf8(score).ok()?.parse::<u8>().ok()?;
        if score > 100 {
            return None;
        }

        let source = fields.next()?;
        let destination = fields.next()?;
        if source.is_empty() || destination.is_empty() {
            return None;
        }
        found |= source == path || destination == path;
    }
    Some(found)
}

fn covering_path_refused(path: &str, reason: impl std::fmt::Display) -> OrbitError {
    AlreadyLanded::refused(format!(
        "cannot verify coverage for {path:?} ({reason}). Check the acceptance criteria on the pinned current HEAD and deliver any missing change. If the current tree satisfies the task, run all required validation there and attach {} with schema_version 1, task_id, run_id, tested_head, reason and validation entries with command, zero exit_code and log_artifact. Attach each log with its run_id, tested_head, command, zero exit_code and output",
        no_diff::ARTIFACT,
    ))
}

/// Refusal for a task selector whose anchor does not resolve in the tested
/// workspace, typically a file a later commit moved. The diagnostic names the
/// selector and its relative anchor; the operator instruction stays one clause.
/// The selector is not remapped here: the operator reconciles it.
fn unavailable_anchor_refused(
    selector: &str,
    anchor: &Path,
    reason: impl std::fmt::Display,
) -> OrbitError {
    AlreadyLanded::refused(format!(
        "scope anchor is unavailable for selector {selector:?} (anchor {:?}: {reason}); reconcile the task selectors",
        anchor.to_string_lossy()
    ))
}
