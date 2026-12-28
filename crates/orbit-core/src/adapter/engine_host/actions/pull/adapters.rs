//! Owner, routed-owner and launcher adapters for the pull drain
//! [ORB-12616, ORB-13625].
//!
//! `PullDrain` was proven
//! against injected doubles when the foundation landed; these are the
//! production implementations of its seams, which the drain obtains through
//! [`PullTransportPort`] [ORB-22004].
//!
//! - **Owner-local** (`OwnerPullPeer`, test-only): owner and executor are the
//!   same machine and workspace, so admission runs on this owner's commit
//!   boundary and binding and settlement on this owner's claim journal.
//! - **Follower** ([`RoutedPullPeer`]): the owner is another machine. Every
//!   call goes over the composition-supplied [`DrainOwnerTransport`] to the
//!   owner's registered `orbit.task.pull`, `orbit.drain.claim.bind`,
//!   `orbit.drain.claim.settle` and `orbit.drain.receipt.lookup` tools, which
//!   run the same owner code the owner-local adapter calls directly. There is
//!   no local fallback: a missing transport refuses.
//!
//! Nothing here reads authority from a payload. The destination is caller-side
//! durable identity built by the drain from its runtime; on the owner, each
//! claim mutation carries a [`ClaimInvocation`] the store fences task, machine,
//! bound run and phase against inside its own transaction, with the machine
//! taken from the trusted session rather than from anything a follower sends.

use orbit_common::{ClaimRefusalKind, OrbitError, RemoteToolCode};
use orbit_store::contract::{
    AdmissionLookup, AdmissionReceipt, AdmissionRequest, ClaimMutation, ExecutionClaim,
    LocalPullAdmission, PullDestination,
};
use orbit_tools::DrainOwnerTransport;
use orbit_types::tool::WorkerInvocation;
use orbit_types::workflow::JobRunState;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::adapter::tool_execution::execute_owner_coordination;
use crate::app::agent::{leaf_reported_effort, leaf_reported_invocations};
use crate::app::experiment::validate_experiment_capture;
use crate::app::run::WorkerLaunchError;
use crate::app::run::{
    cancel_job_run_with_reason, recorded_run_worktree, spawn_claimed_leaf_worker,
};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::unit::distributed::{
    is_owner_refusal, owner_protocol_error, prepare_pull_capacity, reconcile_pull_capacity,
    release_pull_capacity,
};
use crate::unit::pull_drain::{
    PullLauncher, PullPeer, PullTransportPort, leaf_attribution, recorded_base_no_longer_red,
};

impl PullTransportPort for Run {
    fn follower_pull_peer(
        &self,
        transport: Arc<dyn DrainOwnerTransport>,
    ) -> Box<dyn PullPeer + '_> {
        Box::new(RoutedPullPeer {
            runtime: self.host(),
            transport,
        })
    }

    fn bound_leaf_launcher(&self) -> Box<dyn PullLauncher + '_> {
        Box::new(LeafPullLauncher { runtime: self })
    }
}

/// The follower half of the pull protocol: every call is delivered to the
/// owner's registered tools over the composition-supplied transport.
///
/// The owner resolves the calling machine from its trusted session, so
/// nothing sent here names a machine; the claim and run IDs only say which
/// attempt is being carried forward, and the owner's claim journal refuses any
/// attempt that is not this machine's current one.
struct RoutedPullPeer<'a> {
    runtime: &'a Host,
    transport: Arc<dyn DrainOwnerTransport>,
}

