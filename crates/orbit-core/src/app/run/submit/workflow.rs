use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::workflow::WorkflowVerb;
use orbit_types::identity::normalize_optional_attribution_label;
use orbit_types::workflow::{JobRun, JobRunTrigger, PipelineState};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::ShipMode;
use crate::app::run::CompletionPolicy;
use crate::app::run::activity_invocation_evidence;
use crate::app::run::agent_invoke_result;
use crate::app::run::catalog::{parse_optional_string_array_field, parse_string_array_field};
use crate::app::run::list_job_runs;
use crate::app::run::read_job_run_list_states;
use crate::app::run::read_run_state;
use crate::app::run::resolve_ship_mode;
use crate::app::run::show_job_run;
use crate::app::run::show_job_run_observed;
use crate::app::run::source_repair_request;
use crate::app::run::submit_resume_run;
use crate::app::run::{
    ActivityInvocationEvidence, JobRunProjectionEvidence, JobRunProjectionProfile, project_job_run,
    run_display_steps, run_execution_progress_to_json, trim_full_show_agent_invocation_answer,
};
use crate::app::run::{
    Command, Operation, ResumeSubmissionProfile, ResumeSubmissionReceipt, RunListFilter,
    RunListProfile, RunPullDrainSource, read_run_pull_drain_evidence,
};
use crate::app::run::{ShipModeResolutionProfile, ShipSubmissionProfile};
use crate::app::task::land_task_pull_request;
use crate::app::task::refresh_task_pull_request;
use crate::app::tool_fields::serialize_error;
use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::audit::run::{
    MAX_RECOVERY_ATTEMPTS, RECOVERY_FETCH_PER_RUN, RunExecutionProgress, RunRecoveryAttempts,
};
use crate::runtime::audit::tag_instructions::RunTagInstructions;

const DEFAULT_RUN_LIST_LIMIT: usize = 25;

const MAX_RUN_LIST_LIMIT: usize = 200;

/// Query counts for one list-page projection. Reconciliation reads that happen
/// inside `list_job_runs` are excluded: they are not this enrichment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunListProjectionReads {
    pub pipeline_state_queries: usize,
    pub recovery_event_queries: usize,
    pub recovery_presence_queries: usize,
    pub per_run_recovery_fetch_limit: usize,
    pub per_run_recovery_projection_limit: usize,
}

impl<'a> Command<'a, Value> {
    pub(crate) fn workflow(
        session: &'a orbit_types::tool::ToolSessionContext,
        verb: WorkflowVerb,
        input: Value,
        agent: Option<String>,
        model: Option<String>,
        trigger: JobRunTrigger,
    ) -> Self {
        Self::new(Operation::of(verb, &input), move |core| {
            dispatch(core.run()?, session, verb, input, agent, model, trigger)
        })
    }
}

/// Run a workflow operation. `trigger` is the provenance of a run this call
/// submits.
fn dispatch(
    runtime: &Run,
    session: &orbit_types::tool::ToolSessionContext,
    verb: WorkflowVerb,
    input: Value,
    agent: Option<String>,
    model: Option<String>,
    trigger: JobRunTrigger,
) -> Result<Value, OrbitError> {
    if verb == WorkflowVerb::Auto {
        orbit_common::governance::workflow::validate_auto_concurrency_input(&input)?;
    }
    // Re-wraps the input the tool entry already parsed; see `parse_input`.
    let input = verb.spec().parse_input(input)?.into_value();
    match verb {
        WorkflowVerb::Auto => super::auto::control(
            runtime,
            input,
            trigger,
            &actor(runtime.base(), agent.as_deref(), model.as_deref()),
        ),
        WorkflowVerb::RunList => list(runtime, input),
        WorkflowVerb::RunResume if input.get("source_repair").is_some() => {
            source_repair_request(runtime, session, &input)
        }
        WorkflowVerb::RunResume => resume(runtime, input, agent, model),
        WorkflowVerb::RunObserve => show(runtime, input, true),
        WorkflowVerb::RunShow => show(runtime, input, false),
        WorkflowVerb::Ship => ship(runtime, input, agent, model, trigger),
        WorkflowVerb::Land => {
            let id = orbit_common::protocol::tool_input::required_string(
                &input,
                &["task_id"],
                "task_id",
            )?;
            let actor = actor(runtime.base(), agent.as_deref(), model.as_deref());
            let landing = land_task_pull_request(runtime, &id, Some(&actor))?;
            serde_json::to_value(landing).map_err(serialize_error("serialize landing"))
        }
        WorkflowVerb::Refresh => {
            let id = orbit_common::protocol::tool_input::required_string(
                &input,
                &["task_id"],
                "task_id",
            )?;
            let actor = actor(runtime.base(), agent.as_deref(), model.as_deref());
            let refresh = refresh_task_pull_request(runtime.host(), &id, Some(&actor))?;
            serde_json::to_value(refresh).map_err(serialize_error("serialize refresh"))
        }
    }
}

