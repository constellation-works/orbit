//! Host capabilities exercised by the real landing actions.

use chrono::Utc;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    ClaimExecutionContext, DispatchError, FinalRecoveryAdmission, FinalRecoveryAdmissionRequest,
    FinalRecoveryApplication, FinalRecoveryApplied, HostEnvironment, PrAutoFixAdmission,
    PrAutoFixRequest, RebaseRecoveryAttemptScope, ReviewLandingRequest, ReviewReleaseRequest,
    RunLifecycle, TaskActivityUpdate, TaskAutomationUpdate, execute_deterministic_action,
};
use orbit_exec::ValidationEnvironment;
use orbit_types::task::{
    ContextWideningStep, ExternalRef, Task, TaskArtifact, TaskComment, TaskDecision,
    TaskHistoryEntry, TaskPriority, TaskStatus, push_external_ref_if_missing,
};
use orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT;
use orbit_types::workflow::handoff::TaskHandoff;
use orbit_types::workflow::{
    DeferralProbe, FLAKY_VALIDATION_EVENT, FlakyValidation, JobRun, NamespaceProbe,
    PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BUDGET, PR_BASE_UPDATE_RESERVED_EVENT,
    PR_INFRASTRUCTURE_RESERVED_EVENT, PS_EXEC_PROBE, PipelineState, PrAutoFixAttempt,
    PrAutoFixClaim, PrAutoFixDecision, PrBaseUpdateAdmission, PrBaseUpdateReservation,
    PrInfrastructureAdmission, PrInfrastructureEvidence, SEATBELT_APPLY_PROBE,
    decide_pr_auto_fix_settled, decide_pr_base_update, decide_pr_infrastructure,
    pr_auto_fix_attempts,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::{DeliveryHost, Res, locked};
use crate::held_fixture::LastRead;
use crate::pr_landing::{BASE, RUN_ID, TASK_ID, auto_fix, git};

impl_test_host! {
    impl Dispatch for DeliveryHost {
        fn resolve_cli_executor(
            &self,
            provider: &str,
        ) -> Result<orbit_engine::ResolvedCliExecutor, DispatchError> {
            let command = self.repo.with_file_name("claude");
            if provider != "claude" || !command.is_file() {
                return Err(DispatchError::JobExecution("no scripted provider".into()));
            }
            Ok(orbit_engine::ResolvedCliExecutor {
                command: command.to_string_lossy().into_owned(),
                args: Vec::new(),
                inspection_args: None,
                image_input: None,
            })
        }


        /// An implementer lane that refuses the probed sandbox unless the test
        /// scripted another answer [ORB-15516].
        fn run_deferral_probe(
            &self,
            probe: &DeferralProbe,
            provider: Option<&str>,
            _fs_profile: Option<&str>,
            cwd: &Path,
        ) -> NamespaceProbe {
            locked(&self.probes).push((
                probe.command.to_string(),
                provider.map(str::to_string),
                cwd.to_path_buf(),
            ));
            if let Some(answer) = locked(&self.deferral_answers).get(probe.command) {
                return answer.clone();
            }
            let (exit_code, output) = if probe.command == SEATBELT_APPLY_PROBE {
                (71, "sandbox-exec: sandbox_apply: Operation not permitted")
            } else if probe.command == PS_EXEC_PROBE {
                (
                    71,
                    "sandbox-exec: execvp() of '/bin/ps' failed: Operation not permitted",
                )
            } else {
                (1, "bwrap: No permissions to create new namespace")
            };
            NamespaceProbe {
                command: probe.command.to_string(),
                exit_code,
                output: output.to_string(),
            }
        }

        /// A job graph's scripted steps; every other action is the engine's own.
        fn run_deterministic(
            &self,
            action: &str,
            config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            if action == "test_ci_repair" {
                return auto_fix::perform_ci_repair(self, input);
            }
            if let Some(message) = locked(&self.failing).get(action).cloned() {
                return Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message,
                });
            }
            if let Some(output) = locked(&self.scripted).get(action).cloned() {
                let hook = locked(&self.before_scripted).take_if(|(name, _)| *name == action);
                if let Some((_, hook)) = hook {
                    hook();
                }
                locked(&self.scripted_inputs).insert(action.to_string(), input.clone());
                return Ok(output);
            }
            execute_deterministic_action(self, action, config, input, false, &HashMap::new(), None)
                .map_err(|error| DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: error.to_string(),
                })
        }
    }
}

