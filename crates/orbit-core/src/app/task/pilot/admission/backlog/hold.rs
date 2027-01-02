//! Pilot admission holds a backlog task carries, and the owner-host claim hold.

use orbit_common::OrbitError;
use orbit_store::contract::TaskRow;
use orbit_types::task::{
    ArtifactManifestFileV2, Task, TaskComment, TaskDecision, TaskHistoryEntry, TaskOsRequirement,
    TaskStatus, is_human_attributed_task_actor,
};
use serde::Deserialize;
use serde_json::Value;
use std::path::Path;

use super::handoff::{
    criteria_digest, host_operational_material, invoked_operator_requirements, native_os_resolved,
    operator_handoff_record, operator_resolution, operator_resolved,
    operator_validation_requirements, stable_tier_breaking_resolved, validation_material,
};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::TaskRunReadPort;
use crate::app::task::pilot::PilotAuditReadError;
use crate::app::task::pilot::admission::holds::{
    HOST_OPERATIONAL_HELD, HostOperationalHold, NativeOsHold, OperatorValidationHold,
    OperatorValidationRequirement, PilotAdmissionHold, STABLE_TIER_BREAKING_TAG,
    StableTierBreakingHold,
};
use crate::app::task::pilot::criteria_label;
use crate::app::task::pilot::explicit_owner_host_criteria;
use crate::app::task::pilot::feasibility::feasibility_rules_current;
use crate::app::task::pilot::is_no_diff_task;
use crate::app::task::pilot::pilot_receipts;
use crate::app::task::pilot::post_deploy::requirements_from_audit;
use crate::app::task::pilot::promotion::warning_text;
use crate::app::task::pilot::reuse::{pilot_repilot_unresolved, pilot_requirements_stale};
use crate::app::task::pilot::skip;
use crate::app::task::pilot::skip::skips_pilot;
use crate::app::task::pilot::task_pilot_audit;
use crate::app::task::pilot::task_pilot_audit_with;
use crate::app::task::pilot::utility_warning::UtilityHold;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;

/// The trusted history events an operator decision on a hold records.
pub(super) const OPERATOR_VALIDATION_RESOLVED: &str = "operator_validation_resolved";

pub(super) const HOST_OPERATIONAL_RESOLVED: &str = "host_operational_resolved";

pub(super) const STABLE_TIER_BREAKING_RESOLVED: &str = "stable_tier_breaking_resolved";

/// Top-level workspace guide files checked for a stable-tier sign-off rule, in
/// preference order.
const STABLE_TIER_GUIDE_FILES: &[&str] = &["ARCHITECTURE.md", "AGENTS.md", "CLAUDE.md"];

/// Maximum size of a workspace guide file inspected for a stable-tier rule.
const MAX_GUIDE_FILE_BYTES: u64 = 1024 * 1024;

/// One pilot classification of a detected `(criterion, tool)` mention.
#[derive(Deserialize)]
pub(super) struct OperatorToolClassification {
    pub(super) criterion: usize,
    pub(super) tool: String,
    pub(super) classification: String,
    #[serde(default)]
    pub(super) reason: Option<String>,
}

/// Owner identities and audit reader for [`explicit_owner_host_claim_hold`].
pub(crate) struct OwnerHostClaimContext<'a> {
    pub(crate) owner_machine_id: Option<&'a str>,
    pub(crate) workspace_owner_machine_id: Option<&'a str>,
    pub(crate) audit:
        &'a dyn Fn(orbit_types::task::CommentReceipt<'_>) -> Result<Value, PilotAuditReadError>,
}

/// Whether `tags` carry the `stable-tier-breaking` tag.
pub(crate) fn has_stable_tier_breaking_tag(tags: &[String]) -> bool {
    tags.iter().any(|tag| tag == STABLE_TIER_BREAKING_TAG)
}

