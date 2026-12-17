//! Task readiness: what a `proposed` or `backlog` task still lacks before
//! automation will approve or admit it.
//!
//! [`readiness_gaps`] is the only implementation of the context-files and
//! complexity rules. Drain approval (`run auto --approve-proposed`) withholds a
//! `proposed` task on its first blocking gap, backlog admission withholds a
//! task with any blocking gap, and every read surface (task show, the task
//! write tools, the dashboard) projects the same gaps, so what a reader is told
//! a task lacks is exactly what automation checks.
//!
//! A backlog task with no footprint ([`declares_no_footprint`]) is not
//! refused, but it holds no file lock: a multi-slot drain holds it for the
//! task pilot and then runs it alone [ORB-15191]. Its advisory gap and the
//! task write warning ([`backlog_footprint_warning`]) say so.
//!
//! The operator's [`READINESS_WAIVED_TAG`] or the absence of an enabled
//! preparation routine waives two backlog gaps: missing context files
//! (the unknown-footprint rule) and unassessed complexity. Absence is a
//! catalog that was read and parsed and declares no enabled preparation
//! routine. A definition that cannot be read or parsed is not absence, so
//! the waiver is not granted. A waived gap is still
//! reported, as advisory and `waived`, and automatic selection admits the task
//! like ordinary ready work: it holds no file lock and does not reserve the
//! tree, so a drain may run it beside other work. Waits outside readiness
//! (host OS, labels, browser kit, human crew, dependencies, real lock holders)
//! are not readiness gaps, so the tag never lifts them. The proposed stage is
//! not waivable: approval still needs a prepared task.
//!
//! Readiness covers what an edit to the task fixes. Waits that clear on their
//! own — dependencies, context locks, host OS or crew, provider backoff, a red
//! base — are reported by the drain, not here. A `no-auto-approve` tag is an
//! operator choice, not a gap.

use serde_json::{Value, json};

use super::{NO_DIFF_EXPECTED_TAG, Task, TaskComplexity, TaskStatus};

/// The tag an operator adds to waive a backlog task's readiness gaps, so
/// automatic drain selection admits it like ordinary ready work.
pub const READINESS_WAIVED_TAG: &str = "readiness-waived";

const CONTEXT_FILES_FIX: &str = "add context files, run the task pilot, or tag no-diff-expected";

const COMPLEXITY_FIX: &str = "set --complexity, or run the task pilot";

/// The lifecycle stage readiness is judged against. Only `proposed` and
/// `backlog` tasks wait on preparation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadinessStage {
    /// Awaiting approval; drain approval checks every gap.
    Proposed,
    /// Approved and queued; admission checks only the complexity gap.
    Backlog,
}

impl ReadinessStage {
    /// The stage for `status`, or `None` for a status readiness does not
    /// describe.
    pub fn of(status: TaskStatus) -> Option<Self> {
        match status {
            TaskStatus::Proposed => Some(Self::Proposed),
            TaskStatus::Backlog => Some(Self::Backlog),
            _ => None,
        }
    }
}

/// Whether the checkout declares an enabled preparation routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskPilotState {
    /// One or more enabled definitions, regardless of ownership or pauses.
    Enabled,
    /// No enabled preparation routine.
    Off,
}

/// Why automatic backlog admission waives a readiness gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadinessWaiver {
    /// The operator's task tag.
    Operator,
    /// The workspace has no enabled preparation routine.
    PilotOff,
}

impl ReadinessWaiver {
    /// The wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::PilotOff => "pilot_off",
        }
    }
}

/// What a task lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadinessGapCode {
    /// No `context_files`, and the task is expected to produce a diff.
    MissingContextFiles,
    /// Complexity is `unassessed` or absent, and the task is expected to
    /// produce a diff.
    UnassessedComplexity,
}

impl ReadinessGapCode {
    /// The wire code; also the drain's hold reason for the same gap.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingContextFiles => "missing_context_files",
            Self::UnassessedComplexity => "unassessed_complexity",
        }
    }
}

/// Whether automation refuses the task while the gap stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadinessSeverity {
    /// Automation will not approve or admit the task.
    Blocking,
    /// Automation proceeds, but the run starts with less to go on.
    Advisory,
}

impl ReadinessSeverity {
    /// The wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocking => "blocking",
            Self::Advisory => "advisory",
        }
    }
}

