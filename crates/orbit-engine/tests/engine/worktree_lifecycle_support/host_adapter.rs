//! Runtime capabilities supplied by the worktree lifecycle test host.

use orbit_common::NotFoundKind;
use orbit_engine::git::Integrator;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    FinalRecoveryAdmission, FinalRecoveryApplied, ResolvedCliExecutor, TaskAutomationUpdate,
};

use super::*;
use crate::git_fixture::LocalIntegration;

impl LifecycleHost {
    /// The reserved attempt `output` certifies, or why the authority refuses it.
    fn certifiable_attempt(
        &self,
        run_id: &str,
        step_id: &str,
        output: &Value,
    ) -> Result<i64, OrbitError> {
        bound_recovery_fields(run_id, step_id, output)?;
        let attempt = match output.get("recovery_attempt") {
            None => {
                return Err(OrbitError::Execution(format!(
                    "rebase recovery evidence for run {run_id} step `{step_id}` names no \
                     host-reserved attempt"
                )));
            }
            Some(value) => value
                .as_i64()
                .filter(|attempt| *attempt >= 1)
                .ok_or_else(|| {
                    OrbitError::Execution(
                        "rebase recovery evidence has an invalid `recovery_attempt`".to_string(),
                    )
                })?,
        };
        let attempts = self.rebase_recovery_attempts(run_id, step_id)?;
        let reserved = usize::try_from(attempt)
            .ok()
            .and_then(|attempt| attempts.get(attempt - 1))
            .ok_or_else(|| {
                OrbitError::PolicyDenied(format!(
                    "rebase recovery attempt {attempt} for run {run_id} step `{step_id}` was not \
                     reserved by this host"
                ))
            })?;
        if attempt as usize != attempts.len() {
            return Err(OrbitError::PolicyDenied(format!(
                "rebase recovery attempt {attempt} for run {run_id} step `{step_id}` was \
                 superseded by a later attempt"
            )));
        }
        let field = |name: &str| output.get(name).and_then(Value::as_str);
        if field("workspace_path") != Some(reserved.workspace_path.as_str())
            || field("head_sha_before") != Some(reserved.head_sha_before.as_str())
            || field("target_base_sha") != Some(reserved.target_base_sha.as_str())
        {
            return Err(OrbitError::PolicyDenied(format!(
                "rebase recovery evidence for run {run_id} step `{step_id}` attempt {attempt} \
                 does not describe the reserved workspace, original HEAD and pinned base"
            )));
        }
        Ok(attempt)
    }
}

impl_test_host! {
    impl Dispatch for LifecycleHost {
        fn resolve_executor_sandbox(
            &self,
            _provider: &str,
            _fs_profile: Option<&str>,
            _cwd: Option<&Path>,
        ) -> Result<Option<orbit_engine::ResolvedSandbox>, DispatchError> {
            Ok(self.sandbox.clone())
        }

        fn task_context_for_agent_input(
            &self,
            _run_id: &str,
            _step_id: &str,
            input: &Value,
        ) -> Result<Option<Value>, DispatchError> {
            if !self.publish_task_context {
                return Ok(None);
            }
            let Some(task_id) = input.get("task_id").and_then(Value::as_str) else {
                return Ok(None);
            };
            let Some(task) = self.tasks.lock().unwrap().get(task_id).cloned() else {
                return Ok(None);
            };
            Ok(Some(json!({
                "id": task.id,
                "status": task.status.cli_name(),
                "terminal": orbit_types::task::refuses_implementer_writes(task.status),
                "context_files": task.context_files,
            })))
        }

        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            let Some(reply) = stored_record(&self.stubs, action) else {
                return Err(DispatchError::DeterministicActionNotRegistered(
                    action.to_string(),
                ));
            };
            self.stub_calls
                .lock()
                .unwrap()
                .push((action.to_string(), input.clone()));
            reply
        }

        fn resolve_cli_executor(
            &self,
            provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            let command = self
                .provider
                .as_ref()
                .unwrap_or_else(|| panic!("no substitute CLI configured for provider {provider}"));
            Ok(ResolvedCliExecutor {
                command: command.to_string_lossy().into_owned(),
                args: Vec::new(),
                inspection_args: None,
                image_input: None,
            })
        }
    }
}

