//! The resident cycle: the `resident_due` trigger fires a mandate only when
//! something it watches changed (or its heartbeat elapsed) and its cadence
//! floor allows, never while a cycle is live; core scopes a cycle's tool
//! calls to its grant; an open maintenance notice makes the cycle
//! observe-only and its closing wakes the mandate; a killed cycle leaves a
//! synthesized `incomplete` checkpoint and its recovery never repeats an
//! action the dead cycle completed.

mod accept_shortfall;
mod answer_triage;
mod archive_superseded;
mod assignment_lifecycle;
mod attention_read;
mod auto_task_right;
mod checkpoint_history;
mod claim_recovery;
mod config_right;
#[cfg(unix)]
mod consensus_dispute;
#[cfg(unix)]
mod consensus_dispute_expiry;
mod consensus_hold;
#[cfg(unix)]
mod consensus_reader;
mod control_admission;
mod cycle_tools;
mod deadline_expiry;
mod decision_floor;
mod drain_status_read;
mod friction_update;
mod landing;
#[cfg(unix)]
mod launch;
mod open_cap;
mod promote_held;
mod recover;
mod refresh;
mod shift_handoff;
mod standing_warn;
mod wake_scope;
mod warn_recheck;
mod would_wake;

use chrono::{DateTime, Duration, Utc};
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::automation::evaluate_routine;
use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::HostEnvironment as _;
use orbit_store::contract::KeyedJobRunAdmission;
use orbit_tools::{ActivityBinding, ToolContext};
use orbit_types::task::{TaskArtifact, TaskHistoryEntry, TaskStatus};
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use orbit_types::workflow::{
    JobRunState, RESIDENT_ACTION_EVENT, ResidentActionPhase, ResidentActionRow, ResidentComment,
    RoutineDefinition,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

const CONFIG: &str = "[workflow]\ndefault_crew = \"sol\"\n\n\
     [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [crews.other]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [crews.gem]\nprovider = \"gemini\"\nmodel = \"test\"\n\n\
     [crews.dk]\nkind = \"human\"\ndescription = \"Daniel's own work\"\n";

const TOOL_ENV: [&str; 9] = [
    "ORBIT_PLUGIN_BROKER",
    "ORBIT_MANAGED_RUN_CONTEXT",
    "ORBIT_RUN_ID",
    "ORBIT_TASK_ID",
    "ORBIT_ACTIVE_TASK_ID",
    "ORBIT_AGENT_NAME",
    "ORBIT_AGENT_MODEL",
    "ORBIT_ACTIVITY_ID",
    "ORBIT_STEP_INDEX",
];

struct Fixture {
    /// Holds the process environment's lock for the whole test with no
    /// managed-run envelope, so a parallel test's envelope never leaks in.
    env: std::cell::RefCell<Option<orbit_common::test_env::ScopedEnv>>,
    _root: TempDir,
    global: PathBuf,
    repo: PathBuf,
    runtime: OrbitRuntime,
    jobs: Arc<JobRuns>,
    /// The cycle run `as_cycle_agent` is serving, whose notice writes carry
    /// its activity binding.
    cycle_run: std::cell::RefCell<Option<String>>,
}

fn fixture() -> Fixture {
    fixture_at("repo")
}

/// A fixture whose workspace root directory is named `repo_dir`.
fn fixture_at(repo_dir: &str) -> Fixture {
    crate::scenarios::require_isolated_mutable_fixture("resident_cycle::fixture");
    let env = std::cell::RefCell::new(Some(orbit_common::test_env::unset(TOOL_ENV)));
    // The default macOS temp path leaves too little room for the broker socket.
    let temp_root = if cfg!(target_os = "macos") {
        PathBuf::from("/tmp")
    } else {
        orbit_common::test_env::bulk_write_temp_dir()
    };
    let root = TempDir::new_in(temp_root).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join(repo_dir);
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    std::fs::write(repo.join(".orbit/config.toml"), CONFIG).unwrap();
    let git = |args: &[&str]| {
        let status = crate::git_test_support::command()
            .args([
                "-c",
                "user.name=Orbit Test",
                "-c",
                "user.email=orbit-test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "seed"]);
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.sqlite_store().unwrap(),
        runtime.workspace_id().unwrap(),
    );
    Fixture {
        env,
        _root: root,
        global,
        repo,
        runtime,
        jobs,
        cycle_run: Default::default(),
    }
}

/// Preserve the existing per-test child process, authority clearing and deadline.
macro_rules! isolated_fixture {
    ($name:ident) => {{
        if !super::dispatch_admission::isolated(concat!("resident_cycle::", stringify!($name))) {
            return;
        }
        fixture()
    }};
    ($name:ident, $repo_dir:expr) => {{
        if !super::dispatch_admission::isolated(concat!("resident_cycle::", stringify!($name))) {
            return;
        }
        fixture_at($repo_dir)
    }};
}

fn session(capability: McpCapability) -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [capability].into(),
        ..Default::default()
    }
}

pub(super) fn call(
    runtime: &OrbitRuntime,
    tool: &str,
    input: Value,
    capability: McpCapability,
) -> Result<Value, String> {
    // MCP names a family action through its family.
    let (tool, input) = orbit_types::tool::tool_family_call(tool, input);
    let env = orbit_common::Env::capture();
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
        &orbit_core::test_support::with_runtime_env(runtime.clone(), env.clone()),
        &env,
        orbit_core::adapter::command::ToolCommandCall {
            name: &tool,
            input,
            agent_override: None,
            model_override: None,
            entry_point: ToolEntryPoint::Mcp,
            session_context: session(capability),
        },
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

/// The local `orbit tool run` route a resident shell uses: no session
/// capabilities, so authority is the process envelope, and the family name
/// is what the caller sends.
pub(super) fn call_cli(runtime: &OrbitRuntime, tool: &str, input: Value) -> Result<Value, String> {
    let (tool, input) = orbit_types::tool::tool_family_call(tool, input);
    let env = orbit_common::Env::capture();
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
        &orbit_core::test_support::with_runtime_env(runtime.clone(), env.clone()),
        &env,
        orbit_core::adapter::command::ToolCommandCall {
            name: &tool,
            input,
            agent_override: None,
            model_override: None,
            entry_point: ToolEntryPoint::Cli,
            session_context: ToolSessionContext {
                transport: Some(McpTransport::Local),
                ..Default::default()
            },
        },
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

#[cfg(unix)]
pub(super) fn resident_test_broker(
    runtime: &OrbitRuntime,
    mandate: &str,
    run_id: &str,
) -> orbit_core::runtime::plugin::broker::PluginBroker {
    resident_broker_under(runtime, mandate, run_id, None)
}

impl Fixture {
    /// Run `body` as `run_id`'s cycle agent in process, without a broker. Its
    /// notice writes carry the run's activity binding, as the dispatching host
    /// supplies it.
    fn as_cycle_agent<T>(&self, run_id: &str, body: impl FnOnce() -> T) -> T {
        let outer = self.cycle_run.replace(Some(run_id.to_string()));
        let result = self.with_cycle_environment(run_id, None, body);
        self.cycle_run.replace(outer);
        result
    }

    /// `ORBIT_RUN_ID` and an agent name, without the managed-run marker.
    /// Audit can still name the run; the resident binding cannot.
    fn as_run_id_without_marker<T>(&self, run_id: &str, body: impl FnOnce() -> T) -> T {
        self.env.borrow_mut().take();
        let managed = orbit_common::test_env::scoped(TOOL_ENV.into_iter().map(|name| match name {
            "ORBIT_RUN_ID" => (name, Some(run_id)),
            "ORBIT_AGENT_NAME" => (name, Some("claude")),
            _ => (name, None),
        }));
        let result = body();
        drop(managed);
        *self.env.borrow_mut() = Some(orbit_common::test_env::unset(TOOL_ENV));
        result
    }

    #[cfg(unix)]
    fn as_brokered_cycle<T>(&self, mandate: &str, run_id: &str, body: impl FnOnce() -> T) -> T {
        use orbit_engine::PluginBrokerHandle;
        let broker = self.with_cycle_environment(run_id, None, || {
            let runtime = orbit_core::test_support::with_runtime_env(
                self.runtime.clone(),
                orbit_common::Env::capture(),
            );
            resident_test_broker(&runtime, mandate, run_id)
        });
        self.with_cycle_environment(run_id, Some(broker.socket_path().to_str().unwrap()), body)
    }

    /// [`Self::as_brokered_cycle`] behind the broker policy a dispatch of the
    /// shipped `resident_cycle` activity enforces for `run_id`.
    #[cfg(unix)]
    fn as_brokered_shipped_cycle<T>(
        &self,
        mandate: &str,
        run_id: &str,
        body: impl FnOnce() -> T,
    ) -> T {
        use orbit_engine::PluginBrokerHandle;
        let disallow_list = self
            .shipped_cycle_policy(run_id)
            .disallow_list
            .expect("the shipped cycle runs in deny mode");
        let policy = orbit_types::workflow::ActivityToolDenyPolicy {
            activity: "resident_cycle".into(),
            disallow_list,
        };
        let broker = self.with_cycle_environment(run_id, None, || {
            let runtime = orbit_core::test_support::with_runtime_env(
                self.runtime.clone(),
                orbit_common::Env::capture(),
            );
            resident_broker_under(&runtime, mandate, run_id, Some(policy))
        });
        self.with_cycle_environment(run_id, Some(broker.socket_path().to_str().unwrap()), body)
    }

    /// The tool policy a dispatch of the shipped `resident_cycle` activity
    /// composes for `run_id`.
    fn shipped_cycle_policy(
        &self,
        run_id: &str,
    ) -> orbit_engine::test_support::ComposedActivityToolPolicy {
        let activity = orbit_engine::load_activity_asset(include_str!(
            "../../assets/activities/resident_cycle.yaml"
        ))
        .unwrap();
        let orbit_types::workflow::ActivityV2Spec::AgentLoop(spec) = activity.spec.spec else {
            panic!("the cycle is an agent loop");
        };
        orbit_engine::test_support::composed_activity_tool_policy(
            &orbit_core::test_support::EngineHost::new(&self.runtime),
            &spec,
            run_id,
            "resident_cycle",
            &[],
        )
        .unwrap()
    }

    fn with_cycle_environment<T>(
        &self,
        run_id: &str,
        socket: Option<&str>,
        body: impl FnOnce() -> T,
    ) -> T {
        self.env.borrow_mut().take();
        let managed = orbit_common::test_env::scoped(TOOL_ENV.into_iter().map(|name| match name {
            "ORBIT_MANAGED_RUN_CONTEXT" => (name, Some("1")),
            "ORBIT_RUN_ID" => (name, Some(run_id)),
            "ORBIT_PLUGIN_BROKER" => (name, socket),
            _ => (name, None),
        }));
        let result = body();
        drop(managed);
        *self.env.borrow_mut() = Some(orbit_common::test_env::unset(TOOL_ENV));
        result
    }

    fn automation_runtime(&self) -> OrbitRuntime {
        orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots(&self.global, &self.repo.join(".orbit")).unwrap(),
            Some("fixture-machine".into()),
        )
    }

    fn task(&self, title: &str) -> String {
        self.add_task(TaskAddParams {
            title: title.into(),
            ..Default::default()
        })
    }

    /// A tagged, in-progress assignment watching `watched`, floor 10 minutes.
    fn mandate(&self, watched: &str) -> String {
        self.mandate_for_crew(watched, "sol")
    }

    /// [`Self::mandate`] running `crew`.
    fn mandate_for_crew(&self, watched: &str, crew: &str) -> String {
        let id = self.add_task(TaskAddParams {
            title: format!("[orchestration]: scribe v2 - {crew}"),
            tags: vec!["resident".into()],
            ..Default::default()
        });
        let body = json!({
            "schema": "resident.mandate/v1",
            "goal": "Deliver the remaining scribe v2 slices",
            "exit_criteria": ["Every scribe-v2 task is done or rejected"],
            "workspaces": [self.runtime.workspace_id().unwrap()],
            "watch": {"tasks": [watched], "tags": ["scribe-v2"]},
            "crew": crew,
            "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        });
        self.update_task(
            &id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "resident/mandate.json",
                    body.to_string(),
                )],
                ..Default::default()
            },
        );
        id
    }

    fn grant(&self, mandate: &str, rights: &[&str]) {
        self.operator_call(
            "orbit.resident.grant",
            json!({"task_id": mandate, "add": rights,
                   "workspaces": [self.runtime.workspace_id().unwrap()]}),
        );
    }

    /// A pending `resident_cycle_pipeline` run for `mandate`, as the routine
    /// admits it.
    fn cycle_run(&self, mandate: &str, key: &str) -> String {
        let KeyedJobRunAdmission::Admitted(run) = self
            .jobs
            .insert_automation_job_run(
                "resident_cycle_pipeline",
                json!({"task_ids": [mandate]}),
                key,
            )
            .unwrap()
        else {
            panic!("a fresh run key admits its run");
        };
        run.run_id
    }

    /// Finish `run_id` with a conclusively stopped owner, as the
    /// decision-request fixtures do.
    fn stop_run(&self, run_id: &str, state: JobRunState) {
        let mut owner = crate::git_test_support::command()
            .args(["hash-object", "--stdin"])
            .current_dir(&self.repo)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        self.jobs
            .mark_job_run_running(run_id, Utc::now(), owner.id())
            .unwrap();
        drop(owner.stdin.take());
        assert!(owner.wait().unwrap().success());
        self.jobs
            .finalize_job_run(run_id, state, Utc::now(), None)
            .unwrap();
    }

    fn run_state(&self, run: &str) -> String {
        rusqlite::Connection::open(self.global.join("orbit.db"))
            .unwrap()
            .query_row(
                "SELECT state FROM job_runs WHERE run_id = ?1",
                [run],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn set_run_state(&self, run: &str, state: &str) {
        rusqlite::Connection::open(self.global.join("orbit.db"))
            .unwrap()
            .execute(
                "UPDATE job_runs SET state = ?1 WHERE run_id = ?2",
                [state, run],
            )
            .unwrap();
    }

    fn delete_run(&self, run: &str) {
        rusqlite::Connection::open(self.global.join("orbit.db"))
            .unwrap()
            .execute("DELETE FROM job_runs WHERE run_id = ?1", [run])
            .unwrap();
    }

    fn agent_call(&self, tool: &str, input: Value) -> Result<Value, String> {
        let cycle = self.cycle_run.borrow().clone();
        match cycle {
            Some(run_id) if matches!(tool, "orbit.notice.post" | "orbit.notice.close") => {
                orbit_core::test_support::EngineHost::new(&self.runtime)
                    .run_tool_with_context(
                        tool,
                        input,
                        ToolContext {
                            session_context: session(McpCapability::Agent),
                            activity_binding: Some(ActivityBinding {
                                job_run_id: run_id,
                                task_id: None,
                            }),
                            ..ToolContext::default()
                        },
                    )
                    .map_err(|error| error.to_string())
            }
            _ => call(&self.runtime, tool, input, McpCapability::Agent),
        }
    }

    fn seed_action_row(&self, mandate: &str, row: ResidentActionRow) {
        self.runtime
            .stores()
            .task_history()
            .update_task_history(
                mandate,
                orbit_store::contract::TaskHistoryUpdateParams {
                    actor: "system".into(),
                    append_history: vec![TaskHistoryEntry {
                        actor: None,
                        at: Utc::now(),
                        by: "system".into(),
                        event: RESIDENT_ACTION_EVENT.into(),
                        note: Some(serde_json::to_string(&row).unwrap()),
                        from_status: None,
                        to_status: None,
                        operation_id: None,
                        decision: None,
                        surface: None,
                        caller: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    }

    fn latest_action_row(&self, mandate: &str, cycle: &str) -> ResidentActionRow {
        task::get_task_history(self.runtime.stored(), mandate)
            .unwrap()
            .iter()
            .filter(|entry| entry.event == RESIDENT_ACTION_EVENT)
            .filter_map(|entry| {
                serde_json::from_str::<ResidentActionRow>(entry.note.as_deref()?).ok()
            })
            .rfind(|row| row.cycle == cycle)
            .unwrap()
    }

    fn operator_call(&self, tool: &str, input: Value) -> Value {
        call(&self.runtime, tool, input, McpCapability::Operator).unwrap()
    }

    fn add_task(&self, params: TaskAddParams) -> String {
        task::add_task(&self.runtime, params)
            .unwrap()
            .id
            .to_string()
    }

    fn update_task(&self, id: &str, params: TaskUpdateParams) {
        task::update_task_as_human(&self.runtime, id, params, "human:daniel".into()).unwrap();
    }

    #[cfg(unix)]
    fn install_codex(&self, program: &std::path::Path, script: String) {
        use orbit_types::resource::ExecutorResource;

        use std::os::unix::fs::PermissionsExt;

        std::fs::write(program, script).unwrap();
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let resource: ExecutorResource =
            serde_yaml::from_str(include_str!("../../assets/executors/codex.yaml")).unwrap();
        let mut def = resource
            .spec
            .clone()
            .into_executor_def(resource.metadata.name.clone());
        def.command = Some(program.to_string_lossy().into_owned());
        def.sandbox = None;
        self.runtime.upsert_executor_def(&def).unwrap();
    }

    #[cfg(unix)]
    fn dispatch_cycle(&self, run: &str, brief: &Value) -> Result<bool, String> {
        use orbit_engine::{
            V2AuditWriter, V2DispatchInput, dispatch_v2_activity, load_activity_asset,
        };
        let mut activity =
            load_activity_asset(include_str!("../../assets/activities/resident_cycle.yaml"))
                .unwrap();
        if let orbit_types::workflow::activity_job::ActivityV2Spec::AgentLoop(ref mut spec) =
            activity.spec.spec
        {
            spec.provider = orbit_types::workflow::activity_job::Provider::Codex;
            spec.crew_name = Some("sol".into());
        }
        let audit_dir = tempfile::tempdir().unwrap();
        let audit = V2AuditWriter::with_disk_sinks(
            audit_dir.path(),
            orbit_store::Store::open_in_memory().unwrap(),
            "ws_test",
            run,
            "codex:test".to_string(),
            None,
        )
        .unwrap();
        dispatch_v2_activity(V2DispatchInput {
            activity_name: "resident_cycle",
            spec: &activity.spec.spec,
            fs_profile: None,
            input: json!({"brief": brief, "crew": "sol"}),
            audit,
            run_id: run,
            host: Some(&orbit_core::test_support::EngineHost::new(&self.runtime)),
        })
        .map(|outcome| outcome.success)
        .map_err(|error| error.to_string())
    }

    fn watched_mandate(&self, title: &str) -> (String, String) {
        let watched = self.task(title);
        let mandate = self.mandate(&watched);
        (watched, mandate)
    }

    fn begin_cycle(&self, run: &str, at: DateTime<Utc>) -> Value {
        resident::begin_resident_cycle(&self.runtime, run, at).unwrap()
    }

    // Seed historical state in the isolated fixture through the coordinated store.
    fn append_history(&self, id: &str, event: &str, note: String) {
        self.append_history_at(id, event, note, Utc::now());
    }

    fn append_history_at(&self, id: &str, event: &str, note: String, at: DateTime<Utc>) {
        let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
            &orbit_store::maintenance::task_registry::task_registry_path(
                &self.runtime.global_root(),
            ),
        )
        .unwrap();
        let backends = orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
            registry,
            self.runtime.workspace_id().unwrap(),
            self.runtime.sqlite_store().unwrap(),
        )
        .unwrap();
        backends
            .task
            .history
            .update_task_history(
                id,
                orbit_store::contract::TaskHistoryUpdateParams {
                    actor: "system".into(),
                    append_history: vec![orbit_types::task::TaskHistoryEntry {
                        actor: None,
                        at,
                        by: "system".into(),
                        event: event.into(),
                        note: Some(note),
                        from_status: None,
                        to_status: None,
                        operation_id: None,
                        decision: None,
                        surface: None,
                        caller: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    }

    fn expire_cycle(&self, mandate: &str, run: &str, brief: &Value) {
        let live = orbit_types::workflow::ResidentLiveCycle {
            cycle: brief["cycle"].as_str().unwrap().into(),
            run_id: run.into(),
            expires_at: Utc::now() - Duration::hours(1),
        };
        self.append_history(
            mandate,
            "resident_cycle_changed",
            serde_json::to_string(&live).unwrap(),
        );
    }

    fn finish_cycle(&self, run: &str) {
        resident::finish_resident_cycle(&self.runtime, run).unwrap();
        self.stop_run(run, JobRunState::Success);
    }

    /// Common checkpoint fields; overrides keep scenario-specific authority,
    /// timestamps and continuity visible at each call site.
    fn write_checkpoint(&self, brief: &Value, run: &str, overrides: Value) -> Value {
        self.write_checkpoint_as(&self.runtime, Some("codex".into()), brief, run, overrides)
    }

    /// [`Self::write_checkpoint`] through `runtime`, under `agent`'s
    /// attribution; none lets the runtime's own actor label the comment.
    fn write_checkpoint_as(
        &self,
        runtime: &OrbitRuntime,
        agent: Option<String>,
        brief: &Value,
        run: &str,
        overrides: Value,
    ) -> Value {
        let mandate = brief["task_id"].as_str().unwrap();
        let mut checkpoint = json!({
            "kind": "resident.checkpoint", "schema": 1, "mandate": mandate,
            "cycle": brief["cycle"], "run_id": run, "crew": "sol",
            "recovery_of": brief["recovery_of"], "wake": brief["wake"],
            "authority": {"rights": brief["authority"]["rights"],
                          "observe_only": brief["authority"]["observe_only"],
                          "narrowed_by": brief["authority"]["narrowed_by"]},
            "actions": [], "decisions": [], "requests": [],
            "notes": "Nothing to do yet.",
            "next_wake": {"reason": "heartbeat", "not_before": Utc::now() + Duration::hours(2)},
            "continuity": "rebuilt", "outcome": "idle", "probe": false
        });
        checkpoint
            .as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        resident::append_resident_checkpoint(runtime, mandate, checkpoint, agent, None).unwrap()
    }

    fn checkpoint(&self, brief: &Value, run: &str) {
        self.checkpoint_with_outcome(brief, run, "idle");
    }

    fn checkpoint_with_outcome(&self, brief: &Value, run: &str, outcome: &str) {
        self.write_checkpoint(brief, run, json!({"outcome": outcome}));
    }

    /// Dispatch the shipped activity to a substitute provider that interprets
    /// its checkpoint example. Relay the provider's call through the public
    /// tool boundary; never add fields to the record on the provider's behalf.
    #[cfg(unix)]
    fn checkpoint_as_instructed(&self, brief: &Value, run: &str) -> Value {
        let provider_dir = tempfile::tempdir_in(self._root.path()).unwrap();
        let request_path = provider_dir.path().join("checkpoint-call.json");
        let script = format!(
            r#"#!/usr/bin/env python3
import datetime, json, pathlib, re, sys
envelope = json.loads(sys.stdin.read().strip().splitlines()[-1])
brief = envelope["input"]["brief"]
# Interpret the dispatched example's placeholder syntax, not a second copy
# of its fields. ORB-21467: an omitted field must stay omitted in our call.
contract, = re.findall(r'`(\{{"task_id":.*?\}})`', envelope["instruction"], re.S)
def substitute(match):
    expression = match.group(1)
    if expression.startswith("brief."):
        value = brief
        for part in expression.removeprefix("brief.").removesuffix(" or null").split("."):
            value = value.get(part)
        return json.dumps(value)
    return json.dumps("Checkpoint from dispatched instructions.")
concrete = re.sub(r'"?<([^<>]+)>"?', substitute, contract.replace("[...]", "[]"))
call = json.loads(concrete)
# Supply only the discretionary outcome and wake time, after deriving the
# entire record from the contract actually delivered to this process.
call["record"]["outcome"] = "idle"
call["record"]["next_wake"]["not_before"] = (
    datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=2)
).isoformat()
pathlib.Path({request_path}).write_text(json.dumps({{"args": sys.argv[1:], "call": call}}))
print(json.dumps({{"schemaVersion": 1, "status": "success", "result": {{"outcome": "idle"}}, "error": None}}))
"#,
            request_path = serde_json::to_string(&request_path).unwrap(),
        );
        self.install_codex(&provider_dir.path().join("codex"), script);
        assert!(
            self.dispatch_cycle(run, brief).unwrap(),
            "ORB-21467: substitute provider must interpret the dispatched checkpoint contract"
        );
        let request: Value = serde_json::from_slice(&std::fs::read(request_path).unwrap()).unwrap();
        let args: Vec<String> = serde_json::from_value(request["args"].clone()).unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "resume" && pair[1] == brief["conversation_ref"]),
            "ORB-21467: provider must resume the live conversation: {args:?}"
        );
        self.as_cycle_agent(run, || {
            self.agent_call("orbit.resident.checkpoint", request["call"].clone())
                .unwrap()
        })
    }

    fn seed_conversation(
        &self,
        mandate: &str,
        key: &str,
        now: DateTime<Utc>,
        reference: &str,
        notes: &str,
        assert_rebuilt: bool,
    ) {
        let run = self.cycle_run(mandate, key);
        let brief = self.begin_cycle(&run, now);
        if assert_rebuilt {
            assert_eq!(brief["continuity"], "rebuilt");
            assert_eq!(brief["conversation_ref"], Value::Null);
        }
        self.write_checkpoint(
            &brief,
            &run,
            json!({
                "recovery_of": null,
                "authority": {"rights": [], "observe_only": false, "narrowed_by": null},
                "notes": notes,
                "next_wake": {"reason": "heartbeat", "not_before": now + Duration::hours(2) + Duration::minutes(1)},
                "conversation_ref": reference
            }),
        );
        self.finish_cycle(&run);
    }

    /// One complete cycle: observe, the agent's checkpoint, finalize.
    fn complete_cycle(&self, mandate: &str, key: &str) -> Value {
        let (brief, finished) = self.complete_cycle_at(mandate, key, Utc::now());
        assert_eq!(finished["synthesized"], false, "{finished}");
        brief
    }

    fn complete_cycle_at(&self, mandate: &str, key: &str, at: DateTime<Utc>) -> (Value, Value) {
        let run = self.cycle_run(mandate, key);
        let brief = self.begin_cycle(&run, at);
        assert_eq!(brief["cycle_count"], 1, "{brief}");
        self.checkpoint(&brief, &run);
        let finished = resident::finish_resident_cycle(&self.runtime, &run).unwrap();
        self.stop_run(&run, JobRunState::Success);
        (brief, finished)
    }

    /// The mandates a clock tick at `now` would admit or hold as due.
    fn due_mandates(&self, now: DateTime<Utc>) -> Vec<String> {
        let due = evaluate_routine(&self.automation_runtime(), &routine(), true, now).unwrap();
        due.state
            .and_then(|state| state.members)
            .map(|members| members.pending.into_keys().collect())
            .unwrap_or_default()
    }

    fn would_fire(&self, now: DateTime<Utc>) -> bool {
        evaluate_routine(&self.automation_runtime(), &routine(), true, now)
            .unwrap()
            .reason
            == "would_fire"
    }
}

/// A cycle broker enforcing `deny_policy` the way a deny-mode dispatch hands
/// it over (no allowlist), or the hand-built allowlist when `None`.
#[cfg(unix)]
fn resident_broker_under(
    runtime: &OrbitRuntime,
    mandate: &str,
    run_id: &str,
    deny_policy: Option<orbit_types::workflow::ActivityToolDenyPolicy>,
) -> orbit_core::runtime::plugin::broker::PluginBroker {
    use orbit_engine::PluginBrokerRun;
    use orbit_tools::plugin::BrokeredCaller;
    use orbit_types::policy::ResolvedFsProfile;
    let hand_built: Vec<String> = [
        "orbit.workflow:ship",
        "orbit.workflow:land",
        "orbit.workflow:refresh",
        "orbit.task.recover:repilot",
        "orbit.task.recover:requeue",
        "orbit.task.recover:resume_delivery",
        "orbit.task.recover:recover_claim",
        "orbit.decision.answer",
        "orbit.decision:raise",
        "orbit.config.set",
    ]
    .map(String::from)
    .into();
    let run = PluginBrokerRun {
        run_id: run_id.into(),
        job_run_id: Some(run_id.into()),
        task_id: Some(mandate.into()),
        activity_name: "resident_cycle".into(),
        agent_name: Some("codex".into()),
        model_name: None,
        workspace: Some(runtime.workspace_id().unwrap()),
        allowed_tools: if deny_policy.is_some() {
            Vec::new()
        } else {
            hand_built
        },
        tool_deny_policy: deny_policy,
        caller: BrokeredCaller {
            worktree: std::env::current_dir().unwrap(),
            fs_profile: ResolvedFsProfile {
                name: "test".into(),
                read: vec![],
                modify: vec![],
            },
            proc_allowed_programs: vec![],
            proc_disallowed_programs: None,
        },
    };
    orbit_core::test_support::start_test_run_broker(runtime, run).unwrap()
}

fn routine() -> RoutineDefinition {
    serde_json::from_value(json!({
        "schemaVersion": 1, "name": "resident-cycle-fixture", "enabled": true,
        "target": "job:resident_cycle_pipeline",
        "trigger": {"state": {
            "kind": "resident_due", "owner_machine": "fixture-machine", "branch": "main",
            "debounce_minutes": 1, "max_wait_minutes": 5, "max_items": 50,
            "batch_size": 1, "retries": 2, "deadline_minutes": 60,
        }},
    }))
    .unwrap()
}

#[test]
fn resident_status_line_does_not_consume_the_open_warning_cap() {
    let fx = isolated_fixture!(resident_status_line_does_not_consume_the_open_warning_cap);
    let (watched, mandate) = fx.watched_mandate("Resident warning cap");
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-notice-open-cap");
    let now = Utc::now();
    let brief = fx.begin_cycle(&run, now);
    assert_eq!(brief["cycle_count"], 1, "{brief}");

    let warning_prefix = orbit_types::record::resident_notice_key_prefix(&mandate);
    let (warnings, status_line, tenth_warning, over_cap_warning) =
        orbit_core::test_support::with_notice_post_time(now, || {
            fx.as_cycle_agent(&run, || {
                let warnings = (0..9)
                    .map(|index| {
                        fx.agent_call(
                            "orbit.notice.post",
                            json!({
                                "kind": "warn",
                                "title": format!("Blocker {index}"),
                                "dedupe_key": format!("{warning_prefix}blocker-{index}"),
                                "linked_task": watched,
                            }),
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>();
                let status_line = fx
                    .agent_call(
                        "orbit.notice.post",
                        json!({
                            "kind": "info",
                            "title": "Watching work",
                            "dedupe_key": orbit_types::record::resident_status_notice_key(&mandate),
                        }),
                    )
                    .unwrap();
                let tenth_warning = fx
                    .agent_call(
                        "orbit.notice.post",
                        json!({
                            "kind": "warn",
                            "title": "Blocker 9",
                            "dedupe_key": format!("{warning_prefix}blocker-9"),
                            "linked_task": watched,
                        }),
                    )
                    .unwrap();
                let over_cap_warning = fx.agent_call(
                    "orbit.notice.post",
                    json!({
                        "kind": "warn",
                        "title": "Blocker 10",
                        "dedupe_key": format!("{warning_prefix}blocker-10"),
                        "linked_task": watched,
                    }),
                );
                (warnings, status_line, tenth_warning, over_cap_warning)
            })
        });

    assert_eq!(warnings.len(), 9);
    assert!(warnings.iter().all(|post| post["outcome"] == "created"));
    assert_eq!(status_line["outcome"], "created");
    assert_eq!(status_line["notice"]["kind"], "info");
    assert_eq!(tenth_warning["outcome"], "created");
    let error = over_cap_warning.expect_err("the eleventh blocker warning must be refused");
    assert!(
        error.starts_with("notice_limit_exceeded"),
        "expected the resident open-notice limit, got: {error}"
    );

    for post in warnings.iter().chain([&status_line, &tenth_warning]) {
        let id = post["notice"]["id"].as_str().unwrap();
        let shown = call(
            &fx.runtime,
            "orbit.notice.show",
            json!({"id": id}),
            McpCapability::Operator,
        )
        .unwrap();
        assert_eq!(shown["notice"]["status"], "open", "{shown}");
        assert_eq!(shown["notice"]["title"], post["notice"]["title"]);
        assert_eq!(shown["notice"]["reports"]["count"], 1);
        assert_eq!(shown["notice"]["author"]["task_id"], mandate);
    }
    assert_eq!(
        task::get_task(fx.runtime.stored(), &watched)
            .unwrap()
            .status,
        TaskStatus::Proposed
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &mandate)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );

    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
}

#[test]
fn expired_resident_status_line_is_recreated_at_full_warning_cap() {
    let fx = isolated_fixture!(expired_resident_status_line_is_recreated_at_full_warning_cap);
    let (watched, mandate) = fx.watched_mandate("Resident expired status cap");
    fx.grant(&mandate, &["dispatch"]);
    let warning_prefix = orbit_types::record::resident_notice_key_prefix(&mandate);
    let status_key = orbit_types::record::resident_status_notice_key(&mandate);

    let t0 = Utc::now();
    let run1 = fx.cycle_run(&mandate, "resident-notice-expired-status-1");
    let brief1 = fx.begin_cycle(&run1, t0);
    assert_eq!(brief1["cycle_count"], 1, "{brief1}");

    let (first_status, warnings) = orbit_core::test_support::with_notice_post_time(t0, || {
        fx.as_cycle_agent(&run1, || {
            let first_status = fx
                .agent_call(
                    "orbit.notice.post",
                    json!({
                        "kind": "info",
                        "title": "Watching work",
                        "dedupe_key": status_key,
                    }),
                )
                .unwrap();
            let warnings = (0..10)
                .map(|index| {
                    fx.agent_call(
                        "orbit.notice.post",
                        json!({
                            "kind": "warn",
                            "title": format!("Blocker {index}"),
                            "dedupe_key": format!("{warning_prefix}blocker-{index}"),
                            "linked_task": watched,
                        }),
                    )
                    .unwrap()
                })
                .collect::<Vec<_>>();
            (first_status, warnings)
        })
    });
    assert_eq!(first_status["outcome"], "created");
    assert_eq!(warnings.len(), 10);
    assert!(warnings.iter().all(|post| post["outcome"] == "created"));
    fx.write_checkpoint(
        &brief1,
        &run1,
        json!({"next_wake": {"reason": "heartbeat", "not_before": t0 + Duration::hours(2)}}),
    );
    fx.finish_cycle(&run1);

    // After 5 hours, the 4-hour status line has expired while all ten 72-hour
    // blocker warnings remain open.
    let t1 = t0 + Duration::hours(5);
    let first_expires: DateTime<Utc> =
        serde_json::from_value(first_status["notice"]["expires_at"].clone()).unwrap();
    assert!(
        first_expires < t1,
        "initial status line should be expired at t1: {first_status}"
    );
    let run2 = fx.cycle_run(&mandate, "resident-notice-expired-status-2");
    let brief2 = fx.begin_cycle(&run2, t1);
    assert_eq!(brief2["cycle_count"], 1, "{brief2}");

    let (recreated_status, over_cap_warn, over_cap_info) =
        orbit_core::test_support::with_notice_post_time(t1, || {
            fx.as_cycle_agent(&run2, || {
                let recreated_status = fx
                    .agent_call(
                        "orbit.notice.post",
                        json!({
                            "kind": "info",
                            "title": "Still watching blockers",
                            "dedupe_key": status_key,
                        }),
                    )
                    .unwrap();
                let over_cap_warn = fx.agent_call(
                    "orbit.notice.post",
                    json!({
                        "kind": "warn",
                        "title": "Blocker 10",
                        "dedupe_key": format!("{warning_prefix}blocker-10"),
                        "linked_task": watched,
                    }),
                );
                let over_cap_info = fx.agent_call(
                    "orbit.notice.post",
                    json!({
                        "kind": "info",
                        "title": "Extra info",
                        "dedupe_key": format!("{warning_prefix}extra-info"),
                    }),
                );
                (recreated_status, over_cap_warn, over_cap_info)
            })
        });

    assert_eq!(recreated_status["outcome"], "created");
    assert_ne!(
        recreated_status["notice"]["id"], first_status["notice"]["id"],
        "recreating after expiry creates a new notice row"
    );
    assert_eq!(recreated_status["notice"]["kind"], "info");
    assert_eq!(recreated_status["notice"]["dedupe_key"], status_key);
    assert_eq!(recreated_status["notice"]["reports"]["count"], 1);

    for (name, refused) in [("warn", over_cap_warn), ("info", over_cap_info)] {
        let error = refused.expect_err(&format!(
            "eleventh non-status {name} notice must still be refused"
        ));
        assert!(
            error.starts_with("notice_limit_exceeded") && error.contains("max_open_per_resident"),
            "expected max_open_per_resident refusal for {name}, got: {error}"
        );
    }

    for post in warnings.iter().chain([&recreated_status]) {
        let id = post["notice"]["id"].as_str().unwrap();
        let shown = call(
            &fx.runtime,
            "orbit.notice.show",
            json!({"id": id}),
            McpCapability::Operator,
        )
        .unwrap();
        assert_eq!(shown["notice"]["status"], "open", "{shown}");
    }

    fx.write_checkpoint(
        &brief2,
        &run2,
        json!({"next_wake": {"reason": "heartbeat", "not_before": t1 + Duration::hours(2)}}),
    );
    fx.finish_cycle(&run2);
}

/// [ORB-24301] A cycle launches in a managed worktree of the workspace
/// integration base under `.orbit/state/worktrees/`, so linux-bwrap can enforce the
/// `**/.env` deny with its post-run guard instead of refusing the launch;
/// finalize removes the worktree.
#[test]
fn a_cycle_launches_in_a_managed_worktree_that_finalize_removes() {
    let fx = isolated_fixture!(a_cycle_launches_in_a_managed_worktree_that_finalize_removes);
    let git = |args: &[&str]| {
        let output = crate::git_test_support::command()
            .args(args)
            .current_dir(&fx.repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let old_head = git(&["rev-parse", "HEAD"]);
    git(&[
        "-c",
        "user.name=Orbit Test",
        "-c",
        "user.email=orbit-test@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-qm",
        "integration",
    ]);
    let integration = git(&["rev-parse", "HEAD"]);
    git(&["update-ref", "refs/remotes/origin/main", &integration]);
    git(&["checkout", "--detach", "-q", &old_head]);
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let run = fx.cycle_run(&mandate, "resident-cycle-worktree");
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");

    let workspace = brief["workspace_path"]
        .as_str()
        .unwrap_or_else(|| panic!("a due cycle names its managed worktree: {brief}"));
    let worktree = PathBuf::from(workspace);
    let expected = fx
        .repo
        .join(format!(".orbit/state/worktrees/resident-{run}"));
    assert_eq!(worktree, expected.canonicalize().unwrap());
    assert!(
        worktree.join(".git").exists(),
        "the launch checkout is a linked worktree of the workspace"
    );
    let head = |dir: &std::path::Path| {
        let output = crate::git_test_support::command()
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git rev-parse in {dir:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    assert_eq!(head(&worktree), integration);
    assert_eq!(brief["worktree_sha"], integration);
    assert_eq!(head(&fx.repo), old_head, "primary checkout stays put");

    std::fs::write(worktree.join("resume-scratch.txt"), "keep-this").unwrap();
    git(&["update-ref", "-d", "refs/remotes/origin/main"]);
    git(&["branch", "-D", "main"]);
    let resumed = fx.begin_cycle(&run, Utc::now());
    assert_eq!(
        resumed["workspace_path"].as_str(),
        Some(worktree.to_str().unwrap()),
        "resuming the live cycle reuses its owned worktree: {resumed}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("resume-scratch.txt")).unwrap(),
        "keep-this",
        "resuming preserves worktree scratch"
    );
    assert_eq!(resumed["worktree_sha"], integration);
    assert_eq!(head(&fx.repo), old_head);

    fx.checkpoint(&brief, &run);
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert!(
        !worktree.exists(),
        "finalize removes the cycle's managed worktree"
    );
}

#[test]
fn a_missing_integration_base_is_reported_without_moving_the_primary_checkout() {
    let fx = isolated_fixture!(
        a_missing_integration_base_is_reported_without_moving_the_primary_checkout
    );
    let git = |args: &[&str]| {
        let output = crate::git_test_support::command()
            .args(args)
            .current_dir(&fx.repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let head = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "--detach", "-q"]);
    git(&["branch", "-D", "main"]);
    let (_, mandate) = fx.watched_mandate("Missing base");
    let run = fx.cycle_run(&mandate, "resident-missing-base");
    let brief = fx.begin_cycle(&run, Utc::now());
    assert!(brief["workspace_path"].is_null(), "{brief}");
    assert!(brief["worktree_sha"].is_null(), "{brief}");
    assert!(
        brief["worktree_error"]
            .as_str()
            .unwrap()
            .contains("integration base"),
        "{brief}"
    );
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
    fx.finish_cycle(&run);
}

/// [ORB-24301] A dead predecessor's worktree is discarded even when the next
/// observe is withheld by the cadence floor, so repeated refused cycles
/// cannot accumulate unreferenced checkouts under
/// `.orbit/state/worktrees/`.
#[test]
fn a_withheld_observe_discards_a_dead_predecessors_worktree() {
    let fx = isolated_fixture!(a_withheld_observe_discards_a_dead_predecessors_worktree);
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let start = Utc::now();
    let first = fx.cycle_run(&mandate, "resident-cycle-withheld-1");
    let brief = fx.begin_cycle(&first, start);
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let worktree = PathBuf::from(
        brief["workspace_path"]
            .as_str()
            .unwrap_or_else(|| panic!("a due cycle names its managed worktree: {brief}")),
    );
    assert!(worktree.join(".git").exists(), "the launch checkout exists");

    // The cycle dies before finalizing (its run stops with no checkpoint).
    fx.stop_run(&first, JobRunState::Failed);

    // The next observe falls inside the 10-minute floor: it starts no
    // cycle, and still discards the dead predecessor's worktree.
    let second = fx.cycle_run(&mandate, "resident-cycle-withheld-2");
    let withheld = fx.begin_cycle(&second, start + Duration::minutes(1));
    assert_eq!(withheld["cycle_count"], 0, "{withheld}");
    assert_eq!(withheld["skip_reason"], "cadence_floor", "{withheld}");
    assert!(
        !worktree.exists(),
        "a withheld observe discards the dead cycle's managed worktree"
    );
}

#[test]
fn a_locked_dead_predecessor_worktree_is_reported_by_withheld_observe() {
    let fx = isolated_fixture!(a_locked_dead_predecessor_worktree_is_reported_by_withheld_observe);
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let start = Utc::now();
    let first = fx.cycle_run(&mandate, "resident-cycle-locked-predecessor-1");
    let brief = fx.begin_cycle(&first, start);
    let worktree = PathBuf::from(
        brief["workspace_path"]
            .as_str()
            .unwrap_or_else(|| panic!("a due cycle names its managed worktree: {brief}")),
    );
    std::fs::write(worktree.join("investigation.txt"), "keep-this").unwrap();
    let lock = crate::git_test_support::command()
        .args([
            "worktree",
            "lock",
            "--reason",
            "preserve predecessor investigation",
            worktree.to_str().unwrap(),
        ])
        .current_dir(&fx.repo)
        .status()
        .unwrap();
    assert!(lock.success(), "git worktree lock");
    fx.stop_run(&first, JobRunState::Failed);

    let second = fx.cycle_run(&mandate, "resident-cycle-locked-predecessor-2");
    let withheld = fx.begin_cycle(&second, start + Duration::minutes(1));
    assert_eq!(withheld["cycle_count"], 0, "{withheld}");
    let error = withheld["worktree_removal_error"]
        .as_str()
        .unwrap_or_else(|| panic!("observe reports the kept predecessor worktree: {withheld}"));
    assert!(
        error.contains("cannot remove a locked working tree"),
        "the report quotes Git's refusal: {error}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("investigation.txt")).unwrap(),
        "keep-this"
    );
    let listed = crate::git_test_support::command()
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&fx.repo)
        .output()
        .unwrap();
    assert!(listed.status.success(), "git worktree list");
    assert!(
        String::from_utf8(listed.stdout)
            .unwrap()
            .contains(&worktree.display().to_string()),
        "Git still registers the locked predecessor worktree"
    );
}

/// [ORB-24317] Git refuses `worktree remove --force` for a locked registered
/// worktree. Finalize must keep the checkout, its registration and the
/// investigation file, and report Git's refusal.
#[test]
fn a_locked_resident_worktree_stays_and_finalize_reports_gits_refusal() {
    let fx = isolated_fixture!(a_locked_resident_worktree_stays_and_finalize_reports_gits_refusal);
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let run = fx.cycle_run(&mandate, "resident-cycle-locked");
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let worktree = PathBuf::from(
        brief["workspace_path"]
            .as_str()
            .unwrap_or_else(|| panic!("a due cycle names its managed worktree: {brief}")),
    );
    std::fs::write(worktree.join("investigation.txt"), "keep-this").unwrap();
    let lock = crate::git_test_support::command()
        .args([
            "worktree",
            "lock",
            "--reason",
            "preserve cycle investigation",
            worktree.to_str().unwrap(),
        ])
        .current_dir(&fx.repo)
        .status()
        .unwrap();
    assert!(lock.success(), "git worktree lock");

    let finished = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert_eq!(finished["finalized"], true, "{finished}");
    let error = finished["worktree_removal_error"]
        .as_str()
        .unwrap_or_else(|| panic!("finalize reports the refusal: {finished}"));
    assert!(
        error.contains("cannot remove a locked working tree"),
        "the report quotes Git's refusal: {error}"
    );
    assert!(
        error.contains("preserve cycle investigation"),
        "the report keeps the lock reason: {error}"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("investigation.txt")).unwrap(),
        "keep-this",
        "a refused removal leaves the checkout contents in place"
    );
    assert!(
        worktree.join(".git").exists(),
        "the locked worktree is still a checkout"
    );
    let listed = crate::git_test_support::command()
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&fx.repo)
        .output()
        .unwrap();
    assert!(listed.status.success(), "git worktree list");
    let listed = String::from_utf8(listed.stdout).unwrap();
    assert!(
        listed.contains(&worktree.display().to_string()),
        "Git still registers the locked worktree: {listed}"
    );
}

/// A locked resident worktree is a registered worktree whatever its path
/// holds. Git's machine-delimited listing carries a multiline workspace
/// root and a multiline lock reason whole, so the checkout is kept and
/// Git's refusal is reported instead of the checkout being treated as
/// unregistered and deleted as owned.
#[test]
fn a_locked_resident_worktree_is_registered_under_ordinary_and_multiline_roots() {
    for (label, repo_dir) in [("ordinary", "repo"), ("multiline", "multi\nline repo")] {
        let fx = isolated_fixture!(
            a_locked_resident_worktree_is_registered_under_ordinary_and_multiline_roots,
            repo_dir
        );
        let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
        let run = fx.cycle_run(&mandate, "resident-cycle-locked-root");
        let brief = fx.begin_cycle(&run, Utc::now());
        let worktree = PathBuf::from(
            brief["workspace_path"]
                .as_str()
                .unwrap_or_else(|| panic!("{label}: a due cycle names its worktree: {brief}")),
        );
        assert_eq!(
            worktree.to_str().unwrap().contains('\n'),
            label == "multiline",
            "{label}: the worktree path {worktree:?}"
        );
        std::fs::write(worktree.join("investigation.txt"), "keep-this").unwrap();
        let lock = crate::git_test_support::command()
            .args([
                "worktree",
                "lock",
                "--reason",
                "keep this\ncycle investigation",
                worktree.to_str().unwrap(),
            ])
            .current_dir(&fx.repo)
            .status()
            .unwrap();
        assert!(lock.success(), "{label}: git worktree lock");

        let finished = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
        assert_eq!(finished["finalized"], true, "{label}: {finished}");
        let error = finished["worktree_removal_error"]
            .as_str()
            .unwrap_or_else(|| panic!("{label}: finalize reports the refusal: {finished}"));
        assert!(
            error.contains("refused to remove registered resident cycle worktree"),
            "{label}: the locked checkout takes the registered branch: {error}"
        );
        assert!(
            error.contains("cannot remove a locked working tree"),
            "{label}: the report quotes Git's refusal: {error}"
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join("investigation.txt")).unwrap(),
            "keep-this",
            "{label}: a locked checkout is never routed to unregistered cleanup"
        );
        assert!(worktree.join(".git").exists(), "{label}: still a checkout");
    }
}

/// [ORB-24317] A directory already at `resident-<run>` is not this run's
/// interrupted checkout. Observe and finalize preserve it and say so,
/// instead of deleting it because of the name.
#[test]
fn a_preexisting_resident_directory_is_preserved_without_ownership_proof() {
    let fx =
        isolated_fixture!(a_preexisting_resident_directory_is_preserved_without_ownership_proof);
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let run = fx.cycle_run(&mandate, "resident-cycle-planted");
    let planted = fx
        .repo
        .join(format!(".orbit/state/worktrees/resident-{run}"));
    std::fs::create_dir_all(&planted).unwrap();
    std::fs::write(planted.join("not-ours"), "preserve").unwrap();

    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert!(
        brief["workspace_path"].is_null(),
        "observe does not adopt a directory it cannot prove it created: {brief}"
    );
    let error = brief["worktree_error"]
        .as_str()
        .unwrap_or_else(|| panic!("observe reports the preserved directory: {brief}"));
    assert!(
        error.contains("preserved"),
        "the report says the directory was preserved: {error}"
    );
    assert_eq!(
        std::fs::read_to_string(planted.join("not-ours")).unwrap(),
        "preserve"
    );

    let finished = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert_eq!(finished["finalized"], true, "{finished}");
    let removal = finished["worktree_removal_error"]
        .as_str()
        .unwrap_or_else(|| panic!("finalize reports the preserved directory: {finished}"));
    assert!(
        removal.contains("preserved"),
        "finalize reports preservation: {removal}"
    );
    assert_eq!(
        std::fs::read_to_string(planted.join("not-ours")).unwrap(),
        "preserve",
        "finalize does not delete a directory this run did not create"
    );
}

#[test]
fn a_preexisting_git_directory_is_not_adopted_as_a_resident_worktree() {
    let fx = isolated_fixture!(a_preexisting_git_directory_is_not_adopted_as_a_resident_worktree);
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let run = fx.cycle_run(&mandate, "resident-cycle-planted-git");
    let planted = fx
        .repo
        .join(format!(".orbit/state/worktrees/resident-{run}"));
    std::fs::create_dir_all(planted.join(".git")).unwrap();
    std::fs::write(planted.join("investigation.txt"), "not-ours").unwrap();

    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert!(
        brief["workspace_path"].is_null(),
        "observe must not adopt a directory based only on its name and .git entry: {brief}"
    );
    assert!(
        brief["worktree_error"]
            .as_str()
            .is_some_and(|error| error.contains("preserved")),
        "observe reports the ambiguous directory: {brief}"
    );
    assert_eq!(
        std::fs::read_to_string(planted.join("investigation.txt")).unwrap(),
        "not-ours"
    );
}

#[test]
fn a_preexisting_registered_worktree_is_preserved_without_ownership_proof() {
    let fx =
        isolated_fixture!(a_preexisting_registered_worktree_is_preserved_without_ownership_proof);
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let run = fx.cycle_run(&mandate, "resident-cycle-planted-registered");
    let planted = fx
        .repo
        .join(format!(".orbit/state/worktrees/resident-{run}"));
    std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
    let add = crate::git_test_support::command()
        .args([
            "worktree",
            "add",
            "--detach",
            planted.to_str().unwrap(),
            "HEAD",
        ])
        .current_dir(&fx.repo)
        .status()
        .unwrap();
    assert!(add.success(), "plant a foreign registered worktree");
    std::fs::write(planted.join("investigation.txt"), "preserve").unwrap();

    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert!(brief["workspace_path"].is_null(), "{brief}");
    assert!(
        brief["worktree_error"]
            .as_str()
            .is_some_and(|error| error.contains("preserved")),
        "observe reports the foreign worktree: {brief}"
    );

    let finished = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert_eq!(finished["finalized"], true, "{finished}");
    assert!(
        finished["worktree_removal_error"]
            .as_str()
            .is_some_and(|error| error.contains("preserved")),
        "finalize reports the foreign worktree: {finished}"
    );
    assert_eq!(
        std::fs::read_to_string(planted.join("investigation.txt")).unwrap(),
        "preserve"
    );
    let listed = crate::git_test_support::command()
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&fx.repo)
        .output()
        .unwrap();
    assert!(listed.status.success(), "git worktree list");
    assert!(
        String::from_utf8(listed.stdout)
            .unwrap()
            .contains(&planted.display().to_string()),
        "Git still registers the foreign worktree"
    );
}

#[test]
fn a_mandate_fires_only_on_change_after_its_floor_and_never_beside_a_live_cycle() {
    let fx = isolated_fixture!(
        a_mandate_fires_only_on_change_after_its_floor_and_never_beside_a_live_cycle
    );
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let now = Utc::now();
    assert!(
        fx.would_fire(now + Duration::minutes(2)),
        "a mandate that never cycled is due"
    );

    fx.complete_cycle(&mandate, "resident-cycle-1");

    // Nothing it watches changed and the heartbeat is two hours away.
    for minutes in [1, 11, 60] {
        assert!(
            !fx.would_fire(now + Duration::minutes(minutes)),
            "an unchanged mandate starts no run at +{minutes}m"
        );
    }

    // A watched task changes: held by the 10-minute floor, then due.
    fx.update_task(
        &watched,
        TaskUpdateParams {
            description: Some("Narrowed to the export path.".into()),
            ..Default::default()
        },
    );
    assert!(
        !fx.would_fire(now + Duration::minutes(5)),
        "the floor holds it"
    );
    let due = evaluate_routine(
        &fx.automation_runtime(),
        &routine(),
        true,
        now + Duration::minutes(11),
    )
    .unwrap();
    assert_eq!(
        due.reason, "would_fire",
        "due once the floor allows: {due:?}"
    );

    // An operator comment on the assignment is a wake event too.
    let quiet = fx.mandate(&watched);
    fx.complete_cycle(&quiet, "resident-cycle-quiet");
    let later = now + Duration::minutes(11);
    assert!(
        !fx.due_mandates(later).contains(&quiet),
        "nothing changed yet"
    );
    fx.update_task(
        &quiet,
        TaskUpdateParams {
            comment: Some("Hold slice 5 until Monday.".into()),
            ..Default::default()
        },
    );
    assert!(
        fx.due_mandates(later).contains(&quiet),
        "the comment wakes it"
    );

    // A decision request on a watched task: the cycle that sees it raised
    // is not woken again until the human answers it.
    let asked = fx.add_task(TaskAddParams {
        title: "Choose the export format".into(),
        description: "Daniel decides the export format.".into(),
        acceptance_criteria: vec!["A format is chosen".into()],
        crew: Some("dk".into()),
        ..Default::default()
    });
    let asking = fx.mandate(&asked);
    let request = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.raise",
        json!({"task_id": asked, "model": "codex",
        "question": "Which export format ships first?",
        "options": [
            {"label": "CSV", "consequence": "The export writes CSV.", "recommended": true},
            {"label": "JSON", "consequence": "The export writes JSON."},
        ]}),
    )
    .unwrap();
    let request_id = request["id"]
        .as_str()
        .unwrap_or_else(|| panic!("raised request id: {request}"))
        .to_string();
    fx.complete_cycle(&asking, "resident-cycle-asking");
    assert!(
        !fx.due_mandates(later).contains(&asking),
        "an open request it already saw does not wake it"
    );
    task::answer_decision_request_as_human(
        &fx.runtime,
        &request_id,
        "1",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    assert!(
        fx.due_mandates(later).contains(&asking),
        "the human's answer wakes it"
    );

    // While one cycle is live, a second run for the mandate starts none.
    let first = fx.cycle_run(&mandate, "resident-cycle-2");
    let started = fx.begin_cycle(&first, now + Duration::minutes(11));
    assert_eq!(started["cycle_count"], 1, "{started}");
    let second = fx.cycle_run(&mandate, "resident-cycle-3");
    let refused = fx.begin_cycle(&second, now + Duration::minutes(11));
    assert_eq!(refused["cycle_count"], 0, "{refused}");
    assert_eq!(refused["skip_reason"], "cycle_live");
    assert!(
        !fx.due_mandates(now + Duration::minutes(12))
            .contains(&mandate),
        "a mandate with a live cycle is never due"
    );
}

#[test]
fn a_cycle_reaches_only_its_granted_rights_and_workspaces() {
    let fx = isolated_fixture!(a_cycle_reaches_only_its_granted_rights_and_workspaces);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-cycle-1");
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["authority"]["rights"], json!(["dispatch"]), "{brief}");

    fx.as_cycle_agent(&run, || {
        // No merge right: completing a task is refused before it runs.
        let error = fx
            .agent_call(
                "orbit.task.update",
                json!({"id": watched, "status": "done", "model": "codex"}),
            )
            .expect_err("a cycle without merge cannot land");
        assert!(error.contains("resident_right_refused"), "{error}");
        assert!(error.contains("merge"), "{error}");

        // A workspace outside the mandate's authority is refused by core.
        let error = fx
            .agent_call(
                "orbit.task.add",
                json!({"title": "Elsewhere", "description": "Out of scope.",
                   "acceptance_criteria": ["Done."], "complexity": "low", "type": "chore",
                   "workspace": "ws_not_granted", "model": "codex"}),
            )
            .expect_err("a foreign workspace is refused");
        assert!(error.contains("resident_scope_refused"), "{error}");

        // A comment needs no right; its key comes back for the checkpoint.
        let commented = fx
            .agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "Checked CI.", "model": "codex"}),
            )
            .unwrap();
        let cycle = brief["cycle"].as_str().unwrap();
        assert_eq!(
            commented["resident_action_key"],
            format!("resident:{mandate}:{cycle}:1")
        );
    });

    // Outside its run binding, the same caller is not a resident cycle.
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    fx.as_cycle_agent(&run, || {
        let error = fx
            .agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "Late.", "model": "codex"}),
            )
            .expect_err("a finished cycle may only read");
        assert!(error.contains("resident_cycle_stale"), "{error}");
    });
}

