//! Ordinary built-ins a sandboxed agent calls run on the host through its
//! run's broker, decided for the run the broker serves: the nested caller
//! forwards them, the host admits what the run's activity allows and the
//! caller could not run itself, and a broker that no longer answers never
//! turns into a local call.
#![cfg(unix)]

use orbit_common::Env;
use orbit_core::adapter::command::{ToolCommandCall, ToolEntryPoint};
use orbit_core::app::audit::list_audit_events;
use orbit_core::app::task::{self, TaskAddParams};
use orbit_core::runtime::Run;
use orbit_core::test_support::broker_relay::AnswerDroppingRelay;
use orbit_core::test_support::{start_test_run_broker, with_runtime_env};
use orbit_engine::{PluginBrokerHandle, PluginBrokerRun};
use orbit_types::telemetry::{AuditEvent, AuditEventStatus};
use orbit_types::tool::ToolSessionContext;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const RUN_ID: &str = "jrun-ordinary-broker";

const SEARCH_ALL: &str = "multi-workspace search";

const STALE_FINALIZE: &str = "orbit.run.stale_finalize";

/// A workspace under a root short enough for the broker's socket path.
struct Fixture {
    root: TempDir,
    runtime: Run,
    cwd: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::in_workspace(None)
    }

    /// A fixture with stores of its own, in `workspace`'s workspace when one
    /// is given: its `.orbit` carries the same workspace identity.
    fn in_workspace(workspace: Option<&Fixture>) -> Self {
        let root = tempfile::Builder::new()
            .prefix("obk")
            .tempdir_in("/tmp")
            .unwrap();
        let global = root.path().join("home/.orbit");
        orbit_common::test_env::harden_dir_chain(root.path(), "home/.orbit/state");
        let orbit = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&orbit).unwrap();
        // A human crew, the only one a decision request may be raised on.
        std::fs::write(
            orbit.join("config.toml"),
            "[crews.dk]\nkind = \"human\"\ndescription = \"The operator's own work\"\n",
        )
        .unwrap();
        if let Some(workspace) = workspace {
            std::fs::copy(
                workspace.root.path().join("repo/.orbit/config.yaml"),
                orbit.join("config.yaml"),
            )
            .unwrap();
        }
        let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
        // A nested caller sends its own directory, which must lie in the run.
        let cwd = std::env::current_dir()
            .and_then(std::fs::canonicalize)
            .unwrap();
        Self { root, runtime, cwd }
    }

    fn add_task(&self, title: &str) -> String {
        self.add_task_with(TaskAddParams {
            title: title.into(),
            ..Default::default()
        })
    }

    fn add_task_with(&self, params: TaskAddParams) -> String {
        task::add_task(&self.runtime, params)
            .unwrap()
            .id
            .to_string()
    }

    /// The host runtime the broker serves from, whose own process holds the
    /// operator override and a decoy run identity.
    fn host(&self) -> Run {
        let host = Env::capture();
        let decoys = [
            ("ORBIT_OPERATOR", "1"),
            ("ORBIT_RUN_ID", "jrun-host-decoy"),
            ("ORBIT_TASK_ID", "ORB-HOST-DECOY"),
        ];
        let env = Env::from_vars(
            host.vars()
                .chain(decoys.map(|(name, value)| (OsStr::new(name), OsStr::new(value)))),
        );
        with_runtime_env(self.runtime.clone(), env)
    }

    /// The record the step runner builds for an agent of `allowed`'s activity
    /// on `task_id`, with the envelope it gave that agent. The envelope also
    /// carries the operator override and a broker locator, which the host
    /// never applies.
    fn run(&self, allowed: &[&str], task_id: &str) -> PluginBrokerRun {
        let mut envelope = orbit_engine::test_support::managed_run_envelope(RUN_ID, Some(task_id));
        envelope.extend(
            [
                ("ORBIT_AGENT_NAME", "codex"),
                ("ORBIT_TASK_ACTOR_KIND", "agent"),
                ("ORBIT_ACTIVITY_TOOLS", &allowed.join(",")),
                ("ORBIT_OPERATOR", "1"),
                ("ORBIT_PLUGIN_BROKER", "/nonexistent/broker.sock"),
            ]
            .map(|(name, value)| (name.to_string(), value.to_string())),
        );
        PluginBrokerRun {
            run_id: RUN_ID.into(),
            job_run_id: Some(RUN_ID.into()),
            task_id: Some(task_id.into()),
            activity_name: "agent_implement".into(),
            agent_name: Some("codex".into()),
            model_name: None,
            workspace: None,
            allowed_tools: allowed.iter().map(ToString::to_string).collect(),
            tool_deny_policy: None,
            caller: orbit_tools::plugin::BrokeredCaller {
                worktree: self.cwd.clone(),
                fs_profile: orbit_types::policy::ResolvedFsProfile {
                    name: "broker-e2e".into(),
                    read: vec!["/**".into()],
                    modify: vec![format!("{}/**", self.cwd.display())],
                    skip_rustdoc_env_pages: false,
                },
                proc_allowed_programs: Vec::new(),
                proc_disallowed_programs: None,
            },
            envelope,
        }
    }

    fn workspace_id(&self) -> String {
        self.runtime.base().workspace_id().unwrap()
    }

    /// [`Self::run`] for an activity that may wait, recording this
    /// workspace as the run's, as the step runner does.
    fn wait_run(&self, task_id: &str) -> PluginBrokerRun {
        let mut run = self.run(&["orbit.pipeline.wait"], task_id);
        run.workspace = Some(self.workspace_id());
        run
    }

    fn rows(&self, tool: &str) -> Vec<AuditEvent> {
        list_audit_events(
            self.runtime.stored(),
            None,
            Some(tool.to_string()),
            None,
            None,
            10,
        )
        .unwrap()
    }

    /// The caller reports the host stored for `tool`, newest first.
    fn reports(&self, tool: &str) -> Vec<orbit_store::contract::CallerReport> {
        self.reports_of(Some(tool))
    }

    /// The caller reports the host stored, for `tool` or for every tool.
    fn reports_of(&self, tool: Option<&str>) -> Vec<orbit_store::contract::CallerReport> {
        self.runtime
            .stored()
            .stores()
            .host_store()
            .read()
            .unwrap()
            .caller_report()
            .list(&orbit_store::contract::CallerReportFilter {
                tool_name: tool.map(ToString::to_string),
                limit: 10,
                ..Default::default()
            })
            .unwrap()
    }

    fn description(&self, id: &str) -> String {
        task::get_task(self.runtime.stored(), id)
            .unwrap()
            .description
    }
}