impl_test_host! {
    impl HostEnvironment for LifecycleHost {
        fn git_integrator(
            &self,
            _action: orbit_types::workflow::EngineDeterministicAction,
            _run_id: Option<&str>,
        ) -> Result<Option<&dyn Integrator>, OrbitError> {
            Ok(Some(&LocalIntegration))
        }

        fn validation_subprocess_environment(&self) -> orbit_exec::ValidationEnvironment {
            let mut environment = orbit_exec::ValidationEnvironment::launcher(
                HostEnvironment::agent_subprocess_environment(self, &[]),
            );
            environment.build_output_env = vec!["BUILD_OUTPUT_DIR".into()];
            environment
        }

        fn run_private_vcs_operation(
            &self,
            operation: &str,
            input: Value,
        ) -> Result<Value, OrbitError> {
            if operation == "pr.status"
                && let Some(status) = self.pr_status.lock().unwrap().clone()
            {
                return Ok(status);
            }
            orbit_engine::run_private_vcs_operation(
                &orbit_common::Env::capture(),
                operation,
                &input,
            )
        }

        fn required_validation_commands(&self) -> Vec<String> {
            self.required_commands.lock().unwrap().clone()
        }

        fn validation_gates(&self) -> orbit_types::workflow::HostValidationGates {
            orbit_types::workflow::HostValidationGates {
                gates: orbit_types::workflow::ValidationGates {
                    required_validation_commands: self.required_commands.lock().unwrap().clone(),
                    baseline_commands: Vec::new(),
                    light_delivery_paths: None,
                    review_skip_tags: None,
                },
                source: self
                    .gate_source
                    .unwrap_or(orbit_types::workflow::ValidationGateSource::LocalConfig),
            }
        }

        fn record_validated_tree(
            &self,
            tree: &orbit_engine::ValidatedTree,
        ) -> Result<(), OrbitError> {
            store_record(&self.validated_trees, &tree.run_id, tree.clone());
            Ok(())
        }

        fn validated_tree(
            &self,
            run_id: &str,
        ) -> Result<Option<orbit_engine::ValidatedTree>, OrbitError> {
            Ok(stored_record(&self.validated_trees, run_id))
        }

        fn list_job_runs_for_gc(&self) -> Result<Vec<JobRun>, OrbitError> {
            Ok(self.runs.lock().unwrap().clone())
        }

        fn lookup_task_for_worktree_gc(
            &self,
            _run_id: &str,
            task_id: &str,
        ) -> WorktreeGcTaskLookup {
            if let Some(answer) = self.owner_answers.lock().unwrap().get(task_id) {
                return answer.clone();
            }
            match RunLifecycle::get_task(self, task_id) {
                Ok(task) => WorktreeGcTaskLookup::Found {
                    status: task.status,
                    pr_status: task.pr_status,
                    status_since: Some(task.updated_at),
                },
                Err(_) => WorktreeGcTaskLookup::Unresolved,
            }
        }

        fn worktree_gc_task_lookup_scope(&self, run_id: &str) -> Option<String> {
            Some(stored_record(&self.lookup_scopes, run_id).unwrap_or_else(|| "local".to_string()))
        }

        fn settled_claim_for_worktree_gc(&self, run_id: &str) -> Option<String> {
            stored_record(&self.settled_claims, run_id)
        }
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for LifecycleHost {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                workspace_base_branch: BASE.to_string(),
                unlocked_path_validation: self.unlocked_validation.lock().unwrap().clone(),
                post_sync_check_commands: self.post_sync_checks.lock().unwrap().clone(),
                generated_paths: self.generated_paths.lock().unwrap().clone(),
                validation_build_output_env: vec!["BUILD_OUTPUT_DIR".into()],
                repo_root: Some(self.repo.to_string_lossy().into_owned()),
                // Unset means the shipped default, as on a host without configuration.
                worktree_reclaim_patterns: self.reclaim_patterns.clone().unwrap_or_else(|| {
                    orbit_types::workspace::DEFAULT_WORKTREE_RECLAIM_PATTERNS
                        .iter()
                        .map(|pattern| (*pattern).to_string())
                        .collect()
                }),
                pr_config: self.pr_config.lock().unwrap().clone(),
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for LifecycleHost {
        fn record_direct_landing_intent(
            &self,
            request: &orbit_types::workflow::automation::DirectLandingRequest,
        ) -> Result<(), OrbitError> {
            self.landing_intents.lock().unwrap().push(request.clone());
            if std::mem::take(&mut *self.landing_hold.lock().unwrap()) {
                self.tasks.lock().unwrap().get_mut("T-LAND").unwrap().hold =
                    Some(crate::held_fixture::hold());
            }
            if let Some(path) = self.landing_advance.lock().unwrap().take() {
                commit_file(&path, "racing.txt", "later candidate\n");
        }
        if let Some((path, bytes)) = self.landing_write.lock().unwrap().take() {
            fs::write(path, bytes).unwrap();
        }
        Ok(())
    }

    fn withdraw_direct_landing_intent(
        &self,
        request: &orbit_types::workflow::automation::DirectLandingRequest,
    ) -> Result<(), OrbitError> {
        self.landing_intents.lock().unwrap().retain(|kept| kept != request);
        Ok(())
    }

    fn get_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        stored_record(&self.tasks, task_id)
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, task_id.to_string()))
    }

    fn list_tasks_filtered(
        &self,
        _status: Option<TaskStatus>,
        _priority: Option<TaskPriority>,
        _parent_id: Option<&str>,
        _job_run_id: Option<&str>,
        _external_ref: Option<&ExternalRef>,
        _has_external_ref_system: Option<&str>,
    ) -> Result<Vec<Task>, OrbitError> {
        Ok(self.tasks.lock().unwrap().values().cloned().collect())
    }

    fn admit_task_for_workflow(
        &self,
        task_id: &str,
        _workflow: &str,
    ) -> Result<Task, OrbitError> {
        self.admitted.lock().unwrap().push(task_id.to_string());
        self.set_status(task_id, TaskStatus::InProgress);
        RunLifecycle::get_task(self, task_id)
    }

    fn apply_task_automation_update(
        &self,
        task_id: &str,
        update: TaskAutomationUpdate,
    ) -> Result<(), OrbitError> {
        let mut tasks = self.tasks.lock().unwrap();
        let task = tasks
            .get_mut(task_id)
            .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, task_id.to_string()))?;
        if let Some(job_run_id) = update.job_run_id {
            task.job_run_id = Some(job_run_id);
        }
        if let Some(status) = update.status {
            task.status = status;
        }
        drop(tasks);
        if let Some(event) = update.status_event {
            let entry = TaskHistoryEntry {
                actor: None,
                note: update.status_note,
                ..history_entry(Utc::now(), "system", &event)
            };
            self.record_history(task_id, entry);
        }
        for entry in update.append_history {
            self.record_history(task_id, entry);
        }
        Ok(())
    }

    fn get_task_history(&self, task_id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
        Ok(self.history(task_id))
    }

    fn get_task_artifact(
        &self,
        task_id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        let artifact = self
            .artifacts
            .lock()
            .unwrap()
            .get(task_id)
            .and_then(|artifacts| artifacts.iter().find(|artifact| artifact.path == path))
            .cloned();
        if let Some(artifact) = &artifact {
            artifact.validate_inline_size(task_id)?;
        }
        Ok(artifact)
    }

    fn get_task_artifacts(&self, task_id: &str) -> Result<Vec<TaskArtifact>, OrbitError> {
        Ok(stored_record(&self.artifacts, task_id).unwrap_or_default())
    }

    fn get_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError> {
        Ok(self
            .runs
            .lock()
            .unwrap()
            .iter()
            .find(|run| run.run_id == run_id)
            .cloned())
    }

    fn read_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError> {
        Ok(stored_record(&self.run_states, run_id))
    }

    fn worker_claim(&self) -> Option<orbit_engine::WorkerClaim> {
        self.worker.as_ref().map(|worker| orbit_engine::WorkerClaim {
                run_id: worker.bound_run_id.clone(),
                task_id: worker.task_id.clone(),
            })
    }

    fn register_worker_process(&self, _pid: u32) -> Result<(), OrbitError> {
        Ok(())
    }

    fn register_worker_pid_namespace(&self, _pid: u32) -> Result<(), OrbitError> {
        Ok(())
    }

    fn widen_task_context_files(
        &self,
        task_id: &str,
        _run_id: &str,
        step: ContextWideningStep,
        activity: &str,
        paths: &[String],
    ) -> Result<Vec<String>, OrbitError> {
        self.widenings.lock().unwrap().push((
            task_id.to_string(),
            step,
            activity.to_string(),
            paths.to_vec(),
        ));
        Ok(paths.iter().map(|path| format!("file:{path}")).collect())
    }
    }
}