/// The run's recorded state and step errors, then the tail of its worker log,
/// where the worker's own stderr lands. The run record does not show that log.
fn leaf_diagnostics(fx: &Fixture, run_id: &str) -> String {
    let record = match orbit_core::app::run::list_job_runs_observed(
        fx.runtime.host(),
        orbit_core::app::run::JobRunListParams::default(),
    ) {
        Ok(runs) => match runs.into_iter().find(|run| run.run_id == run_id) {
            Some(run) => {
                let steps = run
                    .steps
                    .iter()
                    .map(|step| {
                        format!(
                            "step {} {:?} exit_code={:?} error_code={:?} error_message={:?}",
                            step.step_index,
                            step.state,
                            step.exit_code,
                            step.error_code,
                            step.error_message,
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                format!("run state {:?}; steps: [{steps}]", run.state)
            }
            None => "run record not found".to_string(),
        },
        Err(error) => format!("run record unreadable: {error}"),
    };
    let log = fx
        .runtime
        .paths()
        .logs_dir
        .join(format!("{run_id}.worker.log"));
    let tail = match std::fs::read_to_string(&log) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let from = lines.len().saturating_sub(20);
            orbit_common::observability::logging::redact_event_text(&lines[from..].join("\n"))
        }
        Err(error) => format!("no worker log at {}: {error}", log.display()),
    };
    format!("{record}; worker log tail: {tail}")
}

/// A resident's `dispatch` right starts a leaf run through the tool the cycle
/// reference names (ORB-21968): it used to be refused as `capability_denied`
/// whatever the grant. The grant still decides: no right, a foreign workspace,
/// a lapsed cycle and a managed run that is no cycle start nothing. The worker
/// is its own run, so it does not inherit the cycle's run binding.
#[cfg(unix)]
#[test]
fn a_cycle_with_dispatch_ships_a_leaf_run_and_every_other_caller_is_refused() {
    let fx =
        isolated_fixture!(a_cycle_with_dispatch_ships_a_leaf_run_and_every_other_caller_is_refused);
    orbit_core::bootstrap::init::init_workspace_at_root(
        &fx.global,
        orbit_core::bootstrap::init::InitOptions {
            global_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    // The capture must not be named `*.env` or `*.env.*`: the shipped policy
    // denies read and modify of those, so under a managed sandbox such a write
    // is refused. The worker writes only the two binding fields the assertions
    // below check, after a start sentinel, so a worker that ran is told apart
    // from one that never did.
    const WORKER_BINDING_CAPTURE: &str = "{ echo worker-started; if [ -n \"${ORBIT_MANAGED_RUN_CONTEXT+x}\" ]; then echo \"ORBIT_MANAGED_RUN_CONTEXT=$ORBIT_MANAGED_RUN_CONTEXT\"; fi; if [ -n \"${ORBIT_RUN_ID+x}\" ]; then echo \"ORBIT_RUN_ID=$ORBIT_RUN_ID\"; fi; } > \"$0.tmp\" && mv \"$0.tmp\" \"$0\"";
    let worker_binding = fx._root.path().join("worker-binding.txt");
    orbit_core::test_support::install_substitute_pipeline_worker([
        "sh".to_string(),
        "-c".to_string(),
        WORKER_BINDING_CAPTURE.to_string(),
        worker_binding.to_string_lossy().into_owned(),
    ]);
    let leaf = |title: &str| {
        fx.add_task(TaskAddParams {
            title: title.into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        })
    };
    let workspace = fx.runtime.workspace_id().unwrap();
    let ship =
        |task: &str, workspace: &str| {
            fx.agent_call("orbit.workflow.ship",
            json!({"task_ids": [task], "mode": "local", "workspace": workspace, "model": "codex"}))
        };
    let leaf_runs = || {
        orbit_core::app::run::list_job_runs(
            &fx.runtime,
            orbit_core::app::run::JobRunListParams::default(),
        )
        .unwrap()
        .into_iter()
        .filter(|run| run.job_id != "resident_cycle_pipeline")
        .map(|run| run.run_id)
        .collect::<Vec<_>>()
    };

    let task = leaf("Leaf");
    let mandate = fx.mandate(&task);
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "resident-cycle-ship");
    fx.begin_cycle(&run, Utc::now());
    let shipped = fx.as_brokered_cycle(&mandate, &run, || {
        let error = ship(&task, "ws_not_granted").expect_err("a foreign workspace is refused");
        assert!(error.contains("resident_scope_refused"), "{error}");
        assert!(leaf_runs().is_empty(), "a refused ship starts nothing");
        ship(&task, &workspace).expect("a live dispatch grant starts the leaf run")
    });
    let shipped_run = shipped["run_id"].as_str().expect("the leaf's run id");
    assert_eq!(leaf_runs(), [shipped_run], "{shipped}");
    assert!(
        shipped["resident_action_key"]
            .as_str()
            .is_some_and(|key| key.starts_with(&format!("resident:{mandate}:"))),
        "the write is on the cycle's ledger: {shipped}"
    );

    // The state is read before the capture is checked: a terminal run has
    // already exited, so any capture its worker wrote is on disk by then. A run
    // that ends without one fails at once, with its own record and log tail.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let finished =
            orbit_core::app::run::show_job_run_observed(fx.runtime.stored(), shipped_run)
                .is_ok_and(|run| run.state.is_terminal());
        if worker_binding.exists() {
            break;
        }
        if finished || std::time::Instant::now() >= deadline {
            panic!(
                "the leaf's worker wrote no binding capture (run {shipped_run}, finished: {finished}): {}",
                leaf_diagnostics(&fx, shipped_run)
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let inherited = std::fs::read_to_string(&worker_binding).unwrap();
    assert!(
        inherited.lines().any(|line| line == "worker-started"),
        "the binding capture lacks the worker's start sentinel"
    );
    for name in ["ORBIT_MANAGED_RUN_CONTEXT=", "ORBIT_RUN_ID="] {
        assert!(
            !inherited.lines().any(|line| line.starts_with(name)),
            "a leaf worker judged as the cycle that started it loses its own tool calls to \
             the cycle guard: {name}"
        );
    }

    // After its cycle, the same run is no longer dispatching anything.
    let later = leaf("After the cycle");
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = ship(&later, &workspace).expect_err("a lapsed cycle may only read");
        assert!(error.contains("resident_cycle_stale"), "{error}");
    });

    // A live cycle without the right.
    let promote_only = fx.mandate(&later);
    fx.grant(&promote_only, &["promote"]);
    let run = fx.cycle_run(&promote_only, "resident-cycle-no-dispatch");
    fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&promote_only, &run, || {
        let error = ship(&later, &workspace).expect_err("promote does not dispatch");
        assert!(error.contains("resident_right_refused"), "{error}");
        assert!(error.contains("dispatch"), "{error}");
    });

    // Any other managed run stays held to the operator row.
    let KeyedJobRunAdmission::Admitted(other) = fx
        .jobs
        .insert_automation_job_run("agent_explore_pipeline", json!({}), "not-a-cycle")
        .unwrap()
    else {
        panic!("a fresh run key admits its run");
    };
    fx.as_cycle_agent(&other.run_id, || {
        let error = ship(&later, &workspace).expect_err("only a cycle holds a grant");
        assert!(
            error.contains("requires the `operator` capability"),
            "{error}"
        );
    });
    assert_eq!(leaf_runs().len(), 2, "only the granted ship started a leaf");
}

/// Restoring lint is context maintenance, not a resident read (ORB-21580).
#[test]
fn restoring_lint_refuses_resident_cycles_without_partial_context_writes() {
    let fx =
        isolated_fixture!(restoring_lint_refuses_resident_cycles_without_partial_context_writes);
    let named = fx.task("Restore named context");
    let swept = fx.task("Restore swept context");
    std::fs::write(fx.repo.join("pruned.rs"), "pub fn restored() {}\n").unwrap();
    // Seed the exact history produced by the retired pruning path, using the
    // coordinated store just as persisted old task records would carry it.
    for id in [&named, &swept] {
        fx.append_history(
            id,
            "context_files_pruned",
            "dropped: file:pruned.rs (selector anchor not found in workspace)".into(),
        );
        assert_eq!(
            task::plan_context_file_restore(fx.runtime.stored(), id)
                .unwrap()
                .restored,
            ["file:pruned.rs"]
        );
    }
    let mandate = fx.mandate(&named);
    fx.grant(
        &mandate,
        &["dispatch", "promote", "merge", "plugin_upgrade", "refresh"],
    );
    let run = fx.cycle_run(&mandate, "resident-restoring-lint");
    let brief = fx.begin_cycle(&run, Utc::now());

    // The native `orbit task lint` command uses this public registry API.
    // Lint is intentionally inactive on MCP / `orbit tool run`.
    let lint = |input| {
        orbit_core::adapter::tool_execution::run_tool(
            &orbit_core::test_support::with_runtime_env(
                fx.runtime.clone(),
                orbit_common::Env::capture(),
            ),
            "orbit.task.lint",
            input,
        )
        .map_err(|error| error.to_string())
    };

    for (state, expected) in [
        ("live", "resident_tool_refused"),
        ("out_of_scope", "resident_scope_refused"),
        ("expired", "resident_cycle_stale"),
        ("finished", "resident_cycle_stale"),
    ] {
        if state == "expired" {
            // Advance only persisted lease time, never wall-clock sleeps.
            fx.expire_cycle(&mandate, &run, &brief);
        } else if state == "finished" {
            resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
        }
        let before: Vec<_> = [&named, &swept, &mandate]
            .into_iter()
            .map(|id| {
                (
                    task::get_task(fx.runtime.stored(), id)
                        .unwrap()
                        .context_files,
                    serde_json::to_value(task::get_task_history(fx.runtime.stored(), id).unwrap())
                        .unwrap(),
                )
            })
            .collect();
        fx.as_cycle_agent(&run, || {
            for id in [Some(&named), None] {
                let mut input = json!({"model": "codex"});
                if let Some(id) = id {
                    input["id"] = json!(id);
                }
                // Ordinary lint remains a read even after the lease expires.
                let read = lint(input.clone()).unwrap();
                if id.is_none() {
                    assert_eq!(read["dry_run"], true);
                    assert_eq!(read["total_restorable"], 2);
                }
                input["restore_pruned"] = json!(true);
                if state == "out_of_scope" {
                    input["workspace"] = json!("ws_not_granted");
                }
                let error = lint(input)
                    .expect_err("restoring lint must not bypass the resident write guard");
                assert!(error.contains(expected), "{state}: {error}");
            }
        });
        for (id, (selectors, history)) in [&named, &swept, &mandate].into_iter().zip(before) {
            assert_eq!(
                task::get_task(fx.runtime.stored(), id)
                    .unwrap()
                    .context_files,
                selectors,
                "{state}: {id}"
            );
            assert_eq!(
                serde_json::to_value(task::get_task_history(fx.runtime.stored(), id).unwrap())
                    .unwrap(),
                history,
                "{state}: {id}: refusal and reads must not write history or a ledger"
            );
        }
    }
    // Without a resident run binding, both operator entry paths still restore.
    for input in [
        json!({"id": named, "restore_pruned": true}),
        json!({"restore_pruned": true}),
    ] {
        lint(input).unwrap();
    }
    for id in [&named, &swept] {
        assert_eq!(
            task::get_task(fx.runtime.stored(), id)
                .unwrap()
                .context_files,
            ["file:pruned.rs"]
        );
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), id)
                .unwrap()
                .iter()
                .filter(|row| row.event == "context_files_restored")
                .count(),
            1
        );
    }
}

