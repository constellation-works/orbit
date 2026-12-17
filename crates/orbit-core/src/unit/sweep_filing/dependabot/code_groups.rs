//! Bounded logical remediation groups for Code scanning alerts.
//!
//! GitHub reports one alert per location, so a single repair — one tainted
//! source, one unsafe construct — arrives as several alerts at sibling line
//! offsets or across several files. One task per alert produced dozens of
//! records for one edit and sent executors to reconcile work another task had
//! already landed (F2026-09-097, F2026-09-105).
//!
//! Alerts join one group when their *scan provenance* (tool identity and
//! analyzed ref), their *rule* and their *scanner message* all agree. No one
//! of those carries the decision: the same rule twice in one file with
//! different messages describes two findings and stays split, and the same
//! message under a different rule or from a different analysis stays split
//! too. Line and column offsets are deliberately absent from the signature —
//! that is what lets sibling locations of one data flow collapse into one
//! repair.
//!
//! Coverage stays per alert. Every alert keeps the generated key it has always
//! had, a group task carries the key of every member, and the sweep asks the
//! shared duplicate check once per alert. Existing per-alert tasks therefore
//! keep covering their alert with no migration, and an alert that appears
//! after a group was filed becomes explicit delta work instead of silently
//! widening a task somebody may already be running.

use orbit_types::task::{
    CODE_SCANNING_DISPOSITIONS_ARTIFACT, CODE_SCANNING_DISPOSITIONS_SCHEMA_VERSION,
    CodeScanningAlertEvidence, CodeScanningGroupEvidence, TaskComplexity, TaskDecision,
    TaskRelation, TaskRelationType, TaskStatus, TaskType,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::filing::{
    CODE_GROUP_KEY_PREFIX, CODE_KEY_PREFIX, CODE_TITLE_PREFIX, alert_number,
    append_collection_bounds, field, priority_for_rank, severity_rank,
};
use super::snapshot::UNKNOWN_REPOSITORY;
use crate::app::task::TaskAddParams;
use crate::unit::crew_pool::CODE_SCANNING_TAG;
use crate::unit::sweep_filing::{digest, display, seeded_file_selectors, truncate_chars};

/// One leaf task has to stay executable, so a group is bounded both by how
/// many alerts it carries and by how many distinct files it spans. A cause
/// that exceeds either bound splits into consecutive groups rather than
/// growing into a task nobody can finish in one pass.
const MAX_GROUP_ALERTS: usize = 12;

const MAX_GROUP_PATHS: usize = 5;

/// How many alert locations an acceptance criterion names inline before it
/// defers to the ledger in the description.
const MAX_INLINE_LOCATIONS: usize = 5;

const ARTIFACT_ATTACHMENT_TOOL: &str = "orbit.task.artifact:put";

/// One Code scanning line coordinate, preserving the raw display text,
/// parsed line number, and numeric JSON sort key independently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AlertLine {
    /// Numeric JSON `u64` value when present as a JSON number; `0` otherwise.
    numeric: u64,
    /// Parsed line number from a JSON number or numeric string.
    parsed: Option<u64>,
    /// Trimmed display text as `field` renders it; empty when absent or non-scalar.
    raw: String,
}

impl AlertLine {
    pub(super) fn from_line(line: Option<u64>) -> Self {
        match line {
            Some(number) => Self {
                numeric: number,
                parsed: Some(number),
                raw: number.to_string(),
            },
            None => Self::absent(),
        }
    }

    fn from_value(value: Option<&Value>) -> Self {
        match value {
            Some(Value::Number(number)) => {
                let parsed = number.as_u64();
                Self {
                    numeric: parsed.unwrap_or_default(),
                    parsed,
                    raw: number.to_string(),
                }
            }
            Some(Value::String(text)) => {
                let trimmed = text.trim();
                Self {
                    numeric: 0,
                    parsed: trimmed.parse().ok(),
                    raw: trimmed.to_string(),
                }
            }
            Some(Value::Bool(flag)) => Self {
                numeric: 0,
                parsed: None,
                raw: flag.to_string(),
            },
            _ => Self::absent(),
        }
    }