/// One thing a task lacks, with what it costs and how to supply it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadinessGap {
    pub code: ReadinessGapCode,
    pub severity: ReadinessSeverity,
    /// What the gap means for this task, in one sentence.
    pub message: &'static str,
    /// How to close it.
    pub fix: &'static str,
    /// The waiver source, when the gap is advisory and admission proceeds.
    pub waived_by: Option<ReadinessWaiver>,
}

impl ReadinessGap {
    pub fn is_blocking(&self) -> bool {
        self.severity == ReadinessSeverity::Blocking
    }

    /// `{code, severity, message, fix}`, plus `waived` and `waived_by`
    /// for a waived gap.
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "code": self.code.as_str(),
            "severity": self.severity.as_str(),
            "message": self.message,
            "fix": self.fix,
        });
        if let Some(waiver) = self.waived_by {
            value["waived"] = Value::Bool(true);
            value["waived_by"] = json!(waiver.as_str());
        }
        value
    }
}

/// A `proposed` or `backlog` task's readiness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskReadiness {
    pub stage: ReadinessStage,
    pub gaps: Vec<ReadinessGap>,
}

impl TaskReadiness {
    /// Ready means no blocking gap; advisory gaps do not hold a task.
    pub fn ready(&self) -> bool {
        !self.gaps.iter().any(ReadinessGap::is_blocking)
    }

    /// The codes of the gaps an operator can still waive: unwaived gaps the
    /// stage lets [`READINESS_WAIVED_TAG`] waive.
    pub fn waivable(&self) -> Vec<ReadinessGapCode> {
        self.gaps
            .iter()
            .filter(|gap| gap.waived_by.is_none() && is_waivable(self.stage, gap.code))
            .map(|gap| gap.code)
            .collect()
    }

    /// `{ready, gaps: [{code, severity, message, fix, waived?, waived_by?}]}`, plus
    /// `waivable: [code]` while an operator can still waive a gap.
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "ready": self.ready(),
            "gaps": self.gaps.iter().map(ReadinessGap::to_json).collect::<Vec<_>>(),
        });
        let waivable = self.waivable();
        if !waivable.is_empty() {
            value["waivable"] = json!(
                waivable
                    .iter()
                    .map(|code| code.as_str())
                    .collect::<Vec<_>>()
            );
        }
        value
    }
}

/// Whether `tags` carry the operator's readiness waiver.
pub fn has_readiness_waiver_tag(tags: &[String]) -> bool {
    tags.iter().any(|tag| tag == READINESS_WAIVED_TAG)
}

/// The waiver for a task at `stage`. An explicit operator waiver takes
/// precedence over the workspace's pilot setting.
pub fn readiness_waiver(
    stage: ReadinessStage,
    tags: &[String],
    pilot: TaskPilotState,
) -> Option<ReadinessWaiver> {
    if stage != ReadinessStage::Backlog {
        return None;
    }
    if has_readiness_waiver_tag(tags) {
        Some(ReadinessWaiver::Operator)
    } else if pilot == TaskPilotState::Off {
        Some(ReadinessWaiver::PilotOff)
    } else {
        None
    }
}

/// The gaps an operator can waive at `stage`: every backlog gap, no proposed
/// one. Host and crew waits are not readiness gaps, so never waivable.
pub fn is_waivable(stage: ReadinessStage, _code: ReadinessGapCode) -> bool {
    stage == ReadinessStage::Backlog
}

/// Whether a task declares no footprint: no `context_files`, and no
/// [`NO_DIFF_EXPECTED_TAG`] saying it edits nothing. Such a task holds no
/// file lock, so it can conflict with any concurrent work.
pub fn declares_no_footprint(tags: &[String], context_files: &[String]) -> bool {
    context_files.is_empty() && !tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG)
}

/// Whether multi-slot admission applies the unknown-footprint rule to a
/// task: it declares no footprint ([`declares_no_footprint`]) and has no
/// readiness waiver. A waived task holds no file
/// lock and reserves nothing, so it waits for no pilot or exclusive slot and
/// holds no whole tree while it runs.
pub fn footprint_rule_applies(
    tags: &[String],
    context_files: &[String],
    pilot: TaskPilotState,
) -> bool {
    declares_no_footprint(tags, context_files)
        && readiness_waiver(ReadinessStage::Backlog, tags, pilot).is_none()
}

