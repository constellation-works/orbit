use crate::app::run::pipeline::admission::SubmissionAuditOutcome;
use crate::app::run::pipeline::*;
use crate::app::task::RetryKey;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;

/// One durable pipeline submission: what to run, with what input, and how the
/// detached worker will find the definition again.
pub(crate) struct PipelineSubmission<'a> {
    pub(crate) job_name: &'a str,
    pub(crate) definition: SubmittedDefinition<'a>,
    pub(crate) input: Value,
    pub(crate) resume: Option<&'a ResumePlan>,
    /// Whole-run replay lineage, without inheriting resume checkpoints.
    pub(crate) replay_source_run_id: Option<&'a str>,
    pub(crate) actor: Option<&'a str>,
    pub(crate) action_key: Option<&'a str>,
    /// Caller retry key admitted atomically with the run [ORB-13560].
    pub(crate) retry_key: Option<RetryKey<'a>>,
    /// Whether this submission is the governed review reconciliation
    /// admission. Only it may carry [`REVIEW_RECONCILIATION_ADMISSION_KEY`](
    /// orbit_types::workflow::REVIEW_RECONCILIATION_ADMISSION_KEY).
    pub(crate) reconciliation: bool,
    /// How this run was submitted [ORB-12255].
    pub(crate) trigger: JobRunTrigger,
    /// The run binding the operator's `orbit run job --binding` names. Only
    /// that command sets it, after requiring the native operator.
    pub(crate) operator_binding: Option<&'a str>,
}

impl<'a> PipelineSubmission<'a> {
    /// An ordinary submission: catalog definition, no resume, no idempotency
    /// key, and no trusted-host admission.
    pub(crate) fn catalog(job_name: &'a str, input: Value, actor: Option<&'a str>) -> Self {
        Self {
            job_name,
            definition: SubmittedDefinition::Catalog,
            input,
            resume: None,
            replay_source_run_id: None,
            actor,
            action_key: None,
            retry_key: None,
            reconciliation: false,
            trigger: JobRunTrigger::cli(),
            operator_binding: None,
        }
    }

    fn with_trigger(mut self, trigger: JobRunTrigger) -> Self {
        self.trigger = trigger;
        self
    }
}

/// What a parent-authorized child submission produced.
#[derive(Debug, Clone)]
pub(crate) enum ChildSubmission {
    Submitted(PipelineInvokeResult),
    /// A keyed submission resolved the run an earlier submission of the same
    /// retry key admitted. Nothing was written and no worker was spawned.
    Resolved(PipelineInvokeResult),
    /// The atomic admission refused the child; `reason` is
    /// `admissions_stopped`.
    Skipped(String),
}

impl ChildSubmission {
    pub(in crate::app::run::pipeline) fn run_id(&self) -> Option<&str> {
        match self {
            ChildSubmission::Submitted(result) | ChildSubmission::Resolved(result) => {
                Some(result.run_id.as_str())
            }
            ChildSubmission::Skipped(_) => None,
        }
    }
}

/// Trusted context for a pipeline child submitted by a running v2 activity.
///
/// The parent run id comes from the engine-owned [`orbit_tools::ToolContext`],
/// never from tool input. The remaining fields make the parent link complete
/// at the same atomic boundary that creates the child.
#[derive(Debug, Clone)]
pub(crate) struct ChildPipelineAdmission {
    pub parent_run_id: String,
    pub parent_step_id: Option<String>,
    pub action: String,
    pub blocking: bool,
}

/// How a submitted run's definition reaches its worker.
pub(crate) enum SubmittedDefinition<'a> {
    /// Resolve `job_name` from the catalog, at submission and again in the
    /// worker. Catalog assets are managed, so name resolution stays the
    /// contract for them.
    Catalog,
    /// Pin this exact validated YAML alongside the run [ORB-10801]. A direct
    /// path is an unmanaged file the submitter happened to name; rereading it
    /// from a detached worker would let an edit or deletion between submission
    /// and execution change (or destroy) the run.
    Snapshot { spec: &'a JobV2, yaml: &'a str },
}

/// Submit a run for a catalog job id or a direct schemaVersion 2 job YAML
/// path — the shared entry point behind `orbit run job` / `orbit job run`.
///
/// [ORB-10801] Submission is one-shot: it validates the definition,
/// persists the run, and hands it to a detached worker. A direct path is
/// snapshotted next to the run before this returns, so the worker executes
/// exactly the definition that was validated even if the source file is
/// edited or deleted a moment later.
pub fn submit_job_run(
    rt: &Run,
    job_ref: &str,
    input: Value,
    actor: Option<&str>,
) -> Result<PipelineInvokeResult, OrbitError> {
    submit_job_run_with_binding(rt, job_ref, input, actor, None)
}

