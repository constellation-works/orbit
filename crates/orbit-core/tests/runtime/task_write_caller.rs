//! Who a task write counts as, by the route it arrives on.
//!
//! The same update is sent through the task command, the tool entry, a run's
//! broker and a plugin backend's host route. The route decides what the write
//! may do; no field it carries does.
#![cfg(unix)]

use chrono::Utc;
use orbit_common::Env;
use orbit_common::governance::task::{TASK_CLI_OPTIONS_PARAM, TaskVerb};
use orbit_core::adapter::command::{
    ToolCommandCall, ToolEntryPoint,
    execute_tool_command_dispatch_with_session_context_and_env as dispatch,
};
use orbit_core::app::run::escalation_triage_eligibility_json;
use orbit_core::app::task::{
    self, DashboardAction, DashboardWrite, TaskAddParams, TaskUpdateInput,
};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::composition::{core_for_command, core_for_session};
use orbit_core::runtime::Run;
use orbit_core::test_support::{
    EngineHost, broker_socket, start_test_agent_run_broker, with_runtime_env,
};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{
    ArtifactWriter, PilotAdmissionVerdict, Task, TaskComment, TaskDecision, TaskHistoryEntry,
    TaskStatus,
};
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use orbit_types::workflow::{OwedCriterion, POST_DEPLOY_OWED_EVENT, PostDeployOwed};
use serde_json::{Map, Value, json};
use tempfile::TempDir;

use super::admission_audit::callback::{bind_live_callback_session, record_callback_plugin};

const RUN_ID: &str = "jrun-task-write-callers";

const UPDATE: &str = "orbit.task.update";

const ARTIFACT: &str = "orbit.task.artifact";

/// The label the dashboard's comment form signs with.
const AUTHOR: &str = "human";

const OPERATOR: (&str, &str) = ("ORBIT_OPERATOR", "1");

const COMMANDS: [Route; 4] = [
    Route::OperatorCommand,
    Route::TerminalCommand,
    Route::Command,
    Route::AgentCommand,
];

const TOOL_CALLS: [Route; 8] = [
    Route::OperatorToolRun,
    Route::ToolRun,
    Route::OperatorSession,
    Route::AgentSession,
    Route::Broker,
    Route::PluginOfOperator,
    Route::PluginOfTerminal,
    Route::Plugin,
];

/// The routes a person's own write takes.
const OPERATORS: [Route; 6] = [
    Route::OperatorCommand,
    Route::TerminalCommand,
    Route::OperatorToolRun,
    Route::OperatorSession,
    Route::OperatorDashboard,
    Route::OperatorDashboardComment,
];

/// The routes of a caller that is an agent, or that nothing proves to be a
/// person.
const OTHERS: [Route; 10] = [
    Route::Command,
    Route::AgentCommand,
    Route::ToolRun,
    Route::AgentSession,
    Route::Dashboard,
    Route::DashboardComment,
    Route::Broker,
    Route::PluginOfOperator,
    Route::PluginOfTerminal,
    Route::Plugin,
];

