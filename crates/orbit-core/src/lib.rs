//! Directional apps, units, adapters, bootstrap, and composition over the
//! `orbit-runtime` kernel.
//!
//! This crate composes runtime layers on demand and owns the
//! use cases. Composition loads resolved config and joins bootstrap, apps,
//! adapters, and the runtime kernel.
//!
//! # Public face
//! The crate exports three things: [`app`], one module per subject; [`Core`],
//! the opaque handle composition returns for one opened workspace; and
//! [`Error`]. A surface builds an app's `Command`, passes it with its `Core`
//! to that app's `exec`, which runs through the chokepoint that authorizes and
//! audits it, and renders the `Outcome`. A type or function a surface or
//! `orbit-cmd` names is re-exported from the app that owns its subject.
//!
//! Shared use cases live in `unit`, one-shot data migrations in `migrate`,
//! protocol translation in `adapter`, and the four runtime layers in the
//! `orbit-runtime` crate, re-exported internally by `runtime`. A
//! mechanism that needs a use case's answer takes it as an argument, and a
//! flow that needs both lives here. These modules are crate-private in a
//! shipped build.
//!
//! # Dependency direction
//! orbit-common, orbit-store, orbit-policy, orbit-tools, orbit-search, orbit-engine
//! → orbit-runtime → `orbit-core` → orbit-cmd / orbit-web / orbit-cli

#![deny(clippy::print_stderr, clippy::print_stdout)]
// Legacy runtime command surfaces still need a focused documentation pass.
#![allow(missing_docs)]
// Unit tests use unwrap/expect for fixture setup; production call sites remain linted.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(
    not(any(test, feature = "test-support")),
    deny(clippy::disallowed_methods)
)]

// A bare `cargo test` from a managed-run shell must match one from a clean shell.
#[cfg(test)]
orbit_common::isolate_test_process!();

// `adapter`, `bootstrap`, `composition`, `migrate`, `runtime` and `unit` are
// crate-private in a shipped build and public under the dev-only
// `test-support` feature, so integration fixtures can seed and inspect them.
// A shipped build has no such consumer, so an item only a fixture reaches is
// unused there; a `test-support` build still reports a dead crate-private
// item.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod adapter;
#[cfg(not(feature = "test-support"))]
#[allow(dead_code, unused_imports)]
pub(crate) mod adapter;
pub mod app;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod bootstrap;
#[cfg(not(feature = "test-support"))]
#[allow(dead_code, unused_imports)]
pub(crate) mod bootstrap;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod composition;
#[cfg(not(feature = "test-support"))]
#[allow(dead_code, unused_imports)]
pub(crate) mod composition;
mod fan_out;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod migrate;
#[cfg(not(feature = "test-support"))]
#[allow(dead_code, unused_imports)]
pub(crate) mod migrate;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod runtime;
#[cfg(not(feature = "test-support"))]
#[allow(dead_code, unused_imports)]
pub(crate) mod runtime;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod unit;
#[cfg(not(feature = "test-support"))]
pub(crate) mod unit;

/// Hooks for tests in crates that depend on `orbit-core`, behind the
/// `test-support` feature. Enable it only from `[dev-dependencies]`.
#[cfg(feature = "test-support")]
pub mod test_support {
    thread_local! {
        static MERGE_CLOSE_PREFLIGHT: MergeCloseHook = const { std::cell::RefCell::new(None) };
    }

    /// Review ledger operations for delivery fixtures that drive a reviewer directly.
    pub mod review_ledger {
        pub use crate::app::review::ledger::{
            import_claimed_ledger, open_reconciliation, record_certificate, record_invocation,
            release, reserve, review_reset, settle, update_reconciliation,
        };
    }

    /// Checkpoint operations for CLI lifecycle fixtures.
    pub mod automation_checkpoint {
        pub use orbit_automation::checkpoint::{commit_state, initialize, stall};
    }