    fn absent() -> Self {
        Self {
            numeric: 0,
            parsed: None,
            raw: String::new(),
        }
    }

    pub(super) fn parsed(&self) -> Option<u64> {
        self.parsed
    }

    fn numeric(&self) -> u64 {
        self.numeric
    }

    fn raw(&self) -> &str {
        &self.raw
    }
}

/// Typed grouping, dedupe and filing view of one Code scanning alert.
///
/// Decoded once from a fresh provider snapshot row, projected directly from
/// persisted [`CodeScanningAlertEvidence`], or constructed directly by the
/// legacy markdown reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CodeScanningFilingAlert {
    pub(super) number: u64,
    pub(super) rule_id: String,
    pub(super) rule_name: String,
    pub(super) security_severity: String,
    pub(super) tool_name: String,
    pub(super) tool_version: String,
    pub(super) tool_guid: String,
    pub(super) message: String,
    pub(super) git_ref: String,
    pub(super) commit_sha: String,
    pub(super) path: String,
    pub(super) start_line: AlertLine,
    pub(super) end_line: AlertLine,
    pub(super) created_at: String,
    pub(super) updated_at: String,
    pub(super) html_url: String,
}

impl CodeScanningFilingAlert {
    /// Decode one provider snapshot alert row once at the filing boundary.
    pub(super) fn from_row(alert: &Value) -> Self {
        Self {
            number: alert_number(alert),
            rule_id: field(alert, "rule_id"),
            rule_name: field(alert, "rule_name"),
            security_severity: field(alert, "security_severity"),
            tool_name: field(alert, "tool_name"),
            tool_version: field(alert, "tool_version"),
            tool_guid: field(alert, "tool_guid"),
            message: field(alert, "message"),
            git_ref: field(alert, "ref"),
            commit_sha: field(alert, "commit_sha"),
            path: field(alert, "path"),
            start_line: AlertLine::from_value(alert.get("start_line")),
            end_line: AlertLine::from_value(alert.get("end_line")),
            created_at: field(alert, "created_at"),
            updated_at: field(alert, "updated_at"),
            html_url: field(alert, "html_url"),
        }
    }

    /// Project persisted typed evidence into the filing view, normalizing an
    /// empty `tool_guid` through [`display`] so typed and legacy records with
    /// a missing GUID compute the same cause key.
    pub(super) fn from_evidence(evidence: &CodeScanningAlertEvidence) -> Self {
        Self {
            number: evidence.number,
            rule_id: evidence.rule_id.trim().to_string(),
            rule_name: evidence.rule_name.trim().to_string(),
            security_severity: evidence.security_severity.trim().to_string(),
            tool_name: evidence.tool_name.trim().to_string(),
            tool_version: evidence.tool_version.trim().to_string(),
            tool_guid: display(&evidence.tool_guid).trim().to_string(),
            message: evidence.message.trim().to_string(),
            git_ref: evidence.git_ref.trim().to_string(),
            commit_sha: evidence.commit_sha.trim().to_string(),
            path: evidence.path.trim().to_string(),
            start_line: AlertLine::from_line(evidence.start_line),
            end_line: AlertLine::from_line(evidence.end_line),
            created_at: evidence.created_at.trim().to_string(),
            updated_at: evidence.updated_at.trim().to_string(),
            html_url: evidence.html_url.trim().to_string(),
        }
    }

