use super::*;

/// Upper bound on rendered `fan_out.items`; see [`run_fan_out`].
const MAX_FAN_OUT_ITEMS: usize = 256;

pub(super) fn run_fan_out(
    step: &JobV2Step,
    block: &FanOutBlock,
    fan_in: &FanInSpec,
    ctx: &ExecCtx<'_>,
) -> Result<StepOutcome, DispatchError> {
    let items = render_items_expression(&block.items, &ctx.template_ctx(), "fan_out.items")?;
    // Each item gets its own scoped thread (`max_workers` only gates the work
    // inside them), and a refused thread spawn panics the executor, so a
    // rendered list is bounded like `loop.items` is by `max_iterations`.
    if items.len() > MAX_FAN_OUT_ITEMS {
        return Err(DispatchError::JobExecution(format!(
            "fan_out.items produced {} entries, exceeding the limit of {MAX_FAN_OUT_ITEMS}",
            items.len()
        )));
    }
    let worker_count = items.len() as u32;

    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::FanoutDispatched {
            step_id: step.id.clone(),
            worker_count,
        },
    );

    let inherited_parent_stack = ctx
        .audit
        .parent_stack_snapshot()
        .map_err(|err| DispatchError::AuditFailed(format!("{err:?}")))?;
    let semaphore = Arc::new(Semaphore::new(block.max_workers.max(1) as usize));
    let results: Mutex<Vec<(u32, Result<StepOutcome, DispatchError>)>> =
        Mutex::new(Vec::with_capacity(items.len()));

    let panicked_workers = thread::scope(|scope| {
        let mut handles = Vec::new();
        for (idx, item) in items.iter().enumerate() {
            let idx = idx as u32;
            let sem = Arc::clone(&semaphore);
            let item = item.clone();
            let worker_step = block.worker.clone();
            let run_id = ctx.run_id.clone();
            let audit = ctx.audit.clone();
            let host = ctx.host;
            let base_input = ctx.input.clone();
            // Workers share the parent's map as taken at dispatch; a worker's
            // own writes copy on write and never reach the parent.
            let pipeline_snapshot = ctx.pipeline_snapshot();
            let results_ref = &results;
            let inherited_parent_stack = inherited_parent_stack.clone();

            handles.push(scope.spawn(move || {
                let _parent_guard = match audit.install_parent_stack(inherited_parent_stack) {
                    Ok(guard) => guard,
                    Err(err) => {
                        results_ref
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push((idx, Err(DispatchError::AuditFailed(format!("{err:?}")))));
                        return;
                    }
                };
                let _permit = sem.acquire();
                // Resolve task_id once so both worker_state emissions stamp
                // the same value; `base_input` will be moved into worker_ctx
                // below and is no longer accessible afterwards.
                let worker_task_id =
                    crate::activity_job::cli_runner::task_id_from_input(&base_input)
                        .map(str::to_string);
                emit_job_event_lossy(
                    &audit,
                    worker_task_id.as_deref(),
                    V2AuditEventKind::WorkerState {
                        step_id: worker_step.id.clone(),
                        worker_index: idx,
                        state: "dispatched".to_string(),
                    },
                );
                let worker_ctx = ExecCtx {
                    run_id,
                    audit: audit.clone(),
                    host,
                    input: base_input,
                    pipeline: Arc::new(Mutex::new(pipeline_snapshot)),
                    implementer: ctx.implementer.clone(),
                    resumed_diagnostics: ctx.resumed_diagnostics.clone(),
                    recovery_activity: ctx.recovery_activity.clone(),
                    failure_activity: ctx.failure_activity.clone(),
                    final_recovery_activity: None,
                    check_repair_activity: ctx.check_repair_activity.clone(),
                    recovery_validation_continuations: Default::default(),
                    item: Some(item),
                    iteration: Some(idx),
                    restored_branches: None,
                };
                let res = run_step(&worker_step, &worker_ctx);
                let state = match &res {
                    Ok(o) if o.success => "finished",
                    Err(
                        DispatchError::GitObjectLinkEscape(_)
                        | DispatchError::SourceInspectionFetchTimeout(_),
                    ) => "held",
                    Ok(_) => "failed",
                    Err(_) => "failed",
                };
                emit_job_event_lossy(
                    &audit,
                    worker_task_id.as_deref(),
                    V2AuditEventKind::WorkerState {
                        step_id: worker_step.id.clone(),
                        worker_index: idx,
                        state: state.to_string(),
                    },
                );
                results_ref
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((idx, res));
            }));
        }
        let mut panicked_workers = Vec::new();
        for (idx, h) in handles.into_iter().enumerate() {
            if let Err(payload) = h.join() {
                let idx = idx as u32;
                panicked_workers.push(idx);
                let message = panic_payload_message(payload.as_ref());
                emit_job_event_lossy(
                    &ctx.audit,
                    ctx.task_id(),
                    V2AuditEventKind::WorkerState {
                        step_id: block.worker.id.clone(),
                        worker_index: idx,
                        state: "failed".to_string(),
                    },
                );
                results
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((
                        idx,
                        Err(DispatchError::JobExecution(format!(
                            "worker {idx} panicked: {message}"
                        ))),
                    ));
            }
        }

        panicked_workers
    });

    let mut collected: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut collected_count = 0u32;
    let mut failed_count = 0u32;
    let mut first_error: Option<DispatchError> = None;
    let mut run_terminal: Option<DispatchError> = None;
    let mut first_hold: Option<DispatchError> = None;
    let mut failure_diagnostic = FailedOutcomeDiagnostic::default();
    let mut sorted = results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if sorted.len() != items.len() {
        return Err(DispatchError::JobExecution(format!(
            "fan-out collected {} results for {} items",
            sorted.len(),
            items.len()
        )));
    }
    sorted.sort_by_key(|(idx, _)| *idx);
    for (idx, res) in sorted {
        match res {
            Ok(o) if o.success => {
                collected_count += 1;
                collected.push(o.output);
                errors.push(Value::Null);
            }
            Ok(o) => {
                failed_count += 1;
                collected.push(Value::Null);
                failure_diagnostic.consider(&o);
                errors.push(Value::String(o.message.unwrap_or_else(|| {
                    format!("worker {idx} completed with success=false")
                })));
            }
            Err(
                hold @ (DispatchError::GitObjectLinkEscape(_)
                | DispatchError::SourceInspectionFetchTimeout(_)),
            ) => {
                errors.push(Value::String(hold.to_string()));
                first_hold.get_or_insert(hold);
                collected.push(Value::Null);
            }
            Err(e) => {
                failed_count += 1;
                errors.push(Value::String(e.to_string()));
                if matches!(e, DispatchError::RunTerminal { .. }) && run_terminal.is_none() {
                    run_terminal = Some(e.clone());
                }
                if !panicked_workers.contains(&idx) && first_error.is_none() {
                    first_error = Some(e);
                }
                collected.push(Value::Null);
            }
        }
    }

    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::FaninJoined {
            step_id: step.id.clone(),
            collected: collected_count,
            failed: failed_count,
        },
    );

    let block_ok = match &fan_in.join {
        JoinMode::All => collected_count == worker_count,
        JoinMode::Any => collected_count > 0,
        JoinMode::Quorum { n } => collected_count >= *n,
    };

    if let Some(error_key) = &fan_in.errors {
        record_pipeline(ctx, error_key, Value::Array(errors));
    }

    if let Some(err) = run_terminal {
        return Err(err);
    }

    if !block_ok && let Some(err) = first_error {
        return Err(err);
    }
    // Preserve unrelated failures and successful joins. A join short solely
    // because workers hit a host hold (sandbox escape or bounded inspection
    // fetch timeout) holds the run instead of failing it.
    if !block_ok
        && failed_count == 0
        && let Some(hold) = first_hold
    {
        return Err(hold);
    }

    let collected_value = Value::Array(collected);
    if let Some(collect_key) = &fan_in.collect {
        record_pipeline(ctx, collect_key, collected_value.clone());
    }
    record_pipeline(ctx, &step.id, collected_value.clone());

    // A failed join prefers the first provider diagnostic, otherwise the
    // first worker message. An ordinary failure earlier in the batch must
    // not hide a provider failure and leave the next routine tick unheld.
    Ok(StepOutcome {
        success: block_ok,
        output: collected_value,
        message: (!block_ok).then_some(failure_diagnostic.message).flatten(),
        failure_code: (!block_ok)
            .then_some(failure_diagnostic.failure_code)
            .flatten(),
    })
}

// ---------------------------------------------------------------------------
// Loop
// ---------------------------------------------------------------------------
