use orbit_types::workflow::activity_job::ScriptOutputSet;

use super::*;
use crate::activity_job::cli_runner;

pub(super) const CONFLICT_DIAGNOSTIC_KEYS: [&str; 2] = ["conflicting_paths", "conflicting_files"];

/// The private key under which a wrapped entry keeps the full descriptor of
/// the script output set behind its `files` view. Templates read `output`,
/// `state` and `files` only, so this key is never rendered.
const STEP_OUTPUT_SET_KEY: &str = "script_output_set";

/// Outputs of completed steps keyed by step id (or a fan-in `collect` alias),
/// stored in the `{ "output": raw }` shape the template engine reads. One
/// `Arc` is shared by every template context built from it, so evaluation
/// never rebuilds or deep-clones the map; a write after a snapshot was taken
/// copies on write, while a write with no live snapshot mutates in place.
pub(super) type PipelineSteps = Arc<HashMap<String, Value>>;

/// Succeeded `parallel:` branches a resumed auto-task job restores, keyed by
/// the parallel step id and then the branch id.
pub(super) type RestoredBranches =
    std::collections::BTreeMap<String, std::collections::BTreeMap<String, Value>>;

/// The diagnostic and failure code selected from failed outcomes in a join.
#[derive(Default)]
pub(super) struct FailedOutcomeDiagnostic {
    pub(super) message: Option<String>,
    pub(super) failure_code: Option<orbit_types::workflow::StepFailureCode>,
}

impl FailedOutcomeDiagnostic {
    /// Keep the first available message, except that a provider diagnostic
    /// supersedes an ordinary message. Classify with both structured failure
    /// code and message so a code-only provider diagnostic remains paired.
    pub(super) fn consider(&mut self, outcome: &StepOutcome) {
        let provider_failure = |failure_code: Option<&orbit_types::workflow::StepFailureCode>,
                                message: Option<&str>| {
            orbit_types::workflow::ProviderFailureClass::of(
                failure_code.map(|code| code.as_str()),
                message,
            )
            .is_some()
        };
        let selected_is_provider_failure =
            provider_failure(self.failure_code.as_ref(), self.message.as_deref());
        let outcome_is_provider_failure =
            provider_failure(outcome.failure_code.as_ref(), outcome.message.as_deref());
        if (self.message.is_none() && !selected_is_provider_failure)
            || (outcome_is_provider_failure && !selected_is_provider_failure)
        {
            self.message.clone_from(&outcome.message);
            self.failure_code.clone_from(&outcome.failure_code);
        }
    }
}

pub(super) struct ExecCtx<'a, H: ?Sized = dyn RuntimeHost + 'a> {
    pub(super) run_id: String,
    pub(super) audit: Arc<V2AuditWriter>,
    pub(super) host: &'a H,
    pub(super) input: Value,
    pub(super) pipeline: Arc<Mutex<PipelineSteps>>,
    /// The implementing crew and provider session, shared with the PR step
    /// across the implement loop. Neither is restored from agent output.
    pub(super) implementer: Arc<Mutex<Option<pr_evidence::Implementer>>>,
    /// Latest allowlisted conflict diagnostics, keyed by step id. Kept outside
    /// the usable pipeline so they cannot satisfy templates or skip a step.
    /// Nested contexts share this map. A newer conflict replaces both keys,
    /// including explicit empty lists; final recovery clears pipeline entries
    /// and does not clear this map, so a later success checkpoint cannot
    /// resurrect the seed from the incomplete checkpoint.
    pub(super) resumed_diagnostics: Arc<Mutex<HashMap<String, Value>>>,
    pub(super) recovery_activity: Option<ResolvedRecoveryActivity>,
    pub(super) failure_activity: Option<ResolvedRecoveryActivity>,
    /// [ORB-13907] The job's final recovery hook. Only the top-level context
    /// carries it: the hook answers for a failed top-level step, so nested
    /// block contexts leave it `None`.
    pub(super) final_recovery_activity: Option<ResolvedRecoveryActivity>,
    /// The job's own `step_failure_recovery`, as its steps declare it. An
    /// `--auto-fix` check repair the completion watcher admitted is routed
    /// to it from a step whose recovery is the conflict leaf.
    pub(super) check_repair_activity: Option<ResolvedRecoveryActivity>,
    /// Top-level rebase step ids whose resolved continuation will execute host
    /// validation. Computed after job validation; nested contexts clear it.
    pub(super) recovery_validation_continuations: std::collections::HashSet<String>,
    /// `Some(value)` inside a fan-out worker. Rendered into template context
    /// as `{{ item }}`.
    pub(super) item: Option<Value>,
    pub(super) iteration: Option<u32>,
    /// [ORB-20158] `Some` in a job with auto-task steps, outside loops and
    /// fan-outs. Each `parallel:` block checkpoints a succeeded branch, and a
    /// replay restores every branch recorded here — a target or a compound
    /// loop, fan-out, or nested parallel — instead of running it again.
    /// Loops and fan-outs clear the map: their bodies are not separate
    /// restored branches, and a parent parallel restores a succeeded loop or
    /// fan-out whole.
    pub(super) restored_branches: Option<Arc<RestoredBranches>>,
}