impl RoutedPullPeer<'_> {
    fn call(
        &self,
        destination: &PullDestination,
        tool: &str,
        input: Value,
    ) -> Result<Value, OrbitError> {
        self.transport
            .call(&destination.selector, tool, input)
            .map_err(owner_protocol_error)
    }

    /// Whether `admission`'s leaf run has no recorded start, read from the
    /// store as it is now. A run that cannot be read counts as started.
    fn leaf_never_started(&self, admission: &LocalPullAdmission) -> bool {
        admission.leaf_run_id.as_deref().is_some_and(|run_id| {
            matches!(
                self.runtime.stored().stores().jobs().get_job_run(run_id),
                Ok(Some(run)) if run.started_at.is_none() && run.pid.is_none()
            )
        })
    }

    /// Send a settlement the owner refused as `stale_claim` or
    /// `mutation_mismatch` once more, naming no run, for a leaf that never
    /// started: its bind was refused, so the claim has no run bound and a
    /// settlement naming this leaf can never be accepted, and if an earlier
    /// unbound send committed with a lost reply its receipt also records no
    /// run so retrying without one replays that receipt cleanly.
    ///
    /// A leaf is launched only after its bind, and the owner takes a
    /// settlement without a run only for a claim with no run bound, so the
    /// second send can end only a claim under which nothing ran; that the leaf
    /// never started is a second lock on it. When the owner refuses this one
    /// too (including a genuine payload mismatch), its first answer stands.
    fn settle_without_run(
        &self,
        destination: &PullDestination,
        mut input: Value,
        refused: OrbitError,
    ) -> Result<Value, OrbitError> {
        if let Some(object) = input.as_object_mut() {
            object.remove("run_id");
        }
        match self.call(destination, "orbit.drain.claim.settle", input) {
            Err(error) if is_owner_refusal(&error) => Err(refused),
            answer => answer,
        }
    }
}

