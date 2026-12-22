//! The dispatch operations task code calls, implemented by `job` [ORB-17936].
//!
//! Task-pilot preparation asks whether the PR route would find a forge,
//! light delivery reads the candidate's validation gates, the baseline-hold
//! refresh and the blocked-task backstop submit their routine runs, delivery
//! recovery and failed-run resumes dispatch runs, and filing and task-pilot
//! ask whether a required tool is one the implementer can be granted. `job`
//! owns dispatch and also drives task writes, so a direct call from here
//! would close a cycle. This port is implemented by the run app and bound in
//! `app::port`.

use orbit_common::OrbitError;
use orbit_common::fs::git::CheckoutGit;
use orbit_common::governance::operation::OperationInput;
use orbit_tools::ReservationOwnerContext;
use orbit_types::task::{DecisionRequest, FreeFormAct, ScriptAct};
use orbit_types::workflow::{HostValidationGates, JobRunTrigger, ShipMode};
use serde_json::Value;

use crate::app::task::RetryKey;
use crate::app::task::ToolCaller;
use crate::app::task::pilot::{PilotRequestMode, TaskPilotSubmission, TaskPilotSubmitError};

/// Why an approved act did not apply: the refusing code and its message,
/// as the act's row records them.
#[derive(Debug, Clone)]
pub(crate) struct ActFailure {
    pub(crate) code: String,
    pub(crate) message: String,
}

impl ActFailure {
    /// The failure an error ends an act with, its message redacted.
    pub(crate) fn of_error(error: orbit_common::OrbitError) -> Self {
        Self {
            code: error.wire_code().to_string(),
            message: orbit_common::security::redaction::redact_sensitive_env_text(
                &error.to_string(),
            ),
        }
    }
}

/// The dispatch operations task code calls, implemented by `job`.
pub(crate) trait TaskDispatchPort {
    /// Stop a task-only run for an admitted operator closure.
    fn cancel_for_task_close(
        &self,
        run_id: &str,
        actor: &str,
        reason: &str,
    ) -> Result<bool, OrbitError>;

    /// One admission pass's view of whether the PR route would find a forge;
    /// it reads the checkout's remotes at most once.
    type PrForge: Default;

    /// Why an exact task tool name cannot be made available to an agent:
    /// canonical spelling, registration, agent surface or enablement.
    /// `None` means the activity availability rule admits it.
    fn task_tool_availability_refusal(&self, tool_name: &str)
    -> Result<Option<String>, OrbitError>;

    /// The activity whose tool contract `required_tools` names.
    fn implementer_activity_name(&self) -> &'static str;

    /// That activity's deny list when it is a deny-mode agent loop.
    ///
    /// `Ok(None)` when the activity is absent, not an agent loop, or still in
    /// allow mode, so filing does not invent a refusal. A catalog that fails
    /// to load is an error.
    fn required_tool_implementer_disallow_list(&self) -> Result<Option<Vec<String>>, OrbitError>;

    /// Why `required_tools` cannot name `tool_name` against `disallow_list`,
    /// using the same classification dispatch admission uses. `None` when the
    /// name is not covered, or an exact read/repeat-safe grant could lift the
    /// denial later.
    fn unliftable_implementer_requirement(
        &self,
        disallow_list: &[String],
        tool_name: &str,
    ) -> Option<String>;

    /// The validation gates this process holds a candidate to: a claimed
    /// leaf's captured owner gates, else this host's configuration.
    fn candidate_validation_gates(&self) -> HostValidationGates;

    /// Whether a task with `tags` would ship through the PR pipeline in
    /// `mode` while `forge` finds no forge remote for this checkout.
    fn pr_route_lacks_forge(&self, forge: &Self::PrForge, tags: &[String], mode: ShipMode) -> bool;

    /// Submit the catalog routine `job_name` with `input`, stamped with this
    /// workspace's `.orbit` directory so its worker verifies where it runs.
    /// A `retry_key` resolves an earlier run of the same key instead of
    /// admitting another. Returns the run ID.
    fn submit_routine_run(
        &self,
        job_name: &str,
        input: Value,
        actor: &str,
        retry_key: Option<RetryKey<'_>>,
        trigger: JobRunTrigger,
    ) -> Result<String, OrbitError>;