/// The gaps of a task at `stage`, in the order drain approval reports them:
/// missing context files, then unassessed complexity.
///
/// A [`NO_DIFF_EXPECTED_TAG`] task has none: it has no modification targets to
/// declare or size. Otherwise a task needs context selectors (blocking when
/// proposed; advisory in the backlog, where a multi-slot drain holds the task
/// for a footprint rather than refusing it) and an assessed complexity
/// (blocking at both stages).
pub fn readiness_gaps(
    stage: ReadinessStage,
    tags: &[String],
    context_files: &[String],
    complexity: Option<TaskComplexity>,
    pilot: TaskPilotState,
) -> Vec<ReadinessGap> {
    let mut gaps = Vec::new();
    if tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG) {
        return gaps;
    }
    let waived_by = readiness_waiver(stage, tags, pilot);
    if declares_no_footprint(tags, context_files) {
        gaps.push(ReadinessGap {
            code: ReadinessGapCode::MissingContextFiles,
            severity: match stage {
                ReadinessStage::Proposed => ReadinessSeverity::Blocking,
                ReadinessStage::Backlog => ReadinessSeverity::Advisory,
            },
            message: match (stage, waived_by) {
                (ReadinessStage::Proposed, _) => {
                    "No context files, so a drain won't auto-approve it."
                }
                (ReadinessStage::Backlog, None) => {
                    "No context files, so no file lock: it can conflict with concurrent \
                     work. A multi-slot drain holds it for the task pilot, then runs it alone."
                }
                (ReadinessStage::Backlog, Some(ReadinessWaiver::Operator)) => {
                    "No context files and a waived footprint rule: it holds no file lock, \
                     so a drain may run it beside work it can conflict with."
                }
                (ReadinessStage::Backlog, Some(ReadinessWaiver::PilotOff)) => {
                    "No context files and no task pilot enabled: it holds no file lock, \
                     so a drain runs it beside work it can conflict with."
                }
            },
            fix: CONTEXT_FILES_FIX,
            waived_by,
        });
    }
    if !complexity.is_some_and(TaskComplexity::is_assessed) {
        gaps.push(ReadinessGap {
            code: ReadinessGapCode::UnassessedComplexity,
            severity: if waived_by.is_some() {
                ReadinessSeverity::Advisory
            } else {
                ReadinessSeverity::Blocking
            },
            message: match (stage, waived_by) {
                (ReadinessStage::Proposed, _) => {
                    "Complexity unassessed, so a drain won't auto-approve it."
                }
                (ReadinessStage::Backlog, None) => {
                    "Complexity unassessed, so automation won't admit it."
                }
                (ReadinessStage::Backlog, Some(ReadinessWaiver::Operator)) => {
                    "Complexity unassessed and waived: automation admits it with its \
                     configured or default crew."
                }
                (ReadinessStage::Backlog, Some(ReadinessWaiver::PilotOff)) => {
                    "Complexity unassessed and no task pilot enabled: a drain admits it \
                     with its configured or default crew."
                }
            },
            fix: COMPLEXITY_FIX,
            waived_by,
        });
    }
    gaps
}

/// The task's readiness, or `None` for a status other than `proposed` or
/// `backlog`.
pub fn task_readiness(task: &Task, pilot: TaskPilotState) -> Option<TaskReadiness> {
    ReadinessStage::of(task.status).map(|stage| TaskReadiness {
        stage,
        gaps: readiness_gaps(
            stage,
            &task.tags,
            &task.context_files,
            task.complexity,
            pilot,
        ),
    })
}

/// The `readiness` enrichment of a task readout; `None` (the key omitted) for
/// a status readiness does not describe.
pub fn task_readiness_json(task: &Task, pilot: TaskPilotState) -> Option<Value> {
    task_readiness(task, pilot).map(|readiness| readiness.to_json())
}

/// The warning a task write returns when it leaves the task in `backlog` with
/// no footprint: the backlog gap's message and fix, so the writer reads the
/// same words as readiness, waived or not. `None` for every other task.
pub fn backlog_footprint_warning(task: &Task, pilot: TaskPilotState) -> Option<String> {
    if task.status != TaskStatus::Backlog {
        return None;
    }
    readiness_gaps(
        ReadinessStage::Backlog,
        &task.tags,
        &task.context_files,
        task.complexity,
        pilot,
    )
    .into_iter()
    .find(|gap| gap.code == ReadinessGapCode::MissingContextFiles)
    .map(|gap| format!("{} Fix: {}.", gap.message, gap.fix))
}