impl PullPeer for RoutedPullPeer<'_> {
    fn prepare(&self, request: &AdmissionRequest) -> Result<bool, OrbitError> {
        prepare_pull_capacity(self.runtime, request)
    }

    fn capacity(&self, admission: &LocalPullAdmission) -> Result<bool, OrbitError> {
        reconcile_pull_capacity(self.runtime, admission)
    }

    fn discard(&self, request: &AdmissionRequest) -> Result<(), OrbitError> {
        release_pull_capacity(self.runtime.stored(), request)
    }

    fn request(
        &self,
        destination: &PullDestination,
        request: &AdmissionRequest,
    ) -> Result<AdmissionReceipt, OrbitError> {
        let response = self.call(destination, "orbit.task.pull", encode(request)?)?;
        let receipt = response
            .get("receipt")
            .cloned()
            .ok_or_else(|| OrbitError::Store("owner pull response carries no receipt".into()))?;
        decode(receipt, "pull")
    }

    fn bind(&self, admission: &LocalPullAdmission) -> Result<(), OrbitError> {
        let claim = admitted_claim(admission)?;
        let run_id = admission
            .leaf_run_id
            .clone()
            .ok_or_else(|| refused("binding requires a created leaf run"))?;
        self.call(
            &admission.destination,
            "orbit.drain.claim.bind",
            json!({
                "claim_id": claim.claim_id,
                "run_id": run_id,
                "ship": encode(&admission.request.ship)?,
            }),
        )?;
        Ok(())
    }

    fn settle(
        &self,
        admission: &LocalPullAdmission,
    ) -> Result<Option<orbit_store::contract::ExecutionClaimPhase>, OrbitError> {
        let claim = admitted_claim(admission)?;
        let settlement = admission
            .settlement
            .as_ref()
            .ok_or_else(|| refused("settlement was not persisted before the owner call"))?;
        if !matches!(
            settlement,
            ClaimMutation::Fail(_) | ClaimMutation::Release(_) | ClaimMutation::AcceptHandoff(_)
        ) {
            return Err(refused(
                "only a typed handoff, a failure or a release settles a claimed leaf",
            ));
        }
        let mut input = json!({
            "claim_id": claim.claim_id,
            "run_id": admission.leaf_run_id,
            "settlement": encode(settlement)?,
        });
        // The leaf's crew and model ride beside the settlement, since a typed
        // handoff carries no evidence to hold them, and so do the branch and
        // worktree path its `worktree` step recorded, which the owner shows
        // for inspecting the run here, and the effort its main implementing
        // invocation ran at, which the owner's scorecards count the attempt
        // under (`provider_default` for the provider's default, omitted when
        // unknown). An
        // owner that predates the fields warns and ignores them. Attribution
        // only: an unreadable leaf run sends none rather than failing the
        // delivery.
        let leaf = admission
            .leaf_run_id
            .as_deref()
            .and_then(|run_id| {
                self.runtime
                    .stored()
                    .stores()
                    .jobs()
                    .get_job_run(run_id)
                    .ok()
            })
            .flatten();
        if let (Some(leaf), Some(object)) = (leaf, input.as_object_mut()) {
            let attribution = leaf_attribution(&leaf);
            let worktree = recorded_run_worktree(self.runtime.stored(), &leaf.run_id);
            if let Some(effort) = leaf_reported_effort(self.runtime.stored(), &leaf) {
                object.insert(
                    "reasoning_effort".into(),
                    Value::String(effort.unwrap_or_else(|| {
                        orbit_store::contract::PROVIDER_DEFAULT_REPORTED_EFFORT.to_string()
                    })),
                );
            }
            let invocations = leaf_reported_invocations(self.runtime.stored(), &leaf.run_id);
            if !invocations.is_empty() {
                object.insert("invocations".into(), encode(&invocations)?);
            }
            for (key, value) in [
                ("crew", attribution.crew),
                ("crew_model", attribution.crew_model),
                ("branch", worktree.branch),
                ("worktree_path", worktree.worktree_path),
            ] {
                if let Some(value) = value {
                    object.insert(key.into(), Value::String(value));
                }
            }
        }
        let response = match self.call(
            &admission.destination,
            "orbit.drain.claim.settle",
            input.clone(),
        ) {
            Ok(response) => response,
            Err(error)
                if matches!(
                    settlement,
                    ClaimMutation::Fail(_) | ClaimMutation::Release(_)
                ) && (is_stale_claim(&error) || is_mutation_mismatch(&error))
                    && self.leaf_never_started(admission) =>
            {
                self.settle_without_run(&admission.destination, input, error)?
            }
            Err(error)
                if is_unknown_unmet_criteria_field(&error)
                    && matches!(settlement, ClaimMutation::AcceptHandoff(_)) =>
            {
                let ClaimMutation::AcceptHandoff(handoff) = settlement else {
                    unreachable!("checked by match guard");
                };
                if handoff.unmet_criteria.as_deref() == Some(&[][..]) {
                    let mut legacy = handoff.clone();
                    legacy.unmet_criteria = None;
                    input["settlement"] = encode(&ClaimMutation::AcceptHandoff(legacy))?;
                    self.call(&admission.destination, "orbit.drain.claim.settle", input)?
                } else if handoff
                    .unmet_criteria
                    .as_ref()
                    .is_some_and(|criteria| !criteria.is_empty())
                {
                    return Err(OrbitError::ProtocolSkew(format!(
                        "owner settlement contract predates `unmet_criteria` and cannot accept a \
                         handoff reporting unmet criteria ({error}); deploy matching builds on \
                         both hosts and retry, or recover the claim on the owner"
                    )));
                } else {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        };
        response
            .get("phase")
            .filter(|value| !value.is_null())
            .map(|value| decode(value.clone(), "settlement phase"))
            .transpose()
    }

    fn lookup(
        &self,
        destination: &PullDestination,
        request_id: &str,
    ) -> Result<AdmissionLookup, OrbitError> {
        let response = self.call(
            destination,
            "orbit.drain.receipt.lookup",
            json!({ "request_id": request_id }),
        )?;
        match response.get("outcome").and_then(Value::as_str) {
            Some("found") => {
                let receipt = response.get("receipt").cloned().ok_or_else(|| {
                    OrbitError::Store("owner lookup found a receipt but returned none".into())
                })?;
                let current_claim = match response.get("current_claim") {
                    None | Some(Value::Null) => None,
                    Some(claim) => Some(Box::new(decode(claim.clone(), "lookup")?)),
                };
                Ok(AdmissionLookup::Found {
                    receipt: Box::new(decode(receipt, "lookup")?),
                    current_claim,
                })
            }
            Some("expired") => Ok(AdmissionLookup::Expired),
            Some("not_found") => Ok(AdmissionLookup::NotFound),
            other => Err(OrbitError::Store(format!(
                "owner receipt lookup answered an unknown outcome {other:?}"
            ))),
        }
    }
}

/// Launches the one leaf run a claim is bound to, as that claim's worker.
///
/// The launcher does not create, choose or re-target a run: the admission
/// transaction already created exactly one, and [`bound_runtime`] refuses
/// anything else. What it adds is the trusted binding — recorded against the
/// child's PID by the existing supervisor, which also sets
/// `ORBIT_WORKER_CONTEXT_REQUIRED` so a child that cannot resolve it refuses
/// to run rather than falling back to an unauthenticated local identity.
///
/// [`bound_runtime`]: LeafPullLauncher::bound_runtime
struct LeafPullLauncher<'a> {
    runtime: &'a Run,
}