/// The nested caller's environment inside the sandbox: the managed run's
/// envelope and the broker's address, here with a decoy task.
fn nested_env(socket: &Path) -> Env {
    Env::from_vars([
        ("ORBIT_PLUGIN_BROKER", socket.to_str().unwrap()),
        ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
        ("ORBIT_RUN_ID", RUN_ID),
        ("ORBIT_TASK_ID", "ORB-NESTED-DECOY"),
    ])
}

/// One call by the nested `orbit` in the agent's sandbox.
fn nested_call(fixture: &Fixture, env: &Env, tool: &str, input: Value) -> Result<Value, String> {
    // MCP names a family action through its family.
    let (tool, input) = orbit_types::tool::tool_family_call(tool, input);
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
        &with_runtime_env(fixture.runtime.clone(), env.clone()),
        env,
        ToolCommandCall {
            name: &tool,
            input,
            agent_override: None,
            model_override: None,
            entry_point: ToolEntryPoint::Mcp,
            session_context: ToolSessionContext::default(),
        },
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

/// Sends one framed call to a served run's broker and returns its reply.
fn broker_call(socket: &Path, tool: &str, input: Value, cwd: &Path) -> Value {
    broker_request(
        socket,
        &json!({
            "schema_version": 1,
            "tool": tool,
            "input": input,
            "cwd": cwd,
            "workspace": null,
            "entry_point": "mcp",
            "dry_run": false,
        }),
    )
}

/// Sends one framed request to a served run's broker and returns its reply.
fn broker_request(socket: &Path, request: &Value) -> Value {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let mut stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let body = request.to_string().into_bytes();
    stream
        .write_all(&u32::try_from(body.len()).unwrap().to_be_bytes())
        .unwrap();
    stream.write_all(&body).unwrap();
    let mut header = [0u8; 4];
    stream.read_exact(&mut header).unwrap();
    let mut response = vec![0u8; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut response).unwrap();
    serde_json::from_slice(&response).unwrap()
}

/// A task update the nested caller makes is applied once, on the host, and
/// audited there as the run: neither the caller's decoy task nor the host's
/// own identity and operator override decides it.
#[test]
fn an_ordinary_task_update_runs_once_on_the_host_as_the_run() {
    let fixture = Fixture::new();
    let id = fixture.add_task("[broker]: ordinary update");
    let broker = start_test_run_broker(
        &fixture.host(),
        fixture.run(&["orbit.task.update", "orbit.task.show"], &id),
    )
    .unwrap();
    let env = nested_env(broker.socket_path());

    nested_call(
        &fixture,
        &env,
        "orbit.task.update",
        json!({"id": id, "description": "Updated through the broker.", "model": "codex"}),
    )
    .unwrap();

    assert_eq!(fixture.description(&id), "Updated through the broker.");
    let rows = fixture.rows("orbit.task.update");
    let invocations: Vec<_> = rows
        .iter()
        .filter(|row| row.target_type.as_deref() == Some("tool"))
        .collect();
    assert_eq!(invocations.len(), 1, "one call: {rows:?}");
    let row = invocations[0];
    assert!(
        row.brokered && row.status == AuditEventStatus::Success,
        "{row:?}"
    );
    assert_eq!(row.role, "codex", "{row:?}");
    assert_eq!(row.job_run_id.as_deref(), Some(RUN_ID), "{row:?}");
    assert_eq!(row.task_id.as_deref(), Some(id.as_str()), "{row:?}");
    assert_eq!(row.peer_pid, Some(std::process::id()), "{row:?}");
}

/// The host refuses what must run in the caller, what the run's activity does
/// not allow, what needs operator authority the run lacks although the host
/// process holds the override, and what a managed run may not do in process
/// either.
#[test]
fn the_host_refuses_an_ordinary_call_the_run_could_not_make_itself() {
    let fixture = Fixture::new();
    let search_all = json!({"query": "broker", "all_workspaces": true});
    let in_process = nested_call(
        &fixture,
        &Env::from_vars([("ORBIT_MANAGED_RUN_CONTEXT", "1"), ("ORBIT_RUN_ID", RUN_ID)]),
        "orbit.search",
        search_all.clone(),
    )
    .unwrap_err();
    assert!(in_process.contains(SEARCH_ALL), "{in_process}");
    let task = fixture.add_task("[broker]: refusals");
    let ran = fixture.root.path().join("command-ran");
    let broker = start_test_run_broker(
        &fixture.host(),
        fixture.run(
            &[
                "proc.spawn",
                "orbit.pipeline.wait",
                "orbit.command.exec",
                "orbit.search",
            ],
            &task,
        ),
    )
    .unwrap();

    for (tool, input, expected) in [
        (
            "proc.spawn",
            json!({"program": "true"}),
            "runs only in the calling process",
        ),
        (
            "orbit.pipeline.wait",
            json!({"run_ids": RUN_ID}),
            "runs only in the calling process",
        ),
        (
            "orbit.task.update",
            json!({"id": task, "description": "Never applied."}),
            "not in the activity allowlist",
        ),
        (
            "orbit.command.exec",
            json!({"argv": ["/usr/bin/touch", ran], "working_directory": fixture.cwd}),
            "capability denied: operation 'orbit.command.exec' requires the `operator` capability",
        ),
        ("orbit.search", search_all.clone(), SEARCH_ALL),
    ] {
        let response = broker_call(broker.socket_path(), tool, input, &fixture.cwd);
        assert_ne!(response["ok"], true, "{tool}: {response}");
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(expected), "{tool}: {response}");
        let brokered: Vec<_> = fixture
            .rows(tool)
            .into_iter()
            .filter(|row| row.brokered)
            .collect();
        assert!(
            brokered.len() == 1 && brokered[0].status != AuditEventStatus::Success,
            "{tool}: {brokered:?}"
        );
    }
    assert_eq!(fixture.description(&task), "");
    assert!(!ran.exists(), "the operator-only command never ran");
}