/// Whether `task` currently carries an unresolved deterministic
/// `stable-tier-breaking` admission hold.
///
/// Applies only to `proposed` tasks carrying the `stable-tier-breaking` tag in
/// a workspace whose guide defines a stable-tier sign-off rule, until an
/// operator-attributed typed sign-off resolves it. Tasks already in `backlog`
/// or later states are never retroactively held, and the pilot's assessment
/// can neither add nor remove this hold.
pub(crate) fn stable_tier_breaking_hold(
    rt: &Host,
    task: &Task,
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
) -> Result<Option<StableTierBreakingHold>, OrbitError> {
    if task.status != TaskStatus::Proposed || !has_stable_tier_breaking_tag(&task.tags) {
        return Ok(None);
    }
    let Some(guide_file) = workspace_stable_tier_guide_file(&rt.base().paths().repo_root) else {
        return Ok(None);
    };
    if stable_tier_breaking_resolved(&history()?) {
        return Ok(None);
    }
    Ok(Some(StableTierBreakingHold::new(guide_file)))
}

/// The top-level workspace guide file defining a stable-tier sign-off rule, if
/// any. Files outside `repo_root` (such as escaping symlinks) are ignored.
fn workspace_stable_tier_guide_file(repo_root: &Path) -> Option<&'static str> {
    let canonical_root = repo_root.canonicalize().ok()?;
    for &file_name in STABLE_TIER_GUIDE_FILES {
        let candidate = repo_root.join(file_name);
        let Ok(canonical_file) = candidate.canonicalize() else {
            continue;
        };
        if !canonical_file.starts_with(&canonical_root) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canonical_file) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_GUIDE_FILE_BYTES {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&canonical_file) else {
            continue;
        };
        if guide_defines_stable_tier_sign_off(&content) {
            return Some(file_name);
        }
    }
    None
}

/// Whether `content` (a workspace guide document) defines a stable-tier
/// breaking-change owner/operator sign-off rule.
fn guide_defines_stable_tier_sign_off(content: &str) -> bool {
    let mut in_stability_tiers_section: Option<usize> = None;
    let mut paragraph = String::new();
    let flush = |paragraph: &mut String, in_section: bool| -> bool {
        if paragraph.is_empty() {
            return false;
        }
        let matched = entry_defines_stable_tier_sign_off(paragraph, in_section);
        paragraph.clear();
        matched
    };
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if flush(&mut paragraph, in_stability_tiers_section.is_some()) {
                return true;
            }
            continue;
        }
        if let Some((level, heading)) = markdown_heading(trimmed) {
            if flush(&mut paragraph, in_stability_tiers_section.is_some()) {
                return true;
            }
            let lower_heading = heading.to_ascii_lowercase();
            if lower_heading.contains("stability tier") || lower_heading.contains("stability-tier")
            {
                in_stability_tiers_section = Some(level);
            } else if in_stability_tiers_section.is_some_and(|section_level| level <= section_level)
            {
                in_stability_tiers_section = None;
            }
            continue;
        }
        if starts_markdown_list_item(trimmed)
            && flush(&mut paragraph, in_stability_tiers_section.is_some())
        {
            return true;
        }
        if !paragraph.is_empty() {
            paragraph.push(' ');
        }
        paragraph.push_str(trimmed);
    }
    flush(&mut paragraph, in_stability_tiers_section.is_some())
}

fn entry_defines_stable_tier_sign_off(entry: &str, in_stability_tiers_section: bool) -> bool {
    let lower = entry.to_ascii_lowercase();
    if !lower.contains("breaking") || !mentions_sign_off_or_approval(&lower) {
        return false;
    }
    (in_stability_tiers_section && contains_word(&lower, "stable"))
        || lower.contains("stable-tier")
        || lower.contains("stable tier")
}

fn mentions_sign_off_or_approval(lower: &str) -> bool {
    lower.contains("sign-off")
        || lower.contains("sign off")
        || lower.contains("signoff")
        || ((contains_word(lower, "owner") || contains_word(lower, "operator"))
            && contains_word(lower, "approval"))
}

fn markdown_heading(trimmed: &str) -> Option<(usize, &str)> {
    let level = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &trimmed[level..];
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some((level, rest.trim()))
}

fn starts_markdown_list_item(trimmed: &str) -> bool {
    trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ")
}

fn contains_word(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices(word).any(|(start, matched)| {
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let end = start + matched.len();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        before_ok && after_ok
    })
}