    /// Project this alert into persisted typed creation-history evidence.
    pub(super) fn to_evidence(&self, repository: &str) -> CodeScanningAlertEvidence {
        CodeScanningAlertEvidence {
            repository: repository.to_string(),
            number: self.number,
            rule_id: self.rule_id.clone(),
            rule_name: self.rule_name.clone(),
            security_severity: self.security_severity.clone(),
            tool_name: self.tool_name.clone(),
            tool_version: self.tool_version.clone(),
            tool_guid: self.tool_guid.clone(),
            message: self.message.clone(),
            git_ref: self.git_ref.clone(),
            commit_sha: self.commit_sha.clone(),
            path: self.path.clone(),
            start_line: self.start_line.parsed(),
            end_line: self.end_line.parsed(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            html_url: self.html_url.clone(),
        }
    }

    /// Line suffix rendered from raw start/end coordinates, preserving
    /// non-numeric or unnormalized raw display values.
    pub(super) fn line_suffix(&self) -> String {
        let start = self.start_line.raw();
        let end = self.end_line.raw();
        match (start.is_empty(), end.is_empty(), start == end) {
            (true, _, _) => String::new(),
            (false, true, _) | (false, false, true) => format!(" line {start}"),
            (false, false, false) => format!(" lines {start}-{end}"),
        }
    }
}

/// A set of Code scanning alerts that the collected evidence says share one
/// repair.
pub(super) struct CodeAlertGroup {
    pub(super) cause_key: String,
    pub(super) alerts: Vec<CodeScanningFilingAlert>,
}

/// An alert of the same cause that an open task already owns.
pub(super) struct CoveredAlert {
    pub(super) number: u64,
    pub(super) task_id: String,
}

/// Everything the sweep and the consolidation path both need to render one
/// group task through the same builder.
pub(super) struct CodeGroupTaskRequest<'a> {
    /// The repository the alerts belong to, when the evidence names one.
    pub(super) repository: Option<&'a str>,
    /// The Code scanning collection bounds. `None` renders no bounds section;
    /// an explicit `null` collected from the host is rendered as such.
    pub(super) collection_bounds: Option<&'a Value>,
    pub(super) group: &'a CodeAlertGroup,
    /// Same-cause alerts left out of this task because open work owns them.
    pub(super) covered_siblings: &'a [CoveredAlert],
    /// Filing-base checkout the alert paths are seeded against. Paths missing
    /// there, or inside `.git`/`.orbit`, are dropped rather than filed.
    pub(super) repo_root: &'a Path,
}

/// The generated per-alert coverage key. This is the identity the sweep has
/// always deduplicated on, so a group task carrying it covers exactly the
/// alerts it lists and nothing else.
pub(super) fn alert_key(repository: &str, alert: &CodeScanningFilingAlert) -> String {
    digest(&["code-scanning", repository, &alert.number.to_string()])
}

/// The shared-repair identity: scan provenance, rule, and canonical scanner
/// message together. Every component must agree for two alerts to group.
pub(super) fn cause_key(repository: &str, alert: &CodeScanningFilingAlert) -> String {
    digest(&[
        "code-scanning-cause",
        repository,
        &alert.tool_name.to_ascii_lowercase(),
        &alert.tool_guid.to_ascii_lowercase(),
        &alert.git_ref,
        &alert.rule_id,
        &canonical_message(&alert.message),
    ])
}

/// Partition `alerts` into bounded groups, ordered by their lowest alert
/// number so a snapshot and its reordering produce the same sequence.
pub(super) fn group_code_alerts(
    repository: &str,
    alerts: Vec<CodeScanningFilingAlert>,
) -> Vec<CodeAlertGroup> {
    let mut by_cause: BTreeMap<String, Vec<CodeScanningFilingAlert>> = BTreeMap::new();
    for alert in alerts {
        by_cause
            .entry(cause_key(repository, &alert))
            .or_default()
            .push(alert);
    }

    let mut groups = by_cause
        .into_iter()
        .flat_map(|(cause_key, alerts)| split_within_bounds(cause_key, alerts))
        .collect::<Vec<_>>();
    groups.sort_by_key(lowest_alert_number);
    groups
}

/// The bounds a caller can report so an operator can see why a cause split.
pub(super) fn group_bounds() -> Value {
    json!({"max_alerts": MAX_GROUP_ALERTS, "max_paths": MAX_GROUP_PATHS})
}

pub(super) fn group_paths(group: &CodeAlertGroup) -> Vec<String> {
    distinct_paths(&group.alerts)
}