/// [`submit_job_run`] for the operator's `orbit run job --binding`: the run
/// is issued `operator_binding` from the owner config, or refused. The caller
/// has already required the native operator.
pub(crate) fn submit_job_run_with_binding(
    rt: &Run,
    job_ref: &str,
    input: Value,
    actor: Option<&str>,
    operator_binding: Option<&str>,
) -> Result<PipelineInvokeResult, OrbitError> {
    let direct_path = Path::new(job_ref);
    if !direct_path.is_file() {
        refuse_subroutine(rt.host(), job_ref)?;
        let result = crate::app::run::pipeline::admission::submit_persisted_pipeline_run(
            rt,
            PipelineSubmission {
                operator_binding,
                ..PipelineSubmission::catalog(job_ref, input.clone(), actor)
            },
        );
        crate::app::run::pipeline::admission::record_submission_audit(
            rt.stored(),
            job_ref,
            &input,
            None,
            actor,
            SubmissionAuditOutcome::Pipeline(&result),
        );
        return result;
    }

    let (job_name, spec, yaml) = load_direct_job_definition(rt.base(), direct_path)?;
    let result = crate::app::run::pipeline::admission::submit_persisted_pipeline_run(
        rt,
        PipelineSubmission {
            definition: SubmittedDefinition::Snapshot {
                spec: &spec,
                yaml: &yaml,
            },
            operator_binding,
            ..PipelineSubmission::catalog(&job_name, input.clone(), actor)
        },
    );
    crate::app::run::pipeline::admission::record_submission_audit(
        rt.stored(),
        &job_name,
        &input,
        None,
        actor,
        SubmissionAuditOutcome::Pipeline(&result),
    );
    result
}

/// Submit an operator UI's no-input catalog action through the shared dispatcher.
pub fn submit_no_input_catalog_job_run(
    rt: &Run,
    job_id: &str,
    actor: Option<&str>,
    trigger: JobRunTrigger,
) -> Result<PipelineInvokeResult, OrbitError> {
    // Judge the definition execution loads, not the display catalog's
    // workspace-first pick: `submit_catalog_job_run` runs that definition.
    let (path, spec) = crate::app::run::load_v2_job_asset_by_name(rt.host(), job_id)?;
    let entry = crate::app::run::JobCatalogEntry {
        job_id: job_id.to_string(),
        path,
        spec,
    };
    if entry.kind() != orbit_types::workflow::JobKind::Subroutine
        && !entry.supports_no_input_submission()
    {
        return Err(OrbitError::InvalidInput(format!(
            "job '{job_id}' requires task input or a delivery window, or is disabled/subroutine; use Ship or Drain for delivery"
        )));
    }
    submit_catalog_job_run(rt, job_id, json!({}), actor, trigger)
}

/// Submit a catalog job by id. This entry point never interprets the id as
/// a path, so request surfaces can reject direct files while preserving the
/// same catalog validation and subroutine refusal as the CLI. `trigger` is
/// the submitting surface's provenance [ORB-13016].
pub fn submit_catalog_job_run(
    rt: &Run,
    job_id: &str,
    input: Value,
    actor: Option<&str>,
    trigger: JobRunTrigger,
) -> Result<PipelineInvokeResult, OrbitError> {
    submit_catalog_job_run_with_priority(rt, job_id, input, None, actor, trigger)
}

/// [`submit_catalog_job_run`] for a surface that records a `priority`
/// in the submission audit (the pipeline invoke tool).
pub(crate) fn submit_catalog_job_run_with_priority(
    rt: &Run,
    job_id: &str,
    input: Value,
    priority: Option<&str>,
    actor: Option<&str>,
    trigger: JobRunTrigger,
) -> Result<PipelineInvokeResult, OrbitError> {
    refuse_subroutine(rt.host(), job_id)?;
    submit_pipeline_run_with_trigger(rt, job_id, input, priority, actor, trigger)
}

/// Refuse a catalog job that declares `kind: subroutine`, judged on the
/// definition named execution loads: the display catalog prefers the
/// workspace layer, execution prefers the global one, so a display lookup
/// could judge a definition that never runs. An unknown name is the
/// catalog's not-found.
fn refuse_subroutine(rt: &Host, job_id: &str) -> Result<(), OrbitError> {
    let (path, spec) = crate::app::run::load_v2_job_asset_by_name(rt, job_id)?;
    if spec.kind == orbit_types::workflow::JobKind::Subroutine {
        return Err(OrbitError::InvalidInput(format!(
            "job '{job_id}' declares `kind: subroutine` and cannot be run directly (asset: {}).",
            path.display()
        )));
    }
    Ok(())
}