    /// Stands between a run's caller and its broker: every request reaches the
    /// broker, and the broker's whole answer is read, so the host has finished
    /// with it; the answers a fixture picks are then dropped instead of passed
    /// back, as an answer lost in transit after the host acted.
    #[cfg(unix)]
    pub mod broker_relay {
        use serde_json::Value;
        use std::io::{Read, Write};
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::path::Path;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        /// Relays from a listening socket to a broker until dropped.
        pub struct AnswerDroppingRelay {
            stop: Arc<AtomicBool>,
        }

        impl AnswerDroppingRelay {
            /// Listen at `listen` and relay to the broker at `broker`, dropping the
            /// answer to each request `drop_answer` picks.
            pub fn start(listen: &Path, broker: &Path, drop_answer: fn(&Value) -> bool) -> Self {
                let listener = UnixListener::bind(listen)
                    .unwrap_or_else(|error| panic!("bind relay at {}: {error}", listen.display()));
                listener
                    .set_nonblocking(true)
                    .unwrap_or_else(|error| panic!("relay listener: {error}"));
                let broker = broker.to_path_buf();
                let stop = Arc::new(AtomicBool::new(false));
                let stopped = Arc::clone(&stop);
                std::thread::spawn(move || {
                    while !stopped.load(Ordering::Relaxed) {
                        let Ok((mut caller, _)) = listener.accept() else {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        };
                        if caller.set_nonblocking(false).is_err() {
                            continue;
                        }
                        let Some(request) = read_frame(&mut caller) else {
                            continue;
                        };
                        let dropped = serde_json::from_slice::<Value>(&request)
                            .is_ok_and(|request| drop_answer(&request));
                        let Ok(mut host) = UnixStream::connect(&broker) else {
                            continue;
                        };
                        write_frame(&mut host, &request);
                        if let Some(answer) = read_frame(&mut host)
                            && !dropped
                        {
                            write_frame(&mut caller, &answer);
                        }
                    }
                });
                Self { stop }
            }

            /// An ordinary call: a request that names no `kind`.
            pub fn call(request: &Value) -> bool {
                request.get("kind").is_none()
            }

            /// An invocation report.
            pub fn report(request: &Value) -> bool {
                request["kind"] == "invocation_report"
            }
        }

