//! Proposed tasks the task pilot verified as already fixed.
//!
//! A `verified_no_diff` assessment of a task that is not tagged
//! `no-diff-expected` says the work is already on the base branch, so
//! approving it would deliver nothing. Every promotion surface holds such a
//! task under its own reason, [`PILOT_VERIFIED_NO_DIFF`], with the pilot's
//! evidence and the commits it cites, not under whichever readiness gap its
//! empty selectors happen to leave.
//!
//! A `verified_no_diff` task that is a no-diff deliverable rather than an
//! already-fixed finding is not held: apply tags it `no-diff-expected` in the
//! pilot write ([`VerifiedNoDiff::expects_no_repository_diff`]), so this
//! module's hold never sees it again.
//!
//! A task Orbit automation filed (a CI-sweep or delivery-review finding, or
//! any `auto-task:` task) is archived once the cited commits pass the proof
//! in [`VerifiedNoDiff::covering_proof`]. Any other task waits for a person.
//! A task retaining operator creation authorization always waits for operator
//! reconciliation; apply preserves proven landed creation work as an
//! `already_landed` hold with its selectors and grant intact.
//!
//! The pilot schema has no commit list, so citations are read from the
//! assessment's own text (`evidence`, `assessment_rationale`, and
//! `already_landed`). A citation is a whole 7-40 character lowercase hex
//! token holding at least one digit and one letter, which leaves out decimal
//! run IDs and English words. Every citation must name a commit in this
//! repository, and at least one must be an ancestor of the base branch.
//!
//! A commit on the base branch is not yet a fix: the commit that introduced
//! the finding is on the base branch by construction. The commits the finding
//! itself names (any commit in its description, and the landed commit of each
//! `regression_from` target) never count as covering. A target with no
//! recorded delivery names no commit. A pinned delivery definition that
//! cannot be read or parsed, and a recorded landing that merged without a
//! commit that resolves in this repository, are not that case: the proof is
//! refused, so a citation of the culprit itself or of an older same-path
//! change cannot close the finding. A local fast-forward records the commit
//! the base is at after the merge, including one that follows a rebase; an
//! older checkpoint that omits it is a merged landing without that commit.
//! When a culprit commit is known, a covering commit must also be a strict
//! descendant of every one of them, and when the task declares path selectors
//! it must touch one of those paths. A finding that names no commit and
//! declares no path has nothing to relate a citation to, so it is never
//! proven; anything less is not proof.

use orbit_common::OrbitError;
use orbit_types::task::{
    CONTEXT_CREATION_AUTHORIZED_EVENT, NO_AUTO_APPROVE_TAG, NO_DIFF_EXPECTED_TAG, Task,
    TaskHistoryEntry, TaskRelationType, TaskStatus,
};
use orbit_types::workflow::{AUTO_TASK_TAG_PREFIX, LandingObservationStatus};
use serde_json::{Value, json};

use super::super::TaskUpdateParams;
use crate::OrbitRuntime;
use crate::application::task::{
    self, PILOT_WARNING_TRIAGED_EVENT, SourceGit, TaskAutomationPort, TaskJobPort,
};

/// The hold reason, and the admission classification, for a proposed task
/// whose latest pilot assessment is `verified_no_diff`.
pub(crate) const PILOT_VERIFIED_NO_DIFF: &str = "pilot_verified_no_diff";

/// Tags only Orbit automation stamps on the tasks it files.
const AUTO_MINTED_TAGS: [&str; 2] = ["ci-failure-sweep", "delivery-code-review"];
const VERIFIED_NO_DIFF: &str = "verified_no_diff";
const EVIDENCE_SUMMARY_CHARS: usize = 240;

/// A `verified_no_diff` assessment, reduced to what a hold reports and what
/// the proof checks.
pub(crate) struct VerifiedNoDiff {
    pub(crate) evidence: String,
    pub(crate) cited_commits: Vec<String>,
    /// The selectors the task held when the pilot assessed it. A
    /// `verified_no_diff` assessment clears the task's own, so these are the
    /// paths the finding named.
    context_files_before: Vec<String>,
}