const EFFECTS: [Effect; 17] = [
    Effect {
        name: "sign off a stable-tier break",
        tool: UPDATE,
        task: |fixture| fixture.tagged(TaskStatus::Proposed, &["stable-tier-breaking"]),
        fields: |_| json!({"comment": "task-pilot-admission: clear\nThe owner agreed."}),
        options: None,
        present: |fixture, id| fixture.recorded(id, "stable_tier_breaking_resolved"),
        also_on: &[Route::OperatorDashboard, Route::OperatorDashboardComment],
    },
    Effect {
        name: "answer an operator-validation hold",
        tool: UPDATE,
        task: Fixture::operator_validation_hold,
        fields: |_| json!({"comment": "task-pilot-admission: clear\nRan it by hand."}),
        options: None,
        present: |fixture, id| fixture.recorded(id, "operator_validation_resolved"),
        also_on: &[Route::OperatorDashboard, Route::OperatorDashboardComment],
    },
    Effect {
        name: "rescope an operator-validation hold",
        tool: UPDATE,
        task: Fixture::operator_validation_hold,
        fields: |_| json!({"acceptance_criteria": ["The unit tests pass."]}),
        options: None,
        present: |fixture, id| fixture.recorded(id, "operator_validation_resolved"),
        also_on: &[Route::OperatorDashboard],
    },
    Effect {
        name: "approve a duplicate anyway",
        tool: UPDATE,
        task: |fixture| {
            let id = fixture.task(TaskStatus::Backlog);
            fixture.assess(
                &id,
                json!({"duplicate_of": {"task_id": id, "evidence": "It is covered already."}}),
            );
            id
        },
        fields: |_| json!({"comment": "task-pilot-admission: approve-anyway\nIt is not."}),
        options: None,
        present: |fixture, id| fixture.recorded(id, "pilot_admission_decided"),
        also_on: &[Route::OperatorDashboard, Route::OperatorDashboardComment],
    },
    Effect {
        name: "skip the pilot of an assessed task",
        tool: UPDATE,
        task: |fixture| {
            let id = fixture.task(TaskStatus::Backlog);
            fixture.assess(&id, json!({}));
            id
        },
        fields: |_| json!({"tags": ["no-pilot"]}),
        options: None,
        present: |fixture, id| fixture.has_tag(id, "no-pilot"),
        also_on: &[Route::OperatorDashboard],
    },
    Effect {
        name: "waive readiness",
        tool: UPDATE,
        task: |fixture| fixture.task(TaskStatus::Backlog),
        fields: |_| json!({"tags": ["readiness-waived"]}),
        options: None,
        present: |fixture, id| fixture.has_tag(id, "readiness-waived"),
        also_on: &[Route::OperatorDashboard],
    },
    Effect {
        name: "choose light delivery",
        tool: UPDATE,
        task: |fixture| fixture.task(TaskStatus::Backlog),
        fields: |_| json!({"tags": ["skip-review"]}),
        options: None,
        present: |fixture, id| fixture.has_tag(id, "skip-review"),
        also_on: &[
            Route::OperatorToolRun,
            Route::OperatorSession,
            Route::OperatorDashboard,
        ],
    },
    Effect {
        name: "drop the security-state review",
        tool: UPDATE,
        task: |fixture| fixture.tagged(TaskStatus::Backlog, &["security-state-review"]),
        fields: |_| json!({"tags": ["reviewed"]}),
        options: None,
        present: |fixture, id| !fixture.has_tag(id, "security-state-review"),
        also_on: &[
            Route::OperatorToolRun,
            Route::OperatorSession,
            Route::OperatorDashboard,
        ],
    },
    Effect {
        name: "release an approval hold",
        tool: UPDATE,
        task: |fixture| fixture.tagged(TaskStatus::Proposed, &["security"]),
        fields: |_| json!({"tags": []}),
        options: None,
        present: |fixture, id| !fixture.has_tag(id, "security"),
        also_on: &[Route::OperatorDashboard],
    },
    Effect {
        name: "record a post-deploy result",
        tool: UPDATE,
        task: Fixture::owed_criterion,
        fields: |_| json!({"comment": "post-deploy: met 1\nMeasured on the deployed build."}),
        options: None,
        present: |fixture, id| fixture.recorded(id, "post_deploy_recorded"),
        also_on: &[Route::OperatorDashboard, Route::OperatorDashboardComment],
    },
    Effect {
        name: "force a status",
        tool: UPDATE,
        task: |fixture| fixture.task(TaskStatus::Done),
        fields: |_| json!({"status": "backlog"}),
        options: Some(|| json!({"force": true})),
        present: |fixture, id| fixture.read(id).status == TaskStatus::Backlog,
        also_on: &[Route::OperatorDashboard],
    },
    Effect {
        name: "discard a candidate",
        tool: UPDATE,
        task: |fixture| fixture.task(TaskStatus::Backlog),
        fields: |_| json!({}),
        options: Some(|| json!({"discard_candidate": true})),
        present: |fixture, id| fixture.recorded(id, "candidate_discarded"),
        also_on: &[],
    },
    Effect {
        name: "close a human crew's task",
        tool: UPDATE,
        task: |fixture| fixture.human_crew_task(TaskStatus::Backlog),
        fields: |_| json!({"status": "done"}),
        options: None,
        present: |fixture, id| fixture.read(id).status == TaskStatus::Done,
        also_on: &[Route::OperatorDashboard],
    },
    Effect {
        name: "approve a human crew's reviewed task",
        tool: UPDATE,
        task: |fixture| fixture.human_crew_task(TaskStatus::Review),
        fields: |_| json!({}),
        options: Some(|| json!({"approve": true})),
        present: |fixture, id| fixture.read(id).status == TaskStatus::Done,
        also_on: &[Route::OperatorDashboard],
    },
    Effect {
        name: "move a human crew's task past the lifecycle",
        tool: UPDATE,
        task: |fixture| fixture.human_crew_task(TaskStatus::Backlog),
        fields: |_| json!({"status": "review"}),
        options: None,
        present: |fixture, id| fixture.read(id).status == TaskStatus::Review,
        also_on: &[Route::OperatorDashboard],
    },
    Effect {
        name: "attach evidence as the operator",
        tool: ARTIFACT,
        task: |fixture| fixture.task(TaskStatus::Backlog),
        fields: |fixture| {
            let source = fixture.runtime.base().paths().repo_root.join("run.txt");
            json!({"source_path": source, "path": "evidence/run.txt"})
        },
        options: None,
        present: |fixture, id| {
            let manifest = task::get_task_artifact_manifest(fixture.runtime.stored(), id).unwrap();
            manifest
                .iter()
                .any(|file| file.writer == Some(ArtifactWriter::Operator))
        },
        also_on: &[Route::OperatorToolRun],
    },
    Effect {
        name: "take work without starting it",
        tool: UPDATE,
        task: |fixture| fixture.task(TaskStatus::Blocked),
        fields: |_| json!({"status": "in-progress", "execution_summary": "Recovered by hand."}),
        options: None,
        present: |fixture, id| {
            fixture.read(id).status == TaskStatus::InProgress && !fixture.recorded(id, "started")
        },
        also_on: &[
            Route::OperatorToolRun,
            Route::OperatorSession,
            Route::OperatorDashboard,
        ],
    },
];