impl<H: ?Sized> ExecCtx<'_, H> {
    /// Resolved task id for the activity input, if any. Threaded onto every
    /// job-lifecycle tracing emission so subprocess and step events correlate.
    pub(super) fn task_id(&self) -> Option<&str> {
        cli_runner::task_id_from_input(&self.input)
    }

    /// Current step-output map as a shared snapshot. Cheap: bumps one
    /// refcount under the lock. Drop it before the next `record_pipeline`
    /// on the same context so that write can mutate in place.
    pub(super) fn pipeline_snapshot(&self) -> PipelineSteps {
        Arc::clone(&self.pipeline.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Raw step outputs (`step id → output`) as one JSON object, for the run
    /// result and the failure activity payload. Clones each output once.
    pub(super) fn pipeline_value(&self) -> Value {
        Value::Object(
            self.pipeline_snapshot()
                .iter()
                .map(|(k, v)| (k.clone(), unwrap_step_output(v)))
                .collect(),
        )
    }

    pub(super) fn template_ctx(&self) -> TemplateContext {
        let steps = self.pipeline_snapshot();
        let mut input = self.input.clone();
        if let Some(item) = &self.item {
            // Expose item under input.item for template resolution. v1's
            // template engine only splits paths under a named namespace; we
            // reuse the `input.*` namespace to keep the resolver unchanged.
            if let Value::Object(map) = &mut input {
                map.insert("item".to_string(), item.clone());
            }
        }
        if let Some(iteration) = self.iteration
            && let Value::Object(map) = &mut input
        {
            map.insert("iteration".to_string(), Value::from(iteration));
        }
        TemplateContext {
            input,
            item: self.item.clone(),
            iteration: self.iteration,
            steps,
        }
    }
}

impl<H: crate::context::RunLifecycle + ?Sized> ExecCtx<'_, H> {
    /// Durable terminal state of this run, if it has already ended
    /// (`interrupted`, `cancelled`, etc.).
    pub(super) fn terminal_run_state(
        &self,
    ) -> Result<Option<orbit_types::workflow::JobRunState>, DispatchError> {
        match self.host.job_run_state(&self.run_id) {
            Ok(Some(state)) if state.is_terminal() => Ok(Some(state)),
            Ok(_) => Ok(None),
            Err(error) => Err(DispatchError::JobExecution(format!(
                "read lifecycle state of run '{}': {error}",
                self.run_id
            ))),
        }
    }

    /// Refuse further execution once the run has already turned terminal.
    pub(super) fn ensure_run_not_terminal(&self) -> Result<(), DispatchError> {
        if let Some(state) = self.terminal_run_state()? {
            return Err(DispatchError::RunTerminal {
                run_id: self.run_id.clone(),
                state,
            });
        }
        Ok(())
    }

    /// Whether this run ended itself as a gracefully cancelled pull drain.
    pub(super) fn is_graceful_drain_cancel(
        &self,
        state: orbit_types::workflow::JobRunState,
    ) -> bool {
        state == orbit_types::workflow::JobRunState::Cancelled
            && self
                .host
                .read_run_state(&self.run_id)
                .ok()
                .flatten()
                .is_some_and(|pipeline| pipeline.drain_cancelling())
    }
}