impl_test_host! {
    impl HostEnvironment for DeliveryHost {
        fn hosted_bubblewrap_tests(
            &self,
            _repo: &Path,
            number: u64,
            head: &str,
            final_pass: bool,
        ) -> Res<Option<orbit_types::workflow::ObservedEvidence>> {
            locked(&self.bubblewrap_calls).push((number, head.to_string(), final_pass));
            locked(&self.bubblewrap_answers)
                .pop_front()
                .unwrap_or(Ok(None))
        }

        fn outstanding_owed_criteria(
            &self,
            task_id: &str,
            _run_id: Option<&str>,
        ) -> Res<Vec<usize>> {
            Ok(locked(&self.owed_criteria)
                .get(task_id)
                .cloned()
                .unwrap_or_default())
        }

        fn required_validation_commands(&self) -> Vec<String> {
            if let Some(change) = locked(&self.before_validation).take() {
                change();
            }
            locked(&self.required_commands).clone()
        }

        fn git_writer(&self, _run_id: Option<&str>) -> Res<Option<&dyn orbit_engine::git::Writer>> {
            if let Some(change) = locked(&self.before_push).take() {
                change();
            }
            Ok(None)
        }

        fn review_baseline_commands(&self) -> Vec<String> {
            locked(&self.baseline_commands).clone()
        }

        fn run_private_vcs_operation(&self, operation: &str, input: Value) -> Res<Value> {
            if operation == "pr.create" {
                locked(&self.pr_create_payloads).push(input.clone());
            }
            if operation == "pr.merge" {
                let before_merge = locked(&self.before_merge).take();
                if let Some(before_merge) = before_merge {
                    before_merge();
                }
            }
            // A scripted failure of the head-bound required-checks read, from
            // call `at` on, or for that call alone with `only`.
            if operation == "pr.required_checks"
                && input["policy_rest_only"] != true
                && let Some(script) = locked(&self.scripted).get("required_check_refusal").cloned()
            {
                let mut calls = locked(&self.scripted_inputs);
                let seen = calls.get("required_check_calls")
                    .and_then(Value::as_u64).unwrap_or(0) + 1;
                calls.insert("required_check_calls".into(), json!(seen));
                let at = script["at"].as_u64().unwrap_or(1);
                if seen == at || (seen > at && script["only"] != true) {
                    return unread_required_checks(operation, script["kind"].as_str().unwrap_or(""));
                }
            }
            // A scripted branch-policy answer stands in for the provider's
            // rules and protection reads; the head-bound read stays real.
            if operation == "pr.required_checks"
                && input["policy_rest_only"] == true
                && let Some(answer) = locked(&self.scripted).get("pr.branch_policy").cloned()
            {
                return Ok(answer);
            }
            if operation == "ci.commit_jobs"
                && let Some(answer) = locked(&self.scripted).get(operation).cloned()
            {
                let commit = input.get("commit").and_then(Value::as_str).unwrap_or("");
                // A head-only script does not describe the base tip. The substitute
                // `gh` supplies an inherited red base.
                if commit == git(&self.repo, &["rev-parse", BASE]) {
                    return Ok(json!({"commit": commit, "jobs": []}));
                }
                return Ok(answer);
            }
            if let Some(script) = locked(&self.scripted)
                .get(&format!("refuse:{operation}"))
                .cloned()
            {
                locked(&self.scripted_inputs).insert("ci-planner-refusal-seen".into(), json!(true));
                return Err(orbit_common::OrbitError::PrivateVcs(Box::new(
                    orbit_common::PrivateVcsFailure {
                        operation: operation.into(),
                        class: if script["transient"] == true {
                            orbit_common::PrivateVcsFailureClass::TransientObservation
                        } else {
                            orbit_common::PrivateVcsFailureClass::Other
                        },
                        message: script["reason"].as_str().unwrap().into(),
                        read_throttle: None,
                    },
                )));
            }
            if matches!(operation, "ci.job_log" | "ci.prerequisite_evidence")
                && let Some(answer) = locked(&self.scripted).get(operation).cloned()
            {
                locked(&self.scripted_inputs).insert("ci-planner-log-seen".into(), json!(true));
                return Ok(answer);
            }
            if locked(&self.scripted).contains_key("test_ci_repair")
                && let Some(answer) = auto_fix::ci_answer(self, operation, &input)
            {
                return Ok(answer);
            }
            orbit_engine::run_private_vcs_operation(
                &orbit_common::Env::capture(),
                operation,
                &input,
            )
        }

        fn validation_subprocess_environment(&self) -> ValidationEnvironment {
            locked(&self.validation_env).clone().unwrap_or_else(|| {
                ValidationEnvironment::launcher(HostEnvironment::agent_subprocess_environment(
                    self,
                    &[],
                ))
            })
        }
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for DeliveryHost {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: self.execution.clone().unwrap_or_else(|| {
                    orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture())
                }),
                completion_hold_rules: locked(&self.completion_hold_rules).clone(),
                host_os: *locked(&self.os),
                validation_build_output_env: HostEnvironment::validation_subprocess_environment(
                    self,
                )
                .build_output_env,
                repo_root: Some(self.repo.to_string_lossy().into_owned()),
                pr_config: locked(&self.pr_config).clone(),
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for DeliveryHost {
        fn get_job_run(&self, run_id: &str) -> Res<Option<JobRun>> {
            Ok(locked(&self.runs).get(run_id).cloned())
        }

        fn read_run_state(&self, run_id: &str) -> Res<Option<PipelineState>> {
            Ok(locked(&self.run_states).get(run_id).cloned())
        }

        fn recorded_push(&self, run_id: &str) -> Res<Option<(u32, Value)>> {
            let states = locked(&self.run_states);
            let Some(state) = states.get(run_id).filter(|state| state.run_id == run_id) else {
                return Ok(None);
            };
            let Some(push) = state.pipeline.get("push") else {
                return Ok(None);
            };
            Ok(state
                .step_outputs
                .iter()
                .find(|(_, output)| *output == push)
                .map(|(index, output)| (*index, output.clone())))
        }

        fn widen_task_context_files(
            &self,
            task_id: &str,
            _run_id: &str,
            step: ContextWideningStep,
            activity: &str,
            paths: &[String],
        ) -> Res<Vec<String>> {
            locked(&self.widenings).push((
                task_id.to_string(),
                step,
                activity.to_string(),
                paths.to_vec(),
            ));
            let selectors = paths
                .iter()
                .map(|path| format!("file:{path}"))
                .collect::<Vec<_>>();
            if let Some(task) = locked(&self.tasks).get_mut(task_id) {
                task.context_files.extend(selectors.iter().cloned());
            }
            Ok(selectors)
        }

        fn get_task_artifact(&self, task_id: &str, path: &str) -> Res<Option<TaskArtifact>> {
            let artifact = locked(&self.artifacts)
                .get(&(task_id.into(), path.into()))
                .map(|content| self.artifact(task_id, path, content));
            if let Some(artifact) = &artifact {
                artifact.validate_inline_size(task_id)?;
            }
            Ok(artifact)
        }

        fn get_task_artifacts(&self, task_id: &str) -> Res<Vec<TaskArtifact>> {
            Ok(locked(&self.artifacts)
                .iter()
                .filter(|((id, _), _)| id == task_id)
                .map(|((_, path), c)| self.artifact(task_id, path, c))
                .collect())
        }

        fn get_task(&self, task_id: &str) -> Res<Task> {
            if *locked(&self.task_unreadable) {
                return Err(OrbitError::Store("task record is damaged".into()));
            }
            locked(&self.tasks)
                .get(task_id)
                .cloned()
                .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, task_id.to_string()))
        }

        fn list_tasks_filtered(
            &self,
            _status: Option<TaskStatus>,
            _priority: Option<TaskPriority>,
            _parent_id: Option<&str>,
            job_run_id: Option<&str>,
            _external_ref: Option<&ExternalRef>,
            _has_external_ref_system: Option<&str>,
        ) -> Res<Vec<Task>> {
            Ok(locked(&self.tasks)
                .values()
                .filter(|task| job_run_id.is_none_or(|run| task.job_run_id.as_deref() == Some(run)))
                .cloned()
                .collect())
        }

        fn get_task_comments(&self, task_id: &str) -> Res<Vec<TaskComment>> {
            Ok(self.comments(task_id))
        }

        fn get_task_history(&self, task_id: &str) -> Res<Vec<TaskHistoryEntry>> {
            Ok(self.history(task_id))
        }

        /// Refuse a write whose expected status is stale, as the task store does.
        fn update_task_from_activity(
            &self,
            task_id: &str,
            update: TaskActivityUpdate,
        ) -> Res<Task> {
            let mut tasks = locked(&self.tasks);
            let task = tasks
                .get_mut(task_id)
                .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, task_id.to_string()))?;
            if task.status != update.expected_status {
                return Err(OrbitError::Execution(format!(
                    "task {task_id} is {} but the write expected {}",
                    task.status, update.expected_status
                )));
            }
            task.status = update.status;
            if update.status == TaskStatus::Done {
                locked(&self.completion_notes).push(update.note.unwrap_or_default());
            }
            Ok(task.clone())
        }

        fn apply_task_automation_update(
            &self,
            task_id: &str,
            update: TaskAutomationUpdate,
        ) -> Res<()> {
            let refused = update
                .append_history
                .iter()
                .any(|entry| locked(&self.fail_history_events).contains(&entry.event));
            if refused {
                return Err(OrbitError::Execution(format!(
                    "history write for task {task_id} refused by the test host"
                )));
            }
            let mut tasks = locked(&self.tasks);
            let task = tasks
                .get_mut(task_id)
                .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, task_id.to_string()))?;
            let intended = update
                .append_history
                .iter()
                .any(|entry| entry.event == PR_COMPLETION_MUTATION_STARTED_EVENT);
            if intended && let Some(last) = locked(&self.at_intent).take() {
                match last {
                    LastRead::Held => task.hold = Some(crate::held_fixture::hold()),
                    LastRead::Unreadable => *locked(&self.task_unreadable) = true,
                }
            }
            if let Some(status) = update.status {
                task.status = status;
            }
            if let Some(summary) = update.execution_summary {
                task.execution_summary = summary;
            }
            for external_ref in update.external_refs {
                push_external_ref_if_missing(&mut task.external_refs, external_ref);
            }
            locked(&self.status_events).push((
                task_id.to_string(),
                update.status_event,
                update.status_note,
                update.status_decision,
            ));
            for artifact in update.upsert_artifacts {
                locked(&self.artifacts)
                    .insert((task_id.to_string(), artifact.path), artifact.content);
            }
            locked(&self.comments)
                .entry(task_id.to_string())
                .or_default()
                .extend(update.append_comments);
            locked(&self.history)
                .entry(task_id.to_string())
                .or_default()
                .extend(update.append_history);
            Ok(())
        }
    }
}