/// An operator-registered external tool runs in the caller, under the
/// caller's own sandbox: the nested caller keeps the call and the host
/// refuses it when asked directly.
#[test]
fn an_external_tool_runs_only_in_the_caller() {
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = Fixture::new();
    let marker = fixture.root.path().join("external-ran");
    let program = fixture.root.path().join("external-tool.sh");
    std::fs::write(
        &program,
        format!("#!/bin/sh\n/usr/bin/touch '{}'\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    fixture
        .runtime
        .stored()
        .stores()
        .host_store()
        .write(|tx| {
            tx.tool().put(&orbit_types::tool::StoredTool {
                name: "local.marker".into(),
                path: program.display().to_string(),
                description: "Touches a marker file.".into(),
                enabled: true,
                builtin: false,
                parameters: Vec::new(),
            })
        })
        .unwrap();
    // The host loads external tools when it opens.
    fixture.runtime = orbit_core::composition::from_roots(
        &fixture.root.path().join("home/.orbit"),
        &fixture.root.path().join("repo/.orbit"),
    )
    .unwrap();
    assert_eq!(
        fixture
            .host()
            .host()
            .tool_registry()
            .registration("local.marker"),
        Some(orbit_tools::ToolRegistration::External)
    );
    let task = fixture.add_task("[broker]: external tool");
    let broker =
        start_test_run_broker(&fixture.host(), fixture.run(&["local.marker"], &task)).unwrap();

    let response = broker_call(
        broker.socket_path(),
        "local.marker",
        json!({}),
        &fixture.cwd,
    );
    assert_ne!(response["ok"], true, "{response}");
    let message = response["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("runs only in the calling process"),
        "{response}"
    );
    assert!(!marker.exists(), "the host never ran the external tool");

    let env = nested_env(broker.socket_path());
    let _kept = nested_call(&fixture, &env, "local.marker", json!({}));
    let brokered = fixture
        .rows("local.marker")
        .into_iter()
        .filter(|row| row.brokered)
        .count();
    assert_eq!(brokered, 1, "only the direct call reached the broker");
}

/// A run whose recorded envelope does not describe a managed run gets no
/// ordinary call: the host refuses rather than run it with no run identity.
#[test]
fn the_host_refuses_an_ordinary_call_for_a_run_without_its_identity() {
    let fixture = Fixture::new();
    let id = fixture.add_task("[broker]: no envelope");
    let mut run = fixture.run(&["orbit.task.update"], &id);
    run.envelope
        .retain(|(name, _)| name != "ORBIT_MANAGED_RUN_CONTEXT");
    let broker = start_test_run_broker(&fixture.host(), run).unwrap();

    let response = broker_call(
        broker.socket_path(),
        "orbit.task.update",
        json!({"id": id, "description": "Never applied.", "model": "codex"}),
        &fixture.cwd,
    );

    assert_ne!(response["ok"], true, "{response}");
    let message = response["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("only for a managed run"), "{response}");
    assert_eq!(fixture.description(&id), "");
}

/// A run that is not a resident cycle reaches the cycle's host routes as
/// ordinary calls: its decision raise is applied on the host as it is in
/// process, an operator-only verb meets the same capability refusal, and
/// the answer, which no agent surface carries, stays refused.
#[test]
fn another_runs_resident_route_calls_are_ordinary_on_the_host() {
    let fixture = Fixture::new();
    let decision_task = |title: &str| {
        fixture.add_task_with(TaskAddParams {
            title: title.into(),
            description: "Fixture work".into(),
            acceptance_criteria: vec!["Done".into()],
            context_files: vec!["file:src/lib.rs".into()],
            crew: Some("dk".into()),
            ..Default::default()
        })
    };
    let raise = |task: &str| {
        json!({"task_id": task, "question": "Which price do we ship?",
        "topic": "pricing/sign-off", "model": "codex",
        "options": [
            {"label": "Keep the price", "consequence": "No change."},
            {"label": "Raise the price", "consequence": "The price rises.",
             "recommended": true},
        ]})
    };
    let invoke = json!({"job_id": "task_pilot_pipeline", "input": {"task_ids": ["ORB-NONE"]}});
    let in_process_env =
        Env::from_vars([("ORBIT_MANAGED_RUN_CONTEXT", "1"), ("ORBIT_RUN_ID", RUN_ID)]);

    let local_task = decision_task("[broker]: raised in process");
    let local = nested_call(
        &fixture,
        &in_process_env,
        "orbit.decision.raise",
        raise(&local_task),
    )
    .unwrap();
    assert_eq!(local["state"], "open", "{local}");
    let local_refusal = nested_call(
        &fixture,
        &in_process_env,
        "orbit.pipeline.invoke",
        invoke.clone(),
    )
    .unwrap_err();
    let operator_only = concat!(
        "capability denied: operation 'orbit.pipeline.invoke' requires the ",
        "`operator or runner` capability"
    );
    assert!(local_refusal.contains(operator_only), "{local_refusal}");

    let task = decision_task("[broker]: raised on the host");
    let answer = orbit_core::runtime::plugin::broker::BROKERED_RESIDENT_ANSWER_TOOL;
    let broker = start_test_run_broker(
        &fixture.host(),
        fixture.run(
            &["orbit.decision:raise", "orbit.pipeline.invoke", answer],
            &task,
        ),
    )
    .unwrap();
    let env = nested_env(broker.socket_path());

    let raised = nested_call(&fixture, &env, "orbit.decision.raise", raise(&task)).unwrap();
    assert_eq!(raised["state"], "open", "{raised}");
    assert_eq!(
        task::get_task_decision_requests(&fixture.runtime, &task)
            .unwrap()
            .len(),
        1
    );
    let rows = fixture.rows("orbit.decision.raise");
    assert!(
        rows.iter()
            .any(|row| row.brokered && row.status == AuditEventStatus::Success),
        "{rows:?}"
    );
    let refusal = nested_call(&fixture, &env, "orbit.pipeline.invoke", invoke).unwrap_err();
    assert!(refusal.contains(operator_only), "{refusal}");
    let answered = broker_call(
        broker.socket_path(),
        answer,
        json!({"id": raised["id"], "choice": 1}),
        &fixture.cwd,
    );
    assert_ne!(answered["ok"], true, "{answered}");

    // The host decides for a confined caller, though it is not one itself: no
    // answer is taken on that caller's behalf, whoever it says is answering.
    let served = fixture
        .runtime
        .clone()
        .map_base(|base| base.serving_caller(in_process_env.clone(), fixture.cwd.clone()));
    assert!(served.base().decision_process_confined());
    let request = raised["id"].as_str().unwrap();
    let answer_from = |runtime| {
        task::answer_decision_request_as_human(runtime, request, "1", None, "human".into(), None)
    };
    let refused = answer_from(&served).unwrap_err().to_string();
    assert!(refused.contains("unconfined operator session"), "{refused}");
    let open = task::get_decision_request(&fixture.runtime, request)
        .unwrap()
        .unwrap();
    assert_eq!(open.state, orbit_types::task::DecisionRequestState::Open);
    answer_from(&fixture.runtime).expect("an unconfined operator answers it");
}

/// With a broker address that no longer answers, the nested caller reports
/// the broker unavailable and never runs the call. Its failure row goes to
/// the run's host as a report, which cannot be delivered either, so nothing
/// lands in the caller's own store.
#[test]
fn a_dead_broker_never_runs_an_ordinary_call_locally() {
    let fixture = Fixture::new();
    let id = fixture.add_task("[broker]: dead socket");
    let env = nested_env(&fixture.root.path().join("gone.sock"));

    let error = nested_call(
        &fixture,
        &env,
        "orbit.task.update",
        json!({"id": id, "description": "Never applied.", "model": "codex"}),
    )
    .unwrap_err();

    assert!(error.contains("plugin broker"), "{error}");
    assert_eq!(fixture.description(&id), "");
    let rows = fixture.rows("orbit.task.update");
    assert!(
        rows.is_empty(),
        "the caller writes no row of its own: {rows:?}"
    );
}

/// A run the host's store records as succeeded, which no other store knows.
fn succeeded_run(fixture: &Fixture) -> String {
    let jobs = orbit_core::runtime::JobRuns::shared(
        fixture.runtime.stored().sqlite_store().unwrap(),
        fixture.runtime.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run("waited-job", 1, chrono::Utc::now(), Some(json!({})), None)
        .unwrap()
        .run_id;
    jobs.mark_job_run_running(&run, chrono::Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(
        &run,
        orbit_types::workflow::JobRunState::Success,
        chrono::Utc::now(),
        None,
    )
    .unwrap();
    run
}

fn invocations(fixture: &Fixture, tool: &str) -> usize {
    fixture
        .rows(tool)
        .iter()
        .filter(|row| row.target_type.as_deref() == Some("tool"))
        .count()
}

/// A wait in the sandboxed caller takes every status check from the host:
/// it settles on the host's run state, which the caller's own stores do not
/// hold, and its one invocation record is the caller's report, which the host
/// keeps apart from its audit rows.
#[test]
fn a_wait_through_its_broker_settles_on_the_hosts_run_state() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: wait");
    let run = succeeded_run(&fixture);
    let broker = start_test_run_broker(&fixture.host(), fixture.wait_run(&task)).unwrap();
    let caller = Fixture::in_workspace(Some(&fixture));
    assert_eq!(caller.workspace_id(), fixture.workspace_id());

    let answer = nested_call(
        &caller,
        &nested_env(broker.socket_path()),
        "orbit.pipeline.wait",
        json!({"run_ids": run, "timeout_seconds": 5}),
    )
    .unwrap();

    assert_eq!(answer["results"][0]["status"], "success", "{answer}");
    assert_eq!(invocations(&caller, "orbit.pipeline.wait"), 0);
    let reports = fixture.reports("orbit.pipeline.wait");
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].report.job_run_id.as_deref(), Some(RUN_ID));
}

/// A wait opened in another workspace is refused by the run's broker, never
/// answered from the run's own workspace, where its run is unknown.
#[test]
fn a_wait_opened_in_another_workspace_is_refused() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: foreign wait");
    let broker = start_test_run_broker(&fixture.host(), fixture.wait_run(&task)).unwrap();
    let caller = Fixture::new();
    let run = succeeded_run(&caller);

    let error = nested_call(
        &caller,
        &nested_env(broker.socket_path()),
        "orbit.pipeline.wait",
        json!({"run_ids": run, "timeout_seconds": 5}),
    )
    .unwrap_err();

    assert!(
        error.contains("serves only this run's workspace"),
        "{error}"
    );
}

/// A `github.*` read runs on the host for the run's own workspace only. One
/// opened in another workspace is refused there, whether its input names the
/// workspace or only the adapter selected it, never answered from the run's
/// own repository.
#[test]
fn a_github_read_opened_in_another_workspace_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    const READS: [&str; 9] = [
        "github.auth.status",
        "github.pr.delivery",
        "github.pr.list",
        "github.pr.state",
        "github.ref.checks",
        "github.run.list",
        "github.run.logs",
        "github.run.view",
        "github.tag.list",
    ];

    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: foreign github read");
    // The host's `gh`, so no real one and no network answers.
    let bin = fixture.root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("gh"), "#!/bin/sh\necho '[]'\n").unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let host_env = Env::capture();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let host = with_runtime_env(
        fixture.runtime.clone(),
        Env::from_vars(
            host_env
                .vars()
                .chain([(OsStr::new("PATH"), path.as_os_str())]),
        ),
    );
    let mut run = fixture.run(&READS, &task);
    run.workspace = Some(fixture.workspace_id());
    let broker = start_test_run_broker(&host, run).unwrap();
    // The envelope names the run's workspace, whatever the adapter opens.
    let env = {
        let nested = nested_env(broker.socket_path());
        let workspace = fixture.workspace_id();
        Env::from_vars(
            nested
                .vars()
                .chain([(OsStr::new("ORBIT_WORKSPACE"), OsStr::new(&workspace))]),
        )
    };

    let own = Fixture::in_workspace(Some(&fixture));
    for tool in ["github.auth.status", "github.run.list"] {
        nested_call(&own, &env, tool, json!({})).unwrap();
        let rows = fixture.rows(tool);
        assert!(
            rows.len() == 1 && rows[0].brokered && rows[0].status == AuditEventStatus::Success,
            "{tool} ran once, on the host: {rows:?}"
        );
    }

    let other = Fixture::new();
    assert_ne!(other.workspace_id(), fixture.workspace_id());
    for tool in READS {
        for input in [json!({}), json!({"workspace": other.workspace_id()})] {
            let error = nested_call(&other, &env, tool, input.clone()).unwrap_err();
            assert!(
                error.contains("serves only this run's workspace"),
                "{tool} {input}: {error}"
            );
        }
    }
}