fn ship(
    runtime: &Run,
    input: Value,
    agent: Option<String>,
    model: Option<String>,
    trigger: JobRunTrigger,
) -> Result<Value, OrbitError> {
    let task_ids = parse_string_array_field(&input, "task_ids")?;
    let unique = task_ids.iter().collect::<BTreeSet<_>>();
    if unique.len() != task_ids.len() {
        return Err(OrbitError::InvalidInput(
            "`task_ids` must not contain duplicates".to_string(),
        ));
    }
    let explicit = optional_string(&input, "mode")?
        .map(|raw| ShipMode::parse(&raw))
        .transpose()?;
    let mode = resolve_ship_mode(
        runtime.base(),
        explicit,
        ShipModeResolutionProfile::BoundRuntimeOnly,
    )?;
    let base = optional_string(&input, "base")?;
    let allowed_crews = parse_optional_string_array_field(&input, "allowed_crews")?;
    let actor = actor(runtime.base(), agent.as_deref(), model.as_deref());
    let claim_token = optional_string(&input, "claim_token")?;
    let review = review_layer(&input)?;
    let receipt = super::submission::submit_ship(
        runtime,
        crate::ShipRunRequest {
            mode,
            base_branch: base.as_deref(),
            task_ids: &task_ids,
            // [ORB-11187] Completion authority is an operator decision made at the
            // CLI; this tool surface does not advertise or accept it.
            completion: CompletionPolicy::Review,
            allowed_crews: &allowed_crews,
            actor: Some(&actor),
            claim_token: claim_token.as_deref(),
            trigger,
            // Strict worker containment is a CLI-only flag.
            strict_containment: false,
            review,
            // Agents ship through this tool; only an operator's CLI or dashboard
            // ship overrides the drain's readiness gates.
            operator_override: false,
            ignore_dependency_delivery: false,
        },
        ShipSubmissionProfile::Tool,
    )?;
    Ok(receipt.to_json())
}

/// The optional `review` layer a ship or drain start adds [ORB-16572].
pub(in crate::app::run) fn review_layer(
    input: &Value,
) -> Result<Option<orbit_types::workflow::ReviewLayer>, OrbitError> {
    optional_string(input, "review")?
        .map(|raw| {
            raw.parse()
                .map_err(|message: &str| OrbitError::InvalidInput(message.into()))
        })
        .transpose()
}