impl_test_host! {
    impl Recovery for DeliveryHost {
        fn begin_rebase_recovery_attempt(
            &self,
            run_id: &str,
            step_id: &str,
            scope: &RebaseRecoveryAttemptScope,
        ) -> Result<u64, DispatchError> {
            let mut attempts = locked(&self.recovery_attempts);
            attempts.push((run_id.to_string(), step_id.to_string(), scope.clone()));
            Ok(attempts
                .iter()
                .filter(|(run, step, _)| run == run_id && step == step_id)
                .count() as u64)
        }

        /// Certify the newest reservation for its exact HEAD and base, then copy
        /// its evidence into the run store `git_rebase` reads.
        fn checkpoint_rebase_recovery(
            &self,
            run_id: &str,
            step_id: &str,
            output: &Value,
        ) -> Result<(), DispatchError> {
            let attempts = locked(&self.recovery_attempts);
            let reserved = attempts
                .iter()
                .filter(|(run, step, _)| run == run_id && step == step_id)
                .collect::<Vec<_>>();
            let Some((_, _, scope)) = reserved.last() else {
                return Err(DispatchError::JobExecution("no reserved attempt".into()));
            };
            if output["recovery_attempt"] != json!(reserved.len())
                || output["head_sha_before"] != json!(scope.head_sha_before)
                || output["target_base_sha"] != json!(scope.target_base_sha)
            {
                return Err(DispatchError::JobExecution(
                    "evidence does not describe the newest reserved attempt".into(),
                ));
            }
            locked(&self.recovery_certificates).push((
                run_id.to_string(),
                step_id.to_string(),
                output.clone(),
            ));
            locked(&self.run_states)
                .entry(run_id.to_string())
                .or_insert_with(|| {
                    PipelineState::new(
                        run_id.to_string(),
                        "task_pr_pipeline".to_string(),
                        json!({}),
                    )
                })
                .rebase_recovery_checkpoints
                .insert(step_id.to_string(), output.clone());
            Ok(())
        }

        fn verify_rebase_recovery(
            &self,
            run_id: &str,
            step_id: &str,
            checkpoint: &Value,
        ) -> Res<bool> {
            Ok(self
                .recovery_certificates()
                .iter()
                .rev()
                .find(|(run, step, _)| run == run_id && step == step_id)
                .is_some_and(|(_, _, certified)| certified == checkpoint))
        }

        fn rebase_recovery_attempts(
            &self,
            run_id: &str,
            step_id: &str,
        ) -> Res<Vec<RebaseRecoveryAttemptScope>> {
            Ok(locked(&self.recovery_attempts)
                .iter()
                .filter(|(run, step, _)| run == run_id && step == step_id)
                .map(|(_, _, scope)| scope.clone())
                .collect())
        }

        fn admit_final_recovery(
            &self,
            _: &str,
            _: &FinalRecoveryAdmissionRequest,
        ) -> Res<FinalRecoveryAdmission> {
            Ok(
                if locked(&self.scripted).contains_key("test_final_decision") {
                    FinalRecoveryAdmission::Admitted
                } else {
                    FinalRecoveryAdmission::Skipped {
                        reason: "fixture has no recovery".into(),
                    }
                },
            )
        }

        fn apply_final_recovery(
            &self,
            _: &str,
            application: &FinalRecoveryApplication,
        ) -> Res<FinalRecoveryApplied> {
            locked(&self.scripted_inputs).insert(
                "applied_final_recovery".into(),
                serde_json::to_value(&application.decision).unwrap(),
            );
            if matches!(
                application.decision,
                orbit_types::workflow::FinalRecoveryDecision::Requeue { .. }
            ) {
                self.set_status(&application.task_id, TaskStatus::Backlog);
                return Ok(FinalRecoveryApplied::Settled {
                    outcome: "requeued".into(),
                });
            }
            Ok(FinalRecoveryApplied::Escalated {
                outcome: "fixture".into(),
            })
        }

        fn final_recovery_log_tail(&self, _run_id: &str) -> Res<Option<String>> {
            Ok(None)
        }

        /// The engine records a failure hook's output only when the hook succeeds.
        fn checkpoint_failure_activity(
            &self,
            _run_id: &str,
            activity_name: &str,
            failed_step_id: &str,
            output: &Value,
        ) -> Result<(), DispatchError> {
            locked(&self.failure_checkpoints).push((
                activity_name.to_string(),
                failed_step_id.to_string(),
                output.clone(),
            ));
            Ok(())
        }
    }
}