#[test]
fn an_open_maintenance_notice_makes_the_cycle_observe_only_and_its_close_wakes_it() {
    let fx = isolated_fixture!(
        an_open_maintenance_notice_makes_the_cycle_observe_only_and_its_close_wakes_it
    );
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    fx.grant(&mandate, &["dispatch", "promote", "merge"]);
    let posted = fx.operator_call(
        "orbit.notice.post",
        json!({"kind": "maintenance", "title": "Swap disks", "expires_in_hours": 24}),
    );
    let notice = posted["notice"]["id"].as_str().unwrap().to_string();

    let now = Utc::now();
    let run = fx.cycle_run(&mandate, "resident-cycle-1");
    let brief = fx.begin_cycle(&run, now);
    assert_eq!(brief["authority"]["observe_only"], true, "{brief}");
    assert_eq!(brief["authority"]["rights"], json!([]));
    assert_eq!(
        brief["authority"]["narrowed_by"],
        format!("notice:{notice}")
    );
    fx.as_cycle_agent(&run, || {
        for (tool, input) in [
            (
                "orbit.task.update",
                json!({"id": watched, "status": "in-progress", "model": "codex"}),
            ),
            (
                "orbit.task.update",
                json!({"id": watched, "status": "backlog", "model": "codex"}),
            ),
            (
                "orbit.task.update",
                json!({"id": watched, "status": "done", "model": "codex"}),
            ),
        ] {
            let error = fx
                .agent_call(tool, input)
                .expect_err("observe-only refuses every right");
            assert!(error.contains("observe-only"), "{tool}: {error}");
        }
    });
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);

    assert!(
        !fx.would_fire(now + Duration::minutes(11)),
        "nothing changed"
    );
    fx.operator_call(
        "orbit.notice.close",
        json!({"id": notice, "reason": "disks swapped"}),
    );
    assert!(
        fx.would_fire(now + Duration::minutes(11)),
        "the close wakes it"
    );
}