/// One run: the record, the child Runs it dispatched, and what it is doing
/// now.
///
/// [ORB-10971] The `JobRun` row alone cannot answer "what did this run submit,
/// and is it still waiting on it" — that lives in the run's `PipelineState`.
/// Reading it here is what keeps the MCP surface agreeing with the CLI and the
/// dashboard about lineage instead of each reader seeing a different half of
/// the truth. An unreadable state degrades to an empty list rather than
/// failing the read.
fn show(runtime: &Run, input: Value, observed: bool) -> Result<Value, OrbitError> {
    let id = orbit_common::protocol::tool_input::required_string(&input, &["id"], "id")?;
    let run = if observed {
        show_job_run_observed(runtime.stored(), &id)?
    } else {
        show_job_run(runtime, &id)?
    };
    let state = read_run_state(runtime.stored(), &run.run_id).ok().flatten();
    let recovery = runtime
        .stored()
        .collect_run_recovery_attempts(&run.run_id)
        .ok();
    // An unreadable invocation store shows every activity as `unavailable`,
    // never as a failed read of the run.
    let evidence = activity_invocation_evidence(runtime.stored(), &run.run_id).unwrap_or_default();
    let url = crate::runtime::run_permalink_url(runtime.stored(), &run);
    let mut value = run_json_enriched(
        runtime.stored(),
        &run,
        state.as_ref(),
        Some(&evidence),
        recovery.as_ref(),
        url.as_deref(),
    );
    let progress = runtime
        .stored()
        .collect_run_execution_progress(&run.run_id)
        .unwrap_or_else(|_| RunExecutionProgress::unavailable());
    // [ORB-13899] One run, so the invocation also gets its child's evidence:
    // live progress, and the output reference a failed step never checkpoints.
    value["agent_invocation"] = serde_json::to_value(agent_invoke_result(
        &run,
        state.as_ref(),
        progress.provider_processes.last(),
    ))
    .map_err(serialize_error("serialize agent invocation result"))?;
    trim_full_show_agent_invocation_answer(&mut value);
    value["execution_progress"] = run_execution_progress_to_json(&progress);
    // Which trusted tag instructions each activity's prompt carried, so a
    // reader can tell why an agent followed them; `unavailable` when the
    // audit trail cannot be read.
    value["tag_instructions"] = runtime
        .stored()
        .collect_run_tag_instructions(&run.run_id)
        .unwrap_or_else(|_| RunTagInstructions::unavailable())
        .to_json();
    let pull = read_run_pull_drain_evidence(
        RunPullDrainSource::Registered(runtime),
        &run.run_id,
        state.as_ref(),
    );
    for warning in &pull.warnings {
        tracing::warn!(run_id = %run.run_id, section = warning.section,
            error = %warning.error, "run detail omitted a section");
    }
    pull.append_pull_drain_sections(&mut value);
    Ok(value)
}

/// `list` deliberately does not carry `execution_progress` [ORB-11752]:
/// that evidence costs an audit scan plus a liveness probe per open child,
/// the right price for one deliberate `show` and the wrong one for a page.
fn list(runtime: &Run, input: Value) -> Result<Value, OrbitError> {
    let states = optional_string(&input, "state")?
        .map(|token| RunListProfile::Workflow.parse_state(&token))
        .transpose()
        .map_err(|refusal| OrbitError::InvalidInput(refusal.to_string()))?
        .into_iter()
        .collect();
    let since = optional_string(&input, "since")?
        .map(|value| {
            orbit_common::protocol::tool_input::parse_since_with(
                &value,
                orbit_common::protocol::tool_input::parse_duration_seconds,
            )
        })
        .transpose()?;
    let runs = list_job_runs(
        runtime,
        RunListProfile::Workflow.params(RunListFilter {
            states,
            job_id: optional_string(&input, "job_id")?,
            task_id: optional_string(&input, "task_id")?,
            since,
            limit: Some(parse_limit(&input)?),
        }),
    )?;
    // Default list stays the enriched projection. A summary mode, if added,
    // must be an explicit opt-in and cannot replace this path [ORB-11625].
    let (items, _reads) = project_workflow_run_list(runtime.stored(), &runs)?;
    Ok(json!({ "items": items }))
}

