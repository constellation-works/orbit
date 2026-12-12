//! The script-step capability: the request the job executor hands its host
//! for one attempt of a `target: script:<name>` step, and the answer. An
//! approved act's step (`decision-act:script`) uses the same answer for a
//! saved script or an unsaved line.
//!
//! The host owns the grant check, the snapshot and the sandboxed spawn; the
//! executor owns what the answer means for the step (its output, retry and
//! the `script_execution` audit entry).

use orbit_types::workflow::activity_job::{ScriptExecutionRecord, ScriptOutputSet};
use serde_json::Value;

/// One attempt of a script step.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptStepRequest {
    pub run_id: String,
    pub step_id: String,
    /// The script name (`script:<name>` without its prefix).
    pub script: String,
    /// The rendered step input: validated against the manifest's
    /// `input_schema_json`, rendered into its `args` and written to stdin.
    pub input: Value,
    /// The run's worktree (`workspace_path` of the run input), when the job
    /// has one; otherwise the script runs in the workspace root, read-only.
    pub workspace_path: Option<String>,
    /// The step's `timeout_seconds`; the manifest's request or the default
    /// applies when absent, capped by the grant.
    pub timeout_seconds: Option<u64>,
}

/// How a script that ran ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptStepEnd {
    Exited(i32),
    Signaled(i32),
    TimedOut,
    ScratchCapExceeded,
}

/// What the script produced.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptStepRan {
    pub end: ScriptStepEnd,
    pub stdout: Vec<u8>,
    pub stdout_over_cap: bool,
    /// The snapshotted manifest's `output_schema_json` (`null` for none).
    pub output_schema: Value,
    /// The capped, redacted log of stdout and stderr.
    pub log: Vec<u8>,
    pub record: ScriptExecutionRecord,
    /// The declared output files the host kept, or why it kept none.
    pub outputs: ScriptStepOutputs,
}

/// What became of a script's `out/` directory.
///
/// The host collects only for a manifest that declares outputs, after exit
/// 0 with stdout that passes the step's output check. A set is all or
/// nothing: either every file is stored with its digest before the scratch
/// directory goes, or none is and the step fails.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptStepOutputs {
    /// Nothing was collected: no outputs declared, or the run did not
    /// succeed.
    None,
    /// The complete stored set.
    Kept(ScriptOutputSet),
    /// `out/` broke a rule; `code` is one of the `script_outputs_*`
    /// failure codes and nothing was kept.
    Rejected { code: &'static str, message: String },
}

/// The host's answer for one attempt.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptStepRun {
    /// Nothing was spawned. `code` is one of
    /// `orbit_types::workflow::activity_job::script_refusal`.
    Refused {
        code: &'static str,
        message: String,
        record: Box<ScriptExecutionRecord>,
    },
    Ran(Box<ScriptStepRan>),
}

/// The approved act a `decision-act:script` step runs: what the host loaded
/// from the decision request, never from the run's input.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptActLoaded {
    /// A `script` act: a saved script from the catalogue.
    Script {
        /// The script's name in the catalogue.
        script: String,
        /// The input the act was approved with.
        input: Value,
    },
    /// A `free_form` act: an unsaved line.
    Line(ScriptStepLine),
}

/// An approved `free_form` line and the one-run grant that is its approval
/// (operator acts §4.2). Only the host builds one, from an approved act;
/// a `script:<name>` step has no request that can carry it.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptStepLine {
    /// The approved request that holds the act.
    pub request_id: String,
    /// The act's digest: what the approval, and so this one run, is bound
    /// to.
    pub digest: String,
    /// The line, handed whole to `/bin/sh -c` unless [`Self::allowed`] is
    /// set.
    pub command: String,
    /// The directory it runs in.
    pub cwd: String,
    pub timeout_seconds: u64,
    /// Host environment variable names to pass.
    pub env: Vec<String>,
    /// The commit the directory's checkout must be at.
    pub at_head: Option<String>,
    /// Who approved it: the grantor of the one-run grant.
    pub grantor: String,
    /// Set when a pre-approved `[[acts.allow]]` entry settled the act
    /// (operator acts §5.1): its words run directly, with no shell.
    pub allowed: Option<orbit_types::task::ActAllowCitation>,
}

/// Why the host would not hand the step an act. Nothing ran.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptActRefusal {
    /// One of `orbit_types::workflow::activity_job::script_refusal`.
    pub code: &'static str,
    pub message: String,
    /// The act's script, when the refusal came after a `script` act was
    /// found.
    pub script: Option<String>,
}

/// How an act's run ended, for the act's row on its request.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptActEnd {
    /// Exit 0, with output the step accepted when the act is a script.
    Applied { output: Value },
    /// The step refused or the script failed: `code` is the step's
    /// refusal or failure code, and `output` the step's output, if any.
    Failed {
        code: String,
        message: String,
        output: Option<Value>,
    },
}