pub(super) fn group_alert_numbers(group: &CodeAlertGroup) -> Vec<u64> {
    let mut numbers = group
        .alerts
        .iter()
        .map(|alert| alert.number)
        .collect::<Vec<_>>();
    numbers.sort_unstable();
    numbers
}

pub(super) fn code_group_task_params(request: &CodeGroupTaskRequest<'_>) -> TaskAddParams {
    let repository = request.repository.unwrap_or(UNKNOWN_REPOSITORY);
    let alerts = &request.group.alerts;
    let rule = alerts[0].rule_id.as_str();
    // A per-alert (single-alert) task carries its evidence as a typed
    // creation decision; a group task carries its typed group identity.
    let single_evidence = match alerts.as_slice() {
        [alert] => Some(alert.to_evidence(repository)),
        _ => None,
    };
    let creation_decision = match &single_evidence {
        Some(evidence) => TaskDecision::CodeScanningAlert(evidence.clone()),
        None => TaskDecision::CodeScanningGroup(group_evidence(request)),
    };

    let mut tags = vec![CODE_SCANNING_TAG.to_string()];
    tags.extend(
        alerts
            .iter()
            .map(|alert| format!("{CODE_KEY_PREFIX}{}", alert_key(repository, alert))),
    );
    tags.push(format!(
        "{CODE_GROUP_KEY_PREFIX}{}",
        request.group.cause_key
    ));
    tags.push("security".to_string());

    // Seed a starting footprint from the alert locations that exist at the
    // filing base. Scanner locations are still only evidence of where the
    // finding was observed, not a promise of every file the repair will
    // modify: the task pilot and the run's own widening add the real repair
    // site on top of this seed, and missing or `.git`/`.orbit` paths are
    // dropped rather than filed.
    let context_files =
        seeded_file_selectors(distinct_paths(&request.group.alerts), request.repo_root);

    TaskAddParams {
        title: group_title(rule, request.group),
        description: group_description(request, single_evidence.as_ref()),
        acceptance_criteria: group_acceptance_criteria(rule, request.group),
        relations: covering_relations(request.covered_siblings),
        tags,
        required_tools: vec![ARTIFACT_ATTACHMENT_TOOL.to_string()],
        context_files,
        priority: priority_for_rank(highest_severity_rank(alerts)),
        complexity: TaskComplexity::Unassessed,
        task_type: Some(TaskType::Bug),
        status: Some(TaskStatus::Backlog),
        system_created: true,
        creation_decision: Some(creation_decision),
        ..TaskAddParams::default()
    }
}

/// Build a group's typed identity from its typed alerts.
/// Post-fix-scan deferral and rejected-owner suppression match on it; the
/// shared-cause and ledger prose stay for people and pre-typing readers.
/// An unnamed repository stays empty here rather than taking the prose's
/// placeholder.
fn group_evidence(request: &CodeGroupTaskRequest<'_>) -> CodeScanningGroupEvidence {
    let repository = request.repository.unwrap_or_default().to_string();
    let alerts = &request.group.alerts;
    CodeScanningGroupEvidence {
        git_ref: alerts
            .first()
            .map(|alert| alert.git_ref.clone())
            .unwrap_or_default(),
        cause_key: request.group.cause_key.clone(),
        alerts: alerts
            .iter()
            .map(|alert| alert.to_evidence(&repository))
            .collect(),
        repository,
    }
}

/// Locations of one cause are ordered file by file so a bound-forced split
/// lands on a file boundary whenever the bounds allow it.
fn split_within_bounds(
    cause_key: String,
    mut alerts: Vec<CodeScanningFilingAlert>,
) -> Vec<CodeAlertGroup> {
    alerts.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| start_line(left).cmp(&start_line(right)))
            .then_with(|| left.number.cmp(&right.number))
    });

    let mut groups = Vec::new();
    let mut members: Vec<CodeScanningFilingAlert> = Vec::new();
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for alert in alerts {
        let bound_reached = members.len() >= MAX_GROUP_ALERTS
            || (paths.len() >= MAX_GROUP_PATHS && !paths.contains(&alert.path));
        if bound_reached {
            groups.push(CodeAlertGroup {
                cause_key: cause_key.clone(),
                alerts: std::mem::take(&mut members),
            });
            paths.clear();
        }
        paths.insert(alert.path.clone());
        members.push(alert);
    }
    if !members.is_empty() {
        groups.push(CodeAlertGroup {
            cause_key,
            alerts: members,
        });
    }
    groups
}

