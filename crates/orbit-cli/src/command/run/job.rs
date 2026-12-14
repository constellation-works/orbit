use clap::Args;
use orbit_common::OrbitError;
use orbit_core::Core;
use orbit_core::app::run::{Command, JobEntry, exec};
use orbit_core::app::run::{
    JobRunProjectionEvidence, JobRunProjectionProfile, ResumeSubmissionProfile,
    ResumeSubmissionReceipt, project_job_run,
};
use orbit_core::app::run::{PipelineInvokeResult, PipelineSubmissionProfile, PipelineWaitEntry};
use orbit_types::workflow::JobRun;
use orbit_types::workflow::PipelineState;
use serde_json::{Value, json};

use super::support::WaitArgs;
use crate::command::{CommandOut, CommandOutput, ExecuteCore, Payload};

#[derive(Args)]
#[command(
    after_help = concat!(
        "Runs are submitted to a detached worker; insp",
        "ect with `orbit run show <RUN_ID>`.\n\nExamples",
        ":\n  orbit run job task_auto_pipeline\n  orbit ",
        "run job task_auto_pipeline --input mode=local",
        "\n  orbit run job task_pilot_pipeline --wait\n ",
        " orbit run job task_pilot_pipeline --input cr",
        "ew=luna --json",
    ),
    after_long_help = concat!(
        "Examples:\n  orbit run job task_auto_pipeline\n",
        "  orbit run job task_auto_pipeline --input mo",
        "de=local\n  orbit run job task_pilot_pipeline ",
        "--wait\n  orbit run job task_pilot_pipeline --",
        "input crew=luna --json\n\nThere is no `--crew` ",
        "flag: crew selection is a run input, `--input",
        " crew=<name>`.\nThat picks this run's resolved",
        " crew; an activity with an explicit `crew` or",
        "\n`crew_config_key` pool still routes there in",
        "stead. Check `activity_provenance` in\n`orbit ",
        "run show <RUN_ID> --json` for what actually d",
        "ispatched.\n\nBy default the run is submitted to a detached worker and the command ret",
        "urns as soon as it is durable.\n`--wait` blocks until the run reaches a terminal ",
        "outcome or the wait deadline (`--timeout-seconds`, 3600 seconds by default).\n",
        "Inspect it with `orbit run history -j <JOB_ID>` and `orbit run show <RUN_ID>`.\n\n",
        "Details: the installed orbit skill reference `cli-command-details.md`.",
    )
)]
pub struct JobRunArgs {
    /// Job ID from the catalog, or a direct path to a schemaVersion 2 job YAML.
    pub job_id: String,
    /// Input key=value pairs passed to all job steps (repeatable).
    /// Example: --input task_id=T123 --input base=main
    #[arg(long)]
    pub input: Vec<String>,
    /// Issue a global run binding that permits operator dispatch (operator terminal only)
    #[arg(long, value_name = "NAME")]
    pub binding: Option<String>,
    #[command(flatten)]
    pub(super) wait: WaitArgs,
}

impl JobRunArgs {
    pub(crate) fn submit(self, core: &Core, entry: JobEntry) -> CommandOut {
        let input = build_job_run_input(&self.input)?;
        let timeout_seconds = self.wait.timeout_seconds()?;
        // Submission failure — an unknown job, an invalid asset, a worker that
        // could not start — is this command's own failure and surfaces as an
        // error. Everything the submitted run does afterwards is reported by
        // `--wait`, so the two outcomes never share an exit path.
        let result = exec(
            core,
            Command::submit_job(
                entry,
                &self.job_id,
                input,
                self.binding.as_deref(),
                timeout_seconds,
                |message| eprintln!("warning: {message}"),
            ),
        )?
        .value;
        match result.waited {
            Some((entry, expired)) => render_wait(&result.invoke, &entry, expired),
            None => render_submission(&result.invoke),
        }
    }
}

#[derive(Args)]
#[command(after_help = concat!(
        "Examples:\n  orbit job replay jrun-task_auto_p",
        "ipeline-20260505T061300.000",
    ))]
pub struct JobReplayArgs {
    /// Source job run ID to replay from step 0.
    pub run_id: String,
    /// Workspace claim token held by this caller.
    #[arg(long)]
    pub claim_token: Option<String>,
}