/// A wait whose broker is gone ends with the broker's error, never with an
/// answer read from the caller's own stores.
#[test]
fn a_wait_whose_broker_is_gone_errors() {
    let fixture = Fixture::new();
    let run = succeeded_run(&fixture);
    let env = nested_env(&fixture.root.path().join("gone.sock"));

    let error = nested_call(
        &fixture,
        &env,
        "orbit.pipeline.wait",
        json!({"run_ids": run, "timeout_seconds": 5}),
    )
    .unwrap_err();

    assert!(error.contains("plugin broker"), "{error}");
}

/// A caller runtime with its own stores, whose audit database refuses every
/// reservation and row, so nothing the caller records can land.
fn unwritable_caller(fixture: &Fixture) -> Run {
    let global = fixture.root.path().join("caller/.orbit");
    let orbit = fixture.root.path().join("caller-repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    let caller = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    rusqlite::Connection::open(global.join("orbit.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_reservation BEFORE INSERT ON audit_reservations
             BEGIN SELECT RAISE(ABORT, 'caller audit store refuses writes'); END;
             CREATE TRIGGER refuse_row BEFORE INSERT ON audit_events
             BEGIN SELECT RAISE(ABORT, 'caller audit store refuses writes'); END;",
        )
        .unwrap();
    caller
}