fn lowest_alert_number(group: &CodeAlertGroup) -> u64 {
    group
        .alerts
        .iter()
        .map(|alert| alert.number)
        .min()
        .unwrap_or_default()
}

fn highest_severity_rank(alerts: &[CodeScanningFilingAlert]) -> u8 {
    alerts
        .iter()
        .filter_map(|alert| severity_rank(&alert.security_severity.to_ascii_lowercase()))
        .max()
        .unwrap_or(1)
}

fn distinct_paths(alerts: &[CodeScanningFilingAlert]) -> Vec<String> {
    let mut paths = alerts
        .iter()
        .filter(|alert| !alert.path.is_empty())
        .map(|alert| alert.path.clone())
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    paths
}

fn start_line(alert: &CodeScanningFilingAlert) -> u64 {
    alert.start_line.numeric()
}

/// Lowercase the scanner message into a token sequence. Punctuation and
/// spacing vary between analyses of one finding; the words do not. Digits are
/// kept, so `CWE-79` and `CWE-89` remain distinct causes.
fn canonical_message(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut separated = true;
    for character in message.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() {
            out.push(character);
            separated = false;
        } else if !separated {
            out.push(' ');
            separated = true;
        }
    }
    out.trim_end().to_string()
}

fn group_title(rule: &str, group: &CodeAlertGroup) -> String {
    let budget = 120usize.saturating_sub(CODE_TITLE_PREFIX.chars().count());
    let paths = distinct_paths(&group.alerts);
    let count = group.alerts.len();
    let body = match paths.as_slice() {
        _ if count == 1 => format!(
            "Fix {} in {}",
            display(rule),
            display(&group.alerts[0].path)
        ),
        [path] => format!("Fix {} at {count} locations in {path}", display(rule)),
        paths => format!(
            "Fix {} at {count} locations across {} files",
            display(rule),
            paths.len()
        ),
    };
    format!("{CODE_TITLE_PREFIX}{}", truncate_chars(&body, budget))
}

fn group_acceptance_criteria(rule: &str, group: &CodeAlertGroup) -> Vec<String> {
    let remediate = if let [alert] = group.alerts.as_slice() {
        format!(
            "Remediate Code scanning rule `{}` at `{}`{} with a real code or configuration fix; do not suppress, dismiss, or exclude the finding.",
            display(rule),
            display(&alert.path),
            alert.line_suffix(),
        )
    } else {
        format!(
            "Remediate Code scanning rule `{}` at every alert location listed in the task description ({}) with a real code or configuration fix; do not suppress, dismiss, or exclude any of them.",
            display(rule),
            inline_locations(&group.alerts),
        )
    };

    vec![
        remediate,
        "Preserve the intended behavior while removing the data flow or unsafe construct identified in the inline alert evidence.".to_string(),
        format!(
            "Attach one `{CODE_SCANNING_DISPOSITIONS_ARTIFACT}` report as specified in the task \
             description, with a disposition and source evidence for every listed alert."
        ),
        "Run the repository's documented validation and security checks and confirm the identified rule no longer reports at the affected locations. Use the repository's documented local CodeQL procedure for confirmation; a result based on incomplete semantic extraction is not acceptance evidence. Report source-side coverage and hosted alert closure separately: do not record a hosted alert as closed without a hosted rescan.".to_string(),
    ]
}

fn inline_locations(alerts: &[CodeScanningFilingAlert]) -> String {
    let mut rendered = alerts
        .iter()
        .take(MAX_INLINE_LOCATIONS)
        .map(|alert| format!("`{}`{}", display(&alert.path), alert.line_suffix()))
        .collect::<Vec<_>>()
        .join(", ");
    if alerts.len() > MAX_INLINE_LOCATIONS {
        rendered.push_str(&format!(
            ", and {} more in the ledger",
            alerts.len() - MAX_INLINE_LOCATIONS
        ));
    }
    rendered
}