fn project_workflow_run_list(
    runtime: &Stored,
    runs: &[JobRun],
) -> Result<(Vec<Value>, RunListProjectionReads), OrbitError> {
    let reads = RunListProjectionReads {
        pipeline_state_queries: usize::from(!runs.is_empty()),
        recovery_event_queries: 2 * usize::from(!runs.is_empty()),
        recovery_presence_queries: usize::from(!runs.is_empty()),
        per_run_recovery_fetch_limit: RECOVERY_FETCH_PER_RUN,
        per_run_recovery_projection_limit: MAX_RECOVERY_ATTEMPTS,
    };
    if runs.is_empty() {
        return Ok((Vec::new(), reads));
    }

    let run_ids = runs
        .iter()
        .map(|run| run.run_id.clone())
        .collect::<Vec<_>>();
    let states = read_job_run_list_states(runtime, runs).unwrap_or_default();
    let recoveries = runtime
        .collect_run_recovery_attempts_for_runs(&run_ids)
        .map(|page| page.by_run_id)
        .unwrap_or_default();
    let items = runs
        .iter()
        .map(|run| {
            run_json_enriched(
                runtime,
                run,
                states.state(&run.run_id),
                None,
                recoveries.get(&run.run_id),
                None,
            )
        })
        .collect::<Vec<_>>();
    Ok((items, reads))
}

fn resume(
    runtime: &Run,
    input: Value,
    agent: Option<String>,
    model: Option<String>,
) -> Result<Value, OrbitError> {
    let id = orbit_common::protocol::tool_input::required_string(&input, &["id"], "id")?;
    let actor = actor(runtime.base(), agent.as_deref(), model.as_deref());
    let claim_token = optional_string(&input, "claim_token")?;
    let invoke = submit_resume_run(runtime, &id, Some(&actor), claim_token.as_deref())?;
    Ok(ResumeSubmissionReceipt::new(&invoke, &id, ResumeSubmissionProfile::Envelope).to_json())
}

fn optional_string(input: &Value, field: &str) -> Result<Option<String>, OrbitError> {
    orbit_common::protocol::tool_input::optional_string(input, field)
}

fn actor(runtime: &Base, agent: Option<&str>, model: Option<&str>) -> String {
    normalize_optional_attribution_label(model.or(agent), model)
        .unwrap_or_else(|| runtime.actor_label().to_string())
}

fn parse_limit(input: &Value) -> Result<usize, OrbitError> {
    let Some(value) = input.get("limit") else {
        return Ok(DEFAULT_RUN_LIST_LIMIT);
    };
    let limit = value.as_u64().ok_or_else(|| {
        OrbitError::InvalidInput("`limit` must be a positive integer".to_string())
    })?;
    if limit == 0 {
        return Err(OrbitError::InvalidInput(
            "`limit` must be at least 1".to_string(),
        ));
    }
    if limit > MAX_RUN_LIST_LIMIT as u64 {
        return Err(OrbitError::InvalidInput(format!(
            "`limit` must be at most {MAX_RUN_LIST_LIMIT}"
        )));
    }
    usize::try_from(limit).map_err(|_| OrbitError::InvalidInput("`limit` is too large".to_string()))
}

/// One run on the MCP surface, under the shared embedded-steps profile:
/// worker fields, displayed steps, drain and recovery evidence all come
/// from `project_job_run`; this only gathers the audit steps it needs.
/// [ORB-12255] A worker that left the record empty still has its steps in
/// the audit trail; `steps_source` names which one answered.
fn run_json_enriched(
    runtime: &Stored,
    run: &JobRun,
    state: Option<&PipelineState>,
    evidence: Option<&[ActivityInvocationEvidence]>,
    recovery: Option<&RunRecoveryAttempts>,
    url: Option<&str>,
) -> Value {
    let steps = run_display_steps(run, || {
        runtime
            .collect_run_audit_steps(&run.run_id)
            .unwrap_or_default()
    });
    project_job_run(
        run,
        JobRunProjectionProfile::FullDetailEmbeddedSteps,
        JobRunProjectionEvidence {
            state,
            activity_evidence: evidence,
            display_steps: Some(&steps),
            recovery,
            url,
        },
    )
}