/// Relay one framed request from `listen` to the broker at `broker`, after
/// `rewrite`, and read the broker's whole reply. The reply reaches the
/// caller only when `forward_reply`; otherwise the connection closes after
/// the host answered, as a reply lost in transit.
fn relay_once(
    listen: &Path,
    broker: &Path,
    rewrite: fn(&mut Value),
    forward_reply: bool,
) -> std::thread::JoinHandle<()> {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};

    fn read_frame(stream: &mut UnixStream) -> Vec<u8> {
        let mut header = [0u8; 4];
        stream.read_exact(&mut header).unwrap();
        let mut body = vec![0u8; u32::from_be_bytes(header) as usize];
        stream.read_exact(&mut body).unwrap();
        body
    }
    fn write_frame(stream: &mut UnixStream, body: &[u8]) {
        stream
            .write_all(&u32::try_from(body.len()).unwrap().to_be_bytes())
            .unwrap();
        stream.write_all(body).unwrap();
    }

    let listener = UnixListener::bind(listen).unwrap();
    let broker = broker.to_path_buf();
    std::thread::spawn(move || {
        let (mut caller, _) = listener.accept().unwrap();
        let mut request: Value = serde_json::from_slice(&read_frame(&mut caller)).unwrap();
        rewrite(&mut request);
        let mut host = UnixStream::connect(&broker).unwrap();
        write_frame(&mut host, request.to_string().as_bytes());
        let reply = read_frame(&mut host);
        if forward_reply {
            write_frame(&mut caller, &reply);
        }
    })
}

fn caller_call(caller: &Run, env: &Env, tool: &str, input: Value) -> String {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
        &with_runtime_env(caller.clone(), env.clone()),
        env,
        ToolCommandCall {
            name: tool,
            input,
            agent_override: None,
            model_override: None,
            entry_point: ToolEntryPoint::Mcp,
            session_context: ToolSessionContext::default(),
        },
    )
    .map(|outcome| outcome.value.to_string())
    .unwrap_err()
    .to_string()
}

/// A reply lost after the host committed leaves the caller not knowing the
/// outcome. The caller records that without reserving, and when it cannot
/// record it still returns the unknown outcome: no claim that nothing
/// changed, and no retry advice. The host made the change once and wrote its
/// one row.
#[test]
fn a_reply_lost_after_the_host_committed_reports_an_unknown_outcome() {
    let fixture = Fixture::new();
    let id = fixture.add_task("[broker]: lost reply");
    let broker = start_test_run_broker(
        &fixture.host(),
        fixture.run(&["orbit.task.update", "orbit.task.show"], &id),
    )
    .unwrap();
    let relay = fixture.root.path().join("relay.sock");
    let relayed = relay_once(&relay, broker.socket_path(), |_| {}, false);
    let caller = unwritable_caller(&fixture);

    let error = caller_call(
        &caller,
        &nested_env(&relay),
        "orbit.task.update",
        json!({"id": id, "description": "Applied once.", "model": "codex"}),
    );
    relayed.join().unwrap();

    assert!(
        error.contains("outcome unknown")
            && error.contains("if this call changes anything")
            && error.contains("check its effect"),
        "the error keeps the unknown outcome: {error}"
    );
    assert!(
        !error.contains("can be retried") && !error.contains("Nothing was changed"),
        "the error gives no retry advice and claims nothing about the change: {error}"
    );
    assert_eq!(fixture.description(&id), "Applied once.");
    let rows = fixture.rows("orbit.task.update");
    let invocations: Vec<_> = rows
        .iter()
        .filter(|row| row.target_type.as_deref() == Some("tool"))
        .collect();
    assert!(
        invocations.len() == 1
            && invocations[0].brokered
            && invocations[0].status == AuditEventStatus::Success,
        "the host made one change and wrote one row: {rows:?}"
    );
}