fn group_description(
    request: &CodeGroupTaskRequest<'_>,
    single_evidence: Option<&CodeScanningAlertEvidence>,
) -> String {
    let alerts = &request.group.alerts;
    let mut out = "This task was filed from bounded Code scanning evidence collected on the engine-private host boundary. It does not require agent-side GitHub access.\n\n".to_string();

    if let Some(evidence) = single_evidence {
        append_single_alert_evidence(&mut out, evidence);
    } else {
        append_shared_cause(
            &mut out,
            request.repository.unwrap_or(UNKNOWN_REPOSITORY),
            alerts,
        );
        append_alert_ledger(&mut out, alerts);
    }

    append_disposition_contract(&mut out);
    append_covered_siblings(&mut out, request.covered_siblings);
    append_collection_bounds(&mut out, request.collection_bounds);

    out.push_str(if alerts.len() == 1 {
        "\nRemediate the identified rule at the affected location without suppressing or dismissing the finding, then run the repository's normal validation.\n"
    } else {
        "\nRemediate the shared cause once, confirm every location in the ledger, and run the repository's normal validation.\n"
    });
    out.push_str("\nUse the repository's documented local CodeQL procedure to confirm the repair. A CodeQL result based on incomplete semantic extraction cannot confirm it.\n");
    out
}

/// The single-alert record, rendered from typed evidence for people and
/// older binaries. Consolidation reads the typed decision, not these
/// bullets; only the legacy reader for pre-typing tasks parses them.
fn append_single_alert_evidence(out: &mut String, evidence: &CodeScanningAlertEvidence) {
    out.push_str(&format!(
        "## Alert evidence\n\n- Repository: `{}`\n- Alert: `#{}`\n- Rule: `{}` ({})\n- Security severity: `{}`\n- Tool: `{}` (version `{}`, guid `{}`)\n- Message: {}\n- Ref: `{}`\n- Commit: `{}`\n- Location: `{}`{}\n- Created: `{}`\n- Updated: `{}`\n- Alert URL: {}\n",
        evidence.repository,
        evidence.number,
        display(&evidence.rule_id),
        display(&evidence.rule_name),
        display(&evidence.security_severity),
        display(&evidence.tool_name),
        display(&evidence.tool_version),
        display(&evidence.tool_guid),
        display(&evidence.message),
        display(&evidence.git_ref),
        display(&evidence.commit_sha),
        display(&evidence.path),
        evidence_line_suffix(evidence),
        display(&evidence.created_at),
        display(&evidence.updated_at),
        display(&evidence.html_url),
    ));
}

fn evidence_line_suffix(evidence: &CodeScanningAlertEvidence) -> String {
    match (evidence.start_line, evidence.end_line) {
        (None, _) => String::new(),
        (Some(start), None) => format!(" line {start}"),
        (Some(start), Some(end)) if start == end => format!(" line {start}"),
        (Some(start), Some(end)) => format!(" lines {start}-{end}"),
    }
}

fn append_shared_cause(out: &mut String, repository: &str, alerts: &[CodeScanningFilingAlert]) {
    let lead = &alerts[0];
    let paths = distinct_paths(alerts);
    let severity = severity_name(highest_severity_rank(alerts));
    out.push_str(&format!(
        "## Shared cause\n\n- Repository: `{}`\n- Rule: `{}` ({})\n- Highest open security severity: `{severity}`\n- Tool: `{}` (version `{}`, guid `{}`)\n- Ref: `{}`\n- Message: {}\n- Grouped because: {} alerts across {} report this rule with this message from the same analysis, so the evidence puts them behind one repair. Their line and column offsets differ; the construct to repair does not.\n",
        repository,
        display(&lead.rule_id),
        display(&lead.rule_name),
        display(&lead.tool_name),
        display(&lead.tool_version),
        display(&lead.tool_guid),
        display(&lead.git_ref),
        display(&lead.message),
        alerts.len(),
        match paths.len() {
            0 => "an unreported location".to_string(),
            1 => format!("`{}`", paths[0]),
            count => format!("{count} files"),
        },
    ));
}

