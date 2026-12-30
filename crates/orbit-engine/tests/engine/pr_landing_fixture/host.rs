//! In-memory task and run state for the landing fixture.

#[path = "host/capability.rs"]
mod capability;

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::{
    ExecutionSettings, RebaseRecoveryAttemptScope, ReviewLandingRequest, ReviewReleaseRequest,
    execute_deterministic_action,
};
use orbit_exec::ValidationEnvironment;
use orbit_types::task::{
    ContextWideningStep, ExternalRef, GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskArtifact,
    TaskComment, TaskHistoryEntry, TaskPriority, TaskStatus, TaskType,
};
use orbit_types::workflow::handoff::TaskHandoff;
use orbit_types::workflow::{
    EvidenceHostOs, JobRun, NamespaceProbe, ObservedEvidence, PipelineState,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use super::checkout::Fixture;
use super::validation::Gate;
use super::{PR_NUMBER, RUN_ID, TASK_ID, auto_fix};
use crate::git_fixture;

pub(super) type Res<T> = Result<T, OrbitError>;

pub(super) type Widening = (String, ContextWideningStep, String, Vec<String>);

type StatusEvent = (
    String,
    Option<String>,
    Option<String>,
    Option<orbit_types::task::TaskDecision>,
);

/// A scripted action's name and what to do when it is dispatched.
type ScriptedHook = (&'static str, Box<dyn FnOnce() + Send>);

/// The task store and review-landing record the delivery actions write through, kept in memory. The
/// provider boundary is left to the engine.
#[derive(Default)]
pub(super) struct DeliveryHost {
    pub(super) repo: PathBuf,
    pub(super) execution: Option<ExecutionSettings>,
    pub(super) runs: Mutex<BTreeMap<String, JobRun>>,
    pub(super) tasks: Mutex<BTreeMap<String, Task>>,
    comments: Mutex<BTreeMap<String, Vec<TaskComment>>>,
    completion_notes: Mutex<Vec<String>>,
    landings: Mutex<Vec<ReviewLandingRequest>>,
    required_commands: Mutex<Vec<String>>,
    baseline_commands: Mutex<Vec<String>>,
    pub(super) scripted: Mutex<BTreeMap<String, Value>>,
    failing: Mutex<BTreeMap<String, String>>,
    failure_checkpoints: Mutex<Vec<(String, String, Value)>>,
    pub(super) fail_evidence_writes: Mutex<bool>,
    /// Task-history events whose automation writes this host refuses.
    pub(super) fail_history_events: Mutex<Vec<String>>,
    /// Found by the task reads that follow the next recorded merge intent.
    pub(super) at_intent: Mutex<Option<crate::held_fixture::LastRead>>,
    pub(super) task_unreadable: Mutex<bool>,
    pub(super) before_merge: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Run once, when the named scripted action is dispatched.
    pub(super) before_scripted: Mutex<Option<ScriptedHook>>,
    pub(super) before_validation: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub(super) before_push: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub(super) artifacts: Mutex<BTreeMap<(String, String), Vec<u8>>>,
    pub(super) artifact_creators: Mutex<BTreeMap<(String, String), String>>,
    releases: Mutex<Vec<ReviewReleaseRequest>>,
    validation_env: Mutex<Option<ValidationEnvironment>>,
    widenings: Mutex<Vec<Widening>>,
    pub(super) claim_logs: Mutex<Vec<String>>,
    pub(super) claim_log_contents: Mutex<BTreeMap<String, Vec<u8>>>,
    pub(super) handoffs: Mutex<Vec<TaskHandoff>>,
    pub(super) ship_mode: Mutex<String>,
    pub(super) status_events: Mutex<Vec<StatusEvent>>,
    pub(super) history: Mutex<BTreeMap<String, Vec<TaskHistoryEntry>>>,
    /// Post-deploy criteria each task still owes.
    pub(super) owed_criteria: Mutex<BTreeMap<String, Vec<usize>>>,
    recovery_attempts: Mutex<Vec<(String, String, RebaseRecoveryAttemptScope)>>,
    recovery_certificates: Mutex<Vec<(String, String, Value)>>,
    pub(super) run_states: Mutex<BTreeMap<String, PipelineState>>,
    /// The source-repair publication binding the owner run publishes under.
    pub(super) publication_binding: Mutex<Option<orbit_types::workflow::SourceRepairBinding>>,
    pub(super) scripted_inputs: Mutex<BTreeMap<String, Value>>,
    pub(super) deferral_answers: Mutex<BTreeMap<String, NamespaceProbe>>,
    probes: Mutex<Vec<(String, Option<String>, PathBuf)>>,
    /// The OS this host runs implementers on [ORB-15587].
    os: Mutex<Option<EvidenceHostOs>>,
    /// Recorded `pr.create` payloads sent through the private VCS boundary.
    pr_create_payloads: Mutex<Vec<Value>>,
    /// The workspace's PR settings and delivery conventions.
    pub(super) pr_config: Mutex<orbit_engine::PrConfig>,
    completion_hold_rules: Mutex<Vec<orbit_types::workflow::CompletionHoldRule>>,
    step_recovery_decision: Mutex<Option<orbit_engine::StepRecoveryDecisionRead>>,
    pub(super) bubblewrap_answers: Mutex<VecDeque<Res<Option<ObservedEvidence>>>>,
    pub(super) bubblewrap_calls: Mutex<Vec<(u64, String, bool)>>,
}

impl DeliveryHost {
    pub(super) fn new(repo: &Path, status: TaskStatus) -> Self {
        Self {
            repo: repo.to_path_buf(),
            tasks: Mutex::new(BTreeMap::from([(TASK_ID.to_string(), task(status))])),
            ship_mode: Mutex::new("local".to_string()),
            os: Mutex::new(EvidenceHostOs::current()),
            ..Self::default()
        }
    }

    pub(super) fn ship_pr(&self) {
        *locked(&self.ship_mode) = "pr".to_string();
    }

    pub(super) fn set_conventions(&self, conventions: orbit_types::workflow::DeliveryConventions) {
        locked(&self.pr_config).conventions = conventions;
    }

    /// `pr.delivery_authors` and whether `pr_open` closes earlier delivery PRs.
    pub(super) fn set_delivery_identity(&self, authors: &[&str], close_superseded: bool) {
        let mut config = locked(&self.pr_config);
        config.delivery_authors = authors.iter().map(|author| (*author).to_string()).collect();
        config.close_superseded = close_superseded;
    }

    pub(super) fn put_artifact(&self, task_id: &str, path: &str, content: &str) {
        locked(&self.artifacts).insert((task_id.into(), path.into()), content.into());
    }

    pub(super) fn put_artifact_bytes(&self, task_id: &str, path: &str, content: &[u8]) {
        locked(&self.artifacts).insert((task_id.into(), path.into()), content.to_vec());
    }

    pub(super) fn set_os(&self, os: EvidenceHostOs) {
        *locked(&self.os) = Some(os);
    }

    pub(super) fn resolve_validation_env(&self, environment: ValidationEnvironment) {
        *locked(&self.validation_env) = Some(environment);
    }

    pub(super) fn require_commands(&self, commands: &[&str]) {
        *locked(&self.required_commands) = commands.iter().map(ToString::to_string).collect();
    }

    pub(super) fn baseline_commands(&self, commands: &[&str]) {
        *locked(&self.baseline_commands) = commands.iter().map(ToString::to_string).collect();
    }

    pub(super) fn script_step_recovery_decision(
        &self,
        decision: orbit_engine::StepRecoveryDecisionRead,
    ) {
        *locked(&self.step_recovery_decision) = Some(decision);
    }

    /// Require `true` and name `gate` as the deferred baseline gate.
    pub(super) fn gate_commands(&self, gate: &Gate) {
        self.require_commands(&["true"]);
        self.baseline_commands(&[&gate.command()]);
    }

    pub(super) fn script(&self, action: &str, output: Value) {
        locked(&self.scripted).insert(action.to_string(), output);
    }

    pub(super) fn script_all(&self, entries: &[(&str, Value)]) {
        for (action, output) in entries {
            self.script(action, output.clone());
        }
    }

    pub(super) fn fail(&self, action: &str, message: &str) {
        locked(&self.failing).insert(action.to_string(), message.to_string());
    }

    pub(super) fn failure_checkpoints(&self) -> Vec<(String, String, Value)> {
        locked(&self.failure_checkpoints).clone()
    }

    pub(super) fn pr_create_payloads(&self) -> Vec<Value> {
        locked(&self.pr_create_payloads).clone()
    }

    pub(super) fn scripted_input(&self, action: &str) -> Value {
        locked(&self.scripted_inputs)
            .get(action)
            .cloned()
            .unwrap_or_else(|| panic!("`{action}` ran"))
    }

    pub(super) fn has_artifact(&self, task_id: &str, path: &str) -> bool {
        locked(&self.artifacts).contains_key(&(task_id.to_string(), path.to_string()))
    }

    pub(super) fn validation_log(&self, task_id: &str, path: &str) -> Value {
        let artifacts = locked(&self.artifacts);
        let content = artifacts
            .get(&(task_id.to_string(), path.to_string()))
            .unwrap_or_else(|| panic!("{task_id} has no artifact {path}"));
        serde_json::from_slice(content).unwrap()
    }

    pub(super) fn publish_pr(&self, id: &str) {
        locked(&self.tasks)
            .get_mut(id)
            .unwrap()
            .external_refs
            .push(ExternalRef {
                system: GITHUB_PR_EXTERNAL_REF_SYSTEM.to_string(),
                id: PR_NUMBER.to_string(),
                url: None,
            });
    }

    pub(super) fn releases(&self) -> Vec<ReviewReleaseRequest> {
        locked(&self.releases).clone()
    }

    pub(super) fn set_completion_hold_rules(
        &self,
        rules: Vec<orbit_types::workflow::CompletionHoldRule>,
    ) {
        *locked(&self.completion_hold_rules) = rules;
    }

    pub(super) fn set_context_files(&self, id: &str, selectors: &[&str]) {
        locked(&self.tasks).get_mut(id).unwrap().context_files =
            selectors.iter().map(ToString::to_string).collect();
    }

    pub(super) fn set_status(&self, id: &str, status: TaskStatus) {
        locked(&self.tasks).get_mut(id).unwrap().status = status;
    }

    pub(super) fn task(&self, id: &str) -> Task {
        locked(&self.tasks)[id].clone()
    }

    pub(super) fn status(&self, id: &str) -> TaskStatus {
        locked(&self.tasks)[id].status
    }

    pub(super) fn comments(&self, id: &str) -> Vec<TaskComment> {
        locked(&self.comments).get(id).cloned().unwrap_or_default()
    }

    pub(super) fn history(&self, id: &str) -> Vec<TaskHistoryEntry> {
        locked(&self.history).get(id).cloned().unwrap_or_default()
    }

    /// Rewrite every `pr_section_gap` entry as a build before the typed
    /// decision recorded it: the same note, no decision.
    pub(super) fn as_legacy_section_gap_history(&self) {
        for entries in locked(&self.history).values_mut() {
            for entry in entries
                .iter_mut()
                .filter(|entry| entry.event == orbit_types::workflow::PR_SECTION_GAP_EVENT)
            {
                entry.decision = None;
            }
        }
    }

    /// The typed section-gap decisions recorded for a task, oldest first.
    pub(super) fn section_gap_decisions(
        &self,
        id: &str,
    ) -> Vec<orbit_types::workflow::PrSectionGap> {
        self.history(id)
            .into_iter()
            .filter(|entry| entry.event == orbit_types::workflow::PR_SECTION_GAP_EVENT)
            .filter_map(|entry| match entry.decision {
                Some(orbit_types::task::TaskDecision::PrSectionGap(gap)) => Some(gap),
                _ => None,
            })
            .collect()
    }

    pub(super) fn completion_notes(&self) -> Vec<String> {
        locked(&self.completion_notes).clone()
    }

    pub(super) fn landings(&self) -> Vec<ReviewLandingRequest> {
        locked(&self.landings).clone()
    }

    pub(super) fn handoffs(&self) -> Vec<TaskHandoff> {
        locked(&self.handoffs).clone()
    }

    pub(super) fn probes(&self) -> Vec<(String, Option<String>, PathBuf)> {
        locked(&self.probes).clone()
    }

    pub(super) fn run_log(&self, name: &str) -> Value {
        self.validation_log(TASK_ID, &format!("validation/{RUN_ID}/{name}"))
    }

    pub(super) fn claim_log(&self, path: &str) -> Value {
        serde_json::from_slice(&locked(&self.claim_log_contents)[path]).unwrap()
    }

    pub(super) fn widenings(&self) -> Vec<Widening> {
        locked(&self.widenings).clone()
    }

    pub(super) fn record_run_state(&self, run_id: &str, state: orbit_types::workflow::JobRunState) {
        let run: JobRun = serde_json::from_value(json!({
            "run_id": run_id,
            "job_id": "task_pr_pipeline",
            "attempt": 1,
            "state": state,
            "scheduled_at": Utc::now(),
            "created_at": Utc::now(),
        }))
        .unwrap();
        locked(&self.runs).insert(run_id.to_string(), run);
    }

    pub(super) fn script_bubblewrap(&self, answers: Vec<Res<Option<ObservedEvidence>>>) {
        *locked(&self.bubblewrap_answers) = VecDeque::from(answers);
    }

    pub(super) fn bubblewrap_calls(&self) -> Vec<(u64, String, bool)> {
        locked(&self.bubblewrap_calls).clone()
    }

    pub(super) fn recovery_certificates(&self) -> Vec<(String, String, Value)> {
        locked(&self.recovery_certificates).clone()
    }

    fn artifact(&self, task_id: &str, path: &str, content: &[u8]) -> TaskArtifact {
        TaskArtifact {
            path: path.into(),
            content: content.to_vec(),
            media_type: "application/json".into(),
            created_by: locked(&self.artifact_creators)
                .get(&(task_id.into(), path.into()))
                .cloned(),
        }
    }

    fn seed_reserved(&self, event: &str, note: &impl serde::Serialize, file: &str) {
        auto_fix::seed_auto_fix_history(self, event, note);
        fs::write(self.repo.parent().unwrap().join(file), "reserved").unwrap();
    }
}

pub(super) fn action(host: &DeliveryHost, name: &str, input: &Value) -> Res<Value> {
    if matches!(name, "git_push" | "pr_complete" | "pr_failure_handoff") {
        git_fixture::assert_local_push_remote(&host.repo);
    }
    execute_deterministic_action(host, name, &json!({}), input, false, &HashMap::new(), None)
}

/// [`action`] that must succeed; panics with the action's error.
pub(super) fn action_ok(host: &DeliveryHost, name: &str, input: &Value) -> Value {
    action(host, name, input).unwrap()
}

/// [`action`] that must fail; returns its error.
pub(super) fn action_err(host: &DeliveryHost, name: &str, input: &Value) -> OrbitError {
    action(host, name, input).expect_err(name)
}

pub(crate) fn task(status: TaskStatus) -> Task {
    let now = Utc::now();
    Task {
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        job_run_machine: None,
        id: TASK_ID.to_string(),
        title: "Land the reviewed candidate".to_string(),
        description: String::new(),
        acceptance_criteria: Vec::new(),
        tags: Vec::new(),
        required_tools: Vec::new(),
        plan: String::new(),
        execution_summary: "Outcome: success\n\nChanges:\n- Reviewed change.".to_string(),
        context_files: Vec::new(),
        created_by: None,
        planned_by: None,
        implemented_by: None,
        status,
        priority: TaskPriority::Medium,
        complexity: None,
        task_type: TaskType::Chore,
        pr_status: None,
        external_refs: Vec::new(),
        relations: Vec::new(),
        job_run_id: Some(RUN_ID.to_string()),
        crew: None,
        crew_source: None,
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        created_by_model: None,
        origin: None,
        rule_fingerprint: None,
        created_at: now,
        updated_at: now,
        context_creation_sealed_at: None,
        hold: None,
        not_before: None,
    }
}

pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

pub(super) fn fx_host(sandbox: &Path) -> (Fixture, DeliveryHost) {
    let fx = Fixture::new(sandbox);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    (fx, host)
}

pub(super) fn open_ok(fx: &Fixture, host: &DeliveryHost) -> Value {
    action_ok(host, "pr_open", &fx.open_input(&fx.candidate, &fx.base_sha))
}

pub(super) fn fx_host_requiring(sandbox: &Path, commands: &[&str]) -> (Fixture, DeliveryHost) {
    let (fx, host) = fx_host(sandbox);
    host.require_commands(commands);
    (fx, host)
}

pub(super) fn fx_host_gate(sandbox: &Path) -> (Fixture, DeliveryHost, Gate) {
    let (fx, host) = fx_host(sandbox);
    let gate = Gate::new(sandbox);
    host.gate_commands(&gate);
    (fx, host, gate)
}

pub(super) fn validate_err(fx: &Fixture, host: &DeliveryHost) -> String {
    action_err(host, "candidate_validate", &fx.validate_input()).to_string()
}

pub(super) fn validate_ok(fx: &Fixture, host: &DeliveryHost) -> Value {
    action_ok(host, "candidate_validate", &fx.validate_input())
}

/// The owner and claimed validation boundaries, with their own input contracts.
pub(super) fn validation_routes(fx: &Fixture) -> [(&'static str, Value); 2] {
    [
        ("candidate_validate", fx.validate_input()),
        ("claim_validate", fx.claim_input()),
    ]
}

/// Failed candidate and comparator logs use different namespaces on the two routes.
pub(super) fn failed_validation_logs(host: &DeliveryHost, route: &str) -> (Value, Value) {
    if route == "candidate_validate" {
        (host.run_log("0.json"), host.run_log("0.baseline.json"))
    } else {
        (
            host.claim_log("validation/claim-landing/0.failed.json"),
            host.claim_log("validation/claim-landing/0.baseline.json"),
        )
    }
}

pub(super) fn open_review(fx: &Fixture, host: &DeliveryHost) {
    open_ok(fx, host);
    host.set_status(TASK_ID, TaskStatus::Review);
}

pub(super) fn failure_handoff_ok(
    fx: &Fixture,
    host: &DeliveryHost,
    step: &str,
    code: &str,
    msg: &str,
) -> Value {
    action_ok(
        host,
        "pr_failure_handoff",
        &failure_input(fx, step, code, msg),
    )
}

/// A `pr_failure_handoff` input for a failure in the candidate's worktree.
pub(super) fn failure_input(fx: &Fixture, step: &str, code: &str, message: &str) -> Value {
    json!({
        "failed_step_id": step,
        "error_code": code,
        "error_message": message,
        "run_id": RUN_ID,
        "job_input": {"task_ids": [TASK_ID]},
        "pipeline": {"worktree": {"job_run_id": RUN_ID, "workspace_path": fx.repo}},
    })
}