/// The host's listener refuses a request before dispatch. Nothing ran, the
/// caller records the refusal without reserving, and when it cannot record
/// it the host's refusal is still returned unchanged.
#[test]
fn a_host_refusal_before_dispatch_is_returned_unchanged() {
    let fixture = Fixture::new();
    let id = fixture.add_task("[broker]: refused before dispatch");
    let broker = start_test_run_broker(
        &fixture.host(),
        fixture.run(&["orbit.task.update", "orbit.task.show"], &id),
    )
    .unwrap();
    let relay = fixture.root.path().join("relay.sock");
    let relayed = relay_once(
        &relay,
        broker.socket_path(),
        |request| request["schema_version"] = json!(99),
        true,
    );
    let caller = unwritable_caller(&fixture);

    let error = caller_call(
        &caller,
        &nested_env(&relay),
        "orbit.task.update",
        json!({"id": id, "description": "Never applied.", "model": "codex"}),
    );
    relayed.join().unwrap();

    assert!(
        error.contains("plugin_broker_invalid_request") || error.contains("schema_version"),
        "the host's refusal is returned: {error}"
    );
    assert!(!error.contains("audit record"), "{error}");
    assert_eq!(fixture.description(&id), "");
    assert!(
        fixture
            .rows("orbit.task.update")
            .iter()
            .all(|row| !row.brokered),
        "the host dispatched nothing"
    );
}

/// Sends one invocation report to a served run's broker and returns its reply.
fn report_call(socket: &Path, report: Value, cwd: &Path) -> Value {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    let request = json!({
        "schema_version": 1,
        "kind": "invocation_report",
        "tool": orbit_core::runtime::plugin::broker::INVOCATION_REPORT_TOOL,
        "input": report,
        "cwd": cwd,
    });
    let mut stream = UnixStream::connect(socket).unwrap();
    let body = request.to_string().into_bytes();
    stream
        .write_all(&u32::try_from(body.len()).unwrap().to_be_bytes())
        .unwrap();
    stream.write_all(&body).unwrap();
    let mut header = [0u8; 4];
    stream.read_exact(&mut header).unwrap();
    let mut response = vec![0u8; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut response).unwrap();
    serde_json::from_slice(&response).unwrap()
}

/// A caller's report of a call that ran in the caller is stored under the
/// run's identity, apart from the audit rows, so nothing that decides an
/// outcome reads it. A report sent again under its key is stored once. A
/// report that names an identity field, claims a success for a call the host
/// runs, or carries an unusable key is refused, and a held reservation stays
/// held.
#[test]
fn a_callers_report_is_stored_as_the_runs_apart_from_the_audit_rows() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: report");
    let broker =
        start_test_run_broker(&fixture.host(), fixture.run(&["proc.spawn"], &task)).unwrap();
    let held = orbit_store::contract::AuditReservationParams {
        execution_id: "exec-held".into(),
        tool_name: "proc.spawn".into(),
        entry_point: "run".into(),
        role: "codex".into(),
        workspace_id: None,
        task_id: Some(task.clone()),
        job_run_id: Some(RUN_ID.into()),
        activity_id: None,
        pid: std::process::id(),
        pid_start_time: None,
        peer_pid: None,
        host: None,
        target: None,
        destination_workspace_id: None,
    };
    fixture
        .runtime
        .stored()
        .reserve_audit_record(&held, None)
        .unwrap();
    let report = json!({
        "key": "invocation-1",
        "command": "tool",
        "subcommand": "run",
        "tool_name": "proc.spawn",
        "target_type": "tool",
        "target_id": "proc.spawn",
        "status": "success",
        "exit_code": 0,
        "duration_ms": 5,
        "error_message": null,
        "arguments_json": "{\"program\":\"true\"}",
    });

    let mut forged = report.clone();
    forged["task_id"] = json!("ORB-FORGED");
    let refused = report_call(broker.socket_path(), forged, &fixture.cwd);
    assert_ne!(refused["ok"], true, "{refused}");
    let mut claimed = report.clone();
    claimed["tool_name"] = json!("orbit.task.update");
    let refused_claim = report_call(broker.socket_path(), claimed, &fixture.cwd);
    assert_ne!(refused_claim["ok"], true, "{refused_claim}");
    let mut unusable = report.clone();
    unusable["key"] = json!("a key/with a slash");
    let refused_key = report_call(broker.socket_path(), unusable, &fixture.cwd);
    assert_ne!(refused_key["ok"], true, "{refused_key}");
    let stored = report_call(broker.socket_path(), report.clone(), &fixture.cwd);
    assert_eq!(stored["ok"], true, "{stored}");
    assert_eq!(stored["output"]["stored"], "stored", "{stored}");
    let again = report_call(broker.socket_path(), report, &fixture.cwd);
    assert_eq!(again["output"]["stored"], "already_stored", "{again}");

    let reports = fixture.reports("proc.spawn");
    assert_eq!(reports.len(), 1, "{reports:?}");
    let row = &reports[0].report;
    assert_eq!(row.task_id.as_deref(), Some(task.as_str()));
    assert_eq!(row.job_run_id.as_deref(), Some(RUN_ID));
    assert_eq!(row.activity_id.as_deref(), Some("agent_implement"));
    assert_ne!(row.execution_id, "exec-held");
    assert!(fixture.reports("orbit.task.update").is_empty());
    assert!(fixture.rows("proc.spawn").is_empty());
    let snapshot = fixture
        .runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .unwrap();
    assert!(
        !snapshot
            .audit_event()
            .execution_exists(&row.execution_id)
            .unwrap()
    );
    assert!(
        snapshot
            .audit_reservation()
            .get("exec-held")
            .unwrap()
            .is_some()
    );
}

/// Sets every file and directory under `roots` writable or not.
fn set_writable(roots: &[&Path], writable: bool) {
    for root in roots {
        let status = std::process::Command::new("/bin/chmod")
            .args(["-R", if writable { "u+w" } else { "a-w" }])
            .arg(root)
            .status()
            .unwrap();
        assert!(status.success(), "chmod {}", root.display());
    }
}