/// One bullet per alert. Rejected-owner matching reads each bullet as that
/// alert's own number and location, so both stay on this single line.
fn append_alert_ledger(out: &mut String, alerts: &[CodeScanningFilingAlert]) {
    out.push_str("\n## Per-alert evidence ledger\n\n");
    for alert in alerts {
        out.push_str(&format!(
            "- **Alert `#{}`** — location `{}`{}; security severity `{}`; analyzed commit `{}`; created `{}`; updated `{}`; alert URL: {}\n",
            alert.number,
            display(&alert.path),
            alert.line_suffix(),
            display(&alert.security_severity),
            display(&alert.commit_sha),
            display(&alert.created_at),
            display(&alert.updated_at),
            display(&alert.html_url),
        ));
    }
}

/// The reconciliation contract. A clean checkout whose repair already landed
/// is a real outcome; manufacturing a commit for it, or claiming another
/// task's commit, is not (F2026-09-097, F2026-09-101, F2026-09-105).
fn append_disposition_contract(out: &mut String) {
    out.push_str(&format!(
        "\n## Per-alert disposition\n\n\
         Attach one `{CODE_SCANNING_DISPOSITIONS_ARTIFACT}` JSON report before handoff. Set `schema_version` to `{CODE_SCANNING_DISPOSITIONS_SCHEMA_VERSION}` and put one object per listed alert in the `dispositions` array. Each object has a unique positive integer `alert_number`, a `disposition` from the list below, and a non-empty `evidence` string citing the source location and what you verified.\n\n\
         - `fixed` — this task changed the source and the rule no longer reports at that location.\n\
         - `already-covered` — the repair already landed. Set `covering_revision` to the full covering commit SHA, show it is an ancestor of the HEAD you validated, and cite the current source that carries it. Do not present another task's commit as this task's own change, and do not manufacture an empty or unrelated commit to satisfy delivery.\n\
         - `not-reproducible-in-source` — the reported location does not match the current source (a stale path, line, or message). Record what that location holds today.\n\n\
         Omit `covering_revision` for `fixed` unless the covering commit is already known. Omit it for `not-reproducible-in-source`.\n\n\
         Write the file under `.orbit/tmp/` and call `orbit.task.artifact` with `action` set to `put`, `id` set to this task, `path` set to `{CODE_SCANNING_DISPOSITIONS_ARTIFACT}`, and `source_path` set to the local file. For an owner-delivered claim, include the same file in the handoff's task artifacts. Keep the execution summary in plain text.\n\n\
         Source-side coverage and hosted alert closure are separate outcomes: do not record a hosted alert as closed without a hosted rescan.\n"
    ));
}

fn append_covered_siblings(out: &mut String, covered: &[CoveredAlert]) {
    if covered.is_empty() {
        return;
    }
    out.push_str(
        "\n## Already covered elsewhere\n\n\
         Open work already owns these alerts of the same cause. Leave them to their owner: do not repeat the repair here, and do not widen that task.\n\n",
    );
    for sibling in covered {
        out.push_str(&format!(
            "- Alert `#{}` — owned by {}\n",
            sibling.number, sibling.task_id
        ));
    }
}

fn covering_relations(covered: &[CoveredAlert]) -> Vec<TaskRelation> {
    let mut targets = covered
        .iter()
        .map(|sibling| sibling.task_id.clone())
        .collect::<Vec<_>>();
    targets.sort();
    targets.dedup();
    targets
        .into_iter()
        .map(|target| TaskRelation {
            relation_type: TaskRelationType::RelatedTo,
            target,
            regression: None,
        })
        .collect()
}

fn severity_name(rank: u8) -> &'static str {
    match rank {
        4.. => "critical",
        3 => "high",
        2 => "moderate",
        _ => "low",
    }
}