pub(crate) fn pilot_admission_hold(
    rt: &Run,
    task_id: &str,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let task = task::get_task(rt.stored(), task_id)?;
    pilot_admission_hold_in(rt, &task, &comments, &|| {
        task::get_task_history(rt.stored(), task_id)
    })
}

/// [`pilot_admission_hold`] over a task and comments the caller has
/// read, reading history through `history` only when a pilot receipt
/// needs it. Pull admission re-checks the candidate it is about to claim
/// this way, from the bundle its exclusive section already read, rather
/// than reading the store inside that section [ORB-14724].
pub(crate) fn pilot_admission_hold_in(
    rt: &Run,
    task: &Task,
    comments: &[TaskComment],
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    Ok(pilot_admission_hold_with_audit(
        rt,
        task,
        comments,
        history,
        &|receipt| task_pilot_audit(rt.stored(), &task.id, receipt),
    )?)
}

/// The same hold projection with an aggregate's artifact reader, so a
/// decision scan does not reopen the bundle for its pilot receipt.
pub(crate) fn pilot_admission_hold_with_audit(
    rt: &Run,
    task: &Task,
    comments: &[TaskComment],
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
    audit: &dyn Fn(orbit_types::task::CommentReceipt<'_>) -> Result<Value, PilotAuditReadError>,
) -> Result<Option<PilotAdmissionHold>, PilotAuditReadError> {
    // Deterministic stable-tier breaking-change hold on `proposed` tasks.
    // Independent of the pilot's assessment, `no-pilot` and `no-diff-expected`.
    if let Some(hold) = stable_tier_breaking_hold(rt.host(), task, history)? {
        return Ok(Some(PilotAdmissionHold::StableTierBreaking(hold)));
    }
    // A no-diff task's result lies outside the repository, so its pilot
    // assessment no longer applies and holds nothing, `host_operational`
    // included.
    if is_no_diff_task(&task.tags) {
        return Ok(None);
    }
    // [ORB-21238] An operator's `no-pilot` skip bypasses stale assessments
    // and ordinary pilot findings. A current host-operational hold is
    // checked below first because skipping a pilot cannot resolve the
    // owner-side condition it recorded.
    let material = validation_material(task);
    // Atomic pilot application seals an assessment artifact in a
    // task-pilot-authored comment carrying its replay receipt. Read that
    // durable evidence (or a legacy inline audit), not a history summary
    // or an uncommitted agent result. `pilot_receipts` is the only
    // actor-and-receipt filter. The newest receipt settles the read; an
    // undecodable body is an error, not a skip.
    if let Some((comment, receipt)) = pilot_receipts(comments).next() {
        let audit = audit(receipt)?;
        let assessment = audit.get("assessment").ok_or_else(|| {
            PilotAuditReadError::UnreadableEvidence(
                "pilot receipt is missing its assessment".into(),
            )
        })?;
        if pilot_requirements_stale(task, &audit, receipt.operation_id, history)? {
            if skips_pilot(&task.tags) {
                return Ok(None);
            }
            return Ok(Some(PilotAdmissionHold::StaleAssessment(format!(
                "The task description or acceptance criteria changed after its latest pilot. Dispatch is held until a new assessment completes. {}",
                skip::pilot_hold_remedies(task)
            ))));
        }
        let operation_id = receipt.operation_id;
        if assessment["disposition"] == "host_operational"
            || audit
                .get("host_operational_hold")
                .is_some_and(|hold| !hold.is_null())
        {
            // New receipts seal the assessed material. Older receipts have
            // no snapshot: hold conservatively until admission or a trusted
            // operator decision records one. A generic `updated` event
            // cannot distinguish a re-scope from unrelated metadata edits.
            let task_history = history()?;
            let recorded = audit
                .get("host_operational_hold")
                .filter(|hold| !hold.is_null())
                .cloned()
                .or_else(|| {
                    task_history.iter().rev().find_map(|entry| {
                        if let Some((answered, hold, _)) =
                            operator_resolution(entry, HOST_OPERATIONAL_RESOLVED)
                        {
                            return (answered == operation_id).then_some(hold);
                        }
                        if !matches!(entry.by.as_str(), "system" | "task-pilot") {
                            return None;
                        }
                        let (handed_off, hold) =
                            operator_handoff_record(entry, HOST_OPERATIONAL_HELD)?;
                        (handed_off == operation_id).then_some(hold)
                    })
                });
            let hold = match recorded {
                Some(hold) => Some(serde_json::from_value::<HostOperationalHold>(hold).map_err(
                    |error| {
                        PilotAuditReadError::UnreadableEvidence(format!(
                            "decode host operational hold: {error}"
                        ))
                    },
                )?),
                None => Some(HostOperationalHold::new(
                    task,
                    assessment["evidence"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )),
            };
            // The Git finding assesses the description and criteria, whose
            // freshness was checked above. Plan and selector edits leave
            // that instruction in place.
            if let Some(hold) = hold
                && (UtilityHold::SandboxedGitMetadata
                    .text_in(assessment)
                    .is_some()
                    || UtilityHold::ClaimedDecisionRoute
                        .text_in(assessment)
                        .is_some()
                    || hold.material == host_operational_material(task))
                && !operator_resolved(
                    &task_history,
                    HOST_OPERATIONAL_RESOLVED,
                    operation_id,
                    ("material", &hold.material),
                )
            {
                return Ok(Some(PilotAdmissionHold::HostOperational(hold)));
            }
        }
        if skips_pilot(&task.tags) {
            return Ok(None);
        }
        let operator_decision = operator_resolved(
            &history()?,
            OPERATOR_VALIDATION_RESOLVED,
            operation_id,
            ("material", &material),
        );
        let post_deploy = requirements_from_audit(task, &audit)?;
        let is_candidate_requirement = |requirement: &OperatorValidationRequirement| {
            !post_deploy
                .iter()
                .any(|owed| owed.criterion == requirement.criterion)
        };
        if let Some(hold) = audit
            .get("operator_validation_hold")
            .filter(|hold| !hold.is_null())
        {
            let mut hold: OperatorValidationHold =
                serde_json::from_value(hold.clone()).map_err(|error| {
                    PilotAuditReadError::UnreadableEvidence(format!(
                        "decode operator validation hold: {error}"
                    ))
                })?;
            hold.requirements.retain(is_candidate_requirement);
            if hold.material == material && !hold.requirements.is_empty() && !operator_decision {
                return Ok(Some(PilotAdmissionHold::OperatorValidation(hold)));
            }
        } else if !operator_decision {
            // Older pilot audits have no material snapshot. They remain
            // current only while no document edit follows their receipt.
            let edited = history()?.iter().any(|event| {
                event.at > comment.at && matches!(event.event.as_str(), "updated" | "renamed")
            });
            if !edited {
                let mut registered = rt.host().allowlist_known_tool_names();
                registered.sort();
                let requirements = invoked_operator_requirements(
                    assessment,
                    operator_validation_requirements(task, &registered),
                )
                .into_iter()
                .filter(is_candidate_requirement)
                .collect::<Vec<_>>();
                if !requirements.is_empty() {
                    return Ok(Some(PilotAdmissionHold::OperatorValidation(
                        OperatorValidationHold::new(task, requirements),
                    )));
                }
            }
        }
        // Ranked after the other findings: it holds only some hosts, so a
        // duplicate or landed finding must not hide behind it.
        let native_os = match audit.get("native_os_hold").filter(|hold| !hold.is_null()) {
            Some(hold) => {
                let hold = decode_native_os_hold(hold)?;
                let tags = TaskOsRequirement::from_tags(&task.tags);
                let current = hold.criteria == criteria_digest(task) && hold.outstanding(&tags);
                (current && !native_os_resolved(&history()?, &hold))
                    .then_some(PilotAdmissionHold::NativeOs(hold))
            }
            None => None,
        };
        if operator_overrode(&history()?, operation_id) {
            return Ok(feasibility_rules_hold(rt, task, &audit, history)?.or(native_os));
        }
        for (field, hold) in [
            ("already_landed", PilotAdmissionHold::AlreadyLanded),
            ("duplicate_of", PilotAdmissionHold::Duplicate),
        ] {
            if assessment.get(field).is_some_and(|value| !value.is_null()) {
                return Ok(Some(hold));
            }
        }
        // The host's footprint marker holds like a finding: the task's
        // selectors are not a verified footprint. An advisory warning
        // carries no marker, so it holds nothing here.
        if let Some(finding) = UtilityHold::FootprintUnresolved.find(assessment) {
            return Ok(Some(PilotAdmissionHold::FootprintUnresolved(
                footprint_hold_detail(finding),
            )));
        }
        // A clear latest assessment supersedes any older finding. Unrelated
        // comments and metadata edits do not release an existing hold.
        return Ok(feasibility_rules_hold(rt, task, &audit, history)?.or(native_os));
    }
    Ok(None)
}

/// [`pilot_admission_hold_in`] with the artifact manifest of a row
/// the caller already read. `None` resolves a receipt through the
/// canonical bundle read.
pub(crate) fn pilot_admission_hold_with(
    rt: &Run,
    task: &Task,
    comments: &[TaskComment],
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
    manifest: Option<&[ArtifactManifestFileV2]>,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    Ok(pilot_admission_hold_with_audit(
        rt,
        task,
        comments,
        history,
        &|receipt| task_pilot_audit_with(rt.stored(), &task.id, receipt, manifest),
    )?)
}

/// [`pilot_admission_hold`] from one listed row: the task, its
/// comments, its history and its manifest, with no further bundle read
/// unless a receipt names an artifact.
pub(crate) fn pilot_admission_hold_from_row(
    rt: &Run,
    row: &TaskRow,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    let history = &row.history;
    pilot_admission_hold_with(
        rt,
        &row.task,
        &row.comments,
        &|| Ok(history.clone()),
        Some(&row.artifacts),
    )
}

fn feasibility_rules_hold(
    rt: &Run,
    task: &Task,
    audit: &Value,
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    if !matches!(task.status, TaskStatus::Proposed | TaskStatus::Backlog)
        || feasibility_rules_current(audit)
    {
        return Ok(None);
    }
    // While a backlog task's next run would still adopt its kept publication
    // and no failed repilot is unresolved, stale feasibility rules alone do not
    // hold dispatch: repiloting it would rewrite selectors or crew and break
    // the preserved publication's digest. Unreadable publication records fail
    // closed and keep the hold.
    if task.status == TaskStatus::Backlog
        && task.job_run_id.is_some()
        && !pilot_repilot_unresolved(&history()?)
    {
        match TaskJob(rt).has_kept_publication(task) {
            Ok(true) => return Ok(None),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(
                    target: "orbit_core::app::task::pilot::admission",
                    task_id = %task.id,
                    %error,
                    "could not read preserved publication; keeping stale feasibility hold"
                );
            }
        }
    }
    Ok(Some(PilotAdmissionHold::StaleAssessment(format!(
        "The latest pilot did not assess the current feasibility rules. Dispatch is held until a new assessment completes. {}",
        skip::pilot_hold_remedies(task)
    ))))
}

/// The current native-host hold in `audit`, ignoring the operator's
/// `no-pilot` skip.
///
/// Resident `promote_held` requires a current pilot free of unresolved
/// holds, while ordinary dispatch honors the `no-pilot` skip for routine
/// findings. The workflow-admission projection above respects that skip,
/// so this keeps native holds for the resident held-approval path only:
/// satisfaction through the matching `os:` tag, a criteria re-scope and
/// trusted resolutions still release the hold, exactly as the projection
/// judges them. Ordinary admission keeps its documented `no-pilot`
/// bypass; only the resident held-approval path calls this.
pub(crate) fn pilot_native_hold_ignoring_pilot_skip(
    _rt: &Base,
    task: &Task,
    audit: &Value,
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
) -> Result<Option<PilotAdmissionHold>, OrbitError> {
    let Some(hold) = audit.get("native_os_hold").filter(|hold| !hold.is_null()) else {
        return Ok(None);
    };
    let hold = decode_native_os_hold(hold)?;
    let tags = TaskOsRequirement::from_tags(&task.tags);
    let current = hold.criteria == criteria_digest(task) && hold.outstanding(&tags);
    if current && !native_os_resolved(&history()?, &hold) {
        return Ok(Some(PilotAdmissionHold::NativeOs(hold)));
    }
    Ok(None)
}

/// Hold a non-owner remote claim when an acceptance criterion explicitly
/// requires execution or measurement on the workspace owner and has neither
/// a recorded machine requirement, a current `post_deploy` typing, an
/// operator resolution of that machine hold, nor a `no-pilot` skip.
pub(crate) fn explicit_owner_host_claim_hold(
    context: &OwnerHostClaimContext<'_>,
    task: &Task,
    comments: &[TaskComment],
    history: &dyn Fn() -> Result<Vec<TaskHistoryEntry>, OrbitError>,
    machine_id: Option<&str>,
) -> Result<Option<String>, OrbitError> {
    if skips_pilot(&task.tags) {
        return Ok(None);
    }
    let required = explicit_owner_host_criteria(&task.acceptance_criteria);
    if required.is_empty() {
        return Ok(None);
    }
    let is_owner = machine_id.is_some_and(|machine| {
        context.owner_machine_id == Some(machine)
            || context.workspace_owner_machine_id == Some(machine)
    });
    if is_owner {
        return Ok(None);
    }
    let mut covered = Vec::new();
    if let Some((_, receipt)) = pilot_receipts(comments).next() {
        let audit = (context.audit)(receipt)?;
        if !pilot_requirements_stale(task, &audit, receipt.operation_id, history)? {
            for owed in requirements_from_audit(task, &audit)? {
                covered.push(owed.criterion);
            }
            if let Some(hold) = audit.get("native_os_hold").filter(|value| !value.is_null()) {
                let hold = decode_native_os_hold(hold)?;
                if hold.criteria == criteria_digest(task) {
                    if native_os_resolved(&history()?, &hold) {
                        return Ok(None);
                    }
                    if let Some(machine) = &hold.machine {
                        covered.extend(machine.criteria.iter().copied());
                    }
                }
            }
        }
    }
    let uncovered = required
        .into_iter()
        .filter(|criterion| !covered.contains(criterion))
        .collect::<Vec<_>>();
    if uncovered.is_empty() {
        return Ok(None);
    }
    let label = criteria_label(&uncovered);
    if context.owner_machine_id.is_none() && context.workspace_owner_machine_id.is_none() {
        return Ok(Some(format!(
            "Owner-host requirement: {label} explicitly requires execution or \
             measurement on the workspace owner, and this workspace has no owner machine \
             identity; a follower cannot claim it."
        )));
    }
    Ok(Some(format!(
        "Owner-host requirement: {label} explicitly requires execution or measurement on \
         the workspace owner and has no recorded machine requirement; a follower cannot satisfy \
         it. Re-pilot the task so `required_machine` routes it to the owner."
    )))
}

fn decode_native_os_hold(hold: &Value) -> Result<NativeOsHold, PilotAuditReadError> {
    serde_json::from_value(hold.clone()).map_err(|error| {
        PilotAuditReadError::UnreadableEvidence(format!("decode native OS hold: {error}"))
    })
}

/// Whether an operator's `approve-anyway` or `clear` answers the pilot
/// receipt `operation_id`, releasing its duplicate and already-landed findings.
fn operator_overrode(history: &[TaskHistoryEntry], operation_id: &str) -> bool {
    history.iter().any(|entry| {
        is_human_attributed_task_actor(&entry.by)
            && matches!(
                &entry.decision,
                Some(TaskDecision::PilotAdmission { operation_id: answered, verdict, .. })
                    if answered == operation_id && verdict.overrides_findings()
            )
    })
}

/// What an operator reads for a footprint hold: the finding's own text, then
/// the ways to release it.
fn footprint_hold_detail(finding: &Value) -> String {
    let text =
        warning_text(finding).unwrap_or("The pilot could not establish the task's lock footprint.");
    format!(
        "{text} Dispatch is held until a new assessment establishes a bounded footprint, or an operator records `task-pilot-admission: approve-anyway` or `task-pilot-admission: clear` as a comment's first line. A later assessment supersedes that decision."
    )
}
