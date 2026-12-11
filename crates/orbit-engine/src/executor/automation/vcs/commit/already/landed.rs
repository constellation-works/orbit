//! Conservative revalidation of a task's existing delivery. The worker's
//! structured report is a claim; Git identity, scope, and captured checks must
//! agree before the pipeline can skip creating a new delivery.
//!
//! `covering_task_id` names this task (same-task retry) or a sibling whose
//! covering commit already landed the required change on the pinned HEAD.
//!
//! When this run's resumed candidate is already that covering commit's
//! content, an empty declaration is widened from the candidate's own paths
//! before the covering-scope check. The empty-scope refusal stays when no
//! such candidate is absorbed.

mod covering_hunk;

use orbit_common::OrbitError;
use orbit_common::fs::selector::{anchor_path, overlaps};
use orbit_types::task::{
    CONTEXT_FILES_WIDENED_EVENT, ContextFilesWidening, ContextWideningStep, Task,
};
use orbit_types::workflow::handoff::{
    AlreadyLandedEvidence as Evidence, already_landed_scope as scope, already_landed_scope_matches,
};
use orbit_types::workflow::{DeliveryRefusal, ValidationOutcome, ValidationRole};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use crate::context::{HostEnvironment, RunLifecycle, RuntimeHostProcessEnvironment};
use crate::executor::automation::vcs::commit::checkpoint::pinned_object_id;
use crate::executor::automation::vcs::commit::clean_tree::{Specification, Verifier};
use crate::executor::automation::vcs::commit::no_diff;
use crate::executor::automation::vcs::commit::scope::{self as commit_scope, WideningProvenance};
use crate::executor::automation::vcs::delivery_marker::delivery_markers;
use crate::executor::automation::vcs::git;
use crate::executor::automation::vcs::retry_lineage::{
    LineageStep, LineageStop, RETRY_LINEAGE_MAX_HOPS, RetryLineage,
};

pub(in crate::executor::automation::vcs::commit) const ARTIFACT: &str = "already-landed.json";

/// Checkpoint decision for a verified covering delivery.
pub(in crate::executor::automation::vcs::commit) const DECISION: &str = "verified_already_landed";

pub(in crate::executor::automation::vcs::commit) struct AlreadyLanded;

impl AlreadyLanded {
    fn verify_evidence<
        H: RunLifecycle + HostEnvironment + RuntimeHostProcessEnvironment + ?Sized,
    >(
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
        tested_head: &str,
        supplied_regression_from: &[String],
        scope_change: ScopeChange,
    ) -> Result<Value, OrbitError> {
        let report = Self::artifact(host, &task.id, ARTIFACT)?;
        let evidence: Evidence = serde_json::from_slice(&report.content).map_err(|error| {
            let diagnostic = error.to_string();
            let hints = shape_hints(&diagnostic, &report.content);
            Self::refused(format!("invalid {ARTIFACT}: {diagnostic}{hints}"))
        })?;
        if evidence.schema_version != 1
            || evidence.task_id != task.id
            || evidence.covering_task_id.trim().is_empty()
        {
            return Err(Self::refused(
                "evidence must identify this task and a covering delivery",
            ));
        }
        let comments = host.get_task_comments(&task.id)?;
        if let Some(comparable) = scope_mismatch_after_run_widening(
            host,
            &evidence.scope,
            task,
            &comments,
            supplied_regression_from,
            run_id,
        )? {
            let expected_scope = scope(&comparable, &comments);
            let refused = Self::refused(scope_changed(&evidence.scope, &expected_scope));
            return Err(match (scope_change, refused) {
                (ScopeChange::StaleEvidence, OrbitError::Execution(message)) => {
                    OrbitError::DeliveryRefused {
                        refusal: DeliveryRefusal::EvidenceStale,
                        message,
                    }
                }
                (_, refused) => refused,
            });
        }
        if !run_in_lineage(host, run_id, &evidence.run_id)? {
            return Err(Self::refused(
                "validation belongs to a different run; capture checks in this run or its recorded retry lineage",
            ));
        }
        let head = pinned_object_id(&evidence.tested_head)?;
        let covering = pinned_object_id(&evidence.covering_commit)?;
        if head != tested_head {
            return Err(Self::refused("tested HEAD is not the owner-observed base"));
        }

        // One env serves both ancestry reads. A further `.process_env()` here
        // would raise the architecture ratchet, which admits no new call.
        let process_env = host.process_env();
        git::git_success(
            &process_env,
            workspace,
            &[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                &covering,
                &head,
            ],
        )
        .map_err(|error| {
            Self::refused(format!(
                "covering commit is not a verified ancestor of tested HEAD: {error}"
            ))
        })?;
        let message = git::git_output(
            &process_env,
            workspace,
            &[
                "--no-replace-objects",
                "show",
                "-s",
                "--format=%B",
                &covering,
            ],
        )?;
        if !delivery_markers(&message).contains(&format!("[{}]", evidence.covering_task_id)) {
            return Err(Self::refused(
                "covering commit has no matching task delivery marker",
            ));
        }
        // Verify against local anchors from this run's absorbed candidate
        // when the declaration is empty. A declaration that is already
        // present stays as the task recorded it. Nothing is persisted until
        // every check has passed, so a refusal leaves the task untouched.
        let absorbed = task_with_absorbed_anchors(host, task, workspace, run_id, &head, &covering)?;
        verify_covering_scope(
            &host.process_env(),
            &absorbed.task,
            workspace,
            &covering,
            &head,
        )?;
        let validation_provenance = verify_checks(host, &evidence, task)?;
        absorbed.record(host, task, workspace, run_id);

        Ok(json!({
            "phase": "commit",
            "decision": DECISION,
            "committed": false,
            "skipped_no_diff_expected": true,
            "task_id": task.id,
            "job_run_id": run_id,
            "base_sha": head,
            "already_landed": evidence,
            "validation_provenance": validation_provenance,
        }))
    }
}