/// Read and fully validate a direct-path job definition in the submitting
/// process, so a broken asset is refused before any run is persisted.
fn load_direct_job_definition(
    _rt: &Base,
    yaml_path: &Path,
) -> Result<(String, JobV2, String), OrbitError> {
    let yaml = std::fs::read_to_string(yaml_path).map_err(|error| {
        OrbitError::InvalidInput(format!("read {}: {error}", yaml_path.display()))
    })?;
    let asset = load_job_asset(&yaml).map_err(|error| {
        OrbitError::InvalidInput(format!("load {}: {error}", yaml_path.display()))
    })?;
    Ok((asset.name, asset.spec, yaml))
}

/// Submit an automation-admitted run under its idempotency `key`.
/// `trigger` names what admitted it [ORB-13016].
pub(crate) fn submit_automation_pipeline_run(
    rt: &Run,
    job_name: &str,
    input: Value,
    key: &str,
    trigger: JobRunTrigger,
) -> Result<PipelineInvokeResult, OrbitError> {
    let result = crate::app::run::pipeline::admission::submit_persisted_pipeline_run(
        rt,
        PipelineSubmission {
            action_key: Some(key),
            ..PipelineSubmission::catalog(job_name, input.clone(), Some("automation"))
        }
        .with_trigger(trigger),
    );
    crate::app::run::pipeline::admission::record_submission_audit(
        rt.stored(),
        job_name,
        &input,
        None,
        Some("automation"),
        SubmissionAuditOutcome::Pipeline(&result),
    );
    result
}

/// Submit the shipped job `job_name`, pinned as a snapshot of the binary's
/// own asset so no workspace edit changes what runs, under the durable
/// action `key`: a second submission of the same key resolves the run the
/// first admitted. Returns the run and whether it is that earlier one.
pub(crate) fn submit_shipped_keyed_run(
    rt: &Run,
    job_name: &str,
    input: Value,
    key: &str,
    actor: &str,
    trigger: JobRunTrigger,
) -> Result<PipelineInvokeResult, OrbitError> {
    let spec = crate::app::run::shipped_job_spec(job_name)?;
    let (_, yaml) = crate::app::run::DEFAULT_JOB_FILES
        .iter()
        .find(|(name, _)| *name == job_name)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Job, job_name.to_string()))?;
    let result = crate::app::run::pipeline::admission::submit_persisted_pipeline_run(
        rt,
        PipelineSubmission {
            definition: SubmittedDefinition::Snapshot { spec: &spec, yaml },
            action_key: Some(key),
            ..PipelineSubmission::catalog(job_name, input.clone(), Some(actor))
        }
        .with_trigger(trigger),
    );
    crate::app::run::pipeline::admission::record_submission_audit(
        rt.stored(),
        job_name,
        &input,
        None,
        Some(actor),
        SubmissionAuditOutcome::Pipeline(&result),
    );
    result
}

pub fn submit_pipeline_run(
    rt: &Run,
    job_name: &str,
    input: Value,
    priority: Option<&str>,
    actor: Option<&str>,
) -> Result<PipelineInvokeResult, OrbitError> {
    submit_pipeline_run_with_trigger(rt, job_name, input, priority, actor, JobRunTrigger::cli())
}

pub(crate) fn submit_pipeline_run_with_trigger(
    rt: &Run,
    job_name: &str,
    input: Value,
    priority: Option<&str>,
    actor: Option<&str>,
    trigger: JobRunTrigger,
) -> Result<PipelineInvokeResult, OrbitError> {
    let result = crate::app::run::pipeline::admission::submit_persisted_pipeline_run(
        rt,
        PipelineSubmission::catalog(job_name, input.clone(), actor).with_trigger(trigger),
    );

    crate::app::run::pipeline::admission::record_submission_audit(
        rt.stored(),
        job_name,
        &input,
        priority,
        actor,
        SubmissionAuditOutcome::Pipeline(&result),
    );

    result
}

/// Submit a v2 activity's child through the parent's durable admission
/// boundary [ORB-11310].
///
/// `Ok(None)` is the benign, idempotent result when the parent auto drain
/// has already acknowledged an admissions stop. Direct/non-child callers
/// continue to use [`submit_pipeline_run`] and are unchanged.
pub(crate) fn submit_child_pipeline_run(
    rt: &Run,
    job_name: &str,
    input: Value,
    priority: Option<&str>,
    actor: Option<&str>,
    admission: &ChildPipelineAdmission,
) -> Result<ChildSubmission, OrbitError> {
    let result = crate::app::run::pipeline::admission::submit_persisted_pipeline_run_with_admission(
        rt,
        PipelineSubmission::catalog(job_name, input.clone(), actor)
            .with_trigger(JobRunTrigger::child()),
        Some(admission),
    );

    crate::app::run::pipeline::admission::record_submission_audit(
        rt.stored(),
        job_name,
        &input,
        priority,
        actor,
        SubmissionAuditOutcome::Child {
            admission,
            result: &result,
        },
    );

    result
}