/// How one update reaches the task store.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Route {
    /// `orbit task update` with [`OPERATOR`] set.
    OperatorCommand,
    /// `orbit task update` from a person's terminal.
    TerminalCommand,
    /// `orbit task update` that nothing identifies.
    Command,
    /// `orbit task update` that names an agent's model.
    AgentCommand,
    /// `orbit tool run orbit.task.update` with [`OPERATOR`] set.
    OperatorToolRun,
    /// `orbit tool run orbit.task.update` that nothing identifies.
    ToolRun,
    /// An MCP session its server granted operator capability.
    OperatorSession,
    /// An MCP session its server granted agent capability.
    AgentSession,
    /// The dashboard, on a server with an operator session.
    OperatorDashboard,
    /// The dashboard, on a server without one, started from a terminal with
    /// [`OPERATOR`] set.
    Dashboard,
    /// A comment sent through the dashboard's own comment form, on a server
    /// with an operator session.
    OperatorDashboardComment,
    /// The same form on a server without one, started as [`Self::Dashboard`].
    DashboardComment,
    /// A worker's call, answered by its run's broker.
    Broker,
    /// A plugin backend's call, answered by a host with [`OPERATOR`] set.
    PluginOfOperator,
    /// A plugin backend's call, answered by a host at a person's terminal.
    PluginOfTerminal,
    /// A plugin backend's call, answered by a host nothing identifies.
    Plugin,
}

/// What a write does that only an operator may do.
struct Effect {
    name: &'static str,
    /// The tool that writes it.
    tool: &'static str,
    /// File a task the effect applies to.
    task: fn(&Fixture) -> String,
    /// The write's fields, the task's ID aside.
    fields: fn(&Fixture) -> Value,
    /// The command's own options, when the effect needs one.
    options: Option<fn() -> Value>,
    /// Whether the effect is on the task.
    present: fn(&Fixture, &str) -> bool,
    /// The routes on which an operator gets it, the command aside.
    also_on: &'static [Route],
}

/// A workspace under a root short enough for a broker's socket path.
struct Fixture {
    _root: TempDir,
    runtime: Run,
}

impl Fixture {
    fn new() -> Self {
        Self::with_config("")
    }