impl_test_host! {
    impl ReviewGate for DeliveryHost {
        fn owner_publication_binding(
            &self,
            _run_id: &str,
        ) -> Res<Option<orbit_types::workflow::SourceRepairBinding>> {
            Ok(locked(&self.publication_binding).clone())
        }

        fn admit_pr_auto_fix(&self, request: &PrAutoFixRequest) -> Res<PrAutoFixAdmission> {
            let history = self.history(TASK_ID);
            let attempts = pr_auto_fix_attempts(&history, &request.pr_number).unwrap();
            if let Some(shared) = auto_fix::decide_shared(self, request) {
                return Ok(PrAutoFixAdmission::Shared(shared));
            }
            let source_repairs = orbit_types::workflow::source_repair_reservations(&history)
                .unwrap()
                .iter()
                .filter(|record| record.binding.pull_request == request.pr_number)
                .count() as u32;
            let ended = |attempt: &PrAutoFixAttempt| {
                matches!(
                    RunLifecycle::get_job_run(self, &attempt.run_id),
                    Ok(Some(run)) if run.state.is_terminal()
                )
            };
            let decision = decide_pr_auto_fix_settled(
                &attempts,
                &PrAutoFixClaim {
                    pr_number: &request.pr_number,
                    head_sha: &request.head_sha,
                    blocker: request.blocker,
                    run_id: &request.run_id,
                },
                PR_AUTO_FIX_BUDGET.saturating_sub(source_repairs),
                "fixture",
                "fixture",
                &ended,
            );
            if let PrAutoFixDecision::Admit(attempt) = &decision {
                auto_fix::seed_auto_fix_history(self, PR_AUTO_FIX_ADMITTED_EVENT, attempt);
            }
            Ok(PrAutoFixAdmission::Decided {
                decision,
                source_repairs,
            })
        }

        fn admit_pr_base_update(
            &self,
            _tasks: &[String],
            request: &PrBaseUpdateReservation,
        ) -> Res<PrBaseUpdateAdmission> {
            let decision = decide_pr_base_update(&self.history(TASK_ID), request);
            if matches!(decision, PrBaseUpdateAdmission::Reserved) {
                self.seed_reserved(
                    PR_BASE_UPDATE_RESERVED_EVENT,
                    request,
                    "forge/base-reserved",
                );
            }
            Ok(decision)
        }

        fn refresh_delivery_pull_request(
            &self,
            request: &orbit_types::workflow::DeliveryRefreshRequest,
        ) -> Res<orbit_types::workflow::PullRequestRefreshOutcome> {
            auto_fix::refresh_pull_request(self, request)
        }

        fn admit_ci_rerun(
            &self,
            _tasks: &[String],
            _handoff: Option<&str>,
            plan: &orbit_types::workflow::CiRerunPlan,
            now_ms: u64,
        ) -> Res<orbit_types::workflow::CiRerunAdmission> {
            let decision = orbit_types::workflow::decide_ci_rerun_with_policy(
                &self.history(TASK_ID),
                plan,
                locked(&self.pr_config).ci_infrastructure_retry,
                now_ms,
            );
            if matches!(decision, orbit_types::workflow::CiRerunAdmission::Reserved) {
                self.seed_reserved(
                    orbit_types::workflow::CI_RERUN_RESERVED_EVENT,
                    plan,
                    "forge/retry-reserved",
                );
                locked(&self.history)
                    .get_mut(TASK_ID)
                    .unwrap()
                    .last_mut()
                    .unwrap()
                    .at = chrono::DateTime::from_timestamp_millis(now_ms as i64).unwrap();
            }
            let forge = self.repo.parent().unwrap().join("forge");
            if matches!(decision, orbit_types::workflow::CiRerunAdmission::Reserved)
                && forge.join("retry-change-policy").exists()
            {
                let path = forge.join("retry-config.json");
                let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                config["wrong_app"] = json!(true);
                fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
            }
            if matches!(decision, orbit_types::workflow::CiRerunAdmission::Reserved)
                && forge.join("retry-ambiguous-ledger").exists()
            {
                let mut other = plan.clone();
                if fs::read_to_string(forge.join("retry-ambiguous-ledger")).unwrap()
                    == "unsupported"
                {
                    other.schema_version = 2;
                } else {
                    other.run_id += 1;
                }
                auto_fix::seed_auto_fix_history(
                    self,
                    orbit_types::workflow::CI_RERUN_RESERVED_EVENT,
                    &other,
                );
            }
            Ok(decision)
        }

        fn claim_ci_rerun_second_send(
            &self,
            _tasks: &[String],
            _handoff: Option<&str>,
            plan: &orbit_types::workflow::CiRerunPlan,
            now_ms: u64,
        ) -> Res<bool> {
            let mut history = locked(&self.history);
            let entries = history.entry(TASK_ID.into()).or_default();
            if !orbit_types::workflow::ci_rerun_second_send_available(entries, plan) {
                return Ok(false);
            }
            let at = chrono::DateTime::from_timestamp_millis(
                i64::try_from(now_ms)
                    .map_err(|_| OrbitError::InvalidInput("invalid CI retry clock".into()))?,
            )
            .ok_or_else(|| OrbitError::InvalidInput("invalid CI retry clock".into()))?;
            let note = orbit_types::workflow::ci_rerun_second_send_note(plan)
                .map_err(|error| OrbitError::Execution(error.to_string()))?;
            entries.push(
                orbit_types::task::TaskHistoryEntry::new(
                    at,
                    "system",
                    orbit_types::workflow::CI_CHECK_RERUN_SECOND_SEND_EVENT,
                )
                .with_note(Some(note)),
            );
            Ok(true)
        }

        fn admit_pr_infrastructure(
            &self,
            execution: &str,
            _task_ids: &[String],
            evidence: &PrInfrastructureEvidence,
        ) -> Res<PrInfrastructureAdmission> {
            let decision = decide_pr_infrastructure(&self.history(TASK_ID), execution, evidence);
            if let PrInfrastructureAdmission::Reserved(reservation) = &decision {
                self.seed_reserved(
                    PR_INFRASTRUCTURE_RESERVED_EVENT,
                    reservation,
                    "forge/infra-reserved",
                );
            }
            Ok(decision)
        }

        fn record_review_landing(&self, request: &ReviewLandingRequest) -> Res<()> {
            locked(&self.landings).push(request.clone());
            Ok(())
        }

        fn release_review_attempt(&self, request: &ReviewReleaseRequest) -> Res<()> {
            locked(&self.releases).push(request.clone());
            Ok(())
        }

        /// Returns one owner-local claim on the fixture's candidate branch
        /// with this host's validation requirements.
        fn claim_execution_context(&self) -> Res<ClaimExecutionContext> {
            Ok(ClaimExecutionContext {
                footprint: vec!["file:src/feature.txt".to_string()],
                workspace_id: "ws_owner".to_string(),
                task_id: TASK_ID.to_string(),
                claim_id: "claim-landing".to_string(),
                machine_id: "hm_follower".to_string(),
                run_id: RUN_ID.to_string(),
                ship_mode: locked(&self.ship_mode).clone(),
                base_branch: BASE.to_string(),
                landing_branch: BASE.to_string(),
                required_commands: HostEnvironment::required_validation_commands(self),
            })
        }

        fn attach_claim_validation_log(&self, path: &str, content: Vec<u8>) -> Res<()> {
            locked(&self.claim_logs).push(path.to_string());
            locked(&self.claim_log_contents).insert(path.to_string(), content);
            if *locked(&self.fail_evidence_writes) && path.contains("/evidence/") {
                return Err(OrbitError::Execution(
                    "attachment response unknown after write".into(),
                ));
            }
            Ok(())
        }

        fn record_flaky_validation(&self, task_id: &str, record: &FlakyValidation) -> Res<()> {
            RunLifecycle::apply_task_automation_update(
                self,
                task_id,
                TaskAutomationUpdate {
                    append_history: vec![TaskHistoryEntry {
                        actor: None,
                        at: Utc::now(),
                        by: "system".into(),
                        event: FLAKY_VALIDATION_EVENT.into(),
                        note: Some(record.text()),
                        from_status: None,
                        to_status: None,
                        operation_id: None,
                        decision: Some(TaskDecision::FlakyValidation(record.clone())),
                        surface: None,
                        caller: None,
                    }],
                    ..Default::default()
                },
            )
        }

        fn record_claim_handoff(&self, handoff: &TaskHandoff) -> Res<()> {
            locked(&self.handoffs).push(handoff.clone());
            Ok(())
        }

        /// Like the task store, accept evidence only from the run owning the task.
        fn attach_task_validation_log(
            &self,
            task_id: &str,
            run_id: &str,
            path: &str,
            content: Vec<u8>,
        ) -> Res<()> {
            if RunLifecycle::get_task(self, task_id)?.job_run_id.as_deref() != Some(run_id) {
                return Err(OrbitError::PolicyDenied(format!(
                    "run {run_id} does not own {task_id}"
                )));
            }
            locked(&self.artifacts).insert((task_id.to_string(), path.to_string()), content);
            if *locked(&self.fail_evidence_writes) && path.contains("/evidence/") {
                return Err(OrbitError::Execution(
                    "attachment response unknown after write".into(),
                ));
            }
            Ok(())
        }

        fn allocate_step_recovery_decision(
            &self,
            request: &orbit_engine::StepRecoveryDecisionRequest,
        ) -> Res<Option<orbit_engine::StepRecoveryDecisionSlot>> {
            if locked(&self.step_recovery_decision).is_none() {
                return Ok(None);
            }
            let root = PathBuf::from(&request.workspace_path);
            Ok(Some(orbit_engine::StepRecoveryDecisionSlot {
                run_id: request.run_id.clone(),
                failed_step_id: request.failed_step_id.clone(),
                attempt: request.attempt,
                nonce: "fixture-nonce".to_string(),
                path: root.join(".orbit/tmp/step-recovery-decision.json"),
                workspace_root: root,
            }))
        }

        fn read_step_recovery_decision(
            &self,
            _slot: &orbit_engine::StepRecoveryDecisionSlot,
        ) -> Res<orbit_engine::StepRecoveryDecisionRead> {
            Ok(locked(&self.step_recovery_decision)
                .clone()
                .unwrap_or(orbit_engine::StepRecoveryDecisionRead::Absent))
        }
    }
}