impl_test_host! {
    impl Recovery for LifecycleHost {
        fn begin_agent_execution(
            &self,
            _run_id: &str,
            _activity_id: &str,
            _provider: &str,
            _model: Option<&str>,
            _identity: &orbit_types::telemetry::AgentExecutionIdentity,
        ) -> Result<Option<i64>, OrbitError> {
            if let Some(branch) = &self.primary_branch_at_agent_launch {
                git(&self.repo, &["checkout", "--quiet", branch]);
            }
            Ok(None)
        }

        /// Reserves the next attempt for a run's step as the runtime's recovery
        /// authority does: an incomplete scope is refused and each reservation
        /// supersedes the earlier ones.
        fn begin_rebase_recovery_attempt(
            &self,
            run_id: &str,
            step_id: &str,
            scope: &RebaseRecoveryAttemptScope,
        ) -> Result<u64, DispatchError> {
            let refuse = |error: OrbitError| {
                DispatchError::JobExecution(format!(
                    "reserve rebase recovery attempt (run {run_id}, step `{step_id}`): {error}"
                ))
            };
            if [
                run_id,
                step_id,
                &scope.workspace_path,
                &scope.head_sha_before,
                &scope.target_base_sha,
            ]
            .iter()
            .any(|value| value.is_empty())
            {
                return Err(refuse(OrbitError::InvalidInput(
                    "rebase recovery attempt needs a run, step, workspace, original HEAD and pinned base"
                        .to_string(),
                )));
            }
            let mut attempts = self.recovery_attempts.lock().unwrap();
            attempts.push((run_id.to_string(), step_id.to_string(), scope.clone()));
            Ok(attempts
                .iter()
                .filter(|(run, step, _)| run == run_id && step == step_id)
                .count() as u64)
        }

        /// Certifies a completion as the runtime's recovery authority does, then
        /// copies it into the run store the `git_rebase` retry reads. It refuses
        /// a payload naming another run or step, or lacking its bindings or a
        /// `recovery_attempt`; an attempt this host never reserved or a later
        /// reservation superseded; evidence that does not describe the reserved
        /// workspace, original HEAD and pinned base; and different evidence for an
        /// attempt already certified. The copy needs the run to be Running with a
        /// durable run state: neither is created here. As in the runtime, the
        /// certificate is recorded before the copy is checked, so a refused copy
        /// leaves the certificate in place for `verify_rebase_recovery`.
        fn checkpoint_rebase_recovery(
            &self,
            run_id: &str,
            step_id: &str,
            output: &Value,
        ) -> Result<(), DispatchError> {
            let certify = |error: OrbitError| {
                DispatchError::JobExecution(format!(
                    "certify rebase recovery (run {run_id}, step `{step_id}`): {error}"
                ))
            };
            let attempt = self
                .certifiable_attempt(run_id, step_id, output)
                .map_err(certify)?;
            let persist = |reason: &str| {
                DispatchError::JobExecution(format!(
                    "persist rebase recovery checkpoint (run {run_id}, step `{step_id}`): {reason}"
                ))
            };
            {
                let mut certified = self.checkpoints.lock().unwrap();
                let recorded = certified
                    .iter()
                    .find(|(run, step, payload)| {
                        run == run_id
                            && step == step_id
                            && payload.get("recovery_attempt").and_then(Value::as_i64)
                                == Some(attempt)
                    })
                    .map(|(_, _, payload)| payload.clone());
                match recorded {
                    Some(payload) if payload == *output => {}
                    Some(_) => {
                        return Err(certify(OrbitError::Execution(format!(
                            "rebase recovery for run {run_id} step `{step_id}` attempt {attempt} is \
                             already certified with different evidence; the accepted certificate is \
                             immutable"
                    ))));
                }
                None => {
                    certified.push((run_id.to_string(), step_id.to_string(), output.clone()))
                }
            }
        }
        // Certify first, as the runtime does: the run-state copy below is
        // refused for a run that is not Running or has no durable state, and
        // the certificate recorded above stays in the store
        // `verify_rebase_recovery` reads.
        let running = self
            .runs
            .lock()
            .unwrap()
            .iter()
            .any(|run| run.run_id == run_id && run.state == JobRunState::Running);
        if !running {
            return Err(persist("rebase recovery run is no longer running"));
        }
        let no_run_state = || persist("rebase recovery has no durable run state");
        if !self.run_states.lock().unwrap().contains_key(run_id) {
            return Err(no_run_state());
        }
        self.run_states
            .lock()
            .unwrap()
            .get_mut(run_id)
            .ok_or_else(no_run_state)?
            .rebase_recovery_checkpoints
            .insert(step_id.to_string(), output.clone());
        if let Some(hook) = self.preparation_hook.lock().unwrap().as_mut() {
            hook(output);
        }
        Ok(())
    }

    fn rebase_recovery_attempts(
        &self,
        run_id: &str,
        step_id: &str,
    ) -> Result<Vec<RebaseRecoveryAttemptScope>, OrbitError> {
        Ok(self
            .recovery_attempts
            .lock()
            .unwrap()
            .iter()
            .filter(|(run, step, _)| run == run_id && step == step_id)
            .map(|(_, _, scope)| scope.clone())
            .collect())
    }

    /// Only the newest certified attempt of a run's step vouches for it, and
    /// only for the exact payload certified, as the runtime's recovery
    /// authority does. A payload that cannot be bound, or that names no
    /// attempt, is never vouched for.
    fn verify_rebase_recovery(
        &self,
        run_id: &str,
        step_id: &str,
        checkpoint: &Value,
    ) -> Result<bool, OrbitError> {
        if bound_recovery_fields(run_id, step_id, checkpoint).is_err() {
            return Ok(false);
        }
        let Some(attempt) = checkpoint.get("recovery_attempt").and_then(Value::as_i64) else {
            return Ok(false);
        };
        let certified = self.checkpoints.lock().unwrap();
        let latest = certified
            .iter()
            .filter(|(run, step, _)| run == run_id && step == step_id)
            .filter_map(|(_, _, payload)| {
                payload.get("recovery_attempt").and_then(Value::as_i64)
            })
            .max();
        Ok(latest == Some(attempt)
            && certified.iter().any(|(run, step, payload)| {
                run == run_id && step == step_id && payload == checkpoint
            }))
    }

    /// Conflict recovery dispatched by a job draws from a complexity pool;
    /// with no crew registry here it keeps the activity's inline settings.
    fn agent_crew_config_for_input(
        &self,
        _input: &Value,
    ) -> Result<Option<orbit_engine::CrewConfig>, DispatchError> {
        Ok(None)
    }

    fn final_recovery_log_tail(&self, _run_id: &str) -> Result<Option<String>, OrbitError> {
        Ok(None)
    }

    fn admit_final_recovery(
        &self,
        _run_id: &str,
        request: &FinalRecoveryAdmissionRequest,
    ) -> Result<FinalRecoveryAdmission, OrbitError> {
        self.final_recovery_admissions
            .lock()
            .unwrap()
            .push(request.clone());
        Ok(FinalRecoveryAdmission::Admitted)
    }

    /// Settles every decision but `escalate`, leaving the task as it is: the
    /// runtime's applier, not this host, owns the lifecycle change.
    fn apply_final_recovery(
        &self,
        _run_id: &str,
        application: &FinalRecoveryApplication,
    ) -> Result<FinalRecoveryApplied, OrbitError> {
        self.final_recovery_applications
            .lock()
            .unwrap()
            .push(application.clone());
        Ok(match &application.decision {
            FinalRecoveryDecision::Escalate { .. } => FinalRecoveryApplied::Escalated {
                outcome: "blocked for a human".to_string(),
            },
            other => FinalRecoveryApplied::Settled {
                outcome: other.kind().to_string(),
            },
        })
    }

    fn tool_context_for_activity(
        &self,
        _run_id: Option<&str>,
        _fs_profile: Option<&str>,
        _fs_audit: Option<Arc<dyn orbit_tools::FsAuditLogger>>,
        _proc_allowed_programs: Option<&[String]>,
    ) -> orbit_tools::ToolContext {
        orbit_tools::ToolContext {
            workspace_root: Some(self.repo.clone()),
            ..orbit_tools::ToolContext::default()
        }
    }
    }
}