impl Verifier for AlreadyLanded {
    const SPEC: Specification = Specification {
        decision: DECISION,
        evidence_key: "already_landed",
        refusal_prefix: "already_landed_unverified",
        head_changed: "tested HEAD changed; rerun required validation on the pinned current HEAD",
        dirty_tree: "worktree is no longer clean; deliver or reconcile the pending changes",
        missing_artifact_suffix: "; attach structured landing proof and required validation logs",
        task_count: "already-landed completion requires exactly one task",
        evidence_changed: "accepted landing evidence changed; rerun the commit verification step",
    };

    fn check_artifacts<H: RunLifecycle + ?Sized>(host: &H, task: &Task) -> Result<(), OrbitError> {
        if host.get_task_artifact(&task.id, ARTIFACT)?.is_none()
            && host
                .get_task_artifact(&task.id, no_diff::ARTIFACT)?
                .is_none()
        {
            return Err(Self::refused(format!(
                "missing task artifact {ARTIFACT} or {no_diff}; for a task that correctly changed nothing, attach {no_diff} naming this task, its run or retry lineage, the pinned HEAD as tested_head, a reason, and zero-exit validation logs carrying run_id, tested_head, command, exit_code and output; for work a covering commit delivered, attach {ARTIFACT} with structured landing proof and required validation logs",
                no_diff = no_diff::ARTIFACT,
            )));
        }
        Ok(())
    }

    fn verify_at_revision<
        H: RunLifecycle + HostEnvironment + RuntimeHostProcessEnvironment + ?Sized,
    >(
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
        tested_head: &str,
    ) -> Result<Value, OrbitError> {
        Self::verify_at_revision_with_supplied_regression_from(
            host,
            task,
            workspace,
            run_id,
            tested_head,
            &[],
        )
    }

    fn verify_at_revision_with_supplied_regression_from<
        H: RunLifecycle + HostEnvironment + RuntimeHostProcessEnvironment + ?Sized,
    >(
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
        tested_head: &str,
        supplied_regression_from: &[String],
    ) -> Result<Value, OrbitError> {
        Self::verify_evidence(
            host,
            task,
            workspace,
            run_id,
            tested_head,
            supplied_regression_from,
            ScopeChange::Fails,
        )
    }