impl VerifiedNoDiff {
    /// The finding in `assessment`, when its disposition is
    /// `verified_no_diff`.
    pub(crate) fn from_assessment(assessment: &Value) -> Option<Self> {
        if assessment.get("disposition").and_then(Value::as_str) != Some(VERIFIED_NO_DIFF) {
            return None;
        }
        Some(Self::from_landed_evidence(assessment))
    }

    /// Evidence that the complete scope already landed, including a selectors
    /// assessment that retained an operator's creation grant.
    pub(super) fn from_landed_evidence(assessment: &Value) -> Self {
        fn normalized(raw: Option<&str>) -> String {
            raw.unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        }
        // Top-level `evidence` is optional for a selectors assessment: when
        // it is absent, blank, or whitespace-only, the nested landed
        // finding carries the covering proof.
        let top = normalized(assessment.get("evidence").and_then(Value::as_str));
        let nested = normalized(
            assessment
                .get("already_landed")
                .and_then(|landed| landed.get("evidence"))
                .and_then(Value::as_str),
        );
        let evidence = if top.is_empty() { nested } else { top };
        let mut texts = Vec::new();
        for field in ["evidence", "assessment_rationale", "already_landed"] {
            if let Some(value) = assessment.get(field) {
                collect_strings(value, &mut texts);
            }
        }
        Self {
            evidence,
            cited_commits: commit_citations(texts),
            context_files_before: Vec::new(),
        }
    }

    /// Whether `assessment` verifies that the task expects no repository diff,
    /// as opposed to a task whose work already landed, duplicates another
    /// task, awaits an operator release action or rests on an invalid finding.
    /// Only the first kind is a no-diff deliverable: its evidence cites no
    /// commit (known non-commit Git objects such as blob or tree checksums do
    /// not count as commit citations, whereas commits and unknown object IDs
    /// still fail closed) and the assessment carries none of the typed findings
    /// that say the work is already done or the task is not work, and `after`
    /// (the selectors apply keeps) is empty.
    ///
    /// A finding task (a review, QA or CI-sweep finding, filed directly or by
    /// its auto-task) is never one: its `verified_no_diff` says the finding is
    /// already fixed or does not hold, so it keeps the
    /// [`PILOT_VERIFIED_NO_DIFF`] hold and its commit proof.
    pub(super) fn expects_no_repository_diff(
        assessment: &Value,
        after: &[String],
        tags: &[String],
        source: Option<&dyn SourceGit>,
    ) -> bool {
        const NOT_A_DELIVERABLE: [&str; 4] = [
            "already_landed",
            "duplicate_of",
            "release_action_required",
            super::FINDING_INVALID,
        ];
        let Some(finding) = Self::from_assessment(assessment) else {
            return false;
        };
        !finding_filed(tags)
            && after.is_empty()
            && !finding.cites_commit(source)
            && NOT_A_DELIVERABLE
                .iter()
                .all(|field| assessment.get(field).is_none_or(Value::is_null))
    }

    /// Whether any parsed citation may name a commit: empty citations do not;
    /// without a source reader, every citation fails closed; with one, known
    /// non-commit objects (such as blobs or trees) are excluded while commits
    /// and unknown object IDs still count.
    fn cites_commit(&self, source: Option<&dyn SourceGit>) -> bool {
        if self.cited_commits.is_empty() {
            return false;
        }
        let Some(source) = source else {
            return true;
        };
        self.cited_commits
            .iter()
            .any(|sha| !is_known_non_commit_object(source, sha))
    }

    /// One line for a hold's `detail`: the evidence, then what it cites.
    pub(crate) fn detail(&self) -> String {
        let mut evidence = self
            .evidence
            .chars()
            .take(EVIDENCE_SUMMARY_CHARS)
            .collect::<String>();
        if self.evidence.chars().count() > EVIDENCE_SUMMARY_CHARS {
            evidence.push('…');
        }
        if evidence.is_empty() {
            evidence = "task-pilot verified the work is already on the base branch".into();
        }
        if self.cited_commits.is_empty() {
            format!("{evidence} [no commit cited]")
        } else {
            format!("{evidence} [cites {}]", self.cited_commits.join(", "))
        }
    }