    /// A workspace whose configuration also holds `config`.
    fn with_config(config: &str) -> Self {
        let root = tempfile::Builder::new()
            .prefix("otw")
            .tempdir_in("/tmp")
            .unwrap();
        orbit_common::test_env::harden_dir_chain(root.path(), "home/.orbit/state");
        let global = root.path().join("home/.orbit");
        let orbit = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&orbit).unwrap();
        let crews = "[crews.owner]\nkind = \"human\"\ndescription = \"Work done by hand\"\n";
        std::fs::write(orbit.join("config.toml"), format!("{crews}{config}")).unwrap();
        std::fs::write(
            root.path().join("repo/ARCHITECTURE.md"),
            "# Architecture\n\n## Stability tiers\n\n\
             - **stable**: breaking changes need owner sign-off.\n",
        )
        .unwrap();
        std::fs::write(root.path().join("repo/run.txt"), "passed\n").unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
        record_callback_plugin(&runtime, &[UPDATE, ARTIFACT]);
        Self {
            _root: root,
            runtime,
        }
    }

    fn add(&self, params: TaskAddParams) -> String {
        let params = TaskAddParams {
            title: "Write from a known caller".into(),
            plan: "Do it by hand.".into(),
            ..params
        };
        task::add_task(&self.runtime, params).unwrap().id
    }

    fn task(&self, status: TaskStatus) -> String {
        self.tagged(status, &[])
    }

    fn tagged(&self, status: TaskStatus, tags: &[&str]) -> String {
        self.add(TaskAddParams {
            status: Some(status),
            tags: tags.iter().map(ToString::to_string).collect(),
            ..Default::default()
        })
    }

    fn human_crew_task(&self, status: TaskStatus) -> String {
        self.add(TaskAddParams {
            status: Some(status),
            crew: Some("owner".into()),
            ..Default::default()
        })
    }

    /// An assessed task whose criterion only an operator's tool can check.
    fn operator_validation_hold(&self) -> String {
        let id = self.add(TaskAddParams {
            status: Some(TaskStatus::Backlog),
            acceptance_criteria: vec!["Run orbit.pipeline.invoke to check the start.".into()],
            ..Default::default()
        });
        self.assess(&id, json!({}));
        id
    }

    /// A task that owes its first criterion after deploy.
    fn owed_criterion(&self) -> String {
        let id = self.task(TaskStatus::Review);
        let owed = PostDeployOwed {
            run_id: "jrun-delivery".into(),
            criteria: vec![OwedCriterion {
                criterion: 1,
                host: "production".into(),
                command: "measure".into(),
                target: "under 150 ms".into(),
                candidate_evidence: "One read per request.".into(),
            }],
        };
        let entry = TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
            .with_note(Some(serde_json::to_string(&owed).unwrap()))
            .with_decision(Some(TaskDecision::PostDeployOwed(owed)));
        self.automation(
            &id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        );
        id
    }

    /// Record a pilot's `assessment` of the task.
    fn assess(&self, id: &str, mut assessment: Value) {
        assessment["disposition"] = json!("selectors");
        let audit = json!({ "assessment": assessment });
        self.automation(
            id,
            TaskAutomationUpdate {
                append_comments: vec![TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: "task-pilot".into(),
                    message: format!("operation_id={}\n{audit}", "a".repeat(64)),
                    operation_id: None,
                }],
                ..Default::default()
            },
        );
    }

    fn automation(&self, id: &str, update: TaskAutomationUpdate) {
        EngineHost::new(&self.runtime)
            .apply_task_automation_update(id, update)
            .unwrap();
    }

    fn has_tag(&self, id: &str, tag: &str) -> bool {
        self.read(id).tags.iter().any(|held| held == tag)
    }

    fn read(&self, id: &str) -> Task {
        task::get_task(self.runtime.stored(), id).unwrap()
    }

    /// Whether the task's history holds an `event`.
    fn recorded(&self, id: &str, event: &str) -> bool {
        task::get_task_history(self.runtime.stored(), id)
            .unwrap()
            .iter()
            .any(|entry| entry.event == event)
    }

    /// This workspace as a process with `vars` beside its own environment
    /// opens it.
    fn process(&self, vars: &[(&str, &str)]) -> Run {
        let own = Env::capture();
        let env = Env::from_vars(
            own.vars()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .chain(vars.iter().map(|(name, value)| (name.into(), value.into()))),
        );
        with_runtime_env(self.runtime.clone(), env)
    }

    /// Write `effect` to `id` along `route`.
    fn write(&self, route: Route, id: &str, effect: &Effect) -> Result<(), String> {
        let options = effect.options.map(|options| options());
        self.call(route, id, effect.tool, (effect.fields)(self), options)
    }

    /// Send `fields` as an update of `id` along `route`, with `options` as
    /// the command's own options when any are given.
    fn send(
        &self,
        route: Route,
        id: &str,
        fields: Value,
        options: Option<Value>,
    ) -> Result<(), String> {
        self.call(route, id, UPDATE, fields, options)
    }

    fn call(
        &self,
        route: Route,
        id: &str,
        tool: &str,
        mut fields: Value,
        options: Option<Value>,
    ) -> Result<(), String> {
        fields["id"] = json!(id);
        match route {
            Route::OperatorDashboard => {
                let session = Session::new(true);
                return dashboard(self.process(&[]), session, id, tool, fields, options);
            }
            Route::Dashboard => {
                let server = self.process(&[OPERATOR]);
                return at_a_terminal(|| {
                    dashboard(server, Session::new(false), id, tool, fields, options)
                });
            }
            Route::OperatorDashboardComment => {
                return dashboard_comment(self.process(&[]), Session::new(true), &fields, options);
            }
            Route::DashboardComment => {
                let server = self.process(&[OPERATOR]);
                return at_a_terminal(|| {
                    dashboard_comment(server, Session::new(false), &fields, options)
                });
            }
            _ => {}
        }
        if let Some(options) = options {
            fields[TASK_CLI_OPTIONS_PARAM] = options;
        }
        let native = ToolSessionContext::default;
        match route {
            Route::OperatorCommand => command(self.process(&[OPERATOR]), tool, fields),
            Route::TerminalCommand => at_a_terminal(|| command(self.process(&[]), tool, fields)),
            Route::Command => command(self.process(&[]), tool, fields),
            Route::AgentCommand => {
                fields["model"] = json!("claude-opus-5-6");
                command(self.process(&[OPERATOR]), tool, fields)
            }
            Route::OperatorToolRun => tool_call(&self.process(&[OPERATOR]), tool, fields, native()),
            Route::ToolRun => tool_call(&self.process(&[]), tool, fields, native()),
            Route::OperatorSession => {
                let session = session(McpCapability::Operator);
                tool_call(&self.process(&[]), tool, fields, session)
            }
            Route::AgentSession => {
                let session = session(McpCapability::Agent);
                tool_call(&self.process(&[]), tool, fields, session)
            }
            Route::OperatorDashboard
            | Route::Dashboard
            | Route::OperatorDashboardComment
            | Route::DashboardComment => unreachable!("sent above"),
            Route::PluginOfOperator => self.plugin(&self.process(&[OPERATOR]), tool, fields),
            Route::PluginOfTerminal => {
                at_a_terminal(|| self.plugin(&self.process(&[]), tool, fields))
            }
            Route::Plugin => self.plugin(&self.process(&[]), tool, fields),
            Route::Broker => {
                let worktree = std::env::current_dir()
                    .and_then(std::fs::canonicalize)
                    .unwrap();
                let broker = start_test_agent_run_broker(
                    &self.process(&[OPERATOR]),
                    RUN_ID,
                    id,
                    &[UPDATE, ARTIFACT],
                    &worktree,
                )
                .unwrap();
                let socket = broker_socket(&broker);
                let worker = self.process(&[
                    ("ORBIT_PLUGIN_BROKER", socket.to_str().unwrap()),
                    ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
                    ("ORBIT_RUN_ID", RUN_ID),
                    ("ORBIT_TASK_ID", id),
                ]);
                tool_call(&worker, tool, fields, native())
            }
        }
    }

    /// The host's answer to a call its plugin backend's child routed to it.
    fn plugin(&self, host: &Run, tool: &str, fields: Value) -> Result<(), String> {
        bind_live_callback_session(&self.runtime)
            .answer_routed_call(|| tool_call(host, tool, fields, ToolSessionContext::default()))
    }
}