#[test]
fn a_killed_cycle_is_recovered_without_repeating_its_completed_actions() {
    let fx = isolated_fixture!(a_killed_cycle_is_recovered_without_repeating_its_completed_actions);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let dead_run = fx.cycle_run(&mandate, "resident-cycle-1");
    let dead = fx.begin_cycle(&dead_run, Utc::now());
    let comment = json!({"id": watched, "comment": "Checked CI.", "model": "codex"});
    let key = fx.as_cycle_agent(&dead_run, || {
        fx.agent_call("orbit.task.update", comment.clone()).unwrap()["resident_action_key"]
            .as_str()
            .unwrap()
            .to_string()
    });
    // Killed: no checkpoint, no finalize.
    fx.stop_run(&dead_run, JobRunState::Failed);
    let comments = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();

    let run = fx.cycle_run(&mandate, "resident-cycle-2");
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::minutes(11));
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert_eq!(brief["recovery_of"], dead["cycle"]);
    let synthesized = task::get_task_comments(fx.runtime.stored(), &mandate)
        .unwrap()
        .iter()
        .find_map(
            |comment| match ResidentComment::parse(&comment.message).ok()? {
                ResidentComment::Checkpoint(record) if record.cycle == dead["cycle"] => {
                    Some(record)
                }
                _ => None,
            },
        )
        .expect("the dead cycle has a synthesized checkpoint");
    assert_eq!(synthesized.outcome, "incomplete");
    assert!(synthesized.error.is_some());
    assert_eq!(synthesized.actions.len(), 1);
    assert_eq!(synthesized.actions[0].key, key);
    assert_eq!(synthesized.actions[0].result, "ok");

    let retried = fx.as_cycle_agent(&run, || {
        fx.agent_call("orbit.task.update", comment).unwrap()
    });
    assert_eq!(retried["resident_action"], "already_done", "{retried}");
    assert_eq!(retried["key"], key);
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments,
        "the recovered action did not run again"
    );
    fx.checkpoint(&brief, &run);
    let finished = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert_eq!(finished["synthesized"], false, "{finished}");
}