    /// The structured evidence an admission decision carries.
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "evidence": self.evidence,
            "cited_commits": self.cited_commits,
        })
    }

    /// The cited commits git proves are on `base` and relate to `task`'s
    /// finding, or why there is no proof. Every citation must resolve to a
    /// commit, and at least one must be an ancestor of the local or `origin`
    /// branch, differ from every commit the finding names, descend from all of
    /// them, and touch the task's context paths. Nothing is fetched.
    pub(crate) fn covering_proof(
        &self,
        runtime: &OrbitRuntime,
        task: &Task,
    ) -> Result<Vec<String>, String> {
        let mut paths = task.context_files.clone();
        paths.extend(self.context_files_before.iter().cloned());
        self.covering_proof_for(runtime, task, &paths, None)
    }

    /// Creation intent needs every retained scope path covered at the pinned
    /// revision, rather than a later base commit touching just one task path.
    pub(super) fn creation_covering_proof(
        &self,
        runtime: &OrbitRuntime,
        task: &Task,
        paths: &[String],
        pinned_revision: &str,
    ) -> Result<Vec<String>, String> {
        self.covering_proof_for(runtime, task, paths, Some(pinned_revision))
    }

    fn covering_proof_for(
        &self,
        runtime: &OrbitRuntime,
        task: &Task,
        paths: &[String],
        pinned_revision: Option<&str>,
    ) -> Result<Vec<String>, String> {
        if self.cited_commits.is_empty() {
            return Err("the assessment cites no commit".into());
        }
        let automation = crate::app::port::TaskAutomation(runtime);
        let source = automation.bounded_source();
        let source = source.as_ref();
        let base = runtime.workspace_base_branch();
        let base_refs = [
            format!("refs/heads/{base}"),
            format!("refs/remotes/origin/{base}"),
        ]
        .into_iter()
        .filter(|reference| resolve_commit(source, reference).is_some())
        .collect::<Vec<_>>();
        if base_refs.is_empty() {
            return Err(format!("base branch {base} does not resolve"));
        }
        let mut cited = Vec::with_capacity(self.cited_commits.len());
        for sha in &self.cited_commits {
            let Some(full) = resolve_commit_object(source, sha) else {
                return Err(format!("cited {sha} is not a commit in this repository"));
            };
            cited.push((sha, full));
        }
        let on_base = cited
            .into_iter()
            .filter(|(_, full)| {
                pinned_revision
                    .is_none_or(|revision| matches!(source.is_ancestor(full, revision), Ok(true)))
                    && base_refs
                        .iter()
                        .any(|reference| matches!(source.is_ancestor(full, reference), Ok(true)))
            })
            .collect::<Vec<_>>();
        if on_base.is_empty() {
            return Err(format!("no cited commit is on {base}"));
        }

        let named = named_commits(runtime, source, task)?;
        if named.is_empty() && paths.is_empty() {
            return Err(
                "the finding names no commit and no path to relate a cited commit to".into(),
            );
        }
        let covering = on_base
            .into_iter()
            .filter(|(_, full)| {
                !named.contains(full)
                    && named
                        .iter()
                        .all(|culprit| matches!(source.is_ancestor(culprit, full), Ok(true)))
                    && (paths.is_empty() || touches_paths(source, full, paths))
            })
            .collect::<Vec<_>>();
        if covering.is_empty() {
            return Err(format!(
                "no cited commit on {base} is a later change to the finding's paths; \
                 the commits the finding names do not count"
            ));
        }
        if pinned_revision.is_some() {
            for path in paths {
                if !covering
                    .iter()
                    .any(|(_, full)| touches_paths(source, full, std::slice::from_ref(path)))
                {
                    return Err(format!(
                        "no cited covering commit at the pinned revision changes {path}; \
                         creation and remaining scope must all be covered"
                    ));
                }
            }
        }
        Ok(covering.into_iter().map(|(sha, _)| sha.clone()).collect())
    }
}