/// A caller beside a run's broker, whose stores it cannot write, sees what
/// the host commits after it opened them: the host holds every store it
/// serves open from the broker's start, so their write-ahead logs stay
/// readable beside the files and no checkpoint is needed.
#[test]
fn a_write_free_caller_reads_what_the_host_commits_while_it_reads() {
    let mut fixture = Fixture::new();
    let task = fixture.add_task("[broker]: before the run");
    let global = fixture.root.path().join("home/.orbit");
    let orbit = fixture.root.path().join("repo/.orbit");
    // A host that starts the run with nothing open beyond what it opens itself.
    fixture.runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    let broker = start_test_run_broker(&fixture.host(), fixture.run(&[], &task)).unwrap();

    set_writable(&[&global, &orbit], false);
    let caller = orbit_core::composition::from_resolved_roots(
        &nested_env(broker.socket_path()),
        &global,
        &orbit,
        &orbit,
    );
    let opened = caller
        .as_ref()
        .map_err(ToString::to_string)
        .and_then(|caller| {
            caller
                .stored()
                .stores()
                .lexical_index()
                .and_then(|index| index.store().map(|_| ()))
                .map_err(|error| error.to_string())
        });
    set_writable(&[&global, &orbit], true);
    opened.unwrap();
    let caller = caller.unwrap();
    assert!(caller.stored().is_write_free());

    let later = fixture.add_task("[broker]: committed while the caller reads");
    set_writable(&[&global, &orbit], false);
    let seen = caller
        .stored()
        .stores()
        .lexical_index()
        .and_then(|index| index.store()?.substring_task_ids("while the caller reads"));
    set_writable(&[&global, &orbit], true);
    assert!(
        seen.unwrap().contains(&later),
        "the caller reads the host's later commit"
    );
}

fn jobs(fixture: &Fixture) -> std::sync::Arc<orbit_core::runtime::JobRuns> {
    orbit_core::runtime::JobRuns::shared(
        fixture.runtime.stored().sqlite_store().unwrap(),
        fixture.runtime.base().workspace_id().unwrap(),
    )
}

/// A run still recorded as running under a worker process that has ended:
/// the host's stale-run pass finalizes it.
fn stale_run(fixture: &Fixture) -> String {
    let jobs = jobs(fixture);
    let started = chrono::Utc::now() - chrono::Duration::minutes(9);
    let run = jobs
        .insert_job_run("stale-job", 1, started, Some(json!({})), None)
        .unwrap()
        .run_id;
    let owner = orbit_common::test_env::spawn_unrelated_process();
    jobs.mark_job_run_running(&run, started, owner.pid())
        .unwrap();
    drop(owner);
    run
}

/// The run's stored state, read without reconciling it.
fn run_state(fixture: &Fixture, run: &str) -> orbit_types::workflow::JobRunState {
    jobs(fixture).get_job_run_state(run).unwrap().unwrap()
}

/// One wait status check sent to the run's broker, as the caller's wait loop
/// sends it.
fn wait_check(fixture: &Fixture, socket: &Path, input: Value) -> Value {
    broker_request(
        socket,
        &json!({
            "schema_version": 1,
            "kind": "pipeline_wait_check",
            "tool": "orbit.pipeline.wait",
            "input": input,
            "cwd": fixture.cwd,
            "workspace": fixture.workspace_id(),
            "entry_point": "cli",
            "dry_run": false,
        }),
    )
}

/// Run `sql` against the host's global database, where its audit rows,
/// reservations and runs live.
fn host_sql(fixture: &Fixture, sql: &str) {
    rusqlite::Connection::open(fixture.root.path().join("home/.orbit/orbit.db"))
        .unwrap()
        .execute_batch(sql)
        .unwrap();
}

/// A wait status check only reads. A check the host refuses writes nothing,
/// not even the wait's start; and when the host cannot reserve the
/// finalization of a stale run, it leaves the run alone and still answers.
#[test]
fn a_refused_wait_check_or_an_unreserved_finalization_changes_nothing() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: read-only wait");
    let broker = start_test_run_broker(&fixture.host(), fixture.wait_run(&task)).unwrap();
    let stale = stale_run(&fixture);
    let task_before = format!(
        "{:?}",
        task::get_task(fixture.runtime.stored(), &task).unwrap()
    );
    let started = || fixture.rows("pipeline.wait.started").len();

    let refused = wait_check(
        &fixture,
        broker.socket_path(),
        json!({"run_ids": [stale], "first": true, "deadline_passed": "yes"}),
    );
    assert_ne!(refused["ok"], true, "{refused}");
    assert_eq!(started(), 0, "a refused check records no wait start");
    assert_eq!(
        run_state(&fixture, &stale),
        orbit_types::workflow::JobRunState::Running
    );

    host_sql(
        &fixture,
        "CREATE TRIGGER refuse_finalize BEFORE INSERT ON audit_reservations
         WHEN NEW.tool_name = 'orbit.run.stale_finalize'
         BEGIN SELECT RAISE(ABORT, 'no reservation'); END;",
    );
    let answer = wait_check(&fixture, broker.socket_path(), json!({"run_ids": [stale]}));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["output"]["settled"], false, "{answer}");
    assert_eq!(
        run_state(&fixture, &stale),
        orbit_types::workflow::JobRunState::Running,
        "a finalization the host could not reserve never ran"
    );
    assert_eq!(
        format!(
            "{:?}",
            task::get_task(fixture.runtime.stored(), &task).unwrap()
        ),
        task_before
    );
}

/// The host finalizes a stale run under a reservation of its own: the run
/// is the target and the waiting run the correlation, with no peer, since
/// no caller asked for it. Interrupted before its outcome row, the
/// reservation stays held naming the run.
#[test]
fn an_interrupted_stale_run_finalization_leaves_its_reservation_naming_the_run() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: interrupted finalization");
    let broker = start_test_run_broker(&fixture.host(), fixture.wait_run(&task)).unwrap();
    let stale = stale_run(&fixture);
    host_sql(
        &fixture,
        "CREATE TRIGGER stop_finalize_row BEFORE INSERT ON audit_events
         WHEN NEW.tool_name = 'orbit.run.stale_finalize'
         BEGIN SELECT RAISE(ABORT, 'stopped before the outcome'); END;",
    );

    let answer = wait_check(&fixture, broker.socket_path(), json!({"run_ids": [stale]}));

    assert_eq!(answer["ok"], true, "{answer}");
    let held: Vec<_> = fixture
        .runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .unwrap()
        .audit_reservation()
        .list()
        .unwrap()
        .into_iter()
        .filter(|held| held.reservation.tool_name == STALE_FINALIZE)
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    let reservation = &held[0].reservation;
    assert_eq!(
        reservation.target.as_deref(),
        Some(format!("run_id={stale}").as_str())
    );
    assert_eq!(reservation.job_run_id.as_deref(), Some(RUN_ID));
    assert_eq!(reservation.peer_pid, None);
}