/// Result of running a single step.
pub(super) struct StepOutcome {
    pub(super) success: bool,
    pub(super) output: Value,
    pub(super) message: Option<String>,
    /// The typed step-failure code parsed once at ingestion, when the
    /// failure declared one.
    pub(super) failure_code: Option<orbit_types::workflow::StepFailureCode>,
}

/// The template engine reads `{{ steps.<id>.output.<field> }}`, so pipeline
/// outputs are stored under an `output` key — the same `.output.` prefix
/// callers would use against a v1 step. Moves `raw`; no copy.
pub(super) fn wrap_step_output(raw: Value) -> Value {
    let mut wrapped = serde_json::Map::with_capacity(1);
    wrapped.insert("output".to_string(), raw);
    Value::Object(wrapped)
}

/// [`wrap_step_output`] for a script step that kept an output set: the
/// entry also carries `files`, the `[{name, path, bytes, media_type,
/// sha256}]` list templates read as `steps.<id>.files`, and the descriptor
/// checkpoints persist.
pub(super) fn wrap_step_output_with_files(raw: Value, set: &ScriptOutputSet) -> Value {
    let mut wrapped = serde_json::Map::with_capacity(3);
    wrapped.insert("output".to_string(), raw);
    wrapped.insert(
        "files".to_string(),
        serde_json::to_value(&set.files).unwrap_or(Value::Null),
    );
    wrapped.insert(
        STEP_OUTPUT_SET_KEY.to_string(),
        serde_json::to_value(set).unwrap_or(Value::Null),
    );
    Value::Object(wrapped)
}

/// Inverse of [`wrap_step_output`]: the raw output a step recorded.
pub(super) fn unwrap_step_output(wrapped: &Value) -> Value {
    wrapped.get("output").cloned().unwrap_or(Value::Null)
}

/// The script output set a wrapped entry carries, if any.
pub(super) fn step_output_set(wrapped: &Value) -> Option<ScriptOutputSet> {
    serde_json::from_value(wrapped.get(STEP_OUTPUT_SET_KEY)?.clone()).ok()
}

/// Build the shared step map from raw outputs and the script output sets
/// that back some of them (resume seeding).
pub(super) fn pipeline_steps_from_raw(
    raw: HashMap<String, Value>,
    mut sets: HashMap<String, ScriptOutputSet>,
) -> PipelineSteps {
    Arc::new(
        raw.into_iter()
            .map(|(k, v)| {
                let wrapped = match sets.remove(&k) {
                    Some(set) => wrap_step_output_with_files(v, &set),
                    None => wrap_step_output(v),
                };
                (k, wrapped)
            })
            .collect(),
    )
}

/// Record a step output. Mutates the map in place unless a snapshot handed
/// out by `pipeline_snapshot` (a fan-out worker's inherited map, a template
/// context still in scope) is alive, in which case the map is copied first.
pub(super) fn record_pipeline(ctx: &ExecCtx<'_, impl ?Sized>, key: &str, v: Value) {
    let mut steps = ctx.pipeline.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::make_mut(&mut steps).insert(key.to_string(), wrap_step_output(v));
}

/// [`record_pipeline`] for a script step that kept an output set.
pub(super) fn record_pipeline_with_files(
    ctx: &ExecCtx<'_, impl ?Sized>,
    key: &str,
    v: Value,
    set: &ScriptOutputSet,
) {
    let mut steps = ctx.pipeline.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::make_mut(&mut steps).insert(key.to_string(), wrap_step_output_with_files(v, set));
}

/// Replace the step's allowlisted conflict diagnostics with the evidence from
/// the conflict just observed.
///
/// `diagnostic` carries both keys. An empty list is a present value and must
/// win over paths resumed from an older stop. The usable pipeline is separate
/// and may be cleared by final recovery; this map is the source a later
/// success checkpoint reads.
pub(super) fn record_conflict_diagnostics(
    ctx: &ExecCtx<'_, impl ?Sized>,
    step_id: &str,
    diagnostic: &Value,
) {
    ctx.resumed_diagnostics
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(step_id.to_string(), diagnostic.clone());
}

// ---------------------------------------------------------------------------
// Parallel
// ---------------------------------------------------------------------------