/// What [`OrbitRuntime::close_verified_no_diff`] did.
pub(crate) enum NoDiffClosure {
    /// Archived on the strength of these commits.
    Archived { covering_commits: Vec<String> },
    /// Left proposed; `reason` says why it was not closed.
    Held {
        finding: VerifiedNoDiff,
        reason: String,
    },
}

impl OrbitRuntime {
    /// The task's current `verified_no_diff` finding: it is `proposed`, not
    /// tagged `no-diff-expected`, and its newest change is the pilot write
    /// whose audited assessment has that disposition. An edit after the
    /// assessment supersedes it.
    pub(crate) fn verified_no_diff(
        &self,
        task_id: &str,
        status: TaskStatus,
        tags: &[String],
    ) -> Result<Option<(String, VerifiedNoDiff)>, OrbitError> {
        if status != TaskStatus::Proposed || tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG) {
            return Ok(None);
        }
        let history = self.get_task_history(task_id)?;
        let Some(operation_id) = history
            .iter()
            .rev()
            .find(|entry| {
                // Neither a context grant nor the triage of a warning hold
                // changes what the latest pilot write decided.
                entry.event != CONTEXT_CREATION_AUTHORIZED_EVENT
                    && entry.event != PILOT_WARNING_TRIAGED_EVENT
            })
            .filter(|entry| entry.event == "task_pilot_applied")
            .and_then(TaskHistoryEntry::receipt)
            .map(str::to_string)
        else {
            return Ok(None);
        };
        let comments = self.get_task_pilot_comments(task_id)?;
        // Newest receipt for this operation. An unreadable audit is not
        // evidence; the task keeps its other hold reasons. A bad operation
        // id is not rejected here: the history receipt already named it.
        let Some(audit) = super::pilot_receipts(&comments).find_map(|(_, receipt)| {
            (receipt.operation_id == operation_id).then_some(receipt.body)
        }) else {
            return Ok(None);
        };
        // An unreadable audit is not evidence; the task keeps its other
        // hold reasons.
        let Ok(audit) = serde_json::from_str::<Value>(audit) else {
            return Ok(None);
        };
        let context_files_before = audit
            .get("context_files_before")
            .and_then(Value::as_array)
            .map(|selectors| {
                selectors
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Ok(audit
            .get("assessment")
            .and_then(VerifiedNoDiff::from_assessment)
            .map(|finding| {
                (
                    operation_id,
                    VerifiedNoDiff {
                        context_files_before,
                        ..finding
                    },
                )
            }))
    }

    /// Archive a proposed task Orbit automation filed when its current
    /// `verified_no_diff` finding is proven, with a system comment naming the
    /// covering commits and the assessment. `None` when the task has no such
    /// finding. The decision and the transition run under the task lock.
    pub(crate) fn close_verified_no_diff(
        &self,
        task_id: &str,
    ) -> Result<Option<NoDiffClosure>, OrbitError> {
        let mut closure = None;
        self.stores()
            .tasks()
            .with_task_write_lock(task_id, &mut || {
                let task = self.get_task(task_id)?;
                let Some((operation_id, finding)) =
                    self.verified_no_diff(task_id, task.status, &task.tags)?
                else {
                    return Ok(());
                };
                let held = |finding, reason: &str| NoDiffClosure::Held {
                    finding,
                    reason: reason.to_string(),
                };
                closure = Some(if !auto_minted(&task.tags) {
                    held(finding, "not filed by Orbit automation; a person decides")
                } else if !self.context_creation_state(&task)?.selectors().is_empty() {
                    held(finding, "operator-authorized creation targets require operator reconciliation")
                } else if task.tags.iter().any(|tag| tag == NO_AUTO_APPROVE_TAG) {
                    held(finding, "tagged no-auto-approve; a person decides")
                } else {
                    match finding.covering_proof(self, &task) {
                        Err(reason) => held(finding, &reason),
                        Ok(covering_commits) => {
                            let comment = format!(
                                "Archived automatically: task-pilot verified this finding is already fixed (verified_no_diff, assessment operation_id={operation_id}). Covering commit(s) on {}: {}.\nPilot evidence: {}",
                                self.workspace_base_branch(),
                                covering_commits.join(", "),
                                finding.evidence,
                            );
                            self.update_task_as_system(
                                task_id,
                                TaskUpdateParams {
                                    comment: Some(comment),
                                    status: Some(TaskStatus::Archived),
                                    ..Default::default()
                                },
                                None,
                            )?;
                            NoDiffClosure::Archived { covering_commits }
                        }
                    }
                });
                Ok(())
            })?;
        Ok(closure)
    }
}

/// Whether Orbit automation filed the task, so a proven `verified_no_diff`
/// may close it without a person.
pub(crate) fn auto_minted(tags: &[String]) -> bool {
    tags.iter().any(|tag| {
        AUTO_MINTED_TAGS.contains(&tag.as_str()) || tag.starts_with(AUTO_TASK_TAG_PREFIX)
    })
}

/// Whether the task is a finding Orbit or a review filed, whose
/// `verified_no_diff` means the finding is already fixed.
fn finding_filed(tags: &[String]) -> bool {
    let kinds = tags
        .iter()
        .map(|tag| {
            tag.strip_prefix(AUTO_TASK_TAG_PREFIX)
                .unwrap_or(tag)
                .to_string()
        })
        .collect::<Vec<_>>();
    super::review_filed(&kinds) || kinds.iter().any(|kind| kind == "ci-failure-sweep")
}

fn collect_strings<'a>(value: &'a Value, texts: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => texts.push(text),
        Value::Array(values) => values
            .iter()
            .for_each(|value| collect_strings(value, texts)),
        Value::Object(fields) => fields
            .values()
            .for_each(|value| collect_strings(value, texts)),
        _ => {}
    }
}