impl_test_host! {
    impl ReviewGate for LifecycleHost {
        fn security_state_review_ready(
            &self,
            task: &orbit_types::task::Task,
            head: &str,
        ) -> Result<bool, OrbitError> {
            Ok(!orbit_types::task::requires_security_state_review(&task.tags)
                && !task.tags.iter().any(|tag| tag == "stale-review")
                && head.len() == 40)
        }

        fn claim_execution_context(
            &self,
        ) -> Result<orbit_engine::ClaimExecutionContext, OrbitError> {
            let worker = self.worker.as_ref().expect("claimed fixture");
            Ok(orbit_engine::ClaimExecutionContext {
                footprint: vec!["file:README.md".to_string()],
                workspace_id: worker.owner_workspace_id.clone(),
                task_id: worker.task_id.clone(),
                claim_id: worker.claim_id.clone(),
                machine_id: worker.execution.machine_id.clone(),
                run_id: worker.bound_run_id.clone(),
                ship_mode: "pr".to_string(),
                base_branch: "agent-main".to_string(),
                landing_branch: "agent-main".to_string(),
                required_commands: self.required_commands.lock().unwrap().clone(),
            })
        }

        fn attach_task_validation_log(
            &self,
            task_id: &str,
            run_id: &str,
            path: &str,
            content: Vec<u8>,
        ) -> Result<(), OrbitError> {
            // As the runtime's host does: validate the path, refuse a run that
            // does not own the task with a typed error, and store the bytes raw.
            orbit_types::task::validate_relative_artifact_path(path)?;
            if RunLifecycle::get_task(self, task_id)?.job_run_id.as_deref() != Some(run_id) {
                return Err(OrbitError::PolicyDenied(format!(
                    "run '{run_id}' does not own task '{task_id}'; it cannot attach validation evidence"
                )));
            }
            let mut artifacts = self.artifacts.lock().unwrap();
            let artifacts = artifacts.entry(task_id.to_string()).or_default();
            artifacts.retain(|artifact| artifact.path != path);
            artifacts.push(TaskArtifact {
                path: path.to_string(),
                content,
                media_type: "application/json".to_string(),
                created_by: None,
            });
            Ok(())
        }

        fn attach_claim_validation_log(
            &self,
            path: &str,
            content: Vec<u8>,
        ) -> Result<(), OrbitError> {
            let worker = self
                .worker
                .as_ref()
                .expect("claim routes evidence to its owner");
            ReviewGate::attach_task_validation_log(
                self,
                &worker.task_id,
                &worker.bound_run_id,
                path,
                content,
            )
        }

        fn local_machine_id(&self) -> Option<String> {
            self.machine.lock().unwrap().clone()
        }

        fn kept_claim_candidate(
            &self,
            _task_id: &str,
        ) -> Result<Option<KeptClaimCandidate>, OrbitError> {
            Ok(self.kept_claim.lock().unwrap().clone())
        }

        fn validate_step_recovery_mutation(
            &self,
            _run_id: &str,
            _step_id: &str,
            _task_ids: &[String],
            _workspace_path: &Path,
        ) -> Result<(), OrbitError> {
            match self.recovery_owner_refusal.lock().unwrap().clone() {
                Some(reason) => Err(OrbitError::Execution(reason)),
                None => Ok(()),
            }
        }
    }
}

/// The bindings the recovery authority derives from a payload: it names the
/// run and step it is certified under, and carries a workspace, HEAD and base.
fn bound_recovery_fields(
    run_id: &str,
    step_id: &str,
    checkpoint: &Value,
) -> Result<(), OrbitError> {
    let bound = |field: &str| {
        checkpoint
            .get(field)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                OrbitError::Execution(format!(
                    "rebase recovery evidence is missing its `{field}` binding"
                ))
            })
    };
    let (payload_run, payload_step) = (bound("run_id")?, bound("step_id")?);
    if payload_run != run_id || payload_step != step_id {
        return Err(OrbitError::Execution(format!(
            "rebase recovery evidence names run {payload_run} step `{payload_step}`, not run \
             {run_id} step `{step_id}`"
        )));
    }
    bound("workspace_path")?;
    bound("head_sha")?;
    bound("base_sha")?;
    Ok(())
}