/// A scalar `field` projection answers a ledgered write with its bare value,
/// which cannot carry the `resident_action_key` a cycle cites. The call is
/// refused before its ledger row opens, so nothing runs unrecorded; the same
/// write with a `fields` list keeps its key on the ledger row.
#[test]
fn a_scalar_field_projection_is_refused_before_a_ledgered_write_runs() {
    let fx = isolated_fixture!(a_scalar_field_projection_is_refused_before_a_ledgered_write_runs);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let run = fx.cycle_run(&mandate, "resident-cycle-scalar-field");
    let brief = fx.begin_cycle(&run, Utc::now());
    let cycle = brief["cycle"].as_str().unwrap().to_string();
    let comments = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();

    fx.as_cycle_agent(&run, || {
        let error = fx
            .agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "Checked CI.", "field": "id", "model": "codex"}),
            )
            .expect_err("a scalar field projection is refused before the write");
        assert!(error.contains("resident_projection_refused"), "{error}");
    });
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments,
        "the refused write did not run"
    );
    assert!(
        task::get_task_history(fx.runtime.stored(), &mandate)
            .unwrap()
            .iter()
            .all(|entry| entry.event != RESIDENT_ACTION_EVENT),
        "the refused write opened no ledger row"
    );

    let projected = fx.as_cycle_agent(&run, || {
        fx.agent_call(
            "orbit.task.update",
            json!({"id": watched, "comment": "Checked CI.", "fields": ["id"], "model": "codex"}),
        )
        .unwrap()
    });
    assert_eq!(projected["id"], watched, "{projected}");
    let key = projected["resident_action_key"]
        .as_str()
        .unwrap_or_else(|| panic!("a `fields` projection keeps the key: {projected}"));
    assert_eq!(key, format!("resident:{mandate}:{cycle}:1"));
    assert_eq!(fx.latest_action_row(&mandate, &cycle).key, key);
}