    /// Apply a human's answer `answer_id` to the script-grant decision
    /// `request`.
    fn answer_script_grant_decision(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
        via: &str,
    ) -> Result<(), OrbitError>;

    /// Check a proposed `script` act as the script step would admit it:
    /// the script is in the workspace's catalogue, `input` passes its input
    /// schema and renders its arguments, its granted interpreter is
    /// unchanged and this host has the script profile. Returns the
    /// script's content digest and whether the card must offer a grant.
    fn check_script_act(&self, script: &str, input: &Value) -> Result<(String, bool), String>;

    /// The card an open request shows for a `script` act: the script, its
    /// grant's state, the input and rendered arguments, and for a missing,
    /// stale or short grant the diff and the requested against the granted
    /// capabilities.
    fn script_act_card(&self, act: &ScriptAct) -> Value;

    /// Start the approved `script` act of `request_id` as one run of the
    /// shipped act job, writing the grant first when it is missing, stale
    /// or short ("Grant and run", `approver` as grantor). Returns the run
    /// ID, or the code that stopped it with nothing run.
    fn start_script_act(
        &self,
        request_id: &str,
        act: &ScriptAct,
        approver: &str,
        via: &str,
    ) -> Result<String, ActFailure>;

    /// Check what only this host can say of a proposed `free_form` act:
    /// `cwd` resolves, on its physical path, inside a checkout or linked
    /// worktree registered here, and each `env` name is in the host's
    /// `acts.env_pass`. Returns the directory's physical path, or why the
    /// act is refused.
    fn check_free_form_act(&self, cwd: &str, env: &[String]) -> Result<String, String>;

    /// Whether the physical directory `cwd` sits in this runtime's own
    /// checkout or one of its linked worktrees, and in no other registered
    /// checkout nested inside it; or why that could not be read.
    fn free_form_cwd_in_own_checkout(&self, cwd: &str) -> Result<bool, String>;

    /// The checkout the physical directory `cwd` sits in, with its Git
    /// directory verified against the registered repository; or why it
    /// could not be.
    fn free_form_checkout_git(&self, cwd: &str) -> Result<CheckoutGit, String>;

    /// The card an open request shows for a `free_form` act: the line
    /// whole, then the host, the user, the directory with its workspace,
    /// branch and head read now, the `env` names, the timeout and what it
    /// runs with.
    fn free_form_act_card(&self, act: &FreeFormAct) -> Value;

    /// Start the approved `free_form` act of `request_id` as one run of the
    /// shipped act job. Returns the run ID, or the code that stopped it
    /// with nothing run.
    fn start_free_form_act(
        &self,
        request_id: &str,
        act: &FreeFormAct,
        approver: &str,
        via: &str,
    ) -> Result<String, ActFailure>;

    /// Reserve the task locks requested by the task tool after stale-owner reconciliation.
    fn reserve_task_locks(
        &self,
        input: Value,
        agent: Option<String>,
        model: Option<String>,
        reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError>;

    /// Resume a delivery through the operator or resident task tool.
    fn resume_delivery(
        &self,
        caller: ToolCaller<'_>,
        input: &OperationInput,
        resident_action_key: Option<&str>,
        managed_agent: bool,
    ) -> Result<(Value, Option<String>), OrbitError>;

    /// Check an explicit pilot request before saving its task edit.
    fn explicit_pilot_preflight(&self, task_id: &str) -> Result<(), TaskPilotSubmitError>;

    /// Whether a decision option may request a task-pilot for `task_id`;
    /// the refusal or failure is returned as its display text.
    fn decision_pilot_preflight(&self, task_id: &str) -> Result<(), String>;

    /// Submit an explicit task-pilot run for `task_id` with the requested mode.
    fn request_explicit_task_pilot(
        &self,
        task_id: &str,
        actor: Option<&str>,
        trigger: JobRunTrigger,
        mode: PilotRequestMode,
    ) -> Result<TaskPilotSubmission, TaskPilotSubmitError>;

    /// Resume the failed run `source_run_id` as `actor`, returning the new
    /// run's ID.
    fn resume_failed_run(
        &self,
        source_run_id: &str,
        actor: Option<&str>,
        claim_token: Option<&str>,
    ) -> Result<String, OrbitError>;

    /// The task-pilot run still pending or running for `task_id`, if any.
    fn live_pilot_run(&self, task_id: &str) -> Result<Option<String>, OrbitError>;
}