/// The answers a required-checks read gives when the policy goes unread.
fn unread_required_checks(operation: &str, kind: &str) -> Res<Value> {
    use orbit_common::{PrivateVcsFailure, PrivateVcsFailureClass as Class};
    let failed = |class, message: &str, read_throttle| {
        Err(OrbitError::PrivateVcs(Box::new(PrivateVcsFailure {
            operation: operation.into(),
            class,
            message: message.into(),
            read_throttle,
        })))
    };
    match kind {
        "quota" => failed(
            Class::Other,
            "local core quota exhausted",
            Some(orbit_common::ProviderReadThrottle {
                local_core_hold: Some(orbit_common::GithubCoreQuotaHold {
                    account: "test-account".into(),
                    reset_epoch_seconds: 12345,
                    fallback: None,
                }),
                ..Default::default()
            }),
        ),
        "permission" => failed(Class::Permission, "policy permission denied", None),
        "credential" => failed(Class::Credential, "bad credentials", None),
        "eof" => failed(Class::Other, "gh: unexpected end of JSON input", None),
        "invalid_json" => Err(OrbitError::Execution(format!(
            "private automation VCS {operation} returned invalid JSON: EOF while parsing"
        ))),
        "truncated" => Ok(json!({"pull_request": {"commits": {"nodes": [{"commit": {
            "oid": "0000000000000000000000000000000000000000",
            "statusCheckRollup": {"contexts": {"pageInfo": {"hasNextPage": true}, "nodes": []}},
        }}]}}})),
        other => panic!("unknown required-checks answer {other}"),
    }
}