#[test]
fn reordered_completed_actions_are_already_done_without_repeating() {
    let fx = isolated_fixture!(reordered_completed_actions_are_already_done_without_repeating);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let dead_run = fx.cycle_run(&mandate, "resident-cycle-1");
    let dead = fx.begin_cycle(&dead_run, Utc::now());
    let dead_cycle = dead["cycle"].as_str().unwrap().to_string();
    let first = json!({"id": watched, "comment": "Checked CI.", "model": "codex", "relations": [{"type": "related_to", "target": mandate}]});
    let key = fx.as_cycle_agent(&dead_run, || {
        fx.agent_call("orbit.task.update", first).unwrap()["resident_action_key"]
            .as_str()
            .unwrap()
            .to_string()
    });
    fx.stop_run(&dead_run, JobRunState::Failed);
    let comments = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();
    let run = fx.cycle_run(&mandate, "resident-cycle-2");
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::minutes(11));
    assert_eq!(brief["recovery_of"], dead_cycle, "{brief}");
    let reordered = json!({"relations": [{"target": mandate, "type": "related_to"}], "model": "codex", "comment": "Checked CI.", "id": watched});
    let retried = fx.as_cycle_agent(&run, || {
        fx.agent_call("orbit.task.update", reordered).unwrap()
    });
    assert_eq!(retried["resident_action"], "already_done", "{retried}");
    assert_eq!(retried["key"], key);
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments,
        "reordered completed action did not run again"
    );
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
}

#[test]
fn reordered_started_actions_remain_in_doubt() {
    let fx = isolated_fixture!(reordered_started_actions_remain_in_doubt);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let dead_run = fx.cycle_run(&mandate, "resident-cycle-1");
    let dead = fx.begin_cycle(&dead_run, Utc::now());
    let dead_cycle = dead["cycle"].as_str().unwrap().to_string();
    let first = json!({"id": watched, "comment": "Checked CI.", "model": "codex"});
    fx.as_cycle_agent(&dead_run, || {
        fx.agent_call("orbit.task.update", first).unwrap();
    });
    // Leave the action in doubt, as a cycle killed mid-call would.
    let mut row = fx.latest_action_row(&mandate, &dead_cycle);
    row.phase = ResidentActionPhase::Started;
    fx.seed_action_row(&mandate, row);
    fx.stop_run(&dead_run, JobRunState::Failed);
    let comments = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();
    let run = fx.cycle_run(&mandate, "resident-cycle-2");
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::minutes(11));
    let reordered = json!({"model": "codex", "comment": "Checked CI.", "id": watched});
    let error = fx.as_cycle_agent(&run, || {
        fx.agent_call("orbit.task.update", reordered)
            .expect_err("started action stays in doubt")
    });
    assert!(error.contains("resident_action_in_doubt"), "{error}");
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments
    );
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
}

#[test]
fn array_reordering_and_value_changes_are_distinct_actions() {
    let fx = isolated_fixture!(array_reordering_and_value_changes_are_distinct_actions);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let dead_run = fx.cycle_run(&mandate, "resident-cycle-1");
    let _dead = fx.begin_cycle(&dead_run, Utc::now());
    let first = json!({"id": watched, "comment": "Checked CI.", "model": "codex", "tags": ["alpha", "beta"]});
    fx.as_cycle_agent(&dead_run, || {
        fx.agent_call("orbit.task.update", first).unwrap();
    });
    fx.stop_run(&dead_run, JobRunState::Failed);
    let comments = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();
    let run = fx.cycle_run(&mandate, "resident-cycle-2");
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::minutes(11));
    let array_reordered = json!({"id": watched, "comment": "Checked CI.", "model": "codex", "tags": ["beta", "alpha"]});
    let first_retry = fx.as_cycle_agent(&run, || {
        fx.agent_call("orbit.task.update", array_reordered).unwrap()
    });
    assert_ne!(
        first_retry["resident_action"], "already_done",
        "{first_retry}"
    );
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments + 1
    );
    let changed = json!({"id": watched, "comment": "Checked CI again.", "model": "codex", "tags": ["alpha", "beta"]});
    let second_retry = fx.as_cycle_agent(&run, || {
        fx.agent_call("orbit.task.update", changed).unwrap()
    });
    assert_ne!(
        second_retry["resident_action"], "already_done",
        "{second_retry}"
    );
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments + 2
    );
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
}

#[test]
fn legacy_rows_never_replay_uncertain_writes() {
    let fx = isolated_fixture!(legacy_rows_never_replay_uncertain_writes);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let dead_run = fx.cycle_run(&mandate, "resident-cycle-1");
    let dead = fx.begin_cycle(&dead_run, Utc::now());
    let dead_cycle = dead["cycle"].as_str().unwrap().to_string();
    let original = json!({"id": watched, "comment": "Checked CI.", "model": "codex"});
    let legacy_bytes = serde_json::to_vec(&json!(["orbit.task.update", original])).unwrap();
    let legacy_digest = format!(
        "sha256:{}",
        orbit_types::identity::lower_hex(Sha256::digest(legacy_bytes))
    );
    fx.seed_action_row(
        &mandate,
        ResidentActionRow {
            key: format!("resident:{mandate}:{dead_cycle}:1"),
            cycle: dead_cycle.clone(),
            tool: "orbit.task.update".into(),
            input_digest: legacy_digest,
            subject: Some(watched.clone()),
            phase: ResidentActionPhase::Ok,
            reference: None,
            consensus: None,
        },
    );
    fx.stop_run(&dead_run, JobRunState::Failed);
    let comments = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();
    let run = fx.cycle_run(&mandate, "resident-cycle-2");
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::minutes(11));
    // Reordered against a legacy digest cannot be established: refuse.
    let reordered = json!({"model": "codex", "comment": "Checked CI.", "id": watched});
    let error = fx.as_cycle_agent(&run, || {
        fx.agent_call("orbit.task.update", reordered)
            .expect_err("legacy reordered action is refused")
    });
    assert!(error.contains("resident_action_in_doubt"), "{error}");
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments
    );
    // Byte-identical legacy input is recognised without running again.
    let retried = fx.as_cycle_agent(&run, || {
        fx.agent_call("orbit.task.update", original).unwrap()
    });
    assert_eq!(retried["resident_action"], "already_done", "{retried}");
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments
    );
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
}

#[test]
fn a_status_request_wake_survives_later_wakes_until_the_next_cycle() {
    let fx = isolated_fixture!(a_status_request_wake_survives_later_wakes_until_the_next_cycle);
    let (_, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let now = Utc::now();
    fx.complete_cycle(&mandate, "resident-cycle-status-seed");

    let control = |action: &str, status_request: bool| {
        fx.operator_call(
            "orbit.resident.control",
            json!({"task_id": mandate.as_str(), "action": action,
                   "reason": "Manager control", "status_request": status_request}),
        );
    };
    let reasons = |brief: &Value| -> Vec<String> {
        brief["wake"]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|reason| reason.as_str().map(str::to_string))
            .collect()
    };

    for (case, actions, minutes, status_request) in [
        ("plain-wake", &["wake"][..], 11, true),
        ("pause-resume", &["pause", "resume"][..], 22, true),
        ("consumed", &["wake"][..], 33, false),
    ] {
        // The first two rows introduce a status request; the last observes its consumption.
        if status_request {
            control("wake", true);
        }
        for action in actions {
            control(action, false);
        }
        let (brief, _) = fx.complete_cycle_at(
            &mandate,
            &format!("resident-cycle-status-{case}"),
            now + Duration::minutes(minutes),
        );
        assert_eq!(brief["status_request"], status_request, "{case}: {brief}");
        assert_eq!(
            reasons(&brief).contains(&"status_request".to_string()),
            status_request,
            "{case}: {brief}"
        );
    }
}