impl ExecuteCore for JobReplayArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let source_run_id = self.run_id;
        let result = exec(
            core,
            Command::replay(&source_run_id, self.claim_token.as_deref()),
        )?
        .value;
        let doc = json!({
            "run_id": result.run_id,
            "source_run_id": source_run_id,
            "job_name": result.job_name,
            "success": result.success,
            "message": result.message,
            "pipeline": result.pipeline,
            "events_emitted": result.events_emitted,
        });
        let mut lines = vec![format!(
            "run_id={};replayed_from={};job={};success={};events={}",
            result.run_id, source_run_id, result.job_name, result.success, result.events_emitted,
        )];
        if let Some(msg) = &result.message {
            lines.push(format!("message: {msg}"));
        }
        lines.push(format!(
            "pipeline: {}",
            serde_json::to_string_pretty(&result.pipeline).unwrap_or_default()
        ));
        let payload = Payload::detail(doc, lines.join("\n"));
        if !result.success {
            return Ok(payload.with_exit_code(1).into());
        }
        Ok(payload.into())
    }
}

#[derive(Args)]
#[command(
    after_help = concat!(
        "Examples:\n  orbit job resume jrun-20260704-07",
        "10\n  orbit job resume jrun-20260704-0710 --wa",
        "it\n\nSubmits a new linked run to a detached wo",
        "rker and returns its run ID.\nCompleted top-le",
        "vel checkpoints are reused. Use `orbit run sh",
        "ow <RUN_ID>`\nto inspect it, or `--wait` to bl",
        "ock and exit with its terminal outcome.",
    )
)]
pub struct JobResumeArgs {
    /// Source job run ID to resume from its persisted step checkpoints.
    pub run_id: String,
    #[command(flatten)]
    pub(super) wait: WaitArgs,
}

impl ExecuteCore for JobResumeArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let timeout_seconds = self.wait.timeout_seconds()?;
        let result = exec(core, Command::resume_job(&self.run_id, timeout_seconds))?.value;
        let invoke = result.invoke;
        if let Some((entry, expired)) = result.waited {
            render_wait(&invoke, &entry, expired)
        } else {
            let receipt =
                ResumeSubmissionReceipt::new(&invoke, &self.run_id, ResumeSubmissionProfile::Cli);
            render_resume_submission(&invoke, &receipt)
        }
    }
}

#[derive(Args)]
pub struct JobRunPipelineWorkerArgs {
    /// Persisted run ID to claim and execute.
    pub run_id: String,
}

impl ExecuteCore for JobRunPipelineWorkerArgs {
    fn execute(self, core: &Core) -> CommandOut {
        exec(core, Command::pipeline_worker(&self.run_id))?;
        Ok(CommandOutput::Silent)
    }
}

fn render_submission(invoke: &PipelineInvokeResult) -> CommandOut {
    let receipt = invoke.receipt(PipelineSubmissionProfile::Cli);
    Ok(Payload::detail(
        Value::Object(receipt.fields()),
        submission_lines(invoke, receipt.state()).join("\n"),
    )
    .into())
}

fn render_resume_submission(
    invoke: &PipelineInvokeResult,
    receipt: &ResumeSubmissionReceipt,
) -> CommandOut {
    Ok(Payload::detail(
        receipt.to_json(),
        submission_lines(invoke, receipt.state()).join("\n"),
    )
    .into())
}

/// Render a completed `--wait`, then fail the command for a non-success
/// terminal state so a caller can branch on the exit status alone.
fn render_wait(
    invoke: &PipelineInvokeResult,
    entry: &PipelineWaitEntry,
    wait_timeout: bool,
) -> CommandOut {
    let mut doc = Value::Object(invoke.receipt(PipelineSubmissionProfile::Cli).fields());
    doc["state"] = json!(entry.status);
    doc["waited"] = json!(true);
    doc["wait_timeout"] = json!(wait_timeout);
    doc["finished_at"] = json!(entry.finished_at);
    doc["duration_ms"] = json!(entry.duration_ms);
    doc["error"] = json!(entry.error);
    doc["pipeline"] = json!(entry.pipeline);
    doc["delivery_holds"] = json!(entry.delivery_holds);
    doc["delivery_hold_scan_errors"] = json!(entry.delivery_hold_scan_errors);
    let payload = Payload::detail(doc, wait_lines(invoke, entry, wait_timeout).join("\n"));
    if wait_timeout || !entry.status.is_success() {
        return Ok(payload.with_exit_code(1).into());
    }
    Ok(payload.into())
}

