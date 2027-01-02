//! The resident cycle: the `resident_due` trigger fires a mandate only when
//! something it watches changed (or its heartbeat elapsed) and its cadence
//! floor allows, never while a cycle is live; core scopes a cycle's tool
//! calls to its grant; an open maintenance notice makes the cycle
//! observe-only and its closing wakes the mandate; a killed cycle leaves a
//! synthesized `incomplete` checkpoint and its recovery never repeats an
//! action the dead cycle completed.

mod accept_shortfall;
#[cfg(unix)]
mod act_route;
mod answer_triage;
mod archive_superseded;
mod assignment_lifecycle;
mod attention_read;
mod auto_task_right;
#[cfg(unix)]
mod brokered_review_attention;
mod checkpoint_history;
mod claim_recovery;
mod config_right;
mod control_admission;
mod cycle_tools;
mod deadline_expiry;
mod decision_floor;
mod drain_status_read;
mod friction_update;
mod landing;
#[cfg(unix)]
mod launch;
mod listed_start;
mod open_cap;
mod promote_held;
mod recover;
mod refresh;
mod shift_handoff;
mod standing_warn;
#[cfg(unix)]
mod task_write;
mod wake_scope;
mod warn_recheck;
mod would_wake;

use chrono::{DateTime, Duration, Utc};
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::automation::evaluate_routine;
use orbit_core::app::resident;
use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::{JobRuns, Run};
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

const TOOL_ENV: [&str; 13] = [
    "ORBIT_ACTOR",
    "ORBIT_OPERATOR",
    "ORBIT_WORKSPACE",
    "ORBIT_PLUGIN_BROKER",
    "ORBIT_MANAGED_RUN_CONTEXT",
    "ORBIT_RUN_ID",
    "ORBIT_SESSION_ID",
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
    runtime: Run,
    jobs: Arc<JobRuns>,
    /// The cycle run `as_cycle_agent` is serving, whose notice writes carry
    /// its activity binding.
    cycle_run: std::cell::RefCell<Option<String>>,
    /// The `ORBIT_WORKSPACE` selector the cycle's envelope carries, as a
    /// dispatch sets it for a registered workspace; unset unless a test
    /// needs the nested client to tell another opened workspace from its own.
    managed_workspace: std::cell::RefCell<Option<String>>,
}