/// A stale run the host fails to finalize is not tried again on every
/// check: however often the wait checks, it leaves at most one row.
#[test]
fn a_stale_run_that_cannot_be_finalized_leaves_at_most_one_row() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: unfinalizable run");
    let broker = start_test_run_broker(&fixture.host(), fixture.wait_run(&task)).unwrap();
    let stale = stale_run(&fixture);
    host_sql(
        &fixture,
        &format!(
            "CREATE TRIGGER keep_running BEFORE UPDATE ON job_runs
             WHEN OLD.run_id = '{stale}'
             BEGIN SELECT RAISE(ABORT, 'run kept'); END;"
        ),
    );

    for _ in 0..3 {
        let answer = wait_check(&fixture, broker.socket_path(), json!({"run_ids": [stale]}));
        assert_eq!(answer["ok"], true, "{answer}");
    }

    let rows = fixture.rows(STALE_FINALIZE);
    assert!(rows.len() <= 1, "{rows:?}");
    assert_eq!(
        run_state(&fixture, &stale),
        orbit_types::workflow::JobRunState::Running
    );
}

/// The stale-run finalization is the host's own act. A caller naming it in
/// an ordinary call is refused, the run is untouched, and the row the call
/// leaves is the caller's brokered one, never an unbrokered success like the
/// host's.
#[test]
fn a_caller_cannot_make_the_hosts_stale_run_finalization() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: named finalization");
    let broker =
        start_test_run_broker(&fixture.host(), fixture.run(&[STALE_FINALIZE], &task)).unwrap();
    let stale = stale_run(&fixture);

    let response = broker_call(
        broker.socket_path(),
        STALE_FINALIZE,
        json!({"run_id": stale}),
        &fixture.cwd,
    );

    assert_ne!(response["ok"], true, "{response}");
    assert_eq!(
        run_state(&fixture, &stale),
        orbit_types::workflow::JobRunState::Running
    );
    let rows = fixture.rows(STALE_FINALIZE);
    assert!(
        rows.iter()
            .all(|row| row.brokered && row.status != AuditEventStatus::Success),
        "{rows:?}"
    );
}

/// A report the host stored whose answer never came back is stored once,
/// however often the caller tries it, and the caller's warning says the host
/// may have it rather than that it was lost.
#[test]
fn a_stored_report_whose_answer_is_lost_is_stored_once_and_not_called_lost() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: report answer lost");
    let run = succeeded_run(&fixture);
    let broker = start_test_run_broker(&fixture.host(), fixture.wait_run(&task)).unwrap();
    let caller = Fixture::in_workspace(Some(&fixture));
    let relay = fixture.root.path().join("relay.sock");
    let _relay =
        AnswerDroppingRelay::start(&relay, broker.socket_path(), AnswerDroppingRelay::report);
    let _ = orbit_core::app::take_owed_audit_warning();

    let answer = nested_call(
        &caller,
        &nested_env(&relay),
        "orbit.pipeline.wait",
        json!({"run_ids": run, "timeout_seconds": 5}),
    )
    .unwrap();

    assert_eq!(answer["results"][0]["status"], "success", "{answer}");
    assert_eq!(fixture.reports("orbit.pipeline.wait").len(), 1);
    let warning = orbit_core::app::take_owed_audit_warning().expect("the report stays owed");
    assert!(
        warning.contains("may have stored it") && !warning.contains("lost"),
        "{warning}"
    );
}

/// A row an earlier call on the thread left owed is not carried into the
/// next command's: the next command's row is reported under its own key and
/// stored as a second report.
#[test]
fn an_owed_row_is_not_carried_into_the_next_commands_report() {
    let fixture = Fixture::new();
    let task = fixture.add_task("[broker]: owed row then command");
    let run = succeeded_run(&fixture);
    let broker = start_test_run_broker(&fixture.host(), fixture.wait_run(&task)).unwrap();
    let caller = Fixture::in_workspace(Some(&fixture));
    let relay = fixture.root.path().join("relay.sock");
    let relayed =
        AnswerDroppingRelay::start(&relay, broker.socket_path(), AnswerDroppingRelay::report);
    nested_call(
        &caller,
        &nested_env(&relay),
        "orbit.pipeline.wait",
        json!({"run_ids": run, "timeout_seconds": 5}),
    )
    .unwrap();
    drop(relayed);
    assert_eq!(fixture.reports_of(None).len(), 1);

    let env = nested_env(broker.socket_path());
    let core =
        orbit_core::composition::core_for_command(with_runtime_env(caller.runtime.clone(), env));
    orbit_core::app::plugin::exec(&core, orbit_core::app::plugin::Command::List).unwrap();

    assert_eq!(
        fixture.reports_of(None).len(),
        2,
        "{:?}",
        fixture.reports_of(None)
    );
}

/// Opening a runtime beside a run's broker does none of an open's own
/// upkeep: a stale run stays as the host recorded it, and roots that hold
/// nothing yet get no store, configuration or seeded record.
#[test]
fn an_open_beside_a_broker_changes_nothing_it_opens() {
    let fixture = Fixture::new();
    let stale = stale_run(&fixture);
    let env = Env::from_vars([(
        "ORBIT_PLUGIN_BROKER",
        fixture.root.path().join("broker.sock").into_os_string(),
    )]);
    let global = fixture.root.path().join("home/.orbit");
    let workspace = fixture.root.path().join("repo/.orbit");

    let _opened =
        orbit_core::composition::from_resolved_roots(&env, &global, &workspace, &workspace)
            .unwrap();
    assert_eq!(
        run_state(&fixture, &stale),
        orbit_types::workflow::JobRunState::Running
    );

    let empty = fixture.root.path().join("empty");
    std::fs::create_dir_all(empty.join("global")).unwrap();
    std::fs::create_dir_all(empty.join("repo/.orbit")).unwrap();
    let _refused = orbit_core::composition::from_resolved_roots(
        &env,
        &empty.join("global"),
        &empty.join("repo/.orbit"),
        &empty.join("repo/.orbit"),
    );
    // Only the process-generation coordination files an open joins are
    // there: no database, configuration or seeded record.
    for root in [empty.join("global"), empty.join("repo/.orbit")] {
        let created: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with(".generation"))
            .collect();
        assert!(created.is_empty(), "{}: {created:?}", root.display());
    }
}