        impl Drop for AnswerDroppingRelay {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Relaxed);
            }
        }

        fn read_frame(stream: &mut UnixStream) -> Option<Vec<u8>> {
            let mut header = [0u8; 4];
            stream.read_exact(&mut header).ok()?;
            let mut body = vec![0u8; usize::try_from(u32::from_be_bytes(header)).ok()?];
            stream.read_exact(&mut body).ok()?;
            Some(body)
        }

        fn write_frame(stream: &mut UnixStream, body: &[u8]) {
            let Ok(length) = u32::try_from(body.len()) else {
                return;
            };
            let _ = stream
                .write_all(&length.to_be_bytes())
                .and_then(|()| stream.write_all(body));
        }
    }

    #[cfg(unix)]
    use crate::adapter::command::RunDispatch;
    use crate::app::routine::{
        RoutineMachineIdentity, RoutineWorkspaceProvider, SweepOptions, SweepOutcome,
    };
    use crate::app::routine::{SweepContext, run_sweep_pass};
    use crate::app::run;
    use crate::app::task;
    use crate::app::task::ci_sweep_resolution::{CiSweepResolution, refuse_resolved_repair};
    use crate::app::task::pilot::feasibility_rules_digest;
    /// Fail this thread's next managed auto-task manifest digest write.
    use crate::migrate::tool_name::plugin_manifest_publish_hook as publish_hook;
    use crate::runtime::host_signal::FixedHostSignals;
    #[cfg(unix)]
    use crate::runtime::plugin::broker::PluginBroker;

    /// Adapter implementing `orbit-engine`'s host traits over a borrowed
    /// [`FixtureRuntime`], for fixtures that drive engine entry points or host
    /// traits directly.
    pub use crate::adapter::engine_host::EngineHost;
    pub use crate::app::auto_task::completion_test_support::with_completion_adapter_run;
    /// Freeze source budget time in an isolated test process and its CLI children.
    pub use crate::app::automation::source::SOURCE_ELAPSED_ENV;
    pub use crate::app::automation::source::test_support::with_delivery_source_clock;
    pub use crate::app::automation::with_reset_probe_hook;
    pub use crate::app::notice::{with_notice_close_snapshot_hook, with_notice_post_time};
    pub use crate::app::resident::{
        with_resident_action_close_failure, with_resident_cycle_admission_checkpoint,
    };
    pub use crate::app::review::fulfilment_test_support::with_review_evidence_completion;
    /// Replaced with the run id in every argv entry of a substitute worker.
    pub use crate::app::run::RUN_ID_PLACEHOLDER;
    /// Rebuild an auto-drain receipt for an already-admitted run, for
    /// deterministic regression tests of post-admission catalog failures
    /// [ORB-31111].
    pub use crate::app::run::auto_drain_submission_receipt;
    /// Substitute the detached pipeline worker program for this whole test
    /// process. Any test that submits a pipeline run (ship, resume, auto, job)
    /// must install one: a test harness has no production entry-point marker,
    /// so an unsubstituted submission fails.
    pub use crate::app::run::install_substitute_pipeline_worker;
    #[cfg(target_os = "linux")]
    pub use crate::app::run::install_worker_scope_hook;
    /// Run drain merge-quota recovery passes on this thread at a fixed time.
    pub use crate::app::run::with_merge_quota_recovery_time;
    #[cfg(unix)]
    pub use crate::app::run::with_pipeline_worker_log_open_hook;
    /// Stop a worker's startup observer around reaping and exit recording.
    pub use crate::app::run::{WorkerReapPhase, install_worker_reap_hook};
    pub use crate::app::run::{pipeline_worker_observer_completed, pipeline_workers_spawned};
    pub use crate::app::run::{with_before_quota_resume_hook, with_run_root_cause_write_hook};
    pub use crate::app::task::install_candidate_selection_checkpoint;
    pub use crate::app::task::with_artifact_put_after_write_hook;
    pub use crate::app::task::{
        with_decision_answer_checkpoint, with_decision_channel_store_write_hook,
        with_decision_dkim_resolver, with_decision_raise_checkpoint,
        with_handoff_landing_lock_probe, with_handoff_landing_merge_checkpoint,
    };
    /// Fail this thread's next plugin-manifest digest record as a store error.
    pub use crate::migrate::tool_name::plugin_manifest_publish_hook::fail_next_plugin_digest_upsert;
    pub use crate::migrate::tool_name::plugin_manifest_publish_hook::{
        fail_next_auto_task_manifest_restore, fail_next_auto_task_manifest_write,
        with_auto_task_publish_hook,
    };
    pub use crate::runtime::{
        with_host_load_sampling_wait, with_owner_read_retry_wait, with_pipeline_poll_wait,
    };
    /// The forecast step a submitted `backlog_forecast_pipeline` run executes,
    /// at a given time, for a fixture that stands in for that run's worker.
    pub use crate::unit::backlog_forecast::record_backlog_forecast_step_at;
    /// Replace the backlog forecast's wall-time budget for a scenario with
    /// arrivals, in milliseconds, or its generated-node bound, in an isolated
    /// test's server child.
    pub use crate::unit::backlog_forecast::{
        COMPUTE_BUDGET_ENV as BACKLOG_FORECAST_COMPUTE_BUDGET_ENV,
        MAX_GENERATED_ENV as BACKLOG_FORECAST_MAX_GENERATED_ENV,
    };
    pub use crate::unit::crew_pool::{
        with_crew_backfill_checkpoint, with_crew_draw_quantile, with_crew_selection_checkpoint,
        without_auto_effort_exploration,
    };
    pub use crate::unit::distributed::admission_checkpoint::{
        with_claim_settle_checkpoint, with_pull_admission_checkpoint,
    };
    pub use crate::unit::landing::with_landing_retry_reservation_hook;
    pub use crate::unit::managed_asset::{
        with_auto_task_manifest_read_hook, with_routine_retire_read_hook,
    };
    pub use crate::unit::pull_drain::{
        deliver_recorded_pull_settlements, pending_pull_settlements, report_live_claimed_leaves,
        settle_orphaned_pulls,
    };
    pub use crate::unit::workspace_auto::with_post_forecast_checkpoint;
    /// Fail the next drain pass's release of its unadmitted gap-fit reservations.
    pub use crate::unit::workspace_auto::with_reservation_release_failure;
    /// The engine crate, for a fixture that drives an engine mechanism directly.
    pub use orbit_engine as fixture_engine;
    pub use orbit_engine::test_support::with_cli_supervision_clock;
    /// The store crate, for a fixture that seeds or inspects rows directly.
    pub use orbit_store as fixture_store;
    /// The review ledger requests that admit an attempt and record its
    /// reviewer's start and end, as the before-PR gate writes them, for tests
    /// that drive a reviewer without running the whole delivery pipeline.
    pub use orbit_store::V2AuditEventInsertParams;
    pub use orbit_store::contract::{ReviewInvocationRecord, ReviewReserveRequest};
    /// Canonical (artifact-hashing) task-bundle reads on this thread.
    pub use orbit_store::test_support::canonical_bundle_reads;
    /// Full job-run step hydrations (`read_steps` / `read_steps_for_runs`) on
    /// this thread.
    pub use orbit_store::test_support::job_run_full_step_reads;
    /// `JobRun` rows decoded on this thread.
    pub use orbit_store::test_support::job_run_rows_hydrated;
    /// Lightweight task-bundle reads on this thread, listing or by id.
    pub use orbit_store::test_support::lightweight_bundle_reads;
    /// Listing-path task-bundle reads on this thread.
    pub use orbit_store::test_support::listing_bundle_reads;
    /// Retention payload-measuring queries (size sums over a partition or the
    /// host store, page accounting by object) on this thread.
    pub use orbit_store::test_support::retention_payload_scans;
    /// Treat every pending landing repair's owner fallback window as passed
    /// on this thread, for tests of the owner drain taking a repair.
    pub use orbit_store::test_support::with_repair_owner_fallback_elapsed;
    /// Shorten the task-commit lock deadline of the boundary sections entered
    /// on this thread, for tests of what follows a lock timeout.
    pub use orbit_store::test_support::with_task_commit_lock_timeout;
    /// Fail this thread's next rollback after a plugin digest record fails.
    pub use publish_hook::fail_next_plugin_manifest_restore;
    /// Run a competing plugin migration before this thread publishes a manifest.
    pub use publish_hook::with_plugin_manifest_publish_hook;

    /// The workspace handle a fixture seeds and inspects directly, beneath
    /// the `Core` its server is given.
    pub type FixtureRuntime = crate::runtime::Run;

    type MergeCloseHook = std::cell::RefCell<Option<Box<dyn FnOnce()>>>;

    /// Run a single fixture mutation between verified merge preflight and admission.
    pub fn on_merge_close_preflight(action: impl FnOnce() + 'static) {
        MERGE_CLOSE_PREFLIGHT.with(|slot| *slot.borrow_mut() = Some(Box::new(action)));
    }

    pub(crate) fn after_merge_close_preflight() {
        if let Some(action) = MERGE_CLOSE_PREFLIGHT.with(|slot| slot.borrow_mut().take()) {
            action();
        }
    }

    /// Whether a persisted CI sweep provides resolution evidence.
    pub fn has_ci_sweep_resolution(
        runtime: &crate::runtime::Stored,
    ) -> Result<bool, orbit_common::OrbitError> {
        Ok(CiSweepResolution::load(runtime)?.is_some())
    }

    /// Exercise the persisted CI sweep resolution used by admission.
    pub fn ci_sweep_resolution(
        runtime: &crate::runtime::Stored,
        candidate: &orbit_types::task::Task,
    ) -> Result<Option<orbit_types::task::Task>, orbit_common::OrbitError> {
        match CiSweepResolution::load(runtime)? {
            Some(resolution) => resolution.archive_if_green(runtime, candidate, None),
            None => Ok(None),
        }
    }

    /// Exercise the singular ship admission refusal for a CI repair.
    pub fn refuse_resolved_ci_repair(
        runtime: &crate::runtime::Stored,
        id: &str,
    ) -> Result<(), orbit_common::OrbitError> {
        refuse_resolved_repair(runtime, id)
    }

    /// Why a resident may not settle `request`, by the rule its answers and
    /// its delivery recovery both read.
    pub fn resident_triage_refusal(request: &orbit_types::task::DecisionRequest) -> Option<String> {
        task::resident_triage_refusal(request)
    }

    /// Delivery repository identity reads on this thread.
    pub fn delivery_repository_reads() -> u64 {
        run::delivery_repository_reads()
    }

    /// The digest of the shipped pilot feasibility rules that a current
    /// task-pilot receipt seals; a receipt without it is stale.
    pub fn pilot_feasibility_rules_digest() -> &'static str {
        feasibility_rules_digest()
    }

    /// The `Core` a service opens over a fixture's workspace handle. It
    /// shares the handle's stores, so the fixture sees what the server writes.
    pub fn fixture_core(runtime: &FixtureRuntime) -> crate::Core {
        crate::composition::core_for_service(runtime.clone())
    }

    /// The workspace handle beneath `core`, for a fixture's assertions.
    pub fn fixture_runtime(core: &crate::Core) -> FixtureRuntime {
        core.run()
            .unwrap_or_else(|err| panic!("open fixture run: {err}"))
            .clone()
    }

    /// Open a runtime over `global_root` and the workspace `.orbit` directory
    /// `workspace_root`, for a fixture outside `orbit-core`.
    pub fn runtime_from_roots(
        global_root: &std::path::Path,
        workspace_root: &std::path::Path,
    ) -> Result<crate::runtime::Run, crate::OrbitError> {
        crate::composition::from_roots(global_root, workspace_root)
    }

    /// Supply a different caller snapshot while keeping the fixture's runtime state.
    pub fn with_runtime_env(
        runtime: crate::runtime::Run,
        env: orbit_common::Env,
    ) -> crate::runtime::Run {
        runtime.map_host(|host| host.with_test_env(env))
    }

    /// Serve the production broker dispatch in an isolated test whose peer is the test process.
    #[cfg(unix)]
    pub fn start_test_run_broker(
        runtime: &crate::runtime::Run,
        run: orbit_engine::PluginBrokerRun,
    ) -> Result<PluginBroker, orbit_common::OrbitError> {
        let run_id = run.run_id.clone();
        let dispatch = RunDispatch::new(runtime.clone(), run);
        let broker = runtime
            .host()
            .plugin_broker(&run_id, std::sync::Arc::new(dispatch))?;
        broker.bind_own_process()?;
        Ok(broker)
    }

    /// [`start_test_run_broker`] for an agent run of `allowed` tools on
    /// `task_id`, whose sandbox is `worktree`: the record the step runner
    /// builds, for a fixture that cannot name the engine's types.
    #[cfg(unix)]
    pub fn start_test_agent_run_broker(
        runtime: &crate::runtime::Run,
        run_id: &str,
        task_id: &str,
        allowed: &[&str],
        worktree: &std::path::Path,
    ) -> Result<PluginBroker, orbit_common::OrbitError> {
        let mut envelope = orbit_engine::test_support::managed_run_envelope(run_id, Some(task_id));
        envelope.extend(
            [
                ("ORBIT_AGENT_NAME", "codex".to_string()),
                ("ORBIT_TASK_ACTOR_KIND", "agent".to_string()),
                ("ORBIT_ACTIVITY_TOOLS", allowed.join(",")),
            ]
            .map(|(name, value)| (name.to_string(), value)),
        );
        start_test_run_broker(
            runtime,
            orbit_engine::PluginBrokerRun {
                run_id: run_id.into(),
                job_run_id: Some(run_id.into()),
                task_id: Some(task_id.into()),
                activity_name: "agent_implement".into(),
                agent_name: Some("codex".into()),
                model_name: None,
                workspace: None,
                allowed_tools: allowed.iter().map(ToString::to_string).collect(),
                tool_deny_policy: None,
                caller: orbit_tools::plugin::BrokeredCaller {
                    worktree: worktree.to_path_buf(),
                    fs_profile: orbit_types::policy::ResolvedFsProfile {
                        name: "broker-test".into(),
                        read: vec!["/**".into()],
                        modify: vec![format!("{}/**", worktree.display())],
                        skip_rustdoc_env_pages: false,
                    },
                    proc_allowed_programs: Vec::new(),
                    proc_disallowed_programs: None,
                },
                envelope,
            },
        )
    }

    /// The socket `broker` listens on, for a fixture that cannot name the
    /// engine's broker handle.
    #[cfg(unix)]
    pub fn broker_socket(broker: &PluginBroker) -> std::path::PathBuf {
        orbit_engine::PluginBrokerHandle::socket_path(broker).to_path_buf()
    }

    /// A claimed leaf's call to its owner on the host's own channel, the one
    /// the review gate writes its records on. The owner refuses the reserved
    /// review names on every other claimed-worker route, so a test that plays
    /// the gate must cross here and keep the agent's writes on the agent
    /// route.
    pub fn route_worker_host_tool(
        runtime: &crate::runtime::Run,
        name: &str,
        input: serde_json::Value,
    ) -> Result<serde_json::Value, crate::OrbitError> {
        runtime.route_worker_host_tool(name, input)
    }

    /// One clock tick against an explicit global root at `now`, so a test can
    /// make a routine slot or an auto-task interval due. The tick reports no
    /// pending host shutdown, so the host's own schedule never changes its
    /// result; a test that needs a shutdown injects one through `SweepContext`.
    pub fn run_sweep_at(
        global_root: &std::path::Path,
        options: SweepOptions,
        local_machine: RoutineMachineIdentity,
        workspace_provider: &dyn RoutineWorkspaceProvider,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<SweepOutcome, crate::OrbitError> {
        run_sweep_pass(
            crate::composition::store_opener(),
            SweepContext {
                host_signals: std::sync::Arc::new(FixedHostSignals::none()),
                now_utc: now,
                ..SweepContext::production(
                    &orbit_common::Env::capture(),
                    global_root,
                    workspace_provider,
                )
            },
            options,
            local_machine,
        )
    }
}