fn submission_lines(invoke: &PipelineInvokeResult, state: &str) -> Vec<String> {
    vec![
        format!("Job: {}", invoke.job_name),
        format!("Run ID: {}", invoke.run_id),
        format!("State: {state}"),
        inspect_line(invoke),
    ]
}

fn wait_lines(
    invoke: &PipelineInvokeResult,
    entry: &PipelineWaitEntry,
    wait_timeout: bool,
) -> Vec<String> {
    let mut lines = vec![
        format!("Job: {}", invoke.job_name),
        format!("Run ID: {}", invoke.run_id),
        format!("State: {}", entry.status),
    ];
    if wait_timeout {
        lines.push(
            "wait_timeout=true; the wait deadline expired. Inspect this run before resubmitting."
                .to_string(),
        );
    }
    if let Some(finished_at) = &entry.finished_at {
        lines.push(format!("Finished: {finished_at}"));
    }
    if let Some(error) = &entry.error {
        lines.push(format!("Error: {}", single_line(error)));
    }
    for hold in &entry.delivery_holds {
        let tasks = hold["task_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "Delivery held: {} run {} ({})\n  {}\n  {}",
            tasks,
            hold["run_id"].as_str().unwrap_or("-"),
            hold["code"].as_str().unwrap_or("held"),
            hold["message"].as_str().unwrap_or(""),
            hold["next"].as_str().unwrap_or("")
        ));
    }
    for error in &entry.delivery_hold_scan_errors {
        lines.push(format!(
            "Delivery hold scan incomplete for {}: {}",
            error["run_id"].as_str().unwrap_or("-"),
            error["error"].as_str().unwrap_or("unknown error")
        ));
    }
    lines.push(inspect_line(invoke));
    lines
}

fn inspect_line(invoke: &PipelineInvokeResult) -> String {
    format!(
        "Inspect: orbit run history -j {} | orbit run show {}",
        invoke.job_name, invoke.run_id
    )
}

fn single_line(value: &str) -> String {
    value.replace(['\n', '\r'], " ")
}

/// CLI adapter for the shared run projection used by run history.
///
/// History keeps the historical contract of exposing only the claimed worker
/// PID (`ListHistory`); `orbit run show` uses the full-detail profile.
pub(crate) fn cli_job_run_to_json(run: &JobRun, state: Option<&PipelineState>) -> Value {
    project_job_run(
        run,
        JobRunProjectionProfile::ListHistory,
        JobRunProjectionEvidence {
            state,
            activity_evidence: Some(&[]),
            ..JobRunProjectionEvidence::default()
        },
    )
}

/// CLI run inspection enriches the shared full-detail projection with durable
/// invocation evidence. Older runs or unavailable telemetry stores remain
/// inspectable; their activity status is explicitly `unavailable` instead of
/// borrowing the requested run crew as an actual model claim.
pub(crate) fn cli_job_run_to_json_with_activity_provenance(
    evidence: &[orbit_core::app::run::ActivityInvocationEvidence],
    run: &JobRun,
    state: Option<&PipelineState>,
    url: Option<&str>,
) -> Value {
    project_job_run(
        run,
        JobRunProjectionProfile::FullDetailStoredSteps,
        JobRunProjectionEvidence {
            state,
            activity_evidence: Some(evidence),
            url,
            ..JobRunProjectionEvidence::default()
        },
    )
}

fn build_job_run_input(pairs: &[String]) -> Result<Value, OrbitError> {
    let mut map = serde_json::Map::new();
    for pair in pairs {
        let (key, value) = pair.split_once('=').ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "invalid --input entry \"{pair}\": expected key=value"
            ))
        })?;
        let key = key.trim();
        if key.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "invalid --input entry \"{pair}\": key must not be empty"
            )));
        }
        map.insert(key.to_string(), Value::String(value.to_string()));
    }
    Ok(Value::Object(map))
}