/// The distinct commit citations in `texts`, in first-seen order.
fn commit_citations<'a>(texts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    hex_tokens(texts, commit_citation)
}

/// The distinct tokens in `texts` that `accept` takes, in first-seen order.
fn hex_tokens<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    accept: fn(&str) -> bool,
) -> Vec<String> {
    let mut commits = Vec::new();
    for token in texts
        .into_iter()
        .flat_map(|text| text.split(|c: char| !c.is_ascii_alphanumeric()))
    {
        if accept(token) && !commits.iter().any(|seen| seen == token) {
            commits.push(token.to_string());
        }
    }
    commits
}

/// The full SHAs of the commits the finding itself names: every commit that
/// resolves from its description, and the landed commit of each
/// `regression_from` target that delivery observed as merged. A target never
/// delivered names no commit. An unreadable or unparseable pinned definition,
/// an ambiguous commit prefix, a Git inspection failure, or a merged landing
/// whose commit is missing or does not resolve refuses the proof, since a
/// missed culprit would let a proof citing it close the finding.
fn named_commits(
    runtime: &OrbitRuntime,
    source: &dyn SourceGit,
    task: &Task,
) -> Result<Vec<String>, String> {
    let mut named = Vec::new();
    for sha in hex_tokens([task.description.as_str()], abbreviated_sha) {
        if let Some(commit) = resolve_named_commit_object(source, &sha)? {
            named.push(commit);
        }
    }
    for relation in &task.relations {
        if relation.relation_type != TaskRelationType::RegressionFrom {
            continue;
        }
        let observation = match crate::app::port::TaskJob(runtime)
            .delivery_observation(relation.target.as_str(), None)
        {
            Ok(observation) => observation,
            Err(OrbitError::TaskDeliveryUnavailable(_)) => continue,
            Err(error) => {
                return Err(format!(
                    "the delivery of regression culprit {} could not be read: {error}",
                    relation.target
                ));
            }
        };
        match observation.landing.status {
            LandingObservationStatus::Merged => {}
            // Unreadable landing evidence (a malformed checkpoint, say) could
            // hide the culprit's commit, so it refuses the proof like an
            // unreadable delivery does.
            LandingObservationStatus::Unavailable => {
                let reason = observation
                    .landing
                    .reason
                    .map_or_else(|| "unreadable".to_string(), |gap| format!("{gap:?}"));
                return Err(format!(
                    "the landing of regression culprit {} is unavailable ({reason}), so its identity is unavailable",
                    relation.target
                ));
            }
            LandingObservationStatus::NotRequested
            | LandingObservationStatus::NotApplicable
            | LandingObservationStatus::Pending
            | LandingObservationStatus::NotReached => continue,
        }
        let Some(sha) = observation.landing.landed_commit else {
            return Err(format!(
                "the delivery of regression culprit {} landed without a recorded commit, so its identity is unavailable",
                relation.target
            ));
        };
        match resolve_named_commit_object(source, &sha)? {
            Some(commit) => named.push(commit),
            None => {
                return Err(format!(
                    "the landed commit {sha} recorded for regression culprit {} does not resolve to a commit, so its identity is unavailable",
                    relation.target
                ));
            }
        }
    }
    named.sort();
    named.dedup();
    Ok(named)
}