use orbit_runtime::paths;

/// The opaque handle a surface holds for one opened workspace.
pub use composition::Core;
/// What an app's `exec` returns when a command fails.
pub use orbit_common::OrbitError as Error;
// Crate-private shorthands the modules below name as `crate::…`.
pub(crate) use app::run::{
    AutoDrainRequest, CatalogReferenceLayer, PipelineInvokeResult, PipelineWaitEntry,
    PipelineWaitStatus, ShipModeResolutionProfile, ShipRunRequest,
};
pub(crate) use app::run::{
    CompletionPolicy, DrainEntryPoint, ShipMode, find_workflow, resolved_ship_mode,
};
pub(crate) use app::run::{
    DrainAdmissionsStopRequest, DrainWindowExtensionRequest, DrainWorkerLimitRequest,
};
pub(crate) use orbit_common::security::redaction::redact_sensitive_env_text;
pub(crate) use orbit_common::{NotFoundKind, OrbitError};
pub(crate) use orbit_runtime::context::ActorIdentity;
pub(crate) use orbit_store::V2AuditEventFilter;
pub(crate) use orbit_store::skill_store as skill_catalog;
pub(crate) use orbit_types::task::{DEFAULT_TASK_LIST_LIMIT, Task, TaskStatus};
pub(crate) use orbit_types::workflow::{JobRun, JobRunState, JobRunStep};
pub(crate) use runtime::engine::ResolvedCrewProjection;
pub(crate) use unit::workspace_auto::{IDLE_WITH_WORK_DAYS, IdleWithWork};

#[cfg(test)]
#[path = "../tests/support/admission.rs"]
mod admission_test_support;
#[cfg(test)]
#[path = "../tests/support/git.rs"]
mod git_test_support;
#[cfg(test)]
#[path = "../tests/support/task_params.rs"]
mod task_params_test_support;