    /// The owner's recheck of a handoff's pinned evidence. A task whose scope
    /// changed after the evidence was captured is a deliberate, typed
    /// [`DeliveryRefusal::EvidenceStale`], so the owner's landing holds the
    /// candidate in review; every other refusal keeps its plain failure.
    fn verify_handoff_at_revision_with_supplied_regression_from<
        H: RunLifecycle + HostEnvironment + RuntimeHostProcessEnvironment + ?Sized,
    >(
        host: &H,
        task: &Task,
        workspace: &Path,
        run_id: &str,
        checkpoint: &Value,
        supplied_regression_from: &[String],
    ) -> Result<(), OrbitError> {
        let head = checkpoint["base_sha"].as_str().unwrap_or_default();
        let checked = Self::verify_evidence(
            host,
            task,
            workspace,
            run_id,
            head,
            supplied_regression_from,
            ScopeChange::StaleEvidence,
        )?;
        Self::compare_checkpoint(checkpoint, &checked)
    }
}

/// What a task scope that differs from the recorded evidence's scope raises.
#[derive(Clone, Copy)]
enum ScopeChange {
    /// The implement-side commit step: the agent's evidence is wrong, so the
    /// step fails.
    Fails,
    /// The owner's recheck at acceptance or landing: the evidence went stale,
    /// a refusal that parks the run.
    StaleEvidence,
}