fn resolve_commit(source: &dyn SourceGit, revision: &str) -> Option<String> {
    source
        .git(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{revision}^{{commit}}"),
        ])
        .ok()
        .filter(|sha| !sha.is_empty())
}

/// List all full object IDs matching hexadecimal ID or prefix `object` directly
/// in Git's object database via `--disambiguate`, ignoring refs (branches or
/// tags) that share the same spelling. Returns an empty list for non-hex inputs
/// or unknown IDs, and `Err` on Git errors or unexpected output.
fn disambiguate_object_ids(source: &dyn SourceGit, object: &str) -> Result<Vec<String>, String> {
    if object.len() < 4 || !object.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(Vec::new());
    }
    let matches = source
        .git(&["rev-parse", &format!("--disambiguate={object}")])
        .map_err(|error| format!("could not disambiguate object prefix {object}: {error}"))?;
    let mut oids = Vec::new();
    for line in matches.lines().filter(|line| !line.is_empty()) {
        if !line.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!(
                "unexpected git disambiguation output for object prefix {object}"
            ));
        }
        oids.push(line.to_string());
    }
    Ok(oids)
}

/// Resolve a hexadecimal object ID or prefix directly in Git's object database
/// via `--disambiguate`, ignoring refs (branches or tags) that share the same
/// spelling. Returns `None` for non-hex inputs, unknown IDs, ambiguous
/// prefixes, or Git errors.
fn resolve_unique_object_id(source: &dyn SourceGit, object: &str) -> Option<String> {
    let mut oids = disambiguate_object_ids(source, object).ok()?;
    if oids.len() != 1 {
        return None;
    }
    oids.pop()
}

/// Resolve a hexadecimal commit ID or prefix directly in Git's object database
/// so a same-name branch or tag cannot shadow a commit prefix or stand in for
/// an unknown hex token. Requires an unambiguous object ID in the database.
fn resolve_commit_object(source: &dyn SourceGit, object: &str) -> Option<String> {
    let oid = resolve_unique_object_id(source, object)?;
    resolve_commit(source, &oid)
}

/// Peel a full object ID already located in Git's object database to a commit
/// SHA, or `Ok(None)` for non-commit objects (blobs, trees, and tags that do
/// not peel to a commit). Returns `Err` on Git inspection failures.
fn peel_object_to_commit(source: &dyn SourceGit, oid: &str) -> Result<Option<String>, String> {
    let kind = source
        .git(&["cat-file", "-t", oid])
        .map_err(|error| format!("could not inspect git object {oid}: {error}"))?;
    match kind.as_str() {
        "commit" => Ok(Some(oid.to_string())),
        "blob" | "tree" => Ok(None),
        "tag" => {
            let peeled = source
                .git(&["rev-parse", "--verify", "--quiet", &format!("{oid}^{{}}")])
                .map_err(|error| format!("could not inspect tag object {oid}: {error}"))?;
            let peeled_kind = source
                .git(&["cat-file", "-t", &peeled])
                .map_err(|error| format!("could not inspect peeled object {peeled}: {error}"))?;
            Ok((peeled_kind == "commit").then_some(peeled))
        }
        other => Err(format!("unexpected git object type {other} for {oid}")),
    }
}