/// The dashboard's own request for `fields` and `options`. Its update has
/// `force` but none of the command's other options and no artifacts, and its
/// approval is a request of its own.
fn dashboard(
    server: Run,
    session: Session,
    id: &str,
    tool: &str,
    fields: Value,
    options: Option<Value>,
) -> Result<(), String> {
    let id = id.to_string();
    let options = options.unwrap_or_default();
    if tool != UPDATE || options.get("discard_candidate").is_some() {
        return Err("the dashboard's update has no such field".into());
    }
    if options["approve"] == json!(true) {
        let action = DashboardAction::Approve {
            id,
            note: None,
            comment: None,
            lands_nothing: None,
        };
        return dashboard_write(server, session, "approve", action);
    }
    let text = |name: &str| fields[name].as_str().map(str::to_string);
    let list = |name: &str| {
        fields
            .get(name)
            .map(|value| serde_json::from_value::<Vec<String>>(value.clone()).unwrap())
    };
    let input = TaskUpdateInput {
        description: text("description"),
        comment: text("comment"),
        execution_summary: text("execution_summary"),
        acceptance_criteria: list("acceptance_criteria"),
        tags: list("tags"),
        status: text("status").map(|status| status.parse().unwrap()),
        force: options["force"] == json!(true),
        ..Default::default()
    };
    let action = DashboardAction::Update {
        id,
        input: Box::new(input),
        allow_missing_context: false,
        status_note: None,
    };
    dashboard_write(server, session, "update", action)
}

/// The dashboard's comment form. It carries one comment and nothing else.
fn dashboard_comment(
    server: Run,
    session: Session,
    fields: &Value,
    options: Option<Value>,
) -> Result<(), String> {
    let sent = fields.as_object().unwrap();
    let (Some(message), 2, None) = (sent.get("comment"), sent.len(), options) else {
        return Err("the comment form has no such field".into());
    };
    let action = DashboardAction::Comment {
        id: fields["id"].as_str().unwrap().into(),
        message: message.as_str().unwrap().into(),
        author: AUTHOR.into(),
    };
    dashboard_write(server, session, "comment", action)
}