#[test]
fn a_stopped_assignment_whose_live_cycle_dies_is_handed_to_review_without_a_new_cycle() {
    let fx = isolated_fixture!(
        a_stopped_assignment_whose_live_cycle_dies_is_handed_to_review_without_a_new_cycle
    );
    let (_, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    fx.update_task(
        &mandate,
        TaskUpdateParams {
            plan: Some("Run resident cycles until stopped.".into()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    );

    // A cycle is live when the mandate is stopped: the stop defers to its
    // finalizer.
    let run = fx.cycle_run(&mandate, "resident-cycle-stopped");
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let dead_cycle = brief["cycle"].as_str().unwrap().to_string();
    let stopped = fx.operator_call(
        "orbit.resident.control",
        json!({"task_id": mandate, "action": "stop", "reason": "Work is done for now"}),
    );
    assert_eq!(stopped["handoff"], "cycle_live", "{stopped}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &mandate)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );

    // Killed before finalization: no checkpoint, no finalize.
    fx.stop_run(&run, JobRunState::Failed);

    // A preview sees the stopped mandate but must not synthesize a checkpoint,
    // clear the dead cycle or advance the assignment.
    let recovery_at = Utc::now() + Duration::minutes(11);
    evaluate_routine(&fx.automation_runtime(), &routine(), true, recovery_at).unwrap();
    assert_eq!(
        task::get_task(fx.runtime.stored(), &mandate)
            .unwrap()
            .status,
        TaskStatus::InProgress,
        "preview leaves the stopped assignment unchanged"
    );
    let preview_state = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(preview_state["live_cycle"]["cycle"], dead_cycle);
    assert!(
        !task::get_task_comments(fx.runtime.stored(), &mandate)
            .unwrap()
            .iter()
            .filter_map(|comment| ResidentComment::parse(&comment.message).ok())
            .any(
                |comment| matches!(comment, ResidentComment::Checkpoint(record)
                if record.cycle == dead_cycle && record.outcome == "incomplete")
            ),
        "preview does not synthesize the dead cycle's checkpoint"
    );

    // The next observe for the mandate starts no agent cycle, but recovers
    // the handoff.
    let recovery_run = fx.cycle_run(&mandate, "resident-cycle-recovery");
    let recovered = fx.begin_cycle(&recovery_run, recovery_at);
    assert_eq!(recovered["cycle_count"], 0, "{recovered}");
    assert_eq!(
        recovered["skip_reason"], "mandate_not_active",
        "{recovered}"
    );
    assert_eq!(recovered["handoff"], "review", "{recovered}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &mandate)
            .unwrap()
            .status,
        TaskStatus::Review,
        "the stopped assignment reaches review"
    );

    // The dead cycle has its synthesized final checkpoint, and no
    // checkpoint (or cycle) was started for the recovery run.
    let checkpoints: Vec<_> = task::get_task_comments(fx.runtime.stored(), &mandate)
        .unwrap()
        .iter()
        .filter_map(
            |comment| match ResidentComment::parse(&comment.message).ok()? {
                ResidentComment::Checkpoint(record) => Some(*record),
                _ => None,
            },
        )
        .collect();
    let synthesized = checkpoints
        .iter()
        .find(|checkpoint| checkpoint.cycle == dead_cycle)
        .expect("the dead stopped cycle has a synthesized checkpoint");
    assert_eq!(synthesized.outcome, "incomplete");
    assert!(synthesized.error.is_some());
    assert!(
        checkpoints
            .iter()
            .all(|checkpoint| checkpoint.cycle != format!("rcy-{recovery_run}")),
        "no new agent cycle was started: {checkpoints:?}"
    );
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert!(shown["live_cycle"].is_null(), "{shown}");
}

#[test]
fn a_write_is_refused_when_the_run_lookup_errors_but_a_missing_run_proceeds() {
    let fx =
        isolated_fixture!(a_write_is_refused_when_the_run_lookup_errors_but_a_missing_run_proceeds);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    fx.grant(&mandate, &["merge"]);
    let run = fx.cycle_run(&mandate, "resident-cycle-1");
    fx.begin_cycle(&run, Utc::now());

    // A run id that does not exist is not a resident cycle: the call
    // proceeds as an ordinary call, as before.
    fx.as_cycle_agent("jrun-no-such-run", || {
        fx.agent_call(
            "orbit.task.update",
            json!({"id": watched, "comment": "Not a resident run.", "model": "codex"}),
        )
        .unwrap();
    });

    // Corrupt the stored run so its lookup fails with a store error,
    // not `NotFound`: the row no longer parses as a job run.
    fx.set_run_state(&run, "not-a-state");

    let comments_before = task::get_task_comments(fx.runtime.stored(), &watched)
        .unwrap()
        .len();
    fx.as_cycle_agent(&run, || {
        // A write must fail closed rather than bypass the guard.
        let error = fx
            .agent_call(
                "orbit.task.update",
                json!({"id": watched, "comment": "Should not land.", "model": "codex"}),
            )
            .expect_err("a write is refused when the run lookup errors");
        assert!(error.contains("resident_lookup_refused"), "{error}");

        // Reads still pass: they change nothing.
        fx.agent_call("orbit.task.show", json!({"id": watched}))
            .unwrap();
    });
    assert_eq!(
        task::get_task_comments(fx.runtime.stored(), &watched)
            .unwrap()
            .len(),
        comments_before,
        "the refused write did not run"
    );
}

#[test]
fn a_transient_run_lookup_error_keeps_a_live_cycle_while_a_missing_or_expired_run_recovers() {
    let fx = isolated_fixture!(
        a_transient_run_lookup_error_keeps_a_live_cycle_while_a_missing_or_expired_run_recovers
    );
    let (_, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let now = Utc::now();

    // A live cycle holds the mandate.
    let live_run = fx.cycle_run(&mandate, "resident-cycle-live");
    let started = fx.begin_cycle(&live_run, now);
    assert_eq!(started["cycle_count"], 1, "{started}");
    let live_cycle = started["cycle"].as_str().unwrap().to_string();

    // Corrupt the live run's row so its lookup fails with a store error,
    // not `NotFound`: the row no longer parses as a job run.
    let state = fx.run_state(&live_run);
    fx.set_run_state(&live_run, "not-a-state");

    // The lookup error surfaces instead of marking the live cycle dead:
    // no takeover, no synthesized checkpoint.
    let takeover_run = fx.cycle_run(&mandate, "resident-cycle-takeover");
    resident::begin_resident_cycle(&fx.runtime, &takeover_run, now + Duration::minutes(11))
        .expect_err("a lookup error is not a dead cycle");
    fx.set_run_state(&live_run, &state);

    // The cycle survived the error: the same run is still refused as live.
    let refused = fx.begin_cycle(&takeover_run, now + Duration::minutes(11));
    assert_eq!(refused["cycle_count"], 0, "{refused}");
    assert_eq!(refused["skip_reason"], "cycle_live", "{refused}");

    // A missing run is dead: the next run recovers the cycle.
    fx.delete_run(&live_run);
    let recovered = fx.begin_cycle(&takeover_run, now + Duration::minutes(11));
    assert_eq!(recovered["cycle_count"], 1, "{recovered}");
    assert_eq!(recovered["recovery_of"], live_cycle, "{recovered}");
    let takeover_cycle = recovered["cycle"].as_str().unwrap().to_string();

    // An expired lease is dead too, without touching the store.
    let expired = fx.begin_cycle(
        &fx.cycle_run(&mandate, "resident-cycle-expired"),
        now + Duration::minutes(60),
    );
    assert_eq!(expired["cycle_count"], 1, "{expired}");
    assert_eq!(expired["recovery_of"], takeover_cycle, "{expired}");
}

#[test]
fn brief_reconstructs_mandate_authority_checkpoints_requests_wake_and_notices_without_conversation_ref()
 {
    let fx = isolated_fixture!(brief_reconstructs_mandate_authority_checkpoints_requests_wake_and_notices_without_conversation_ref);
    let watched = fx.add_task(TaskAddParams {
        title: "Ship scribe v2 slice 5".into(),
        description: "Slice 5.".into(),
        acceptance_criteria: vec!["Green".into()],
        tags: vec!["scribe-v2".into()],
        crew: Some("dk".into()),
        ..Default::default()
    });
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["dispatch", "promote"]);
    let now = Utc::now();

    // Run more cycles than the bounded checkpoint window.
    for index in 1..=6 {
        let step_time = now + Duration::minutes(index * 15);
        if index > 1 {
            fx.update_task(
                &watched,
                TaskUpdateParams {
                    comment: Some(format!("Progress update {index}")),
                    ..Default::default()
                },
            );
        }
        let run = fx.cycle_run(&mandate, &format!("resident-brief-cycle-{index}"));
        let brief = fx.begin_cycle(&run, step_time);
        assert_eq!(brief["cycle_count"], 1, "{brief}");
        fx.write_checkpoint(
            &brief,
            &run,
            json!({
                "notes": format!("Note from cycle {index}."),
                "next_wake": {"reason": "heartbeat", "not_before": step_time + Duration::hours(2)},
                // Cycle 6 leaves conversation_ref removed (None).
                "conversation_ref": (index < 6).then(|| format!("conv-{index}")),
            }),
        );
        fx.finish_cycle(&run);
    }

    // Raise two decision requests (one answered by the human, one still open) and post an in-scope notice.
    let answered_req = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.raise",
        json!({
            "task_id": watched,
            "model": "codex",
            "question": "Which serialization format should slice 5 use?",
            "options": [
                {"label": "JSON", "consequence": "Use JSON payloads.", "recommended": true},
                {"label": "YAML", "consequence": "Use YAML payloads."}
            ]
        }),
    )
    .unwrap();
    let answered_id = answered_req["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &fx.runtime,
        &answered_id,
        "1",
        Some("JSON matches checkpoint records.".into()),
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();

    let watched_open = fx.add_task(TaskAddParams {
        title: "Decide workspace B widening".into(),
        description: "Slice 5 widening.".into(),
        acceptance_criteria: vec!["Decided".into()],
        tags: vec!["scribe-v2".into()],
        crew: Some("dk".into()),
        ..Default::default()
    });
    let open_req = orbit_core::adapter::tool_execution::run_tool(&fx
        .runtime,
            "orbit.decision.raise",
            json!({
                "task_id": watched_open,
                "model": "codex",
                "question": "Should we widen to workspace B?",
                "options": [
                    {"label": "Keep current scope", "consequence": "Stay in workspace A.", "recommended": true},
                    {"label": "Widen", "consequence": "Include workspace B."}
                ]
            }),
        )
        .unwrap();
    let open_id = open_req["id"].as_str().unwrap().to_string();

    let notice_id = fx.operator_call(
        "orbit.notice.post",
        json!({
            "kind": "info",
            "title": "Registry mirror degraded",
            "body": "Expect slower fetches.",
            "expires_in_hours": 24
        }),
    )["notice"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let run7 = fx.cycle_run(&mandate, "resident-brief-cycle-7");
    let brief = fx.begin_cycle(&run7, now + Duration::minutes(120));
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert_eq!(brief["continuity"], "rebuilt");
    assert_eq!(brief["conversation_ref"], Value::Null);
    assert_eq!(
        brief["mandate"]["goal"],
        "Deliver the remaining scribe v2 slices"
    );
    assert_eq!(
        brief["standing_goals"]["exit_criteria"],
        json!(["Every scribe-v2 task is done or rejected"])
    );
    assert_eq!(brief["authority"]["rights"], json!(["dispatch", "promote"]));

    let checkpoints = brief["checkpoints"].as_array().unwrap();
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0]["notes"], "Note from cycle 6.");
    assert!(checkpoints[0].get("actions").is_some());
    let summaries = brief["earlier_checkpoint_summaries"].as_array().unwrap();
    assert_eq!(
        summaries.len(),
        orbit_types::workflow::RESIDENT_BRIEF_CHECKPOINTS - 1
    );
    assert_eq!(summaries[0]["notes"], "Note from cycle 5.");
    assert_eq!(summaries.last().unwrap()["notes"], "Note from cycle 2.");
    assert_eq!(summaries[0]["outcome"], "idle");
    assert!(
        summaries
            .iter()
            .all(|summary| summary.as_object().unwrap().len() == 3)
    );
    assert!(brief.get("older_checkpoint_notes").is_none());

    let requests = brief["open_requests"].as_array().unwrap();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let answered_entry = requests
        .iter()
        .find(|entry| entry["id"] == answered_id)
        .expect("answered request in brief");
    assert_eq!(answered_entry["state"], "answered");
    assert_eq!(answered_entry["answer_id"], "1");
    assert_eq!(answered_entry["answer"], "JSON");
    let open_entry = requests
        .iter()
        .find(|entry| entry["id"] == open_id)
        .expect("open request in brief");
    assert_eq!(open_entry["state"], "open");

    let wake_reasons = brief["wake"]["reasons"].as_array().unwrap();
    assert!(
        wake_reasons.contains(&json!("digest_changed")),
        "{wake_reasons:?}"
    );

    let notices = brief["notices"].as_array().unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["id"], notice_id);
    assert_eq!(notices[0]["untrusted_title"], "Registry mirror degraded");
}

#[cfg(unix)]
#[test]
fn continuity_adapter_resumes_live_reference_and_records_rebuilt_when_reference_expired() {
    let fx = isolated_fixture!(
        continuity_adapter_resumes_live_reference_and_records_rebuilt_when_reference_expired
    );
    let bin_dir = tempfile::tempdir().unwrap();
    let program = bin_dir.path().join("codex");
    let invocations_log = bin_dir.path().join("invocations.jsonl");
    let script = format!(
        r#"#!/bin/sh
stdin_file="$(mktemp)"
cat > "$stdin_file"
python3 - "$stdin_file" '{log}' "$@" <<'PY'
import json, pathlib, sys
stdin_path = pathlib.Path(sys.argv[1])
log_path = pathlib.Path(sys.argv[2])
args = sys.argv[3:]
prompt = stdin_path.read_text()
stdin_path.unlink(missing_ok=True)
envelope = json.loads(prompt.strip().splitlines()[-1])
brief = envelope["input"]["brief"]
with log_path.open("a") as f:
    f.write(json.dumps({{"args": args, "continuity": brief.get("continuity"), "conversation_ref": brief.get("conversation_ref"), "cycle": brief.get("cycle")}}) + "\n")
if "resume" in args:
    idx = args.index("resume")
    if idx + 1 < len(args) and args[idx + 1] == "conv-expired":
        sys.stderr.write("session conv-expired has expired\n")
        sys.exit(1)
print(json.dumps({{"schemaVersion": 1, "status": "success", "result": {{"outcome": "idle", "summary": "ok"}}, "error": None}}))
PY
"#,
        log = invocations_log.display()
    );
    fx.install_codex(&program, script);

    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 5");
    let now = Utc::now();

    // Cycle 1: establishes a live conversation_ref ("conv-live").
    fx.seed_conversation(
        &mandate,
        "resident-continuity-1",
        now,
        "conv-live",
        "Cycle 1 seeded conv-live.",
        true,
    );

    // An unchanged heartbeat check records scheduling state without replacing
    // the provider conversation that the next real cycle must resume.
    let skip = fx.cycle_run(&mandate, "resident-continuity-heartbeat-skip");
    let skipped = fx.begin_cycle(&skip, now + Duration::minutes(121));
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "unchanged", "{skipped}");
    fx.stop_run(&skip, JobRunState::Success);

    for (case, minutes, reference, next_reference, notes, hours, continuity) in [
        (
            "live",
            130,
            "conv-live",
            Some("conv-expired"),
            "Cycle 2 resumed conv-live and emitted conv-expired.",
            4,
            "resumed",
        ),
        (
            "expired",
            260,
            "conv-expired",
            None,
            "Cycle 3 fell back from expired ref.",
            6,
            "rebuilt",
        ),
    ] {
        let run = fx.cycle_run(&mandate, &format!("resident-continuity-{case}"));
        // An unchanged heartbeat-only check skips its cycle, so each cycle
        // here wakes on a real change to the watched task.
        let status = if case == "live" {
            TaskStatus::Blocked
        } else {
            TaskStatus::Backlog
        };
        fx.update_task(
            &watched,
            TaskUpdateParams {
                status: Some(status),
                ..Default::default()
            },
        );
        let brief = fx.begin_cycle(&run, now + Duration::minutes(minutes));
        if case == "live" {
            assert_eq!(brief["continuity"], "resumed", "{case}: {brief}");
        }
        assert_eq!(brief["conversation_ref"], reference, "{case}: {brief}");
        let outcome = fx.dispatch_cycle(&run, &brief).unwrap();
        assert!(outcome, "{case}: dispatch failed");
        let checkpoint = fx.write_checkpoint(
            &brief,
            &run,
            json!({
                "recovery_of": null,
                "authority": {"rights": [], "observe_only": false, "narrowed_by": null},
                "notes": notes,
                "next_wake": {"reason": "heartbeat", "not_before": now + Duration::hours(hours)},
                "continuity": "resumed", "conversation_ref": next_reference
            }),
        );
        assert_eq!(
            checkpoint["checkpoint"]["continuity"], continuity,
            "{case}: expired reference must record continuity: rebuilt in checkpoint"
        );
        let stored = task::get_task_comments(fx.runtime.stored(), &mandate)
            .unwrap()
            .iter()
            .filter_map(
                |comment| match ResidentComment::parse(&comment.message).ok()? {
                    ResidentComment::Checkpoint(checkpoint)
                        if checkpoint.cycle == brief["cycle"].as_str().unwrap() =>
                    {
                        Some(checkpoint)
                    }
                    _ => None,
                },
            )
            .next_back()
            .unwrap();
        assert_eq!(stored.continuity, continuity, "{case}: {stored:?}");
        assert_eq!(
            stored.continuity_reason.as_deref(),
            (case == "expired").then_some("resume_failed"),
            "{case}: {stored:?}"
        );
        fx.finish_cycle(&run);
    }

    let logged: Vec<Value> = std::fs::read_to_string(&invocations_log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        logged.len(),
        3,
        "expected 1 call for cycle 2 and 2 calls (resume + fallback) for cycle 3: {logged:?}"
    );
    let call1_args: Vec<String> = serde_json::from_value(logged[0]["args"].clone()).unwrap();
    assert!(
        call1_args
            .windows(2)
            .any(|pair| pair == ["resume", "conv-live"]),
        "cycle 2 did not resume conv-live: {call1_args:?}"
    );
    assert_eq!(logged[0]["continuity"], "resumed");
    let call2_args: Vec<String> = serde_json::from_value(logged[1]["args"].clone()).unwrap();
    assert!(
        call2_args
            .windows(2)
            .any(|pair| pair == ["resume", "conv-expired"]),
        "cycle 3 first attempt did not try conv-expired: {call2_args:?}"
    );
    let call3_args: Vec<String> = serde_json::from_value(logged[2]["args"].clone()).unwrap();
    assert!(
        !call3_args
            .iter()
            .any(|arg| arg == "resume" || arg == "conv-expired"),
        "cycle 3 fallback must not pass resume args: {call3_args:?}"
    );
    assert_eq!(logged[2]["continuity"], "rebuilt");
    assert_eq!(logged[2]["conversation_ref"], Value::Null);
}

#[cfg(unix)]
#[test]
fn prefer_resumes_the_conversation_the_previous_run_recorded() {
    let fx = isolated_fixture!(prefer_resumes_the_conversation_the_previous_run_recorded);
    let bin_dir = tempfile::tempdir().unwrap();
    let program = bin_dir.path().join("codex");
    let invocations_log = bin_dir.path().join("invocations.jsonl");
    let script = format!(
        r#"#!/bin/sh
cat >/dev/null
python3 - '{log}' "$@" <<'PY'
import json, pathlib, sys
with pathlib.Path(sys.argv[1]).open('a') as f:
    f.write(json.dumps(sys.argv[2:]) + '\n')
envelope = {{"schemaVersion": 1, "status": "success", "result": {{"outcome": "idle", "summary": "ok"}}, "error": None}}
print(json.dumps({{"type": "thread.started", "thread_id": "th-recorded"}}))
print(json.dumps({{"type": "item.completed", "item": {{"type": "agent_message", "text": json.dumps(envelope)}}}}))
print(json.dumps({{"type": "turn.completed", "usage": {{}}}}))
PY
"#,
        log = invocations_log.display()
    );
    fx.install_codex(&program, script);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 5");
    let now = Utc::now();

    // The agent's checkpoints below never carry a `conversation_ref`: the
    // provider's own session id is the only source.
    for (index, key) in ["resident-recorded-1", "resident-recorded-2"]
        .into_iter()
        .enumerate()
    {
        let run = fx.cycle_run(&mandate, key);
        fx.update_task(
            &watched,
            TaskUpdateParams {
                status: Some(if index == 0 {
                    TaskStatus::Blocked
                } else {
                    TaskStatus::Backlog
                }),
                ..Default::default()
            },
        );
        let brief = fx.begin_cycle(&run, now + Duration::minutes(130 * index as i64));
        let (continuity, reference, reason) = if index == 0 {
            ("rebuilt", Value::Null, json!("no_saved_conversation"))
        } else {
            ("resumed", json!("th-recorded"), Value::Null)
        };
        assert_eq!(brief["continuity"], continuity, "cycle {index}: {brief}");
        assert_eq!(brief["conversation_ref"], reference, "cycle {index}");
        assert_eq!(brief["continuity_reason"], reason, "cycle {index}");
        assert!(fx.dispatch_cycle(&run, &brief).unwrap(), "cycle {index}");
        let written = fx.write_checkpoint(
            &brief,
            &run,
            json!({"continuity": continuity, "conversation_ref": null}),
        );
        assert_eq!(written["checkpoint"]["continuity"], continuity);
        assert_eq!(
            written["checkpoint"]
                .get("continuity_reason")
                .unwrap_or(&Value::Null),
            &reason,
            "cycle {index}: {written}"
        );
        fx.finish_cycle(&run);
    }

    let calls: Vec<Vec<String>> = std::fs::read_to_string(&invocations_log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(!calls[0].iter().any(|arg| arg == "resume"), "{calls:?}");
    assert!(
        calls[1]
            .windows(2)
            .any(|pair| pair == ["resume", "th-recorded"]),
        "cycle 2 did not resume the recorded conversation: {calls:?}"
    );
}

#[test]
fn prefer_with_a_crew_that_cannot_resume_reports_provider_cannot_resume() {
    let fx =
        isolated_fixture!(prefer_with_a_crew_that_cannot_resume_reports_provider_cannot_resume);
    let watched = fx.task("Ship scribe v2 slice 6");
    // Gemini does not opt into continuity, and no conversation was ever saved:
    // the configured limit is the cause, not the missing record.
    let mandate = fx.mandate_for_crew(&watched, "gem");
    let run = fx.cycle_run(&mandate, "resident-gemini-cannot-resume");
    fx.update_task(
        &watched,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["continuity"], "rebuilt", "{brief}");
    assert_eq!(brief["conversation_ref"], Value::Null, "{brief}");
    assert_eq!(
        brief["continuity_reason"], "provider_cannot_resume",
        "{brief}"
    );
    fx.finish_cycle(&run);
}

#[cfg(unix)]
#[test]
fn a_rejected_conversation_is_not_retried_after_a_fallback_that_records_no_id() {
    let fx = isolated_fixture!(
        a_rejected_conversation_is_not_retried_after_a_fallback_that_records_no_id
    );
    let bin_dir = tempfile::tempdir().unwrap();
    let program = bin_dir.path().join("codex");
    let invocations_log = bin_dir.path().join("invocations.jsonl");
    let fresh_count = bin_dir.path().join("fresh-count");
    // Fresh launches emit `th-old`, then no id, then `th-new`; resuming
    // `th-old` is rejected as expired.
    let script = format!(
        r#"#!/bin/sh
cat >/dev/null
python3 - '{log}' '{count}' "$@" <<'PY'
import json, pathlib, sys
log, count, args = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]), sys.argv[3:]
with log.open('a') as f:
    f.write(json.dumps(args) + '\n')
thread = None
if "resume" in args:
    if args[args.index("resume") + 1] == "th-old":
        sys.stderr.write("session th-old has expired\n")
        sys.exit(1)
else:
    fresh = int(count.read_text()) if count.exists() else 0
    count.write_text(str(fresh + 1))
    thread = ["th-old", None, "th-new"][fresh]
envelope = {{"schemaVersion": 1, "status": "success", "result": {{"outcome": "idle", "summary": "ok"}}, "error": None}}
if thread:
    print(json.dumps({{"type": "thread.started", "thread_id": thread}}))
print(json.dumps({{"type": "item.completed", "item": {{"type": "agent_message", "text": json.dumps(envelope)}}}}))
print(json.dumps({{"type": "turn.completed", "usage": {{}}}}))
PY
"#,
        log = invocations_log.display(),
        count = fresh_count.display()
    );
    fx.install_codex(&program, script);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 5");
    let now = Utc::now();

    // (continuity, conversation_ref, continuity_reason) each brief must show.
    let expected = [
        ("rebuilt", Value::Null, json!("no_saved_conversation")),
        ("resumed", json!("th-old"), Value::Null),
        ("rebuilt", Value::Null, json!("no_saved_conversation")),
        ("resumed", json!("th-new"), Value::Null),
    ];
    for (index, (continuity, reference, reason)) in expected.iter().enumerate() {
        let run = fx.cycle_run(&mandate, &format!("resident-rejected-{index}"));
        fx.update_task(
            &watched,
            TaskUpdateParams {
                status: Some(if index % 2 == 0 {
                    TaskStatus::Blocked
                } else {
                    TaskStatus::Backlog
                }),
                ..Default::default()
            },
        );
        let brief = fx.begin_cycle(&run, now + Duration::minutes(130 * index as i64));
        assert_eq!(brief["continuity"], *continuity, "cycle {index}: {brief}");
        assert_eq!(brief["conversation_ref"], *reference, "cycle {index}");
        assert_eq!(brief["continuity_reason"], *reason, "cycle {index}");
        assert!(fx.dispatch_cycle(&run, &brief).unwrap(), "cycle {index}");
        fx.write_checkpoint(
            &brief,
            &run,
            json!({"continuity": continuity, "conversation_ref": null}),
        );
        fx.finish_cycle(&run);
    }

    let calls: Vec<Vec<String>> = std::fs::read_to_string(&invocations_log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let resumed = |call: &[String], id: &str| call.windows(2).any(|pair| pair == ["resume", id]);
    // Cycle 1 fresh; cycle 2 rejected resume then fresh fallback; cycle 3
    // fresh without retrying `th-old`; cycle 4 resumes `th-new`.
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert!(calls[0].iter().all(|arg| arg != "resume"), "{calls:?}");
    assert!(resumed(&calls[1], "th-old"), "{calls:?}");
    assert!(calls[2].iter().all(|arg| arg != "resume"), "{calls:?}");
    assert!(calls[3].iter().all(|arg| arg != "resume"), "{calls:?}");
    assert!(resumed(&calls[4], "th-new"), "{calls:?}");
}

#[cfg(unix)]
#[test]
fn instructed_checkpoint_preserves_conversation_ref_across_two_resumed_cycles() {
    let fx = isolated_fixture!(
        instructed_checkpoint_preserves_conversation_ref_across_two_resumed_cycles
    );
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 5");
    let now = Utc::now();

    // Setup only: establish the live provider conversation a later cycle
    // can resume. The cycles under test below write no fresh reference.
    fx.seed_conversation(
        &mandate,
        "resident-instructed-seed",
        now,
        "conv-live",
        "Seeded the live provider conversation.",
        true,
    );

    // ORB-21467: two consecutive real dispatches each let the provider derive
    // its checkpoint from the delivered example. Before the template carried
    // conversation_ref, the first dropped it and the next brief rebuilt.
    for (index, key) in ["resident-instructed-1", "resident-instructed-2"]
        .into_iter()
        .enumerate()
    {
        let run = fx.cycle_run(&mandate, key);
        // An unchanged heartbeat-only check skips its cycle, so flip the
        // watched task to make each dispatched cycle wake on a real change.
        let status = if index % 2 == 0 {
            TaskStatus::Blocked
        } else {
            TaskStatus::Backlog
        };
        fx.update_task(
            &watched,
            TaskUpdateParams {
                status: Some(status),
                ..Default::default()
            },
        );
        let brief = fx.begin_cycle(&run, now + Duration::minutes(130 * (index as i64 + 1)));
        assert_eq!(brief["continuity"], "resumed", "cycle {index}: {brief}");
        assert_eq!(brief["conversation_ref"], "conv-live", "cycle {index}");
        let written = fx.checkpoint_as_instructed(&brief, &run);
        assert_eq!(written["checkpoint"]["continuity"], "resumed");
        assert_eq!(
            written["checkpoint"]["conversation_ref"], "conv-live",
            "ORB-21467: the dispatched checkpoint contract must preserve the live reference"
        );
        fx.finish_cycle(&run);
    }

    // The second instructed checkpoint still leaves a resumable reference.
    let run = fx.cycle_run(&mandate, "resident-instructed-3");
    fx.update_task(
        &watched,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    let brief = fx.begin_cycle(&run, now + Duration::minutes(390));
    assert_eq!(brief["continuity"], "resumed", "{brief}");
    assert_eq!(brief["conversation_ref"], "conv-live");
    fx.checkpoint_as_instructed(&brief, &run);
    fx.finish_cycle(&run);
}

/// Seeds a cycle whose checkpoint carries `conversation_ref`, then dispatches
/// the next resident cycle through a fake `codex` running `provider_body`
/// (Python; `args` is the argv). Returns the dispatch result, the argv of every
/// provider call, and the brief's continuity.
#[cfg(unix)]
fn dispatch_resumed_cycle_with_fake_codex(
    conversation_ref: &str,
    provider_body: &str,
) -> (Result<bool, String>, Vec<Vec<String>>, Value) {
    let fx = fixture();
    let bin_dir = tempfile::tempdir().unwrap();
    let program = bin_dir.path().join("codex");
    let invocations_log = bin_dir.path().join("invocations.jsonl");
    let script = format!(
        "#!/bin/sh\ncat >/dev/null\npython3 - '{log}' \"$@\" <<'PY'\nimport json, pathlib, sys\nargs = sys.argv[2:]\nwith pathlib.Path(sys.argv[1]).open('a') as f:\n    f.write(json.dumps(args) + '\\n')\n{body}\nPY\n",
        log = invocations_log.display(),
        body = provider_body
    );
    fx.install_codex(&program, script);

    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 5");
    let now = Utc::now();
    fx.seed_conversation(
        &mandate,
        "resident-resume-seed",
        now,
        conversation_ref,
        "seed",
        false,
    );

    let run2 = fx.cycle_run(&mandate, "resident-resume-under-test");
    fx.update_task(
        &watched,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    let brief2 = fx.begin_cycle(&run2, now + Duration::minutes(130));
    assert_eq!(brief2["conversation_ref"], conversation_ref);
    let outcome = fx.dispatch_cycle(&run2, &brief2);
    let calls = std::fs::read_to_string(&invocations_log)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (outcome, calls, brief2["continuity"].clone())
}

#[cfg(unix)]
#[test]
fn resumed_codex_cycle_outcomes() {
    if !super::dispatch_admission::isolated("resident_cycle::resumed_codex_cycle_outcomes") {
        return;
    }
    for (case, provider_body, successful) in [
        (
            "resumed_codex_cycle_with_a_transient_error_frame_is_not_rerun_or_rebuilt",
            r#"
envelope = {"schemaVersion": 1, "status": "success", "result": {"outcome": "idle", "summary": "ok"}, "error": None}
print(json.dumps({"type": "thread.started", "thread_id": "conv-live"}))
print(json.dumps({"type": "error", "message": "Reconnecting... 1/5"}))
print(json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": json.dumps(envelope)}}))
print(json.dumps({"type": "turn.completed", "usage": {}}))
"#,
            true,
        ),
        (
            "resumed_codex_cycle_failing_for_a_non_session_reason_is_not_rerun",
            r#"
print(json.dumps({"type": "error", "message": "unexpected status 401 Unauthorized: token has expired"}))
print(json.dumps({"type": "turn.failed", "error": {"message": "unexpected status 401 Unauthorized"}}))
sys.stderr.write("authentication failed\n")
sys.exit(1)
"#,
            false,
        ),
    ] {
        use std::io::Write;
        writeln!(std::io::stderr(), "scenario: resident_cycle::{case}").unwrap();
        let (outcome, calls, _) =
            dispatch_resumed_cycle_with_fake_codex("conv-live", provider_body);
        assert_eq!(calls.len(), 1, "{case}: the cycle was re-run: {calls:?}");
        if successful {
            assert_eq!(outcome, Ok(true), "{case}");
            assert!(
                calls[0]
                    .windows(2)
                    .any(|pair| pair == ["resume", "conv-live"]),
                "{case}: {calls:?}"
            );
        } else {
            assert_ne!(outcome, Ok(true), "{case}: the failure must surface");
        }
    }
}

/// The cycle agent runs the mandate's crew; the run's Resolved Run Crew and
/// recorded model must name that crew, not the assignment task's own field.
#[test]
fn a_cycle_run_records_the_mandate_crew_that_runs() {
    let fx = isolated_fixture!(a_cycle_run_records_the_mandate_crew_that_runs);
    let (_, mandate) = fx.watched_mandate("Ship scribe v2 slice 5");
    let run = fx.cycle_run(&mandate, "resident-cycle-crew");
    let before = fx.jobs.get_job_run(&run).unwrap().unwrap();
    assert_eq!(before.resolved_crew, None);
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["crew"], "sol", "{brief}");
    let recorded = fx.jobs.get_job_run(&run).unwrap().unwrap();
    assert_eq!(recorded.resolved_crew.as_deref(), Some("sol"));
    assert_eq!(recorded.crew_model.as_deref(), Some("test"));
}