impl LeafPullLauncher<'_> {
    /// This runtime, bound to the admission's claim and leaf run.
    fn bound_runtime(&self, admission: &LocalPullAdmission) -> Result<Run, OrbitError> {
        let claim = admission
            .receipt
            .as_ref()
            .and_then(|receipt| receipt.claim.clone())
            .ok_or_else(|| refused("launching requires an admitted claim"))?;
        validate_experiment_capture(
            admission
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.experiments.as_ref()),
            &claim.task_id,
        )?;
        let bound_run_id = admission
            .leaf_run_id
            .clone()
            .ok_or_else(|| refused("launching requires a bound leaf run"))?;
        let invocation = WorkerInvocation {
            owner_machine_id: admission.destination.owner_machine_id.clone(),
            owner_workspace_id: admission.destination.owner_workspace_id.clone(),
            owner_destination: admission.destination.selector.clone(),
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            execution: claim.executed_on.clone(),
            bound_run_id,
        };
        let coordinator = self.coordinator(&admission.destination)?;
        self.runtime
            .clone()
            .with_worker_invocation(invocation, coordinator)
    }

    /// Where the bound worker's coordination goes: this process when it is
    /// the owner, otherwise the composition-supplied route to the remote
    /// owner. A follower without that route refuses rather than coordinating
    /// against its own replica store.
    fn coordinator(
        &self,
        destination: &PullDestination,
    ) -> Result<Arc<dyn orbit_tools::OwnerCoordinator>, OrbitError> {
        if self.runtime.stored().automation_machine_identity()
            == Some(destination.owner_machine_id.as_str())
        {
            return Ok(Arc::new(LocalOwnerCoordinator {
                runtime: self.runtime.without_worker_routing(),
            }));
        }
        self.runtime
            .drain_owner_transport()
            .map(|transport| transport.worker_coordinator())
            .ok_or_else(|| {
                refused(format!(
                    "owner '{}' is another machine and this runtime has no route to it",
                    destination.owner_machine_id
                ))
            })
    }
}

impl PullLauncher for LeafPullLauncher<'_> {
    fn base_no_longer_red(&self, hold: &orbit_types::workflow::BaselineRedHold) -> Option<String> {
        recorded_base_no_longer_red(self.runtime, &self.runtime.base().paths().repo_root, hold)
    }

    fn launch(&self, admission: &LocalPullAdmission) -> Result<(), WorkerLaunchError> {
        let bound = self.bound_runtime(admission)?;
        let run_id = bound
            .base()
            .role()
            .claimed_run()
            .map(str::to_owned)
            .ok_or_else(|| refused("bound runtime lost its worker invocation"))?;
        spawn_claimed_leaf_worker(&bound, &run_id)
    }

    /// Cancel a released admission's queued leaf through the ordinary run
    /// cancellation, so it is audited like any other [ORB-13663]. A leaf that
    /// has left `pending` is refused: it may be running, and only a forced
    /// cancel stops a running leaf.
    fn cancel_queued(&self, admission: &LocalPullAdmission) -> Result<(), OrbitError> {
        let run_id = admission
            .leaf_run_id
            .as_deref()
            .ok_or_else(|| refused("cancelling a queued leaf requires a created leaf run"))?;
        let state = self
            .runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(run_id)?
            .map(|run| run.state);
        match state {
            Some(JobRunState::Pending) => {}
            Some(state) if state.is_terminal() => return Ok(()),
            Some(state) => {
                return Err(OrbitError::JobValidation(format!(
                    "leaf {run_id} is {state}, not queued; it is left to finish"
                )));
            }
            None => return Ok(()),
        }
        cancel_job_run_with_reason(
            self.runtime,
            run_id,
            "pull_drain",
            "pull_drain_release",
            Some("its follower drain released the claim before launching it"),
        )?;
        Ok(())
    }
}

