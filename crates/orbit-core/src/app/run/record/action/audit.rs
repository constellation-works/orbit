use super::*;

pub(in crate::app::run::record) fn record_run_cancelled_audit(
    rt: &Stored,
    run: &JobRun,
    request_id: &str,
    actor: &str,
    source: &str,
    reason: Option<&str>,
    previous_state: JobRunState,
) -> Result<(), OrbitError> {
    let workspace_path = Some(rt.base().paths().repo_root.display().to_string());
    let kind = V2AuditEventKind::RunCancelled {
        actor: actor.to_string(),
        source: source.to_string(),
        reason: reason.map(str::to_string),
        previous_state: previous_state.to_string(),
        final_state: run.state.to_string(),
    };
    let event = V2AuditEvent {
        envelope: V2AuditEnvelope {
            schema_version: AUDIT_ENVELOPE_SCHEMA_VERSION,
            event_type: kind.event_type().to_string(),
            event_id: format!("evt-{request_id}"),
            ts: Utc::now(),
            run_id: run.run_id.clone(),
            agent_identity: actor.to_string(),
            parent_event_id: None,
            workspace_path: workspace_path.clone(),
        },
        kind,
    };
    rt.insert_v2_audit_event(&V2AuditEventInsertParams {
        workspace_id: rt.base().workspace_id()?,
        event_id: event.envelope.event_id.clone(),
        source: "v2_envelope".to_string(),
        schema_version: event.envelope.schema_version,
        event_type: event.envelope.event_type.clone(),
        ts: event.envelope.ts,
        run_id: event.envelope.run_id.clone(),
        agent_identity: event.envelope.agent_identity.clone(),
        parent_event_id: None,
        workspace_path,
        payload_json: serde_json::to_string(&event)
            .map_err(|error| OrbitError::Store(format!("serialize cancellation audit: {error}")))?,
    })
}

pub(in crate::app::run::record) fn record_cancellation_request(
    rt: &Stored,
    run: &JobRun,
    request_id: &str,
    actor: &str,
    source: &str,
    reason: Option<&str>,
    block_task: bool,
) -> Result<(), OrbitError> {
    crate::app::run::record::audit_record::record_pipeline_audit(
        rt,
        CANCELLATION_REQUEST_AUDIT,
        Some(&run.run_id),
        Some(actor),
        AuditEventStatus::Success,
        serde_json::json!({
            "request_id": request_id,
            "run_id": run.run_id,
            "requested_state": run.state.to_string(),
            "owner_pid": run.pid,
            "owner_pid_start_time": run.pid_start_time,
            "actor": actor,
            "source": source,
            "reason": reason,
            "block_task": block_task,
            "requested_at": Utc::now().to_rfc3339(),
        }),
        None,
    )
}

pub(in crate::app::run::record) fn persist_task_cancellation_policy(
    rt: &Stored,
    run: &JobRun,
    policy: TaskCancellationPolicy,
) -> Result<(), OrbitError> {
    crate::app::run::record::state_write::update_or_create_run_state(
        rt,
        &run.run_id,
        &run.job_id,
        run.input.as_ref(),
        RunStateCreation::CreateIfMissing,
        &mut |_, state| {
            state.task_cancellation_policy = Some(policy.clone());
            state.updated_at = Utc::now();
            Ok(())
        },
    )?;
    Ok(())
}

pub(super) fn record_cancellation_signal_acknowledgement(
    rt: &Stored,
    run: &JobRun,
    request_id: &str,
    signal_outcome: &str,
) -> Result<(), OrbitError> {
    crate::app::run::record::audit_record::record_pipeline_audit(
        rt,
        CANCELLATION_SIGNAL_AUDIT,
        Some(&run.run_id),
        None,
        AuditEventStatus::Success,
        serde_json::json!({
            "request_id": request_id,
            "run_id": run.run_id,
            "signal_outcome": signal_outcome,
            "acknowledged_at": Utc::now().to_rfc3339(),
        }),
        None,
    )
}

pub(in crate::app::run::record) fn record_cancellation_completion(
    rt: &Stored,
    run: &JobRun,
    request_id: &str,
    outcome: &str,
    signal_outcome: Option<&str>,
    error: Option<&str>,
) -> Result<(), OrbitError> {
    crate::app::run::record::audit_record::record_pipeline_audit(
        rt,
        CANCELLATION_COMPLETION_AUDIT,
        Some(&run.run_id),
        None,
        if outcome == "failed" {
            AuditEventStatus::Failure
        } else {
            AuditEventStatus::Success
        },
        serde_json::json!({
            "request_id": request_id,
            "run_id": run.run_id,
            "outcome": outcome,
            "observed_state": run.state.to_string(),
            "signal_outcome": signal_outcome,
            "completed_at": Utc::now().to_rfc3339(),
        }),
        error.map(str::to_string),
    )
}