impl Fixture {
    fn with_tool_env<T>(&self, overrides: &[(&str, Option<&str>)], body: impl FnOnce() -> T) -> T {
        self.env.borrow_mut().take();
        let iter = TOOL_ENV.into_iter().map(|name| {
            let val = overrides
                .iter()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| *v);
            (name, val)
        });
        let managed = orbit_common::test_env::scoped(iter);
        let result = body();
        drop(managed);
        *self.env.borrow_mut() = Some(orbit_common::test_env::unset(TOOL_ENV));
        result
    }

    fn with_cycle_environment<T>(
        &self,
        run_id: &str,
        socket: Option<&str>,
        body: impl FnOnce() -> T,
    ) -> T {
        let workspace = self.managed_workspace.borrow().clone();
        let vars = [
            ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
            ("ORBIT_RUN_ID", Some(run_id)),
            ("ORBIT_PLUGIN_BROKER", socket),
            ("ORBIT_WORKSPACE", workspace.as_deref()),
        ];
        self.with_tool_env(&vars, body)
    }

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
        let vars = [
            ("ORBIT_RUN_ID", Some(run_id)),
            ("ORBIT_AGENT_NAME", Some("claude")),
        ];
        self.with_tool_env(&vars, body)
    }

    #[cfg(unix)]
    fn as_brokered_with<T>(
        &self,
        mandate: &str,
        run_id: &str,
        policy: Option<orbit_types::workflow::ActivityToolDenyPolicy>,
        body: impl FnOnce() -> T,
    ) -> T {
        use orbit_engine::PluginBrokerHandle;
        let broker = self.with_cycle_environment(run_id, None, || {
            let env = orbit_common::Env::capture();
            let rt = orbit_core::test_support::with_runtime_env(self.runtime.clone(), env);
            resident_broker_under(&rt, mandate, run_id, policy)
        });
        let sock = broker.socket_path().to_str().unwrap();
        self.with_cycle_environment(run_id, Some(sock), body)
    }

    #[cfg(unix)]
    fn as_brokered_cycle<T>(&self, mandate: &str, run_id: &str, body: impl FnOnce() -> T) -> T {
        self.as_brokered_with(mandate, run_id, None, body)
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
        let disallow_list = self
            .shipped_cycle_policy(run_id)
            .disallow_list
            .expect("deny mode");
        let policy = orbit_types::workflow::ActivityToolDenyPolicy {
            activity: "resident_cycle".into(),
            disallow_list,
        };
        self.as_brokered_with(mandate, run_id, Some(policy), body)
    }

    /// The tool policy a dispatch of the shipped `resident_cycle` activity
    /// composes for `run_id`.
    fn shipped_cycle_policy(
        &self,
        run_id: &str,
    ) -> orbit_engine::test_support::ComposedActivityToolPolicy {
        let yaml = include_str!("../../assets/activities/resident_cycle.yaml");
        let activity = orbit_engine::load_activity_asset(yaml).unwrap();
        let orbit_types::workflow::ActivityV2Spec::AgentLoop(spec) = activity.spec.spec else {
            panic!("the cycle is an agent loop");
        };
        let host = orbit_core::test_support::EngineHost::new(&self.runtime);
        orbit_engine::test_support::composed_activity_tool_policy(
            &host,
            &spec,
            run_id,
            "resident_cycle",
            &[],
        )
        .unwrap()
    }

    fn automation_runtime(&self) -> Run {
        let rt = orbit_core::composition::from_roots(&self.global, &self.repo.join(".orbit"));
        orbit_core::runtime::with_automation_machine_identity(
            rt.unwrap(),
            Some("fixture-machine".into()),
        )
    }

    fn task(&self, title: &str) -> String {
        self.add_task(TaskAddParams {
            title: title.into(),
            ..Default::default()
        })
    }

    fn dk_task(&self, title: &str, desc: &str, crit: &str) -> String {
        self.add_task(TaskAddParams {
            title: title.into(),
            description: desc.into(),
            acceptance_criteria: vec![crit.into()],
            tags: vec!["scribe-v2".into()],
            crew: Some("dk".into()),
            ..Default::default()
        })
    }

    fn task_status(&self, id: &str) -> TaskStatus {
        task::get_task(self.runtime.stored(), id).unwrap().status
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
            "schema": "resident.mandate/v1", "goal": "Deliver the remaining scribe v2 slices",
            "exit_criteria": ["Every scribe-v2 task is done or rejected"],
            "workspaces": [self.runtime.base().workspace_id().unwrap()],
            "watch": {"tasks": [watched], "tags": ["scribe-v2"]},
            "crew": crew, "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        });
        let art = TaskArtifact::from_text("resident/mandate.json", body.to_string());
        self.update_task(
            &id,
            TaskUpdateParams {
                upsert_artifacts: vec![art],
                ..Default::default()
            },
        );
        id
    }

    fn grant(&self, mandate: &str, rights: &[&str]) {
        let ws = self.runtime.base().workspace_id().unwrap();
        let input = json!({"task_id": mandate, "add": rights, "workspaces": [ws]});
        self.operator_call("orbit.resident.grant", input);
    }

    /// A pending `resident_cycle_pipeline` run for `mandate`, as the routine
    /// admits it.
    fn cycle_run(&self, mandate: &str, key: &str) -> String {
        let res = self.jobs.insert_automation_job_run(
            "resident_cycle_pipeline",
            json!({"task_ids": [mandate]}),
            key,
        );
        let KeyedJobRunAdmission::Admitted(run) = res.unwrap() else {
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

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.global.join("orbit.db")).unwrap()
    }

    fn run_state(&self, run: &str) -> String {
        let q = "SELECT state FROM job_runs WHERE run_id = ?1";
        self.db().query_row(q, [run], |r| r.get(0)).unwrap()
    }

    fn set_run_state(&self, run: &str, state: &str) {
        let q = "UPDATE job_runs SET state = ?1 WHERE run_id = ?2";
        self.db().execute(q, [state, run]).unwrap();
    }

    fn delete_run(&self, run: &str) {
        let q = "DELETE FROM job_runs WHERE run_id = ?1";
        self.db().execute(q, [run]).unwrap();
    }

    fn agent_call(&self, tool: &str, input: Value) -> Result<Value, String> {
        let cycle = self.cycle_run.borrow().clone();
        match cycle {
            Some(run_id) if matches!(tool, "orbit.notice.post" | "orbit.notice.close") => {
                let ctx = ToolContext {
                    session_context: session(McpCapability::Agent),
                    activity_binding: Some(ActivityBinding {
                        job_run_id: run_id,
                        task_id: None,
                    }),
                    ..ToolContext::default()
                };
                orbit_core::test_support::EngineHost::new(&self.runtime)
                    .run_tool_with_context(tool, input, ctx)
                    .map_err(|error| error.to_string())
            }
            _ => call(&self.runtime, tool, input, McpCapability::Agent),
        }
    }

    fn update_in_cycle(&self, run: &str, input: Value) -> Result<Value, String> {
        self.as_cycle_agent(run, || self.agent_call("orbit.task.update", input))
    }

    fn seed_action_row(&self, mandate: &str, row: ResidentActionRow) {
        let note = serde_json::to_string(&row).unwrap();
        let params = orbit_store::contract::TaskHistoryUpdateParams {
            actor: "system".into(),
            append_history: vec![history_entry(RESIDENT_ACTION_EVENT, note, Utc::now())],
            ..Default::default()
        };
        self.runtime
            .stored()
            .stores()
            .task_history()
            .update_task_history(mandate, params)
            .unwrap();
    }

    fn latest_action_row(&self, mandate: &str, cycle: &str) -> ResidentActionRow {
        task::get_task_history(self.runtime.stored(), mandate)
            .unwrap()
            .iter()
            .filter(|e| e.event == RESIDENT_ACTION_EVENT)
            .filter_map(|e| serde_json::from_str::<ResidentActionRow>(e.note.as_deref()?).ok())
            .rfind(|row| row.cycle == cycle)
            .unwrap()
    }

    fn operator_call(&self, tool: &str, input: Value) -> Value {
        call(&self.runtime, tool, input, McpCapability::Operator).unwrap()
    }

    fn post_op_notice(&self, input: Value) -> String {
        self.operator_call("orbit.notice.post", input)["notice"]["id"]
            .as_str()
            .unwrap()
            .to_string()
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
        let yaml = include_str!("../../assets/executors/codex.yaml");
        let res: ExecutorResource = serde_yaml::from_str(yaml).unwrap();
        let mut def = res
            .spec
            .clone()
            .into_executor_def(res.metadata.name.clone());
        def.command = Some(program.to_string_lossy().into_owned());
        def.sandbox = None;
        self.runtime.stored().upsert_executor_def(&def).unwrap();
    }

    #[cfg(unix)]
    fn dispatch_cycle(&self, run: &str, brief: &Value) -> Result<bool, String> {
        use orbit_engine::{
            V2AuditWriter, V2DispatchInput, dispatch_v2_activity, load_activity_asset,
        };
        use orbit_types::workflow::activity_job::{ActivityV2Spec, Provider};
        let mut activity =
            load_activity_asset(include_str!("../../assets/activities/resident_cycle.yaml"))
                .unwrap();
        if let ActivityV2Spec::AgentLoop(ref mut spec) = activity.spec.spec {
            spec.provider = Provider::Codex;
            spec.crew_name = Some("sol".into());
        }
        let dir = tempfile::tempdir().unwrap();
        let db = orbit_store::Store::open_in_memory().unwrap();
        let sink =
            V2AuditWriter::with_disk_sinks(dir.path(), db, "ws_test", run, "codex:test", None);
        let host = orbit_core::test_support::EngineHost::new(&self.runtime);
        let input = V2DispatchInput {
            activity_name: "resident_cycle",
            spec: &activity.spec.spec,
            fs_profile: None,
            input: json!({"brief": brief, "crew": "sol"}),
            audit: sink.unwrap(),
            run_id: run,
            host: Some(&host),
        };
        dispatch_v2_activity(input)
            .map(|o| o.success)
            .map_err(|e| e.to_string())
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
        use orbit_store::CoordinatedWorkspaceBackends;
        use orbit_store::contract::TaskHistoryUpdateParams;
        use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
        let reg = TaskRegistryStore::open(&task_registry_path(&self.runtime.base().global_root()))
            .unwrap();
        let ws = self.runtime.base().workspace_id().unwrap();
        let db = self.runtime.stored().sqlite_store().unwrap();
        let backends =
            CoordinatedWorkspaceBackends::workspace_coordinated_backends(reg, ws, db).unwrap();
        let params = TaskHistoryUpdateParams {
            actor: "system".into(),
            append_history: vec![history_entry(event, note, at)],
            ..Default::default()
        };
        backends
            .task
            .history
            .update_task_history(id, params)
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
        runtime: &Run,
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
# Interpret the dispatched example's placeholder syntax; ORB-21467: omitted fields stay omitted.
contract, = re.findall(r'`(\{{"task_id":.*?\}})`', envelope["instruction"], re.S)
def sub(m):
    e = m.group(1)
    if e.startswith("brief."):
        v = brief
        for p in e.removeprefix("brief.").removesuffix(" or null").split("."): v = v.get(p)
        return json.dumps(v)
    return json.dumps("Checkpoint from dispatched instructions.")
call = json.loads(re.sub(r'"?<([^<>]+)>"?', sub, contract.replace("[...]", "[]")))
call["record"]["outcome"] = "idle"
call["record"]["next_wake"]["not_before"] = (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=2)).isoformat()
pathlib.Path({req}).write_text(json.dumps({{"args": sys.argv[1:], "call": call}}))
print(json.dumps({{"schemaVersion": 1, "status": "success", "result": {{"outcome": "idle"}}, "error": None}}))
"#,
            req = serde_json::to_string(&request_path).unwrap(),
        );
        self.install_codex(&provider_dir.path().join("codex"), script);
        assert!(
            self.dispatch_cycle(run, brief).unwrap(),
            "ORB-21467: provider must run contract"
        );
        let req: Value = serde_json::from_slice(&std::fs::read(request_path).unwrap()).unwrap();
        let args: Vec<String> = serde_json::from_value(req["args"].clone()).unwrap();
        let cid = brief["conversation_ref"].as_str().unwrap();
        assert!(
            has_resume(&args, cid),
            "ORB-21467: provider must resume the live conversation: {args:?}"
        );
        self.as_cycle_agent(run, || {
            self.agent_call("orbit.resident.checkpoint", req["call"].clone())
                .unwrap()
        })
    }

    fn seed_live(&self, mandate: &str, key: &str, now: DateTime<Utc>, assert_rebuilt: bool) {
        let run = self.cycle_run(mandate, key);
        let brief = self.begin_cycle(&run, now);
        assert!(
            !assert_rebuilt
                || (brief["continuity"] == "rebuilt" && brief["conversation_ref"].is_null())
        );
        let due_at = now + Duration::hours(2) + Duration::minutes(1);
        let wake = json!({"reason": "heartbeat", "not_before": due_at});
        self.write_checkpoint(
            &brief,
            &run,
            json!({"notes": "Seeded.", "next_wake": wake, "conversation_ref": "conv-live"}),
        );
        self.finish_cycle(&run);
    }

    /// Admit a cycle run, begin its observe phase, and assert `cycle_count == 1`.
    fn start_cycle(&self, mandate: &str, key: &str, at: DateTime<Utc>) -> (String, Value) {
        let run = self.cycle_run(mandate, key);
        let brief = self.begin_cycle(&run, at);
        assert_eq!(brief["cycle_count"], 1, "{brief}");
        (run, brief)
    }

    /// One complete cycle: observe, the agent's checkpoint, finalize.
    fn complete_cycle(&self, mandate: &str, key: &str) -> Value {
        let (brief, finished) = self.complete_cycle_at(mandate, key, Utc::now());
        assert_eq!(finished["synthesized"], false, "{finished}");
        brief
    }

    fn complete_cycle_at(&self, mandate: &str, key: &str, at: DateTime<Utc>) -> (Value, Value) {
        let (run, brief) = self.start_cycle(mandate, key, at);
        self.checkpoint(&brief, &run);
        let finished = resident::finish_resident_cycle(&self.runtime, &run).unwrap();
        self.stop_run(&run, JobRunState::Success);
        (brief, finished)
    }

    fn comment_count(&self, task_id: &str) -> usize {
        task::get_task_comments(self.runtime.stored(), task_id)
            .unwrap()
            .len()
    }

    fn incomplete_synth(
        &self,
        mandate: &str,
        dead_cycle: &str,
    ) -> orbit_types::workflow::ResidentCheckpoint {
        let synth = self
            .checkpoints(mandate)
            .into_iter()
            .rfind(|c| c.cycle == dead_cycle)
            .expect("synthesized checkpoint");
        assert_eq!(synth.outcome, "incomplete");
        assert!(synth.error.is_some());
        synth
    }

    fn live_cycle(&self, mandate: &str) -> Value {
        resident::show_resident_mandate(&self.runtime, mandate).unwrap()["live_cycle"].clone()
    }

    fn checkpoints(&self, mandate: &str) -> Vec<orbit_types::workflow::ResidentCheckpoint> {
        task::get_task_comments(self.runtime.stored(), mandate)
            .unwrap()
            .into_iter()
            .filter_map(|c| match ResidentComment::parse(&c.message).ok()? {
                ResidentComment::Checkpoint(record) => Some(*record),
                _ => None,
            })
            .collect()
    }

    fn set_watched_status(&self, watched: &str, status: TaskStatus) {
        self.update_task(
            watched,
            TaskUpdateParams {
                status: Some(status),
                ..Default::default()
            },
        );
    }

    fn worktree_path(&self, brief: &Value, label: &str) -> PathBuf {
        let path = brief["workspace_path"]
            .as_str()
            .unwrap_or_else(|| panic!("{label}: a due cycle names its managed worktree: {brief}"));
        PathBuf::from(path)
    }

    fn finish_keeping_worktree(
        &self,
        run: &str,
        wt: &std::path::Path,
        file: &str,
        contents: &str,
        needles: &[&str],
        label: &str,
    ) {
        let fin = resident::finish_resident_cycle(&self.runtime, run).unwrap();
        assert_eq!(fin["finalized"], true, "{label}: {fin}");
        for needle in needles {
            assert_err_contains(&fin, "worktree_removal_error", needle, label);
        }
        assert_kept_file(wt, file, contents, label);
    }

    fn lock_worktree(&self, worktree: &std::path::Path, reason: &str, label: &str) {
        std::fs::write(worktree.join("investigation.txt"), "keep-this").unwrap();
        let args = [
            "worktree",
            "lock",
            "--reason",
            reason,
            worktree.to_str().unwrap(),
        ];
        let st = crate::git_test_support::command()
            .args(args)
            .current_dir(&self.repo)
            .status()
            .unwrap();
        assert!(st.success(), "{label}: git worktree lock");
    }

    fn assert_worktree_listed(&self, worktree: &std::path::Path, label: &str) {
        let listed = git_in(&self.repo, &["worktree", "list", "--porcelain"]);
        let needle = worktree.display().to_string();
        assert!(listed.contains(&needle), "{label}: {listed}");
    }

    fn raise_choice(&self, id: &str, q: &str, rec: (&str, &str), alt: (&str, &str)) -> String {
        let opts = json!([
            {"label": rec.0, "consequence": rec.1, "recommended": true},
            {"label": alt.0, "consequence": alt.1},
        ]);
        let inp = json!({"task_id": id, "model": "codex", "question": q, "options": opts});
        orbit_core::adapter::tool_execution::run_tool(&self.runtime, "orbit.decision.raise", inp)
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn answer_decision(&self, id: &str, choice: &str, note: Option<&str>) {
        task::answer_decision_request_as_human(
            &self.runtime,
            id,
            choice,
            note.map(str::to_string),
            "human:daniel".into(),
            Some("cli".into()),
        )
        .unwrap();
    }

    fn post_notice(
        &self,
        kind: &str,
        title: &str,
        key: &str,
        linked: Option<&str>,
    ) -> Result<Value, String> {
        let mut input = json!({"kind": kind, "title": title, "dedupe_key": key});
        if let Some(id) = linked {
            input["linked_task"] = json!(id);
        }
        self.agent_call("orbit.notice.post", input)
    }

    fn notice_at<T>(&self, run: &str, at: DateTime<Utc>, body: impl FnOnce() -> T) -> T {
        orbit_core::test_support::with_notice_post_time(at, || self.as_cycle_agent(run, body))
    }

    fn assert_notices_open<'a>(
        &self,
        posts: impl IntoIterator<Item = &'a Value>,
        mandate: Option<&str>,
    ) {
        for post in posts {
            let shown =
                self.operator_call("orbit.notice.show", json!({"id": post["notice"]["id"]}));
            assert_eq!(shown["notice"]["status"], "open", "{shown}");
            if let Some(mandate) = mandate {
                assert_eq!(shown["notice"]["title"], post["notice"]["title"]);
                assert_eq!(shown["notice"]["reports"]["count"], 1);
                assert_eq!(shown["notice"]["author"]["task_id"], mandate);
            }
        }
    }

    fn assert_already_done(
        &self,
        run: &str,
        input: Value,
        expected_key: Option<&str>,
        watched: &str,
        comments: usize,
        label: &str,
    ) {
        let res = self.update_in_cycle(run, input).unwrap();
        assert_eq!(res["resident_action"], "already_done", "{label}: {res}");
        if let Some(key) = expected_key {
            assert_eq!(res["key"], key, "{label}: {res}");
        }
        assert_eq!(self.comment_count(watched), comments, "{label}: repeated");
    }

    /// The mandates a clock tick at `now` would admit or hold as due.
    fn due_mandates(&self, now: DateTime<Utc>) -> Vec<String> {
        let due = evaluate_routine(&self.automation_runtime(), &routine(), true, now).unwrap();
        due.state
            .and_then(|s| s.members)
            .map(|m| m.pending.into_keys().collect())
            .unwrap_or_default()
    }

    fn would_fire(&self, now: DateTime<Utc>) -> bool {
        let due = evaluate_routine(&self.automation_runtime(), &routine(), true, now).unwrap();
        due.reason == "would_fire"
    }
}

fn fixture() -> Fixture {
    fixture_at("repo")
}

fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let out = crate::git_test_support::command()
        .args([
            "-c",
            "user.name=Orbit Test",
            "-c",
            "user.email=orbit-test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A fixture whose workspace root directory is named `repo_dir`.
fn fixture_at(repo_dir: &str) -> Fixture {
    crate::scenarios::require_isolated_mutable_fixture("resident_cycle::fixture");
    let env = std::cell::RefCell::new(Some(orbit_common::test_env::unset(TOOL_ENV)));
    let _root = TempDir::new_in(crate::fixture_root::bulk_root()).unwrap();
    orbit_common::test_env::harden_dir_chain(_root.path(), "global/state");
    let (global, repo) = (_root.path().join("global"), _root.path().join(repo_dir));
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    std::fs::write(repo.join(".orbit/config.toml"), CONFIG).unwrap();
    std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
    git_in(&repo, &["init", "-q", "-b", "main"]);
    git_in(&repo, &["add", "."]);
    git_in(&repo, &["commit", "-qm", "seed"]);
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
    let ws = runtime.base().workspace_id().unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(runtime.stored().sqlite_store().unwrap(), ws);
    Fixture {
        env,
        _root,
        global,
        repo,
        runtime,
        jobs,
        cycle_run: Default::default(),
        managed_workspace: Default::default(),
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

fn dispatch_tool(
    runtime: &Run,
    tool: &str,
    input: Value,
    entry_point: ToolEntryPoint,
    session_context: ToolSessionContext,
) -> Result<Value, String> {
    let env = orbit_common::Env::capture();
    dispatch_tool_in(runtime, env, tool, input, entry_point, session_context)
}

fn dispatch_tool_in(
    runtime: &Run,
    env: orbit_common::Env,
    tool: &str,
    input: Value,
    entry_point: ToolEntryPoint,
    session_context: ToolSessionContext,
) -> Result<Value, String> {
    let (tool, input) = orbit_types::tool::tool_family_call(tool, input);
    let rt = orbit_core::test_support::with_runtime_env(runtime.clone(), env.clone());
    let tc = orbit_core::adapter::command::ToolCommandCall {
        name: &tool,
        input,
        agent_override: None,
        model_override: None,
        entry_point,
        session_context,
    };
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
        &rt, &env, tc,
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

pub(super) fn call(
    runtime: &Run,
    tool: &str,
    input: Value,
    capability: McpCapability,
) -> Result<Value, String> {
    // MCP names a family action through its family.
    let ctx = session(capability);
    dispatch_tool(runtime, tool, input, ToolEntryPoint::Mcp, ctx)
}

/// An agent's MCP call under `env`, for a fixture whose own environment guard
/// already holds the process environment.
pub(super) fn agent_call_in(
    runtime: &Run,
    env: orbit_common::Env,
    tool: &str,
    input: Value,
) -> Result<Value, String> {
    let ctx = session(McpCapability::Agent);
    dispatch_tool_in(runtime, env, tool, input, ToolEntryPoint::Mcp, ctx)
}

/// The local `orbit tool run` route a resident shell uses: no session
/// capabilities, so authority is the process envelope, and the family name
/// is what the caller sends.
pub(super) fn call_cli(runtime: &Run, tool: &str, input: Value) -> Result<Value, String> {
    let ctx = ToolSessionContext {
        transport: Some(McpTransport::Local),
        ..Default::default()
    };
    dispatch_tool(runtime, tool, input, ToolEntryPoint::Cli, ctx)
}

#[cfg(unix)]
pub(super) fn resident_test_broker(
    runtime: &Run,
    mandate: &str,
    run_id: &str,
) -> orbit_core::runtime::plugin::broker::PluginBroker {
    resident_broker_under(runtime, mandate, run_id, None)
}

fn history_entry(event: &str, note: String, at: DateTime<Utc>) -> TaskHistoryEntry {
    TaskHistoryEntry {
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
    }
}

#[cfg(unix)]
fn has_resume(args: &[String], id: &str) -> bool {
    args.windows(2).any(|p| p == ["resume", id])
}

/// A cycle broker enforcing `deny_policy` the way a deny-mode dispatch hands
/// it over (no allowlist), or the hand-built allowlist when `None`.
#[cfg(unix)]
fn resident_broker_under(
    runtime: &Run,
    mandate: &str,
    run_id: &str,
    deny_policy: Option<orbit_types::workflow::ActivityToolDenyPolicy>,
) -> orbit_core::runtime::plugin::broker::PluginBroker {
    use orbit_engine::PluginBrokerRun;
    use orbit_tools::plugin::BrokeredCaller;
    use orbit_types::policy::ResolvedFsProfile;
    let hand_built: Vec<String> = concat!(
        "orbit.workflow:ship,orbit.workflow:land,orbit.workflow:refresh,",
        "orbit.task.recover:repilot,orbit.task.recover:requeue,",
        "orbit.task.recover:resume_delivery,orbit.task.recover:recover_claim,",
        "orbit.decision.answer,orbit.decision:raise,orbit.config.set"
    )
    .split(',')
    .map(String::from)
    .collect();
    let allowed_tools = if deny_policy.is_some() {
        Vec::new()
    } else {
        hand_built
    };
    let fs_profile = ResolvedFsProfile {
        name: "test".into(),
        read: vec![],
        modify: vec![],
        skip_rustdoc_env_pages: false,
    };
    let run = PluginBrokerRun {
        envelope: orbit_engine::test_support::managed_run_envelope(run_id, Some(mandate)),
        run_id: run_id.into(),
        job_run_id: Some(run_id.into()),
        task_id: Some(mandate.into()),
        activity_name: "resident_cycle".into(),
        agent_name: Some("codex".into()),
        model_name: None,
        workspace: Some(runtime.base().workspace_id().unwrap()),
        allowed_tools,
        tool_deny_policy: deny_policy,
        caller: BrokeredCaller {
            worktree: std::env::current_dir().unwrap(),
            fs_profile,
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

fn expect_cap(res: Result<Value, String>, msg: &str, check_reason: bool) {
    let err = res.expect_err(msg);
    assert!(err.starts_with("notice_limit_exceeded"), "{msg}: {err}");
    if check_reason {
        assert!(err.contains("max_open_per_resident"), "{msg}: {err}");
    }
}

fn post_warn(fx: &Fixture, prefix: &str, watched: &str, i: usize) -> Result<Value, String> {
    let k = format!("{prefix}blocker-{i}");
    fx.post_notice("warn", &format!("Blocker {i}"), &k, Some(watched))
}

fn resident_notice_cap_scenarios() {
    let setup = |title: &str, key: &str, t: DateTime<Utc>| {
        let fx = fixture();
        let (w, m) = fx.watched_mandate(title);
        fx.grant(&m, &["dispatch"]);
        let pfx = orbit_types::record::resident_notice_key_prefix(&m);
        let skey = orbit_types::record::resident_status_notice_key(&m);
        let (run, brief) = fx.start_cycle(&m, key, t);
        (fx, w, m, pfx, skey, run, brief)
    };
    let warns = |fx: &Fixture, pfx: &str, w: &str, r: std::ops::Range<usize>| -> Vec<Value> {
        r.map(|i| post_warn(fx, pfx, w, i).unwrap()).collect()
    };
    let post_st = |fx: &Fixture, t: &str, k: &str| fx.post_notice("info", t, k, None).unwrap();
    let created = |v: &[Value]| v.iter().all(|p| p["outcome"] == "created");

    let now = Utc::now();
    let (fx, w, m, pfx, skey, run, brief) =
        setup("Resident warning cap", "resident-notice-open-cap", now);
    let (ws, st, tenth, over) = fx.notice_at(&run, now, || {
        let ws = warns(&fx, &pfx, &w, 0..9);
        let st = post_st(&fx, "Watching work", &skey);
        let tenth = post_warn(&fx, &pfx, &w, 9).unwrap();
        (ws, st, tenth, post_warn(&fx, &pfx, &w, 10))
    });
    assert!(ws.len() == 9 && created(&ws) && st["outcome"] == "created");
    assert!(st["notice"]["kind"] == "info" && tenth["outcome"] == "created");
    expect_cap(over, "the eleventh blocker warning must be refused", false);
    fx.assert_notices_open(ws.iter().chain([&st, &tenth]), Some(&m));
    assert_eq!(fx.task_status(&w), TaskStatus::Proposed);
    assert_eq!(fx.task_status(&m), TaskStatus::InProgress);
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
    drop(fx);

    let t0 = Utc::now();
    let (fx, w, m, pfx, skey, run1, brief1) = setup(
        "Resident expired status cap",
        "resident-notice-expired-status-1",
        t0,
    );
    let (first_st, ws) = fx.notice_at(&run1, t0, || {
        let st = post_st(&fx, "Watching work", &skey);
        (st, warns(&fx, &pfx, &w, 0..10))
    });
    assert!(first_st["outcome"] == "created" && ws.len() == 10 && created(&ws));
    let hb =
        |t| json!({"next_wake": {"reason": "heartbeat", "not_before": t + Duration::hours(2)}});
    fx.write_checkpoint(&brief1, &run1, hb(t0));
    fx.finish_cycle(&run1);

    let t1 = t0 + Duration::hours(5);
    let exp: DateTime<Utc> =
        serde_json::from_value(first_st["notice"]["expires_at"].clone()).unwrap();
    assert!(exp < t1, "initial status line expired at t1: {first_st}");
    let (run2, brief2) = fx.start_cycle(&m, "resident-notice-expired-status-2", t1);
    let (rec, over_w, over_i) = fx.notice_at(&run2, t1, || {
        let rec = post_st(&fx, "Still watching blockers", &skey);
        let oi = fx.post_notice("info", "Extra info", &format!("{pfx}extra-info"), None);
        (rec, post_warn(&fx, &pfx, &w, 10), oi)
    });
    assert!(rec["outcome"] == "created" && rec["notice"]["kind"] == "info");
    assert_ne!(rec["notice"]["id"], first_st["notice"]["id"], "new row");
    assert!(rec["notice"]["dedupe_key"] == skey && rec["notice"]["reports"]["count"] == 1);
    expect_cap(over_w, "eleventh warn notice refused", true);
    expect_cap(over_i, "eleventh info notice refused", true);
    fx.assert_notices_open(ws.iter().chain([&rec]), None);
    fx.write_checkpoint(&brief2, &run2, hb(t1));
    fx.finish_cycle(&run2);
}

fn assert_err_contains(val: &Value, field: &str, needle: &str, case: &str) {
    let err = val[field]
        .as_str()
        .unwrap_or_else(|| panic!("{case}: {val}"));
    assert!(err.contains(needle), "{case}: {err}");
}

fn assert_kept_file(dir: &std::path::Path, file: &str, expected: &str, case: &str) {
    assert_eq!(
        std::fs::read_to_string(dir.join(file)).unwrap(),
        expected,
        "{case}"
    );
}

fn managed_worktree_launch_scenarios() {
    let fx = fixture();
    let head = || git_in(&fx.repo, &["rev-parse", "HEAD"]);
    let old_head = head();
    git_in(&fx.repo, &["commit", "--allow-empty", "-qm", "integration"]);
    let integration = head();
    git_in(
        &fx.repo,
        &["update-ref", "refs/remotes/origin/main", &integration],
    );
    git_in(&fx.repo, &["checkout", "--detach", "-q", &old_head]);
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let (run, brief) = fx.start_cycle(&mandate, "resident-cycle-worktree", Utc::now());

    let wt = fx.worktree_path(&brief, "worktree-launch");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let owner_record = fx
            .repo
            .join(format!(".orbit/state/resident-cycle-worktree-owners/{run}"));
        let mode = std::fs::metadata(&owner_record)
            .expect("owner record metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "owner record must be owner-only");
    }
    let expected_wt = fx
        .repo
        .join(format!(".orbit/state/worktrees/resident-{run}"))
        .canonicalize()
        .unwrap();
    assert!(
        wt == expected_wt && wt.join(".git").exists(),
        "linked worktree: {wt:?}"
    );
    assert_eq!(git_in(&wt, &["rev-parse", "HEAD"]), integration);
    assert_eq!(brief["worktree_sha"], integration);
    assert_eq!(head(), old_head, "primary checkout stays put");

    std::fs::write(wt.join("resume-scratch.txt"), "keep-this").unwrap();
    git_in(&fx.repo, &["update-ref", "-d", "refs/remotes/origin/main"]);
    git_in(&fx.repo, &["branch", "-D", "main"]);
    let resumed = fx.begin_cycle(&run, Utc::now());
    assert_eq!(
        resumed["workspace_path"],
        json!(wt.to_str().unwrap()),
        "{resumed}"
    );
    assert_kept_file(&wt, "resume-scratch.txt", "keep-this", "resume");
    assert!(resumed["worktree_sha"] == integration && head() == old_head);

    fx.checkpoint(&brief, &run);
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert!(!wt.exists(), "finalize removes managed worktree");
    drop(fx);

    let fx = fixture();
    let head = git_in(&fx.repo, &["rev-parse", "HEAD"]);
    git_in(&fx.repo, &["checkout", "--detach", "-q"]);
    git_in(&fx.repo, &["branch", "-D", "main"]);
    let (_, mandate) = fx.watched_mandate("Missing base");
    let run = fx.cycle_run(&mandate, "resident-missing-base");
    let brief = fx.begin_cycle(&run, Utc::now());
    assert!(
        brief["workspace_path"].is_null() && brief["worktree_sha"].is_null(),
        "{brief}"
    );
    assert_err_contains(&brief, "worktree_error", "integration base", "missing base");
    assert_eq!(git_in(&fx.repo, &["rev-parse", "HEAD"]), head);
    fx.finish_cycle(&run);
}

/// [ORB-24301] [ORB-24317] Dead predecessor worktrees are discarded (or kept
/// and reported when locked), and finalize preserves locked registered
/// worktrees under both ordinary and multiline roots.
fn locked_resident_worktree_scenarios() {
    for locked in [false, true] {
        let case = if locked {
            "withheld-locked"
        } else {
            "withheld-unlocked"
        };
        let fx = fixture();
        let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
        let start = Utc::now();
        let (first, brief) = fx.start_cycle(&mandate, &format!("{case}-1"), start);
        let wt = fx.worktree_path(&brief, case);
        assert!(wt.join(".git").exists(), "{case}: launch exists");
        if locked {
            fx.lock_worktree(&wt, "preserve predecessor investigation", case);
        }
        fx.stop_run(&first, JobRunState::Failed);

        let next = fx.cycle_run(&mandate, &format!("{case}-2"));
        let withheld = fx.begin_cycle(&next, start + Duration::minutes(1));
        assert_eq!(withheld["cycle_count"], 0, "{case}: {withheld}");
        if locked {
            assert_err_contains(
                &withheld,
                "worktree_removal_error",
                "cannot remove a locked working tree",
                case,
            );
            assert_kept_file(&wt, "investigation.txt", "keep-this", case);
            fx.assert_worktree_listed(&wt, case);
        } else {
            assert_eq!(
                withheld["skip_reason"], "cadence_floor",
                "{case}: {withheld}"
            );
            assert!(!wt.exists(), "{case}: withheld observe discards worktree");
        }
    }

    let cases = [
        ("ordinary", "repo", "preserve cycle investigation"),
        (
            "multiline",
            "multi\nline repo",
            "keep this\ncycle investigation",
        ),
    ];
    for (label, repo_dir, reason) in cases {
        let fx = fixture_at(repo_dir);
        let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
        let (run, brief) = fx.start_cycle(&mandate, "resident-cycle-locked-root", Utc::now());
        let wt = fx.worktree_path(&brief, label);
        assert_eq!(wt.to_str().unwrap().contains('\n'), label == "multiline");
        fx.lock_worktree(&wt, reason, label);

        let mut needles = vec![
            "refused to remove registered resident cycle worktree",
            "cannot remove a locked working tree",
        ];
        if label == "ordinary" {
            needles.push(reason);
            fx.assert_worktree_listed(&wt, label);
        }
        fx.finish_keeping_worktree(&run, &wt, "investigation.txt", "keep-this", &needles, label);
        assert!(wt.join(".git").exists(), "{label}: still a checkout");
    }
}

/// [ORB-24317] A preexisting directory or foreign worktree at `resident-<run>`
/// is not this run's interrupted checkout: observe and finalize preserve it.
fn preexisting_resident_worktree_scenarios() {
    let cases = [
        ("dir", "not-ours", "preserve", true, false),
        ("git", "investigation.txt", "not-ours", false, false),
        ("worktree", "investigation.txt", "preserve", true, true),
    ];
    for (kind, file, contents, check_finalize, check_listed) in cases {
        let fx = fixture();
        let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
        let run = fx.cycle_run(&mandate, &format!("preexisting-{kind}"));
        let planted = fx
            .repo
            .join(format!(".orbit/state/worktrees/resident-{run}"));
        match kind {
            "dir" => std::fs::create_dir_all(&planted).unwrap(),
            "git" => std::fs::create_dir_all(planted.join(".git")).unwrap(),
            _ => {
                std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
                git_in(
                    &fx.repo,
                    &[
                        "worktree",
                        "add",
                        "--detach",
                        planted.to_str().unwrap(),
                        "HEAD",
                    ],
                );
            }
        }
        std::fs::write(planted.join(file), contents).unwrap();

        let brief = fx.begin_cycle(&run, Utc::now());
        assert_eq!(brief["cycle_count"], 1, "{kind}: {brief}");
        assert!(brief["workspace_path"].is_null(), "{kind}: {brief}");
        assert_err_contains(&brief, "worktree_error", "preserved", kind);
        assert_kept_file(&planted, file, contents, kind);
        if check_finalize {
            fx.finish_keeping_worktree(&run, &planted, file, contents, &["preserved"], kind);
        }
        if check_listed {
            fx.assert_worktree_listed(&planted, kind);
        }
    }
}

/// Re-run `test` alone in a child whose `git` rejects
/// `worktree list --porcelain -z` the way Git 2.34 does (exit 129,
/// `unknown switch` for `z`) and delegates every other invocation to the
/// real Git, so the resident worktree lookup must fall back to
/// line-delimited `--porcelain`. The shim logs each argv it receives.
#[cfg(unix)]
fn enter_legacy_git_worktree_child(test: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let module = module_path!()
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module_path!());
    let exact_test = format!("{module}::{test}");
    if std::env::var("ORBIT_TEST_RESIDENT_LEGACY_GIT_CHILD")
        .ok()
        .as_deref()
        == Some(&exact_test)
    {
        return true;
    }

    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("legacy git shim directory");
    let args_capture = temp.path().join("args");
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("real git on PATH");
    let quote =
        |value: &std::path::Path| format!("'{}'", value.to_string_lossy().replace('\'', "'\"'\"'"));
    let git = temp.path().join("git");
    std::fs::write(
        &git,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> {args}
case "$*" in
  *"worktree list --porcelain -z"*|*"worktree list -z --porcelain"*)
    printf '%s\n' "error: unknown switch \`z'" >&2
    exit 129
    ;;
esac
exec {real} "$@"
"#,
            args = quote(&args_capture),
            real = quote(&real_git),
        ),
    )
    .expect("write legacy git shim");
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))
        .expect("make legacy git shim executable");

    let mut paths = vec![temp.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut child = Command::new(std::env::current_exe().expect("test executable"));
    orbit_common::test_env::clear_inherited_authority(|name| {
        child.env_remove(name);
    });
    child
        .args(["--exact", &exact_test, "--nocapture", "--test-threads=1"])
        .env("ORBIT_TEST_RESIDENT_LEGACY_GIT_CHILD", &exact_test)
        .env("ORBIT_TEST_RESIDENT_LEGACY_GIT_ARGS", &args_capture)
        .env(
            "PATH",
            std::env::join_paths(paths).expect("legacy git PATH"),
        );
    let logs = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("legacy git child logs");
    let output = orbit_common::test_env::run_child_test(&mut child, &exact_test, logs.path());
    orbit_common::test_env::assert_child_test_passed(
        &exact_test,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    false
}

/// The resident worktree lookup routes through `list_worktrees`: Git 2.34
/// has no `worktree list -z`, so registration checks must fall back to
/// line-delimited `--porcelain`, while an ambiguous legacy listing (a
/// worktree path holding a newline) still fails closed as preserved.
#[cfg(unix)]
#[test]
fn resident_worktree_lookup_falls_back_to_legacy_worktree_list_without_z() {
    if !super::dispatch_admission::isolated(
        "resident_cycle::resident_worktree_lookup_falls_back_to_legacy_worktree_list_without_z",
    ) {
        return;
    }
    if !enter_legacy_git_worktree_child(
        "resident_worktree_lookup_falls_back_to_legacy_worktree_list_without_z",
    ) {
        return;
    }

    // Ordinary paths: resume and finalize both list worktrees through the
    // legacy fallback under the Git 2.34 shim.
    let fx = fixture();
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let (run, brief) = fx.start_cycle(&mandate, "legacy-git-worktree", Utc::now());
    let wt = fx.worktree_path(&brief, "legacy-git");
    assert!(wt.join(".git").exists(), "launch created its worktree");

    let resumed = fx.begin_cycle(&run, Utc::now());
    assert_eq!(
        resumed["workspace_path"],
        json!(wt.to_str().unwrap()),
        "legacy listing must resolve the registered worktree: {resumed}"
    );
    assert!(
        resumed["worktree_error"].is_null(),
        "legacy listing must not refuse the registered worktree: {resumed}"
    );

    fx.checkpoint(&brief, &run);
    let fin = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert!(
        fin["worktree_removal_error"].is_null(),
        "finalize must remove through the legacy listing: {fin}"
    );
    assert!(!wt.exists(), "finalize removes the managed worktree");

    // The shim saw the modern `-z` attempt first, then the legacy retry.
    let args_capture = std::path::PathBuf::from(
        std::env::var_os("ORBIT_TEST_RESIDENT_LEGACY_GIT_ARGS").expect("shim argv log path"),
    );
    let calls = std::fs::read_to_string(&args_capture).expect("shim argv log");
    let saw_z_attempt = calls
        .lines()
        .any(|line| line.contains("worktree list --porcelain -z"));
    let saw_legacy_retry = calls
        .lines()
        .any(|line| line.contains("worktree list --porcelain") && !line.contains("-z"));
    assert!(
        saw_z_attempt && saw_legacy_retry,
        "lookup must try -z then fall back to legacy --porcelain:\n{calls}"
    );
    drop(fx);

    // A newline in the managed worktree's path makes the legacy listing
    // ambiguous, so the lookup fails closed and preserves the worktree.
    let fx = fixture_at("multi\nline repo");
    let (_watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let run = fx.cycle_run(&mandate, "legacy-git-ambiguous");
    let brief = fx.begin_cycle(&run, Utc::now());
    let wt = fx
        .repo
        .join(format!(".orbit/state/worktrees/resident-{run}"));
    assert!(
        wt.join(".git").exists(),
        "launch created its worktree: {brief}"
    );

    let resumed = fx.begin_cycle(&run, Utc::now());
    assert!(resumed["workspace_path"].is_null(), "{resumed}");
    assert_err_contains(
        &resumed,
        "worktree_error",
        "preserved resident cycle worktree path",
        "legacy ambiguous",
    );
    assert_err_contains(
        &resumed,
        "worktree_error",
        "cannot decode legacy git worktree list",
        "legacy ambiguous",
    );
    assert!(wt.join(".git").exists(), "ambiguous listing preserves it");

    let fin = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert_err_contains(
        &fin,
        "worktree_removal_error",
        "preserved resident cycle worktree path",
        "legacy ambiguous finalize",
    );
    assert!(wt.join(".git").exists(), "finalize preserves it too");
}

#[test]
fn inside_a_live_cycle_only_a_persons_exact_label_wakes_the_mandate() {
    let fx = isolated_fixture!(inside_a_live_cycle_only_a_persons_exact_label_wakes_the_mandate);
    let cases = [
        ("humanoid-bot", false),
        ("human:", false),
        ("codex", false),
        ("human", true),
        ("human:daniel", true),
    ];
    for (index, (label, wakes)) in cases.into_iter().enumerate() {
        // A mandate of its own, so its first cycle is due now. The comment
        // goes on the mandate: any change to a watched task wakes.
        let (_, mandate) = fx.watched_mandate(&format!("Ship slice {index}"));
        let key = format!("resident-cycle-live-{index}");
        let (run, brief) = fx.start_cycle(&mandate, &key, Utc::now());
        let comment = TaskUpdateParams {
            comment: Some(format!("Note {index}.")),
            ..Default::default()
        };
        task::update_task_as_human(&fx.runtime, &mandate, comment, label.into()).unwrap();
        fx.checkpoint(&brief, &run);
        resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
        fx.stop_run(&run, JobRunState::Success);
        let later = Utc::now() + Duration::minutes(11);
        assert_eq!(
            fx.due_mandates(later).contains(&mandate),
            wakes,
            "comment by `{label}`"
        );
    }
}

#[test]
fn a_mandate_fires_only_on_change_after_its_floor_and_never_beside_a_live_cycle() {
    let fx = isolated_fixture!(
        a_mandate_fires_only_on_change_after_its_floor_and_never_beside_a_live_cycle
    );
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let now = Utc::now();
    let t = |m| now + Duration::minutes(m);
    assert!(fx.would_fire(t(2)), "a mandate that never cycled is due");
    fx.complete_cycle(&mandate, "resident-cycle-1");
    for minutes in [1, 11, 60] {
        assert!(!fx.would_fire(t(minutes)), "no run at +{minutes}m");
    }

    let narrow = TaskUpdateParams {
        description: Some("Narrowed to the export path.".into()),
        ..Default::default()
    };
    fx.update_task(&watched, narrow);
    assert!(!fx.would_fire(t(5)), "the floor holds it");
    let later = t(11);
    let due = evaluate_routine(&fx.automation_runtime(), &routine(), true, later).unwrap();
    assert_eq!(
        due.reason, "would_fire",
        "due once the floor allows: {due:?}"
    );

    let quiet = fx.mandate(&watched);
    fx.complete_cycle(&quiet, "resident-cycle-quiet");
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

    let asked = fx.dk_task(
        "Choose the export format",
        "Daniel decides.",
        "A format is chosen",
    );
    let asking = fx.mandate(&asked);
    let req_id = fx.raise_choice(
        &asked,
        "Which export format ships first?",
        ("CSV", "The export writes CSV."),
        ("JSON", "The export writes JSON."),
    );
    fx.complete_cycle(&asking, "resident-cycle-asking");
    assert!(
        !fx.due_mandates(later).contains(&asking),
        "already seen open request stays quiet"
    );
    fx.answer_decision(&req_id, "1", None);
    assert!(
        fx.due_mandates(later).contains(&asking),
        "the human's answer wakes it"
    );

    fx.start_cycle(&mandate, "resident-cycle-2", later);
    let refused = fx.begin_cycle(&fx.cycle_run(&mandate, "resident-cycle-3"), later);
    assert_eq!(refused["cycle_count"], 0, "{refused}");
    assert_eq!(refused["skip_reason"], "cycle_live");
    assert!(
        !fx.due_mandates(t(12)).contains(&mandate),
        "live cycle quiet"
    );
}

#[test]
fn a_cycle_reaches_only_its_granted_rights_and_workspaces() {
    let fx = isolated_fixture!(a_cycle_reaches_only_its_granted_rights_and_workspaces);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    fx.grant(&mandate, &["dispatch"]);
    let (run, brief) = fx.start_cycle(&mandate, "resident-cycle-1", Utc::now());
    assert_eq!(brief["authority"]["rights"], json!(["dispatch"]), "{brief}");

    fx.as_cycle_agent(&run, || {
        let merge = json!({"id": watched, "status": "done", "model": "codex"});
        let err = fx
            .agent_call("orbit.task.update", merge)
            .expect_err("no merge right");
        assert!(
            err.contains("resident_right_refused") && err.contains("merge"),
            "{err}"
        );
        let add = json!({
            "title": "Elsewhere", "description": "Out of scope.",
            "acceptance_criteria": ["Done."], "complexity": "low", "type": "chore",
            "workspace": "ws_not_granted", "model": "codex",
        });
        let err = fx
            .agent_call("orbit.task.add", add)
            .expect_err("foreign workspace refused");
        assert!(err.contains("resident_scope_refused"), "{err}");
        let ok = json!({"id": watched, "comment": "Checked CI.", "model": "codex"});
        let commented = fx.agent_call("orbit.task.update", ok).unwrap();
        let cycle = brief["cycle"].as_str().unwrap();
        assert_eq!(
            commented["resident_action_key"],
            format!("resident:{mandate}:{cycle}:1")
        );
    });

    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    let late = json!({"id": watched, "comment": "Late.", "model": "codex"});
    let err = fx.update_in_cycle(&run, late).expect_err("stale");
    assert!(err.contains("resident_cycle_stale"), "{err}");
}

#[cfg(unix)]
fn leaf_diagnostics(fx: &Fixture, run_id: &str) -> String {
    let runs = orbit_core::app::run::list_job_runs_observed(fx.runtime.host(), Default::default());
    let rec = match runs {
        Ok(rs) => rs.into_iter().find(|r| r.run_id == run_id).map_or_else(
            || "run record not found".into(),
            |r| {
                let s: Vec<_> = r
                    .steps
                    .iter()
                    .map(|x| {
                        format!(
                            "{} {:?} {:?}/{:?}",
                            x.step_index, x.state, x.exit_code, x.error_code
                        )
                    })
                    .collect();
                format!("run state {:?}; steps: [{}]", r.state, s.join("; "))
            },
        ),
        Err(e) => format!("run record unreadable: {e}"),
    };
    let log = fx
        .runtime
        .base()
        .paths()
        .logs_dir
        .join(format!("{run_id}.worker.log"));
    let tail = std::fs::read_to_string(&log).map_or_else(
        |e| format!("no worker log at {}: {e}", log.display()),
        |t| {
            let ls: Vec<_> = t.lines().collect();
            orbit_common::observability::logging::redact_event_text(
                &ls[ls.len().saturating_sub(20)..].join("\n"),
            )
        },
    );
    format!("{rec}; worker log tail: {tail}")
}

/// A resident's `dispatch` right starts a leaf run through the tool the cycle
/// reference names (ORB-21968).
#[cfg(unix)]
#[test]
fn a_cycle_with_dispatch_ships_a_leaf_run_and_every_other_caller_is_refused() {
    let fx =
        isolated_fixture!(a_cycle_with_dispatch_ships_a_leaf_run_and_every_other_caller_is_refused);
    let init = orbit_core::bootstrap::init::InitOptions {
        global_only: true,
        ..Default::default()
    };
    orbit_core::bootstrap::init::init_workspace_at_root(
        &orbit_common::Env::capture(),
        &fx.global,
        init,
    )
    .unwrap();
    // Avoid `*.env` / `*.env.*`, which the shipped policy denies.
    const CAPTURE: &str = "{ echo worker-started; \
        if [ -n \"${ORBIT_MANAGED_RUN_CONTEXT+x}\" ]; then echo \"ORBIT_MANAGED_RUN_CONTEXT=$ORBIT_MANAGED_RUN_CONTEXT\"; fi; \
        if [ -n \"${ORBIT_RUN_ID+x}\" ]; then echo \"ORBIT_RUN_ID=$ORBIT_RUN_ID\"; fi; \
    } > \"$0.tmp\" && mv \"$0.tmp\" \"$0\"";
    let worker_binding = fx._root.path().join("worker-binding.txt");
    let argv = [
        "sh".into(),
        "-c".into(),
        CAPTURE.into(),
        worker_binding.to_string_lossy().into_owned(),
    ];
    orbit_core::test_support::install_substitute_pipeline_worker(argv);
    let backlog = |t: &str| {
        fx.add_task(TaskAddParams {
            title: t.into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        })
    };
    let ws = fx.runtime.base().workspace_id().unwrap();
    let ship = |task: &str, ws: &str| {
        fx.agent_call(
            "orbit.workflow.ship",
            json!({"task_ids": [task], "mode": "local", "workspace": ws, "model": "codex"}),
        )
    };
    let leaf_runs = || -> Vec<String> {
        orbit_core::app::run::list_job_runs(&fx.runtime, Default::default())
            .unwrap()
            .into_iter()
            .filter(|r| r.job_id != "resident_cycle_pipeline")
            .map(|r| r.run_id)
            .collect()
    };

    let refuse = |m: &str, r: &str, id: &str, w: &str, msg: &str| {
        fx.as_brokered_cycle(m, r, || {
            let e = ship(id, w).unwrap_err();
            assert!(e.contains(msg), "{e}");
            e
        })
    };

    let task = backlog("Leaf");
    let mandate = fx.mandate(&task);
    fx.grant(&mandate, &["dispatch"]);
    let (run, _) = fx.start_cycle(&mandate, "resident-cycle-ship", Utc::now());
    let shipped = fx.as_brokered_cycle(&mandate, &run, || {
        let e = ship(&task, "ws_not_granted").unwrap_err();
        assert!(e.contains("resident_scope_refused"), "{e}");
        assert!(leaf_runs().is_empty(), "a refused ship starts nothing");
        ship(&task, &ws).expect("a live dispatch grant starts the leaf run")
    });
    let shipped_run = shipped["run_id"].as_str().expect("the leaf's run id");
    assert_eq!(leaf_runs(), [shipped_run], "{shipped}");
    let pfx = format!("resident:{mandate}:");
    let k = shipped["resident_action_key"].as_str().unwrap();
    assert!(k.starts_with(&pfx), "{k}");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !worker_binding.exists() {
        let done = orbit_core::app::run::show_job_run_observed(fx.runtime.stored(), shipped_run)
            .is_ok_and(|r| r.state.is_terminal());
        assert!(
            !done && std::time::Instant::now() < deadline,
            "{}",
            leaf_diagnostics(&fx, shipped_run)
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let inherited = std::fs::read_to_string(&worker_binding).unwrap();
    let has_pfx = |p: &str| inherited.lines().any(|l| l.starts_with(p));
    assert!(
        inherited.lines().any(|l| l == "worker-started"),
        "missing sentinel"
    );
    assert!(!has_pfx("ORBIT_MANAGED_RUN_CONTEXT=") && !has_pfx("ORBIT_RUN_ID="));

    let later = backlog("After the cycle");
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    refuse(&mandate, &run, &later, &ws, "resident_cycle_stale");
    let promote_only = fx.mandate(&later);
    fx.grant(&promote_only, &["promote"]);
    let (run2, _) = fx.start_cycle(&promote_only, "resident-cycle-no-dispatch", Utc::now());
    let err = refuse(&promote_only, &run2, &later, &ws, "resident_right_refused");
    assert!(err.contains("dispatch"), "{err}");
    let res = fx
        .jobs
        .insert_automation_job_run("agent_explore_pipeline", json!({}), "not-a-cycle");
    let KeyedJobRunAdmission::Admitted(other) = res.unwrap() else {
        panic!("admit")
    };
    fx.as_cycle_agent(&other.run_id, || {
        assert!(
            ship(&later, &ws)
                .unwrap_err()
                .contains("requires the `operator` capability")
        );
    });
    assert_eq!(leaf_runs().len(), 2, "only the granted ship started a leaf");
}

/// Restoring lint is context maintenance, not a resident read (ORB-21580).
fn restoring_lint_refuses_resident_cycles_without_partial_context_writes() {
    let fx = fixture();
    let named = fx.task("Restore named context");
    let swept = fx.task("Restore swept context");
    std::fs::write(fx.repo.join("pruned.rs"), "pub fn restored() {}\n").unwrap();
    for id in [&named, &swept] {
        let d = "dropped: file:pruned.rs (selector anchor not found in workspace)".into();
        fx.append_history(id, "context_files_pruned", d);
        let plan = task::plan_context_file_restore(fx.runtime.stored(), id).unwrap();
        assert_eq!(plan.restored, ["file:pruned.rs"]);
    }
    let mandate = fx.mandate(&named);
    let grants = ["dispatch", "promote", "merge", "plugin_upgrade", "refresh"];
    fx.grant(&mandate, &grants);
    let (run, brief) = fx.start_cycle(&mandate, "resident-restoring-lint", Utc::now());
    let lint = |input| {
        let env = orbit_common::Env::capture();
        let rt = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env);
        orbit_core::adapter::tool_execution::run_tool(&rt, "orbit.task.lint", input)
            .map_err(|e| e.to_string())
    };
    let ctx_of = |id: &str| {
        task::get_task(fx.runtime.stored(), id)
            .unwrap()
            .context_files
    };
    let snap = |id: &String| {
        let h = task::get_task_history(fx.runtime.stored(), id).unwrap();
        (ctx_of(id), serde_json::to_value(h).unwrap())
    };
    for (state, expected) in [
        ("live", "resident_tool_refused"),
        ("out_of_scope", "resident_scope_refused"),
        ("expired", "resident_cycle_stale"),
        ("finished", "resident_cycle_stale"),
    ] {
        if state == "expired" {
            fx.expire_cycle(&mandate, &run, &brief);
        } else if state == "finished" {
            resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
        }
        let before: Vec<_> = [&named, &swept, &mandate].into_iter().map(snap).collect();
        fx.as_cycle_agent(&run, || {
            for id in [Some(&named), None] {
                let mut inp = json!({"model": "codex"});
                if let Some(id) = id {
                    inp["id"] = json!(id);
                }
                let read = lint(inp.clone()).unwrap();
                if id.is_none() {
                    assert!(read["dry_run"] == true && read["total_restorable"] == 2);
                }
                inp["restore_pruned"] = json!(true);
                if state == "out_of_scope" {
                    inp["workspace"] = json!("ws_not_granted");
                }
                let err = lint(inp).expect_err("restoring lint refused");
                assert!(err.contains(expected), "{state}: {err}");
            }
        });
        for (id, prev) in [&named, &swept, &mandate].into_iter().zip(before) {
            assert_eq!(snap(id), prev, "{state}: {id}: must not mutate");
        }
    }
    lint(json!({"id": named, "restore_pruned": true})).unwrap();
    lint(json!({"restore_pruned": true})).unwrap();
    for id in [&named, &swept] {
        let h = task::get_task_history(fx.runtime.stored(), id).unwrap();
        assert!(
            ctx_of(id) == ["file:pruned.rs"]
                && h.iter()
                    .filter(|r| r.event == "context_files_restored")
                    .count()
                    == 1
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
    let post = json!({"kind": "maintenance", "title": "Swap disks", "expires_in_hours": 24});
    let nid = fx.post_op_notice(post);

    let now = Utc::now();
    let (run, brief) = fx.start_cycle(&mandate, "resident-cycle-1", now);
    assert_eq!(brief["authority"]["observe_only"], true, "{brief}");
    assert_eq!(brief["authority"]["rights"], json!([]));
    assert_eq!(brief["authority"]["narrowed_by"], format!("notice:{nid}"));
    fx.as_cycle_agent(&run, || {
        for st in ["in-progress", "backlog", "done"] {
            let inp = json!({"id": watched, "status": st, "model": "codex"});
            let err = fx
                .agent_call("orbit.task.update", inp)
                .expect_err("observe-only");
            assert!(err.contains("observe-only"), "{st}: {err}");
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
        json!({"id": nid, "reason": "disks swapped"}),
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
    let (dead_run, dead) = fx.start_cycle(&mandate, "resident-cycle-1", Utc::now());
    let comment = json!({"id": watched, "comment": "Checked CI.", "model": "codex"});
    let posted = fx.update_in_cycle(&dead_run, comment.clone()).unwrap();
    let key = posted["resident_action_key"].as_str().unwrap().to_string();
    fx.stop_run(&dead_run, JobRunState::Failed);
    let comments = fx.comment_count(&watched);

    let (run, brief) = fx.start_cycle(
        &mandate,
        "resident-cycle-2",
        Utc::now() + Duration::minutes(11),
    );
    assert_eq!(brief["recovery_of"], dead["cycle"]);
    let synth = fx.incomplete_synth(&mandate, dead["cycle"].as_str().unwrap());
    assert!(
        synth.actions.len() == 1 && synth.actions[0].key == key && synth.actions[0].result == "ok"
    );

    fx.assert_already_done(
        &run,
        comment,
        Some(&key),
        &watched,
        comments,
        "killed-cycle",
    );
    fx.checkpoint(&brief, &run);
    let fin = resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    assert_eq!(fin["synthesized"], false, "{fin}");
    fx.stop_run(&run, JobRunState::Success);
}

/// A scalar `field` projection answers a ledgered write with its bare value,
/// which cannot carry `resident_action_key`: refused before its ledger row
/// opens, while a `fields` list keeps its key; and killed-cycle replay checks.
fn resident_action_ledger_scenarios() {
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let run = fx.cycle_run(&mandate, "resident-cycle-scalar-field");
    let brief = fx.begin_cycle(&run, Utc::now());
    let cycle = brief["cycle"].as_str().unwrap().to_string();
    let comments = fx.comment_count(&watched);
    let scalar = json!({"id": watched, "comment": "Checked CI.", "field": "id", "model": "codex"});
    let err = fx.update_in_cycle(&run, scalar).expect_err("refused");
    assert!(err.contains("resident_projection_refused"), "{err}");
    assert_eq!(
        fx.comment_count(&watched),
        comments,
        "the refused write did not run"
    );
    let hist = task::get_task_history(fx.runtime.stored(), &mandate).unwrap();
    assert!(
        hist.iter().all(|e| e.event != RESIDENT_ACTION_EVENT),
        "no ledger row opened"
    );

    let list = json!({"id": watched, "comment": "Checked CI.", "fields": ["id"], "model": "codex"});
    let projected = fx.update_in_cycle(&run, list).unwrap();
    assert_eq!(projected["id"], watched, "{projected}");
    let key = projected["resident_action_key"]
        .as_str()
        .unwrap_or_else(|| panic!("{projected}"));
    assert_eq!(key, format!("resident:{mandate}:{cycle}:1"));
    assert_eq!(fx.latest_action_row(&mandate, &cycle).key, key);
    drop(fx);

    // Retry outcomes: `Some(true)` = already_done, `None` = in_doubt, `Some(false)` = new action.
    let replay_input = |w: &str, m: &str, comment: &str, extra: &str, reverse: bool| -> Value {
        let rel = json!([{"type": "related_to", "target": m}]);
        let rev = json!([{"target": m, "type": "related_to"}]);
        match (extra, reverse) {
            ("rel", false) => {
                json!({"id": w, "comment": comment, "model": "codex", "relations": rel})
            }
            ("rel", true) => {
                json!({"relations": rev, "model": "codex", "comment": comment, "id": w})
            }
            ("tags_ab" | "tags_ba", _) => {
                let tags = if extra == "tags_ab" {
                    ["alpha", "beta"]
                } else {
                    ["beta", "alpha"]
                };
                json!({"id": w, "comment": comment, "model": "codex", "tags": tags})
            }
            (_, true) => json!({"model": "codex", "comment": comment, "id": w}),
            (_, false) => json!({"id": w, "comment": comment, "model": "codex"}),
        }
    };
    const CI: &str = "Checked CI.";
    type Retry<'a> = (&'a str, &'a str, bool, Option<bool>);
    let cases: [(&str, &str, &str, &[Retry<'_>]); 4] = [
        (
            "reordered-ok",
            "ok",
            "rel",
            &[(CI, "rel", true, Some(true))],
        ),
        ("reordered-started", "started", "", &[(CI, "", true, None)]),
        (
            "array-distinct",
            "ok",
            "tags_ab",
            &[
                (CI, "tags_ba", false, Some(false)),
                ("Checked CI again.", "tags_ab", false, Some(false)),
            ],
        ),
        (
            "legacy",
            "legacy",
            "",
            &[(CI, "", true, None), (CI, "", false, Some(true))],
        ),
    ];
    for (case, seed_kind, first_extra, retries) in cases {
        let fx = fixture();
        let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
        let dead_run = fx.cycle_run(&mandate, "resident-cycle-1");
        let dead = fx.begin_cycle(&dead_run, Utc::now());
        let dead_cycle = dead["cycle"].as_str().unwrap().to_string();
        let first = replay_input(&watched, &mandate, CI, first_extra, false);
        let key = if seed_kind == "legacy" {
            let bytes = serde_json::to_vec(&json!(["orbit.task.update", first])).unwrap();
            let key = format!("resident:{mandate}:{dead_cycle}:1");
            let hex = orbit_types::identity::lower_hex(Sha256::digest(bytes));
            let row = json!({
                "key": key, "cycle": dead_cycle, "tool": "orbit.task.update",
                "input_digest": format!("sha256:{hex}"), "subject": watched, "phase": "ok",
            });
            fx.seed_action_row(&mandate, serde_json::from_value(row).unwrap());
            key
        } else {
            let r = fx.update_in_cycle(&dead_run, first).unwrap();
            if seed_kind == "started" {
                let mut row = fx.latest_action_row(&mandate, &dead_cycle);
                let key = row.key.clone();
                row.phase = ResidentActionPhase::Started;
                fx.seed_action_row(&mandate, row);
                key
            } else {
                r["resident_action_key"].as_str().unwrap().to_string()
            }
        };
        fx.stop_run(&dead_run, JobRunState::Failed);
        let mut comments = fx.comment_count(&watched);

        let run = fx.cycle_run(&mandate, "resident-cycle-2");
        let brief = fx.begin_cycle(&run, Utc::now() + Duration::minutes(11));
        assert_eq!(brief["recovery_of"], dead_cycle, "{case}: {brief}");
        for &(comment, extra, reverse, expected) in retries {
            let inp = replay_input(&watched, &mandate, comment, extra, reverse);
            match expected {
                Some(true) => {
                    let ek = (seed_kind == "ok").then_some(key.as_str());
                    fx.assert_already_done(&run, inp, ek, &watched, comments, case);
                }
                None => {
                    let e = fx.update_in_cycle(&run, inp).unwrap_err();
                    assert!(e.contains("resident_action_in_doubt"), "{case}: {e}");
                }
                Some(false) => {
                    let ret = fx.update_in_cycle(&run, inp).unwrap();
                    comments += 1;
                    assert_ne!(ret["resident_action"], "already_done", "{case}: {ret}");
                }
            }
            if expected != Some(true) {
                assert_eq!(fx.comment_count(&watched), comments, "{case}");
            }
        }
        fx.checkpoint(&brief, &run);
        fx.finish_cycle(&run);
    }
}

fn resident_control_wake_and_stop_scenarios() {
    {
        let fx = fixture();
        let (_, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
        let now = Utc::now();
        fx.complete_cycle(&mandate, "resident-cycle-status-seed");
        let control = |action: &str, sr: bool| {
            let input = json!({
                "task_id": mandate, "action": action,
                "reason": "Manager control", "status_request": sr,
            });
            fx.operator_call("orbit.resident.control", input);
        };
        let cases = [
            ("plain-wake", &["wake"][..], 11, true),
            ("pause-resume", &["pause", "resume"][..], 22, true),
            ("consumed", &["wake"][..], 33, false),
        ];
        for (case, actions, minutes, status_request) in cases {
            if status_request {
                control("wake", true);
            }
            for action in actions {
                control(action, false);
            }
            let key = format!("resident-cycle-status-{case}");
            let (brief, _) = fx.complete_cycle_at(&mandate, &key, now + Duration::minutes(minutes));
            let reasons = brief["wake"]["reasons"].as_array().unwrap();
            let has_sr = reasons.contains(&json!("status_request"));
            assert!(
                brief["status_request"] == status_request && has_sr == status_request,
                "{case}"
            );
        }
    }

    let fx = fixture();
    let (_, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    let upd = TaskUpdateParams {
        plan: Some("Run resident cycles until stopped.".into()),
        status: Some(TaskStatus::InProgress),
        ..Default::default()
    };
    fx.update_task(&mandate, upd);
    let (run, brief) = fx.start_cycle(&mandate, "resident-cycle-stopped", Utc::now());
    let dead_cycle = brief["cycle"].as_str().unwrap().to_string();
    let stop_in = json!({"task_id": mandate, "action": "stop", "reason": "Work is done for now"});
    let stopped = fx.operator_call("orbit.resident.control", stop_in);
    assert_eq!(stopped["handoff"], "cycle_live", "{stopped}");
    assert_eq!(fx.task_status(&mandate), TaskStatus::InProgress);
    fx.stop_run(&run, JobRunState::Failed);

    let recovery_at = Utc::now() + Duration::minutes(11);
    evaluate_routine(&fx.automation_runtime(), &routine(), true, recovery_at).unwrap();
    let no_synth = !fx
        .checkpoints(&mandate)
        .iter()
        .any(|r| r.cycle == dead_cycle && r.outcome == "incomplete");
    assert!(
        fx.task_status(&mandate) == TaskStatus::InProgress
            && fx.live_cycle(&mandate)["cycle"] == dead_cycle
            && no_synth,
        "preview unchanged without synth"
    );

    let rec_run = fx.cycle_run(&mandate, "resident-cycle-recovery");
    let rec = fx.begin_cycle(&rec_run, recovery_at);
    assert!(
        rec["cycle_count"] == 0
            && rec["skip_reason"] == "mandate_not_active"
            && rec["handoff"] == "review",
        "{rec}"
    );
    assert_eq!(fx.task_status(&mandate), TaskStatus::Review);

    fx.incomplete_synth(&mandate, &dead_cycle);
    let cps = fx.checkpoints(&mandate);
    let no_rec_cp = cps.iter().all(|c| c.cycle != format!("rcy-{rec_run}"));
    assert!(no_rec_cp && fx.live_cycle(&mandate).is_null(), "{cps:?}");
}

fn run_lookup_error_scenarios() {
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 4");
    fx.grant(&mandate, &["merge"]);
    let now = Utc::now();
    let (run, started) = fx.start_cycle(&mandate, "resident-cycle-1", now);
    let live_cycle = started["cycle"].as_str().unwrap().to_string();

    let upd = |txt| json!({"id": watched, "comment": txt, "model": "codex"});
    fx.update_in_cycle("jrun-no-such-run", upd("Ok")).unwrap();

    let saved = fx.run_state(&run);
    fx.set_run_state(&run, "not-a-state");
    let before = fx.comment_count(&watched);
    fx.as_cycle_agent(&run, || {
        let err = fx
            .agent_call("orbit.task.update", upd("Should not land."))
            .expect_err("lookup error refuses write");
        assert!(err.contains("resident_lookup_refused"), "{err}");
        fx.agent_call("orbit.task.show", json!({"id": watched}))
            .unwrap();
    });
    assert_eq!(fx.comment_count(&watched), before, "refused write skipped");

    let t1 = now + Duration::minutes(11);
    let takeover = fx.cycle_run(&mandate, "resident-cycle-takeover");
    resident::begin_resident_cycle(&fx.runtime, &takeover, t1)
        .expect_err("lookup error is not dead");
    fx.set_run_state(&run, &saved);

    let refused = fx.begin_cycle(&takeover, t1);
    assert!(
        refused["cycle_count"] == 0 && refused["skip_reason"] == "cycle_live",
        "{refused}"
    );

    fx.delete_run(&run);
    let recovered = fx.begin_cycle(&takeover, t1);
    assert!(
        recovered["cycle_count"] == 1 && recovered["recovery_of"] == live_cycle,
        "{recovered}"
    );
    let takeover_cycle = recovered["cycle"].as_str().unwrap().to_string();

    let expired_run = fx.cycle_run(&mandate, "resident-cycle-expired");
    let expired = fx.begin_cycle(&expired_run, now + Duration::minutes(60));
    assert!(
        expired["cycle_count"] == 1 && expired["recovery_of"] == takeover_cycle,
        "{expired}"
    );
}

fn brief_reconstruction_scenarios() {
    let fx = fixture();
    let watched = fx.dk_task("Ship scribe v2 slice 5", "Slice 5.", "Green");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["dispatch", "promote"]);
    let now = Utc::now();

    for i in 1..=6 {
        let t = now + Duration::minutes(i * 15);
        if i > 1 {
            let p = TaskUpdateParams {
                comment: Some(format!("Progress update {i}")),
                ..Default::default()
            };
            fx.update_task(&watched, p);
        }
        let (run, brief) = fx.start_cycle(&mandate, &format!("resident-brief-cycle-{i}"), t);
        let cp = json!({
            "notes": format!("Note from cycle {i}."),
            "next_wake": {"reason": "heartbeat", "not_before": t + Duration::hours(2)},
            "conversation_ref": (i < 6).then(|| format!("conv-{i}")),
        });
        fx.write_checkpoint(&brief, &run, cp);
        fx.finish_cycle(&run);
    }

    let ans_id = fx.raise_choice(
        &watched,
        "Which serialization format should slice 5 use?",
        ("JSON", "Use JSON."),
        ("YAML", "Use YAML."),
    );
    fx.answer_decision(&ans_id, "1", Some("JSON matches checkpoint records."));
    let open_w = fx.dk_task("Decide workspace B widening", "Slice 5.", "Decided");
    let open_id = fx.raise_choice(
        &open_w,
        "Should we widen to workspace B?",
        ("Keep current scope", "Stay A."),
        ("Widen", "B."),
    );
    let notice_in = json!({
        "kind": "info", "title": "Registry mirror degraded",
        "body": "Expect slower fetches.", "expires_in_hours": 24,
    });
    let nid = fx.post_op_notice(notice_in);

    let (_, brief) = fx.start_cycle(
        &mandate,
        "resident-brief-cycle-7",
        now + Duration::minutes(120),
    );
    assert!(
        brief["continuity"] == "rebuilt"
            && brief["conversation_ref"].is_null()
            && brief["mandate"]["goal"] == "Deliver the remaining scribe v2 slices"
            && brief["mandate"]["exit_criteria"]
                == json!(["Every scribe-v2 task is done or rejected"])
            && brief.get("standing_goals").is_none()
            && brief["authority"]["rights"] == json!(["dispatch", "promote"])
    );

    let cps = brief["checkpoints"].as_array().unwrap();
    assert!(
        cps.len() == 1
            && cps[0]["notes"] == "Note from cycle 6."
            && cps[0].get("actions").is_some()
    );
    let sums = brief["earlier_checkpoint_summaries"].as_array().unwrap();
    assert_eq!(
        sums.len(),
        orbit_types::workflow::RESIDENT_BRIEF_CHECKPOINTS - 1
    );
    assert!(sums[0]["notes"] == "Note from cycle 5." && sums[0]["outcome"] == "idle");
    assert_eq!(sums.last().unwrap()["notes"], "Note from cycle 2.");
    assert!(
        sums.iter().all(|s| s.as_object().unwrap().len() == 3)
            && brief.get("older_checkpoint_notes").is_none()
    );

    let reqs = brief["open_requests"].as_array().unwrap();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    let ans = reqs.iter().find(|e| e["id"] == ans_id).expect("answered");
    assert!(ans["state"] == "answered" && ans["answer_id"] == "1" && ans["answer"] == "JSON");
    assert_eq!(
        reqs.iter().find(|e| e["id"] == open_id).expect("open")["state"],
        "open"
    );
    let reasons = brief["wake"]["reasons"].as_array().unwrap();
    assert!(reasons.contains(&json!("digest_changed")));
    let notices = brief["notices"].as_array().unwrap();
    assert!(
        notices.len() == 1
            && notices[0]["id"] == nid
            && notices[0]["untrusted_title"] == "Registry mirror degraded"
    );
}

#[cfg(unix)]
fn codex_env(py: &str) -> (Fixture, TempDir, PathBuf, String, String, DateTime<Utc>) {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("invocations.jsonl");
    let script = format!(
        "#!/bin/sh\nstdin_file=\"$(mktemp)\"\ncat > \"$stdin_file\"\npython3 - \"$stdin_file\" '{log}' \"$@\" <<'PY'\nimport json, pathlib, sys\nstdin_path, log_path, args = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]), sys.argv[3:]\nprompt = stdin_path.read_text()\nstdin_path.unlink(missing_ok=True)\nidle = {{\"schemaVersion\": 1, \"status\": \"success\", \"result\": {{\"outcome\": \"idle\", \"summary\": \"ok\"}}, \"error\": None}}\nlog_args = lambda: log_path.open('a').write(json.dumps(args) + '\\n')\nemit = lambda e: print(json.dumps(e))\nidle_ev = lambda: (emit({{\"type\": \"item.completed\", \"item\": {{\"type\": \"agent_message\", \"text\": json.dumps(idle)}}}}), emit({{\"type\": \"turn.completed\", \"usage\": {{}}}}))\n{body}\nPY\n",
        log = log.display(),
        body = py,
    );
    fx.install_codex(&dir.path().join("codex"), script);
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 5");
    (fx, dir, log, watched, mandate, Utc::now())
}

#[cfg(unix)]
fn read_codex_calls(invocations_log: &std::path::Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(invocations_log)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[cfg(unix)]
fn run_recorded_continuity_cycles(
    py: &str,
    key_prefix: &str,
    expected: &[(&str, Option<&str>, Option<&str>)],
    assert_written: bool,
) -> Vec<Vec<String>> {
    let (fx, _dir, log, watched, mandate, now) = codex_env(py);
    for (i, &(cont, reference, reason)) in expected.iter().enumerate() {
        let run = fx.cycle_run(&mandate, &format!("{key_prefix}-{i}"));
        fx.set_watched_status(&watched, [TaskStatus::Blocked, TaskStatus::Backlog][i % 2]);
        let brief = fx.begin_cycle(&run, now + Duration::minutes(130 * i as i64));
        assert!(
            brief["continuity"] == cont
                && brief["conversation_ref"] == json!(reference)
                && brief["continuity_reason"] == json!(reason),
            "cycle {i}: {brief}"
        );
        assert!(fx.dispatch_cycle(&run, &brief).unwrap(), "cycle {i}");
        let cp = json!({"continuity": cont, "conversation_ref": null});
        let written = fx.write_checkpoint(&brief, &run, cp);
        if assert_written {
            let wr = written["checkpoint"]
                .get("continuity_reason")
                .unwrap_or(&Value::Null);
            assert!(
                written["checkpoint"]["continuity"] == cont && *wr == json!(reason),
                "cycle {i}: {written}"
            );
        }
        fx.finish_cycle(&run);
    }
    read_codex_calls(&log)
}

#[cfg(unix)]
fn continuity_adapter_resumes_live_reference_and_records_rebuilt_when_reference_expired() {
    let py = r#"
brief = json.loads(prompt.strip().splitlines()[-1])["input"]["brief"]
with log_path.open("a") as f:
    f.write(json.dumps({"args": args, "continuity": brief.get("continuity"), "conversation_ref": brief.get("conversation_ref")}) + "\n")
if "resume" in args and args[args.index("resume") + 1] == "conv-expired":
    sys.stderr.write("session conv-expired has expired\n")
    sys.exit(1)
print(json.dumps(idle))
"#;
    let (fx, _dir, log, watched, mandate, now) = codex_env(py);
    fx.seed_live(&mandate, "resident-continuity-1", now, true);

    let skip = fx.cycle_run(&mandate, "resident-continuity-heartbeat-skip");
    let skipped = fx.begin_cycle(&skip, now + Duration::minutes(121));
    assert!(
        skipped["cycle_count"] == 0 && skipped["skip_reason"] == "unchanged",
        "{skipped}"
    );
    fx.stop_run(&skip, JobRunState::Success);

    use TaskStatus::{Backlog, Blocked};
    for (idx, (case, st)) in [("live", Blocked), ("expired", Backlog)]
        .into_iter()
        .enumerate()
    {
        let i = idx as i64;
        let (ref_in, next_ref, cont, reason) = if idx == 0 {
            ("conv-live", Some("conv-expired"), "resumed", None)
        } else {
            ("conv-expired", None, "rebuilt", Some("resume_failed"))
        };
        let run = fx.cycle_run(&mandate, &format!("resident-continuity-{case}"));
        fx.set_watched_status(&watched, st);
        let brief = fx.begin_cycle(&run, now + Duration::minutes(130 * (i + 1)));
        assert!(
            case != "live" || brief["continuity"] == "resumed",
            "{case}: {brief}"
        );
        assert_eq!(brief["conversation_ref"], ref_in, "{case}: {brief}");
        assert!(fx.dispatch_cycle(&run, &brief).unwrap(), "{case}: dispatch");
        let wake = json!({"reason": "heartbeat", "not_before": now + Duration::hours(4 + i * 2)});
        let cp = json!({
            "notes": format!("Cycle {case}."), "next_wake": wake,
            "continuity": "resumed", "conversation_ref": next_ref,
        });
        let written = fx.write_checkpoint(&brief, &run, cp);
        assert_eq!(written["checkpoint"]["continuity"], cont, "{case}");
        let cycle = brief["cycle"].as_str().unwrap();
        let s = fx
            .checkpoints(&mandate)
            .into_iter()
            .rfind(|c| c.cycle == cycle)
            .unwrap();
        assert!(
            s.continuity == cont && s.continuity_reason.as_deref() == reason,
            "{case}: {s:?}"
        );
        fx.finish_cycle(&run);
    }

    let raw = std::fs::read_to_string(&log).unwrap();
    let logged: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(logged.len(), 3, "{logged:?}");
    let args = |i: usize| serde_json::from_value::<Vec<String>>(logged[i]["args"].clone()).unwrap();
    assert!(has_resume(&args(0), "conv-live") && logged[0]["continuity"] == "resumed");
    assert!(has_resume(&args(1), "conv-expired"));
    assert!(!args(2).iter().any(|a| a == "resume" || a == "conv-expired"));
    assert!(logged[2]["continuity"] == "rebuilt" && logged[2]["conversation_ref"].is_null());
}

#[cfg(unix)]
fn recorded_conversation_continuity_scenarios() {
    let nc = ("rebuilt", None, Some("no_saved_conversation"));
    let rec_expected = [nc, ("resumed", Some("th-recorded"), None)];
    let py = "log_args(); emit({'type': 'thread.started', 'thread_id': 'th-recorded'}); idle_ev()";
    let calls = run_recorded_continuity_cycles(py, "resident-recorded", &rec_expected, true);
    assert!(
        calls.len() == 2
            && !calls[0].iter().any(|a| a == "resume")
            && has_resume(&calls[1], "th-recorded"),
        "{calls:?}"
    );

    let rej_expected = [
        nc,
        ("resumed", Some("th-old"), None),
        nc,
        ("resumed", Some("th-new"), None),
    ];
    let py = r#"
count = log_path.with_name("fresh-count"); log_args(); thread = None
if "resume" in args:
    if args[args.index("resume") + 1] == "th-old":
        sys.stderr.write("session th-old has expired\n"); sys.exit(1)
else:
    fresh = int(count.read_text()) if count.exists() else 0
    count.write_text(str(fresh + 1)); thread = ["th-old", None, "th-new"][fresh]
if thread: emit({"type": "thread.started", "thread_id": thread})
idle_ev()
"#;
    let calls = run_recorded_continuity_cycles(py, "resident-rejected", &rej_expected, false);
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert!(calls[0].iter().all(|a| a != "resume") && has_resume(&calls[1], "th-old"));
    assert!(calls[2].iter().all(|a| a != "resume"));
    assert!(calls[3].iter().all(|a| a != "resume") && has_resume(&calls[4], "th-new"));
}

#[cfg(unix)]
fn instructed_checkpoint_preserves_conversation_ref_across_two_resumed_cycles() {
    use TaskStatus::{Backlog, Blocked};
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Ship scribe v2 slice 5");
    let now = Utc::now();
    fx.seed_live(&mandate, "resident-instructed-seed", now, true);
    for (idx, st) in [Blocked, Backlog, Blocked].into_iter().enumerate() {
        let step = idx as i64 + 1;
        let run = fx.cycle_run(&mandate, &format!("resident-instructed-{step}"));
        fx.set_watched_status(&watched, st);
        let brief = fx.begin_cycle(&run, now + Duration::minutes(130 * step));
        assert!(
            brief["continuity"] == "resumed" && brief["conversation_ref"] == "conv-live",
            "cycle {idx}"
        );
        let w = fx.checkpoint_as_instructed(&brief, &run);
        if step <= 2 {
            assert!(
                w["checkpoint"]["continuity"] == "resumed"
                    && w["checkpoint"]["conversation_ref"] == "conv-live",
                "ORB-21467"
            );
        }
        fx.finish_cycle(&run);
    }
}

/// A crew that cannot resume reports `provider_cannot_resume`, and a cycle run
/// records the mandate crew (`sol`/`test`), not the assignment task's own field.
fn mandate_crew_scenarios() {
    let fx = fixture();
    let watched = fx.task("Ship scribe v2 slice 6");
    let gem = fx.mandate_for_crew(&watched, "gem");
    let gem_run = fx.cycle_run(&gem, "resident-gemini-cannot-resume");
    fx.set_watched_status(&watched, TaskStatus::Blocked);
    let brief = fx.begin_cycle(&gem_run, Utc::now());
    assert!(
        brief["continuity"] == "rebuilt"
            && brief["conversation_ref"].is_null()
            && brief["continuity_reason"] == "provider_cannot_resume",
        "{brief}"
    );
    fx.finish_cycle(&gem_run);

    let (_, sol) = fx.watched_mandate("Ship scribe v2 slice 5");
    let run = fx.cycle_run(&sol, "resident-cycle-crew");
    let crew_of = || fx.jobs.get_job_run(&run).unwrap().unwrap();
    assert_eq!(crew_of().resolved_crew, None);
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["crew"], "sol", "{brief}");
    assert_eq!(crew_of().resolved_crew.as_deref(), Some("sol"));
    assert_eq!(crew_of().crew_model.as_deref(), Some("test"));
}

#[cfg(unix)]
fn resumed_codex_cycle_outcomes() {
    let transient = "log_args(); emit({'type': 'thread.started', 'thread_id': 'conv-live'})\n\
                     emit({'type': 'error', 'message': 'Reconnecting... 1/5'}); idle_ev()";
    let auth_fail = "log_args(); emit({'type': 'error', 'message': \
                     'unexpected status 401 Unauthorized: token has expired'})\n\
                     emit({'type': 'turn.failed', 'error': {'message': 'unexpected status 401 Unauthorized'}})\n\
                     sys.stderr.write('authentication failed\\n'); sys.exit(1)";
    for (case, py, successful) in [
        ("transient-frame", transient, true),
        ("non-session-failure", auth_fail, false),
    ] {
        let (fx, _dir, log, watched, mandate, now) = codex_env(py);
        fx.seed_live(&mandate, "resident-resume-seed", now, false);
        let run2 = fx.cycle_run(&mandate, "resident-resume-under-test");
        fx.set_watched_status(&watched, TaskStatus::Blocked);
        let brief2 = fx.begin_cycle(&run2, now + Duration::minutes(130));
        assert_eq!(brief2["conversation_ref"], "conv-live");
        let outcome = fx.dispatch_cycle(&run2, &brief2);
        let calls = read_codex_calls(&log);
        assert!(
            calls.len() == 1
                && (outcome == Ok(true)) == successful
                && (!successful || has_resume(&calls[0], "conv-live")),
            "{case}: {outcome:?} {calls:?}"
        );
    }
}

crate::scenario_table!(
    resident_cycle_scenarios,
    resident_notice_cap_scenarios,
    managed_worktree_launch_scenarios,
    locked_resident_worktree_scenarios,
    preexisting_resident_worktree_scenarios,
    restoring_lint_refuses_resident_cycles_without_partial_context_writes,
    resident_action_ledger_scenarios,
    resident_control_wake_and_stop_scenarios,
    run_lookup_error_scenarios,
    brief_reconstruction_scenarios,
    mandate_crew_scenarios,
);

#[cfg(unix)]
crate::scenario_table!(
    resident_cycle_unix_scenarios,
    continuity_adapter_resumes_live_reference_and_records_rebuilt_when_reference_expired,
    recorded_conversation_continuity_scenarios,
    instructed_checkpoint_preserves_conversation_ref_across_two_resumed_cycles,
    resumed_codex_cycle_outcomes,
);