/// Owner transport for a drain whose owner is this process.
///
/// The bound parent clone needs a coordinator to exist; in owner-local mode
/// the owner is reachable without a network hop, so routed coordination calls
/// execute against this same workspace under the worker's own capability.
struct LocalOwnerCoordinator {
    runtime: Run,
}

impl orbit_tools::OwnerCoordinator for LocalOwnerCoordinator {
    fn call(
        &self,
        name: &str,
        mut input: serde_json::Value,
        mut session: orbit_types::tool::ToolSessionContext,
    ) -> Result<serde_json::Value, OrbitError> {
        let binding = session
            .worker_invocation
            .clone()
            .ok_or_else(|| refused("owner coordination requires a worker binding"))?;
        // The routed call carries the host-qualified selector; this owner
        // addresses its own workspace by id, exactly as the remote transport's
        // local branch does.
        if let Some(object) = input.as_object_mut() {
            object.insert(
                "workspace".into(),
                serde_json::Value::String(binding.owner_workspace_id.clone()),
            );
        }
        session.workspace = Some(binding.owner_workspace_id.clone());
        execute_owner_coordination(&self.runtime, name, input, session)
    }
}

fn refused(message: impl Into<String>) -> OrbitError {
    OrbitError::PolicyDenied(message.into())
}

/// The claim an admission record is acting on.
fn admitted_claim(admission: &LocalPullAdmission) -> Result<ExecutionClaim, OrbitError> {
    admission
        .receipt
        .as_ref()
        .and_then(|receipt| receipt.claim.clone())
        .ok_or_else(|| refused("this admission holds no claim to act on"))
}

/// Whether the owner refused because the claim acted under is not its current
/// one as named: here, or as a remote owner's answer carries the kind.
fn is_stale_claim(error: &OrbitError) -> bool {
    match error {
        OrbitError::RemoteTool { payload, .. } => {
            payload.get("claim_refusal") == Some(&json!(ClaimRefusalKind::StaleClaim))
        }
        other => other.claim_refusal() == Some(ClaimRefusalKind::StaleClaim),
    }
}

/// Whether the owner refused to replay a recorded settlement because the
/// input differed from the stored receipt: here, or as a remote owner's
/// invalid-input refusal carries the message. A remote refusal is read from
/// its payload: the route names the owner's machine in the display message.
fn is_mutation_mismatch(error: &OrbitError) -> bool {
    match error {
        OrbitError::InvalidInput(message) => message == "mutation_mismatch",
        OrbitError::RemoteTool {
            code: RemoteToolCode::InvalidInput,
            payload,
            ..
        } => payload.get("message") == Some(&json!("invalid input: mutation_mismatch")),
        _ => false,
    }
}

fn is_unknown_unmet_criteria_field(error: &OrbitError) -> bool {
    let message = match error {
        OrbitError::InvalidInput(message) => message.as_str(),
        OrbitError::RemoteTool {
            code: RemoteToolCode::InvalidInput,
            message,
            ..
        } => message.as_str(),
        _ => return false,
    };
    message.contains("unknown field `unmet_criteria`")
}

fn decode<T: serde::de::DeserializeOwned>(value: Value, what: &str) -> Result<T, OrbitError> {
    serde_json::from_value(value)
        .map_err(|error| OrbitError::Store(format!("owner {what} response: {error}")))
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Value, OrbitError> {
    serde_json::to_value(value).map_err(|error| OrbitError::Store(error.to_string()))
}