/// Resolve a hexadecimal commit token named by a finding directly in Git's
/// object database. Non-commit objects sharing the same prefix (such as blobs
/// or trees) do not hide a unique commit culprit, while a prefix matching more
/// than one distinct commit or failing Git inspection fails closed (`Err`) so
/// a culprit is never silently dropped.
fn resolve_named_commit_object(
    source: &dyn SourceGit,
    object: &str,
) -> Result<Option<String>, String> {
    let mut commit = None;
    for oid in disambiguate_object_ids(source, object)? {
        let Some(peeled) = peel_object_to_commit(source, &oid)? else {
            continue;
        };
        match &commit {
            None => commit = Some(peeled),
            Some(existing) if existing == &peeled => {}
            Some(_) => {
                return Err(format!(
                    "commit prefix {object} named by the finding is ambiguous in this repository"
                ));
            }
        }
    }
    Ok(commit)
}

/// Whether `object` resolves in Git's object database as an unambiguous
/// non-commit object (such as a blob, tree, or tag object that does not peel to
/// a commit). Resolving the object ID first via `--disambiguate` prevents a
/// matching branch or tag name from shadowing a commit prefix or masquerading as
/// an unknown hex token. Ambiguous prefixes, unknown SHAs, and Git errors
/// return `false` so callers fail closed.
fn is_known_non_commit_object(source: &dyn SourceGit, object: &str) -> bool {
    let Some(oid) = resolve_unique_object_id(source, object) else {
        return false;
    };
    if resolve_commit(source, &oid).is_some() {
        return false;
    }
    source
        .git(&["cat-file", "-t", &oid])
        .ok()
        .is_some_and(|kind| !kind.is_empty() && kind != "commit")
}

/// Whether `commit` changes a path any of the task's selectors cover. A merge
/// commit is judged by its change against the first parent.
fn touches_paths(source: &dyn SourceGit, commit: &str, selectors: &[String]) -> bool {
    let Ok(revision) = source.git(&["rev-list", "--parents", "-n", "1", commit]) else {
        return false;
    };
    let mut revisions = revision.split_whitespace();
    let Some(commit) = revisions.next() else {
        return false;
    };
    let first_parent = revisions.next();

    let mut args = vec!["diff-tree", "--no-commit-id", "--name-only", "-r", "-z"];
    if let Some(parent) = first_parent {
        args.extend([parent, commit]);
    } else {
        args.extend(["--root", commit]);
    }

    source.git_preserving_output(&args).is_ok_and(|changed| {
        changed
            .split('\0')
            .filter(|path| !path.is_empty())
            .any(|path| task::task_selectors_contain_path(selectors, path))
    })
}

/// A cited commit must hold both a digit and a letter, so that plain numbers
/// in the evidence are not taken as citations: a citation that does not
/// resolve refuses the whole proof.
fn commit_citation(token: &str) -> bool {
    abbreviated_sha(token)
        && token.bytes().any(|byte| byte.is_ascii_digit())
        && token.bytes().any(|byte| byte.is_ascii_alphabetic())
}

/// Any token shaped like a full or abbreviated SHA, including an all-digit
/// abbreviation (about 4% of 7-character ones). `named_commits` keeps only the
/// tokens that resolve, and an extra named commit can only hold a finding, so
/// it takes every such token: missing the culprit would let a proof that cites
/// the culprit itself close the finding.
fn abbreviated_sha(token: &str) -> bool {
    (7..=40).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