/// The task `verify_covering_scope` should see, and the candidate paths to
/// record on the owner's task once the evidence is fully verified.
struct AbsorbedAnchors {
    task: Task,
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
    fn record<H: RunLifecycle + ?Sized>(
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
fn scope_mismatch_after_run_widening<H: RunLifecycle + ?Sized>(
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
fn task_with_absorbed_anchors<H: RunLifecycle + RuntimeHostProcessEnvironment + ?Sized>(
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
        &host.process_env(),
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
fn scope_changed(reported: &Value, expected: &Value) -> String {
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
            "; scope.comments must list the task's comments with only `at`, `by` and `message` per comment (drop receipt fields such as `operation_id` that task.show adds)",
        );
    }
    message
}

/// Field-contract reminders for a report that failed to decode. Type and role
/// mistakes are located structurally, since serde's message names neither the
/// field nor, under `flatten`, the accepted role vocabulary.
fn shape_hints(diagnostic: &str, content: &[u8]) -> String {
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

fn verify_covering_scope(
    process_env: &orbit_common::Env,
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
    process_env: &orbit_common::Env,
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

/// Whether `evidence_run` is the current run or a run in its recorded retry
/// lineage. Shared with the no-diff verifier.
pub(in crate::executor::automation::vcs::commit) fn run_in_lineage<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    evidence_run: &str,
) -> Result<bool, OrbitError> {
    let is_evidence = |id: &str| !evidence_run.is_empty() && id == evidence_run;
    if is_evidence(run_id) {
        return Ok(true);
    }
    let Some(run) = host.get_job_run(run_id)? else {
        return Ok(false);
    };
    // Matches the current run and at most `RETRY_LINEAGE_MAX_HOPS - 1`
    // ancestors by the id their descendant names, stored or not.
    let mut lineage = RetryLineage::any_job(&run);
    for _ in 1..RETRY_LINEAGE_MAX_HOPS {
        match lineage.step(host)? {
            LineageStep::Ancestor(source, _) if is_evidence(&source) => return Ok(true),
            LineageStep::Ancestor(..) => {}
            LineageStep::Stop(LineageStop::Missing(source)) => return Ok(is_evidence(&source)),
            LineageStep::Stop(_) => return Ok(false),
        }
    }
    Ok(false)
}

/// Check captured validation against the workspace's required commands.
///
/// `evidence.required_commands` is not the requirement. The requirement is
/// `HostEnvironment::required_validation_commands`: the list final validation
/// runs (`workflow.required_validation_commands`, or the owner's captured
/// gates on a claimed leaf). An empty report list is accepted only when that
/// set is empty. Passing, exit-0 evidence covers a command whichever accepted
/// role labelled it. A missing command is refused by name.
fn verify_checks<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    evidence: &Evidence,
    task: &Task,
) -> Result<Vec<Value>, OrbitError> {
    if task.acceptance_criteria.is_empty()
        || evidence.criteria_evidence.len() != task.acceptance_criteria.len()
        || evidence
            .criteria_evidence
            .iter()
            .any(|item| item.trim().is_empty())
    {
        return Err(AlreadyLanded::refused(
            "list every required workspace/task check and concrete evidence for every acceptance criterion",
        ));
    }
    let declared: BTreeSet<_> = evidence.required_commands.iter().collect();
    if declared.len() != evidence.required_commands.len()
        || declared.iter().any(|command| command.trim().is_empty())
    {
        return Err(AlreadyLanded::refused(
            "required_commands must list each command once, without blanks",
        ));
    }
    let required = workspace_required_commands(host);
    let mut covered = BTreeSet::new();
    let mut required_labels = BTreeSet::new();
    let mut logs = Vec::new();
    for check in &evidence.validation {
        let validation = &check.validation;
        match validation.role {
            ValidationRole::Required => {
                if validation.outcome != ValidationOutcome::Passed
                    || validation.command.trim().is_empty()
                    || !required_labels.insert(validation.command.as_str())
                {
                    return Err(AlreadyLanded::refused(
                        "required validation is missing, duplicated, failed, denied or not run",
                    ));
                }
            }
            ValidationRole::ExpectedFailure | ValidationRole::Diagnostic => {}
            ValidationRole::Excluded | ValidationRole::Superseded => {
                return Err(AlreadyLanded::refused(
                    "already-landed validation accepts only required, expected_failure or diagnostic checks",
                ));
            }
        }
        let log = AlreadyLanded::artifact(host, &task.id, &check.log_artifact)?;
        let provenance: Value = serde_json::from_slice(&log.content).map_err(|error| {
            AlreadyLanded::refused(format!(
                "invalid validation log {}: {error}",
                check.log_artifact
            ))
        })?;
        let exit_code = provenance["exit_code"].as_i64();
        let exit_matches = match validation.role {
            ValidationRole::Required => exit_code == Some(0),
            ValidationRole::ExpectedFailure => exit_code.is_some_and(|code| code != 0),
            ValidationRole::Diagnostic => exit_code.is_some(),
            ValidationRole::Excluded | ValidationRole::Superseded => false,
        };
        if validation.command.trim().is_empty()
            || !exit_matches
            || !log_has_provenance(
                &provenance,
                &evidence.run_id,
                &evidence.tested_head,
                &validation.command,
            )
        {
            return Err(AlreadyLanded::refused(
                "validation log must capture the exact run, tested HEAD, command, integer exit code and output; required checks must exit zero and expected_failure checks must exit nonzero",
            ));
        }
        if validation.outcome == ValidationOutcome::Passed
            && exit_code == Some(0)
            && required
                .iter()
                .any(|command| command == &validation.command)
        {
            covered.insert(validation.command.as_str());
        }
        logs.push(provenance);
    }
    let missing = required
        .iter()
        .filter(|command| !covered.contains(command.as_str()))
        .map(String::as_str)
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(AlreadyLanded::refused(missing_required_commands(&missing)));
    }
    Ok(logs)
}

/// `host.required_validation_commands`, trimmed, with blanks and repeats dropped.
fn workspace_required_commands<H: HostEnvironment + ?Sized>(host: &H) -> Vec<String> {
    let mut commands = Vec::new();
    for command in host.required_validation_commands() {
        let command = command.trim();
        if command.is_empty() || commands.iter().any(|seen| seen == command) {
            continue;
        }
        commands.push(command.to_string());
    }
    commands
}

fn missing_required_commands(missing: &[&str]) -> String {
    let listed = missing
        .iter()
        .map(|command| format!("`{command}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if missing.len() == 1 {
        format!("missing required command {listed}")
    } else {
        format!("missing required commands {listed}")
    }
}

/// A captured validation log names the exact run, tested HEAD and command,
/// with a zero exit code and captured (possibly empty) output.
pub(in crate::executor::automation::vcs::commit) fn log_matches(
    provenance: &Value,
    run_id: &str,
    tested_head: &str,
    command: &str,
) -> bool {
    log_has_provenance(provenance, run_id, tested_head, command) && provenance["exit_code"] == 0
}

fn log_has_provenance(provenance: &Value, run_id: &str, tested_head: &str, command: &str) -> bool {
    provenance["run_id"] == run_id
        && provenance["tested_head"] == tested_head
        && provenance["command"] == command
        && provenance["output"].as_str().is_some()
}