fn dashboard_write(
    server: Run,
    session: Session,
    verb: &'static str,
    action: DashboardAction,
) -> Result<(), String> {
    let write = DashboardWrite {
        verb,
        target_id: None,
        caller: None,
        role: None,
        model: None,
        detail: json!({}),
        origin: DashboardOrigin::default(),
        action,
    };
    let core = core_for_session(server, session);
    task::exec(&core, task::Command::dashboard(write))
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Run `body` with this process's input and error streams on a terminal.
fn at_a_terminal<T>(body: impl FnOnce() -> T) -> T {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// Puts the streams back, on a panic too, whose message needs them.
    struct Restore([(OwnedFd, i32); 2]);
    impl Drop for Restore {
        fn drop(&mut self) {
            for (saved, stream) in &self.0 {
                // SAFETY: `saved` is this stream's own open duplicate.
                unsafe { libc::dup2(saved.as_raw_fd(), *stream) };
            }
        }
    }

    let (mut master, mut slave) = (-1, -1);
    // SAFETY: both out-pointers are valid, and the optional ones may be null.
    let opened = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0, "openpty: {}", std::io::Error::last_os_error());
    // SAFETY: a successful openpty returned two descriptors nothing else owns.
    let (_master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    let _restore = Restore([libc::STDIN_FILENO, libc::STDERR_FILENO].map(|stream| {
        // SAFETY: both streams are open in this single-test process, and the
        // duplicate is a new descriptor nothing else owns.
        let saved = unsafe { OwnedFd::from_raw_fd(libc::dup(stream)) };
        // SAFETY: as above; `slave` is open.
        assert_ne!(unsafe { libc::dup2(slave.as_raw_fd(), stream) }, -1);
        (saved, stream)
    }));
    body()
}

/// `orbit task update` or `orbit task artifact put`.
fn command(runtime: Run, tool: &str, mut fields: Value) -> Result<(), String> {
    let verb = if tool == ARTIFACT {
        TaskVerb::ArtifactPut
    } else {
        // This command always sends its options object, empty when it has none.
        if fields.get(TASK_CLI_OPTIONS_PARAM).is_none() {
            fields[TASK_CLI_OPTIONS_PARAM] = json!({});
        }
        TaskVerb::Update
    };
    let fields: Map<String, Value> = serde_json::from_value(fields).unwrap();
    task::exec(
        &core_for_command(runtime),
        task::Command::Operation(verb, task::Input::new(fields)),
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// The session of an MCP client whose server grants it `capability`.
fn session(capability: McpCapability) -> ToolSessionContext {
    ToolSessionContext {
        transport: Some(McpTransport::Local),
        effective_capabilities: [capability].into(),
        ..Default::default()
    }
}

/// A call of `tool` under `session`, naming no agent and no model.
fn tool_call(
    runtime: &Run,
    tool: &str,
    mut input: Value,
    session: ToolSessionContext,
) -> Result<(), String> {
    if tool == ARTIFACT {
        input["action"] = json!("put");
    }
    let entry_point = if session.transport.is_some() {
        ToolEntryPoint::Mcp
    } else {
        ToolEntryPoint::Cli
    };
    dispatch(
        runtime,
        runtime.base().env(),
        ToolCommandCall {
            name: tool,
            input,
            agent_override: None,
            model_override: None,
            entry_point,
            session_context: session,
        },
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// The options `orbit task update` sends beside the tool's fields are taken
/// from that command alone. Every tool call that carries them is refused by
/// name before it writes, and the same call without them is applied.
fn the_commands_options_are_taken_only_from_the_command() {
    let fixture = Fixture::new();
    for route in COMMANDS {
        let id = fixture.task(TaskStatus::Backlog);
        fixture
            .send(
                route,
                &id,
                json!({"description": "Edited."}),
                Some(json!({})),
            )
            .unwrap_or_else(|error| panic!("{route:?}: {error}"));
        assert_eq!(fixture.read(&id).description, "Edited.", "{route:?}");
    }
    for route in TOOL_CALLS {
        for options in [json!({}), json!({"approve": true}), json!({"force": true})] {
            let id = fixture.task(TaskStatus::Backlog);
            let refused = fixture
                .send(
                    route,
                    &id,
                    json!({"description": "Edited."}),
                    Some(options.clone()),
                )
                .unwrap_err();
            assert!(
                refused.contains("unknown field 'cli_options'"),
                "{route:?} {options}: {refused}"
            );
            assert_eq!(fixture.read(&id).description, "", "{route:?} {options}");
        }
        let id = fixture.task(TaskStatus::Backlog);
        fixture
            .send(route, &id, json!({"description": "Edited."}), None)
            .unwrap_or_else(|error| panic!("{route:?}: {error}"));
        assert_eq!(fixture.read(&id).description, "Edited.", "{route:?}");
    }
}

/// A forced status and a discarded candidate are an operator's. An agent's
/// command that asks for either is refused, told who can, and writes nothing,
/// not even the fields beside it.
fn a_forced_status_and_a_discarded_candidate_need_an_operator() {
    let fixture = Fixture::new();
    for (status, fields, options, act, recorded) in [
        (
            TaskStatus::Done,
            json!({"status": "backlog"}),
            json!({"force": true}),
            "force a status change on",
            "forced",
        ),
        (
            TaskStatus::Backlog,
            json!({}),
            json!({"discard_candidate": true}),
            "discard the preserved candidate of",
            "candidate_discarded",
        ),
    ] {
        let id = fixture.task(status);
        let send = |route| {
            let mut fields = fields.clone();
            fields["description"] = json!("Edited.");
            fixture.send(route, &id, fields, Some(options.clone()))
        };
        let refused = send(Route::AgentCommand).unwrap_err();
        assert!(
            refused.contains(&format!("only an operator can {act} task {id}"))
                && refused.contains("ORBIT_OPERATOR=1")
                && refused.contains("An agent asks the operator and does not set the override"),
            "{refused}"
        );
        let task = fixture.read(&id);
        assert_eq!((task.status, task.description.as_str()), (status, ""));
        assert!(!fixture.recorded(&id, recorded));

        send(Route::OperatorCommand).unwrap();
        assert_eq!(fixture.read(&id).description, "Edited.");
        assert!(fixture.recorded(&id, recorded));
    }
}

/// The operator's own routes keep every effect they have: the command all of
/// them, the dashboard, the tool entry and an MCP session those they offer.
fn an_operator_has_every_effect_of_the_route() {
    let fixture = Fixture::new();
    for effect in &EFFECTS {
        for route in OPERATORS {
            let id = (effect.task)(&fixture);
            assert!(!(effect.present)(&fixture, &id), "{}", effect.name);
            let answer = fixture.write(route, &id, effect);
            let expected = COMMANDS.contains(&route) || effect.also_on.contains(&route);
            assert_eq!(
                (effect.present)(&fixture, &id),
                expected,
                "{}, {route:?}: {answer:?}",
                effect.name
            );
        }
    }
}

/// No other caller has any of them, whatever the process that serves it may
/// do: a command nothing identifies, an agent, a sandboxed worker, a plugin
/// backend whose host a person started, and a dashboard with no operator
/// session.
fn nobody_else_has_an_effect_of_an_operator() {
    let fixture = Fixture::new();
    for effect in &EFFECTS {
        for route in OTHERS {
            let id = (effect.task)(&fixture);
            let answer = fixture.write(route, &id, effect);
            assert!(
                !(effect.present)(&fixture, &id),
                "{}, {route:?}: {answer:?}",
                effect.name
            );
        }
    }
}

/// Every caller still makes an ordinary edit on every route: a new description,
/// or a plain comment through the comment form, which keeps its author.
fn every_caller_makes_an_ordinary_edit() {
    let fixture = Fixture::new();
    for route in OPERATORS.into_iter().chain(OTHERS) {
        let id = fixture.task(TaskStatus::Backlog);
        let form = matches!(
            route,
            Route::OperatorDashboardComment | Route::DashboardComment
        );
        let field = if form { "comment" } else { "description" };
        fixture
            .send(route, &id, json!({field: "Edited."}), None)
            .unwrap_or_else(|error| panic!("{route:?}: {error}"));
        if form {
            let comments = task::get_task_comments(fixture.runtime.stored(), &id).unwrap();
            let comment = comments.last().unwrap();
            assert_eq!(
                (comment.by.as_str(), comment.message.as_str()),
                (AUTHOR, "Edited."),
                "{route:?}"
            );
        } else {
            assert_eq!(fixture.read(&id).description, "Edited.", "{route:?}");
        }
    }
}

/// Words a process can give as its name that name no person. A decision or a
/// post-deploy result written under one would be dropped by every reader, so
/// the write is refused with the way to give a name, and nothing is stored
/// [ORB-42808].
fn an_operator_without_a_name_is_refused_a_record_no_reader_accepts() {
    const RECORDS: [&str; 5] = [
        "sign off a stable-tier break",
        "answer an operator-validation hold",
        "rescope an operator-validation hold",
        "approve a duplicate anyway",
        "record a post-deploy result",
    ];
    let fixture = Fixture::new();
    let effects = EFFECTS
        .iter()
        .filter(|effect| RECORDS.contains(&effect.name));
    assert_eq!(effects.clone().count(), RECORDS.len());
    for effect in effects {
        for name in ["unidentified", "unknown"] {
            let id = (effect.task)(&fixture);
            let before = fixture.read(&id);
            let history = task::get_task_history(fixture.runtime.stored(), &id).unwrap();
            let comments = task::get_task_comments(fixture.runtime.stored(), &id).unwrap();
            let mut fields = (effect.fields)(&fixture);
            fields["id"] = json!(id);

            let server = fixture.process(&[OPERATOR, ("ORBIT_ACTOR", name)]);
            let answer = command(server, effect.tool, fields);

            let case = format!("{}, {name}", effect.name);
            let refused = answer.expect_err(&case);
            assert!(refused.contains("ORBIT_ACTOR"), "{case}: {refused}");
            assert_eq!(
                fixture.read(&id).acceptance_criteria,
                before.acceptance_criteria,
                "{case}"
            );
            let after = task::get_task_history(fixture.runtime.stored(), &id).unwrap();
            assert_eq!(after.len(), history.len(), "{case}: {after:?}");
            let after = task::get_task_comments(fixture.runtime.stored(), &id).unwrap();
            assert_eq!(after.len(), comments.len(), "{case}: {after:?}");
        }
    }
}

/// A decision an earlier build stored under a label that names no person does
/// not release the hold, so it does not end pilot-warning triage either
/// [ORB-42808].
fn a_decision_by_nobody_named_leaves_the_hold_with_triage() {
    let fixture = Fixture::new();
    let id = fixture.task(TaskStatus::Proposed);
    fixture.assess(
        &id,
        json!({"surface_warnings": ["The change would break a public option."]}),
    );
    let decision = TaskDecision::PilotAdmission {
        operation_id: "a".repeat(64),
        verdict: PilotAdmissionVerdict::ApproveAnyway,
        hold: None,
    };
    let entry = TaskHistoryEntry::new(Utc::now(), "unidentified", "pilot_admission_decided")
        .with_decision(Some(decision));
    fixture.automation(
        &id,
        TaskAutomationUpdate {
            append_history: vec![entry],
            ..Default::default()
        },
    );

    let row = task::get_task_row(fixture.runtime.stored(), &id).unwrap();
    let triage = escalation_triage_eligibility_json(&fixture.runtime, &row)
        .unwrap()
        .expect("a proposed task with a held warning has a triage readout");
    assert_ne!(triage["reason"], json!("operator_decided"), "{triage}");
}

/// A stored admission decision attributed to the bare fallback `agent` or
/// `workflow` must not override a pilot admission hold on replay.
fn a_decision_by_agent_or_workflow_keeps_the_hold_in_replay() {
    for by in ["agent", "workflow"] {
        let fixture = Fixture::new();
        let id = fixture.task(TaskStatus::Backlog);
        fixture.assess(&id, json!({"duplicate_of": "ORB-99999"}));
        let decision = TaskDecision::PilotAdmission {
            operation_id: "a".repeat(64),
            verdict: PilotAdmissionVerdict::ApproveAnyway,
            hold: None,
        };
        let entry = TaskHistoryEntry::new(Utc::now(), by, "pilot_admission_decided")
            .with_decision(Some(decision));
        fixture.automation(
            &id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        );

        assert!(
            task::has_resolvable_pilot_admission_hold(&fixture.runtime, &id).unwrap(),
            "hold replay must still hold when decision was recorded by `{by}`"
        );
    }
}

/// A stored admission decision attributed to the bare fallback `agent` or
/// `workflow` must not mark a pilot-warning hold as operator-decided in triage.
fn a_decision_by_agent_or_workflow_leaves_the_hold_with_triage() {
    for by in ["agent", "workflow"] {
        let fixture = Fixture::new();
        let id = fixture.task(TaskStatus::Proposed);
        fixture.assess(
            &id,
            json!({"surface_warnings": ["The change would break a public option."]}),
        );
        let decision = TaskDecision::PilotAdmission {
            operation_id: "a".repeat(64),
            verdict: PilotAdmissionVerdict::ApproveAnyway,
            hold: None,
        };
        let entry = TaskHistoryEntry::new(Utc::now(), by, "pilot_admission_decided")
            .with_decision(Some(decision));
        fixture.automation(
            &id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        );

        let row = task::get_task_row(fixture.runtime.stored(), &id).unwrap();
        let triage = escalation_triage_eligibility_json(&fixture.runtime, &row)
            .unwrap()
            .expect("a proposed task with a held warning has a triage readout");
        assert_ne!(
            triage["reason"],
            json!("operator_decided"),
            "triage must not treat `{by}` as a person: {triage}"
        );
    }
}

/// A dashboard server with no terminal, name or OS user resolves to `unknown`,
/// which names nobody. A press that would store an operator's decision under it
/// is refused with the way to give a name, and nothing is stored [ORB-42808].
fn a_headless_dashboard_with_no_os_user_refuses_a_decision() {
    let fixture = Fixture::new();
    let id = fixture.operator_validation_hold();
    let before = fixture.read(&id);
    let history = task::get_task_history(fixture.runtime.stored(), &id).unwrap();
    let nothing = Env::from_vars(std::iter::empty::<(String, String)>());
    let server = with_runtime_env(fixture.runtime.clone(), nothing);
    assert_eq!(server.base().actor().label, "unknown");

    let fields = json!({"id": id, "acceptance_criteria": ["The unit tests pass."]});
    let session = Session::new(true);
    let refused = dashboard(server, session, &id, UPDATE, fields, None).unwrap_err();

    assert!(refused.contains("ORBIT_ACTOR"), "{refused}");
    let after = fixture.read(&id);
    assert_eq!(after.acceptance_criteria, before.acceptance_criteria);
    let after = task::get_task_history(fixture.runtime.stored(), &id).unwrap();
    assert_eq!(after.len(), history.len(), "{after:?}");
}

/// A tag listed in `workflow.approval_hold_tags` holds a proposal for a
/// person, so nobody else takes it off, whether the write only changes tags or
/// also starts the task. Adding one stays open, and neither a task past
/// `proposed` nor a workspace that lists no tag is affected.
fn a_hold_tag_stays_on_a_proposal_until_an_operator_removes_it() {
    let fixture = Fixture::new();
    let id = fixture.tagged(TaskStatus::Proposed, &["docs", "security"]);
    for fields in [
        json!({"tags": ["docs"]}),
        json!({"tags": ["docs"], "status": "in-progress"}),
    ] {
        let refused = fixture
            .send(Route::AgentSession, &id, fields, None)
            .unwrap_err();
        assert!(
            refused.contains(&format!(
                "only an operator can remove `security` from proposed task {id}"
            )) && refused.contains("to remove the tag or to approve the task"),
            "{refused}"
        );
        let task = fixture.read(&id);
        assert_eq!(task.status, TaskStatus::Proposed);
        assert_eq!(task.tags, ["docs", "security"]);
    }
    let more = json!({"tags": ["docs", "security", "security-review"]});
    fixture.send(Route::AgentSession, &id, more, None).unwrap();
    assert!(fixture.has_tag(&id, "security-review"));

    for (config, status) in [
        ("", TaskStatus::Backlog),
        (
            "[workflow]\napproval_hold_tags = []\n",
            TaskStatus::Proposed,
        ),
    ] {
        let fixture = Fixture::with_config(config);
        let id = fixture.tagged(status, &["security"]);
        fixture
            .send(Route::AgentSession, &id, json!({"tags": []}), None)
            .unwrap();
        assert!(!fixture.has_tag(&id, "security"), "{status:?} {config}");
    }
}

/// `orbit task archive --force` and the dashboard's forced archive are forced
/// statuses. An archive without the option stays open to every caller.
fn a_forced_archive_needs_an_operator() {
    let fixture = Fixture::new();
    let archive = |route, id: &str, force| {
        let id = id.to_string();
        let on_dashboard = |operator| {
            let action = DashboardAction::Archive {
                id: id.clone(),
                force,
            };
            let server = fixture.process(&[OPERATOR]);
            dashboard_write(server, Session::new(operator), "archive", action)
        };
        let command = |vars: &[(&str, &str)]| {
            let core = core_for_command(fixture.process(vars));
            let id = id.clone();
            task::exec(&core, task::Command::Archive(task::Archive { id, force }))
                .map(|_| ())
                .map_err(|error| error.to_string())
        };
        match route {
            Route::OperatorCommand => command(&[OPERATOR]),
            Route::Command => command(&[]),
            Route::OperatorDashboard => on_dashboard(true),
            _ => on_dashboard(false),
        }
    };
    for (route, operator) in [
        (Route::OperatorCommand, true),
        (Route::OperatorDashboard, true),
        (Route::Command, false),
        (Route::Dashboard, false),
    ] {
        let id = fixture.task(TaskStatus::Backlog);
        let forced = archive(route, &id, true);
        assert_eq!(forced.is_ok(), operator, "{route:?}: {forced:?}");
        assert_eq!(fixture.recorded(&id, "forced"), operator, "{route:?}");

        let id = fixture.task(TaskStatus::Backlog);
        archive(route, &id, false).unwrap_or_else(|error| panic!("{route:?}: {error}"));
        assert_eq!(fixture.read(&id).status, TaskStatus::Archived, "{route:?}");
    }
}

scenario_table!(
    task_write_caller_scenarios,
    an_operator_has_every_effect_of_the_route,
    nobody_else_has_an_effect_of_an_operator,
    every_caller_makes_an_ordinary_edit,
    a_hold_tag_stays_on_a_proposal_until_an_operator_removes_it,
    a_forced_archive_needs_an_operator,
    the_commands_options_are_taken_only_from_the_command,
    a_forced_status_and_a_discarded_candidate_need_an_operator,
    a_decision_by_nobody_named_leaves_the_hold_with_triage,
    a_decision_by_agent_or_workflow_keeps_the_hold_in_replay,
    a_decision_by_agent_or_workflow_leaves_the_hold_with_triage,
    a_headless_dashboard_with_no_os_user_refuses_a_decision,
    an_operator_without_a_name_is_refused_a_record_no_reader_accepts,
);
