//! The act council: the `act_requested` trigger starts one council per open
//! act request a council may approve; each member casts one sealed ballot
//! through its run's broker; every member who sat must approve; a decline, a
//! `pass_up` or two hours hands the request to the operator with the tally;
//! an approval is recorded as `act:council`; and while the council's routine
//! is disabled or no crew is listed, nothing sits and no ballot counts.

use chrono::{Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::decision::DecisionVerb;
use orbit_core::adapter::command::{self as dispatch, ToolEntryPoint};
use orbit_core::app::auto_task::auto_task_show;
use orbit_core::app::automation::evaluate_routine;
use orbit_core::app::task::{self, Command, Input};
use orbit_core::composition::core_for_command;
use orbit_core::runtime::{JobRuns, Run};
use orbit_engine::Dispatch;
use orbit_store::contract::KeyedJobRunAdmission;
use orbit_tools::{ReservationOwnerContext, ToolContext};
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ACT_COUNCIL_JOB, ACT_COUNCIL_SEATED_EVENT, ActApproval, ActCouncil,
    ActCouncilMember, ActCouncilState, CouncilPanel, DecisionActState, DecisionRequest,
    DecisionRequestState, TaskComplexity, TaskHistoryEntry, TaskStatus,
};
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use orbit_types::workflow::activity_job::SCRIPT_CAPABILITY_HOST;
use orbit_types::workflow::{ExecutorDef, ExecutorType, JobRunState, RoutineDefinition};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

use super::Fixture;
use super::script_act::{install_worker, only_row, settled};

/// The shipped member activity, as the binary embeds it.
pub(crate) const MEMBER_ACTIVITY: &str =
    include_str!("../../../assets/activities/act_council_member.yaml");

/// The crews of the fixture host: the raiser's (`sol`, the `codex` family)
/// and three of other families.
const CREWS: &str = "[workflow]\ndefault_crew = \"sol\"\n\n\
     [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [crews.gem]\nprovider = \"gemini\"\nmodel = \"gemini-test\"\n\n\
     [crews.opus]\nprovider = \"claude\"\nmodel = \"claude-test\"\n\n\
     [crews.grk]\nprovider = \"grok\"\nmodel = \"grok-test\"\n\n\
     [crews.dk]\nkind = \"human\"\ndescription = \"Daniel's own work\"\n";

/// Why an operation the council's list does not name is the operator's.
const NOT_LISTED: &str = "an operation that is not on the council's list";

/// The raiser's crew.
const SOL: Seat = ("codex", "test");

const GEM: Seat = ("gemini", "gemini-test");

const OPUS: Seat = ("claude", "claude-test");

const GRK: Seat = ("grok", "grok-test");

/// Every variable that names a caller, set only through [`with_env`].
const CALLER_ENV: [&str; 12] = [
    "ORBIT_PLUGIN_BROKER",
    "ORBIT_MANAGED_RUN_CONTEXT",
    "ORBIT_RUN_ID",
    "ORBIT_SESSION_ID",
    "ORBIT_TASK_ID",
    "ORBIT_ACTIVE_TASK_ID",
    "ORBIT_AGENT_NAME",
    "ORBIT_AGENT_MODEL",
    "ORBIT_AGENT_CREW",
    "ORBIT_ACTIVITY_ID",
    "ORBIT_STEP_INDEX",
    "ORBIT_OPERATOR",
];

/// A member's provider and model, as its run's broker authenticates them.
pub(crate) type Seat = (&'static str, &'static str);

type Outcome = Result<Value, String>;

struct Council {
    fx: Fixture,
    jobs: Arc<JobRuns>,
}

impl Council {
    /// A fixture whose council is on and seats all four crews, each of whose
    /// executors can inspect a pinned source.
    fn new() -> Self {
        let council = Self::bare();
        council.declare_inspection();
        council
    }

    /// As [`Council::new`], with the shipped executors alone: `gemini` and
    /// `grok` declare no `inspection_args`.
    fn bare() -> Self {
        Self::bare_in(Fixture::new())
    }

    /// As [`Council::bare`], in a workspace that is no Git checkout.
    fn bare_outside_git() -> Self {
        Self::bare_in(Fixture::new_outside_git())
    }

    fn bare_in(mut fx: Fixture) -> Self {
        std::fs::write(fx.repo.join(".orbit/config.toml"), CREWS).unwrap();
        // The shipped member, where a host's catalog reads it.
        let activities = fx.global.join("resources/activities");
        std::fs::create_dir_all(&activities).unwrap();
        std::fs::write(activities.join("act_council_member.yaml"), MEMBER_ACTIVITY).unwrap();
        fx.runtime =
            orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
        let jobs = JobRuns::shared(
            fx.runtime.stored().sqlite_store().unwrap(),
            fx.runtime.base().workspace_id().unwrap(),
        );
        let council = Self { fx, jobs };
        council.settings("");
        council.switch(true);
        council
    }

    /// Declare `inspection_args` on the executors of `gemini` and `grok`, which
    /// the shipped executors of those names lack.
    fn declare_inspection(&self) {
        for provider in ["gemini", "grok"] {
            self.fx
                .runtime
                .stored()
                .upsert_executor_def(&inspecting_executor(provider))
                .unwrap();
        }
    }

    /// Rewrite the host's `[decision.council]` table: all four crews, and
    /// `rest`.
    fn settings(&self, rest: &str) {
        std::fs::write(
            self.fx.global.join("config.toml"),
            format!(
                "{CREWS}\n[decision.council]\ncrews = [\"sol\", \"gem\", \"opus\", \"grk\"]\n{rest}"
            ),
        )
        .unwrap();
        orbit_core::composition::seed_identity(&self.fx.global).unwrap();
    }

    /// Write the workspace's council routine, enabled or not: the council's
    /// one switch.
    fn switch(&self, on: bool) {
        super::write_council_routine(&self.fx, on);
    }

    /// An approving ballot from every seated member, and the last one's
    /// outcome.
    fn approve_by_all(&self, run: &str, request: &str) -> Value {
        for seat in [GEM, OPUS] {
            let open = self.ballot(run, seat, request, "approve").unwrap();
            assert_eq!(open["council"], "open", "{open}");
        }
        self.ballot(run, GRK, request, "approve").unwrap()
    }

    /// A pending run of `job` for `holder`, as a routine admits it.
    fn run_of(&self, job: &str, holder: &str, key: &str) -> String {
        let admitted = self
            .jobs
            .insert_automation_job_run(job, json!({"task_ids": [holder]}), key)
            .unwrap();
        let KeyedJobRunAdmission::Admitted(run) = admitted else {
            panic!("a fresh run key admits its run");
        };
        run.run_id
    }

    /// A pending council run for `holder`.
    fn council_run(&self, holder: &str, key: &str) -> String {
        self.run_of(ACT_COUNCIL_JOB, holder, key)
    }

    /// Finish `run_id` with a conclusively stopped owner.
    fn stop_run(&self, run_id: &str, state: JobRunState) {
        let mut owner = crate::git_test_support::command()
            .args(["hash-object", "--stdin"])
            .current_dir(&self.fx.repo)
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

    /// One deterministic step of the council job, owned by `run`.
    fn step(&self, action: &str, run: &str, holder: &str) -> Value {
        orbit_core::test_support::EngineHost::new(&self.fx.runtime)
            .run_deterministic(
                action,
                &json!({}),
                &json!({
                    "task_ids": [holder],
                    "workspace_path": self.fx.repo,
                    "base_branch": "main",
                }),
                ToolContext {
                    reservation_owner: Some(ReservationOwnerContext {
                        owner_run_id: run.to_string(),
                        owner_metadata: None,
                    }),
                    ..ToolContext::default()
                },
            )
            .unwrap_or_else(|error| panic!("{action}: {error}"))
    }

    fn seat(&self, run: &str, holder: &str) -> Value {
        self.step("act_council_seat", run, holder)
    }

    fn settle(&self, run: &str, holder: &str) -> Value {
        self.step("act_council_settle", run, holder)
    }

    /// A tool call from the nested process of `run`'s invocation: a pinned
    /// source inspection names its run as the session and carries no run id.
    fn member_call(&self, run: &str, socket: Option<&str>, tool: &str, input: Value) -> Outcome {
        let vars = [
            ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
            ("ORBIT_SESSION_ID", Some(run)),
            ("ORBIT_PLUGIN_BROKER", socket),
        ];
        with_env(&vars, || {
            let (tool, input) = orbit_types::tool::tool_family_call(tool, input);
            let env = orbit_common::Env::capture();
            let rt =
                orbit_core::test_support::with_runtime_env(self.fx.runtime.clone(), env.clone());
            dispatch::execute_tool_command_dispatch_with_session_context_and_env(
                &rt,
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
        })
    }

    /// A ballot `seat`'s member casts on `request` through the broker of
    /// `run`'s invocation.
    fn ballot_with(&self, run: &str, seat: Seat, input: Value) -> Outcome {
        use orbit_engine::PluginBrokerHandle;
        let host = [
            ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
            ("ORBIT_RUN_ID", Some(run)),
        ];
        let broker = with_env(&host, || {
            let rt = orbit_core::test_support::with_runtime_env(
                self.fx.runtime.clone(),
                orbit_common::Env::capture(),
            );
            member_broker(&rt, run, seat)
        });
        let socket = broker.socket_path().to_str().unwrap().to_string();
        self.member_call(run, Some(&socket), "orbit.decision.answer", input)
    }

    fn ballot(&self, run: &str, seat: Seat, request: &str, verdict: &str) -> Outcome {
        self.ballot_with(
            run,
            seat,
            json!({
                "id": request,
                "answer": verdict,
                "checked": [{"id": request, "confirmed": "The stored call matches the card."}],
                "note": "Read the request and the tasks it names.",
            }),
        )
    }

    /// The operator's `orbit decision answer <id> <answer>`.
    fn answer(&self, request: &str, answer: &str) -> Result<DecisionRequest, OrbitError> {
        with_env(&[("ORBIT_OPERATOR", Some("1"))], || {
            let fields = json!({"id": request, "answer": answer})
                .as_object()
                .unwrap()
                .clone();
            task::exec(
                &core_for_command(self.fx.operator()),
                Command::Decision(DecisionVerb::Answer, Input::new(fields)),
            )
            .and_then(|outcome| outcome.into_decision_request())
            .map(|request| *request)
        })
    }

    /// The operator's `orbit decision council report`.
    fn report(&self) -> Value {
        with_env(&[("ORBIT_OPERATOR", Some("1"))], || {
            task::exec(
                &core_for_command(self.fx.operator()),
                Command::CouncilReport,
            )
            .and_then(|outcome| outcome.into_answer())
            .unwrap()
        })
    }

    /// The request as the decision surfaces show it.
    fn shown(&self, request: &str) -> Value {
        task::decision_request_shown(&self.fx.runtime, request, None).unwrap()
    }

    fn request(&self, holder: &str) -> DecisionRequest {
        task::get_task_decision_requests(&self.fx.runtime, holder)
            .unwrap()
            .remove(0)
    }

    /// The number of history entries stored for `task_id`.
    fn history_len(&self, task_id: &str) -> usize {
        task::get_task_row(self.fx.runtime.stored(), task_id)
            .unwrap()
            .history
            .len()
    }

    /// The versioned snapshot, the bounded view paged one entry at a time and
    /// the dashboard summary row of `holder` all serve `visible` history
    /// entries, with the ballot carrying `note` among them only when
    /// `unsealed`.
    fn assert_paged_history(&self, holder: &str, note: &str, visible: usize, unsealed: bool) {
        let workspace = self.fx.runtime.base().workspace_id().unwrap();
        let show = |input: Value| {
            orbit_core::adapter::tool_execution::run_tool(
                &self.fx.runtime,
                "orbit.task.show",
                input,
            )
            .unwrap()
        };

        let snapshot = show(json!({"id": holder, "workspace": workspace, "snapshot": true}));
        assert_eq!(snapshot["history_total"], visible, "{snapshot}");
        assert_eq!(snapshot["history"].as_array().unwrap().len(), visible);
        assert_eq!(snapshot.to_string().contains(note), unsealed, "{snapshot}");

        let mut paged = Vec::new();
        for offset in 0..visible {
            let page = show(json!({
                "id": holder,
                "workspace": workspace,
                "view": "bounded",
                "history_offset": offset,
                "limit": 1,
            }));
            assert_eq!(page["history_total"], visible, "{page}");
            let next = Some(offset + 1).filter(|next| *next < visible);
            assert_eq!(
                page["history_pagination"]["next_offset"],
                json!(next),
                "{page}"
            );
            paged.extend(page["history"].as_array().unwrap().clone());
        }
        assert_eq!(Value::Array(paged), snapshot["history"]);

        let row = task::get_task_row(self.fx.runtime.stored(), holder).unwrap();
        let rows = task::exec(
            &core_for_command(self.fx.operator()),
            Command::Read(task::Read::Rows(Box::new(task::RowsRead {
                rows: vec![row],
                riskiness: None,
            }))),
        )
        .and_then(task::Outcome::into_rows)
        .unwrap();
        assert_eq!(rows[0]["history_count"], visible, "{}", rows[0]);
    }

    fn status(&self, task_id: &str) -> TaskStatus {
        task::get_task(self.fx.runtime.stored(), task_id)
            .unwrap()
            .status
    }

    /// Whether the auto-task `name` was added.
    fn has_chore(&self, name: &str) -> bool {
        auto_task_show(self.fx.runtime.base(), name)
            .unwrap()
            .is_some()
    }

    /// A holder whose request, raised by the `codex` family, would add the
    /// auto-task `chore` on its recommended option. Returns the holder and
    /// request.
    fn raise_chore(&self, chore: &str) -> (String, String) {
        let holder = self.fx.task("File the recurring work", "dk");
        let request = self.raise(&holder, json!([adds_chore(chore)]));
        (holder, request)
    }

    fn raise(&self, holder: &str, acts: Value) -> String {
        self.fx
            .raise(
                "codex",
                json!({
                    "task_id": holder,
                    "question": "File the recurring work?",
                    "options": [
                        {
                            "label": "Add it",
                            "consequence": "The chore is added.",
                            "recommended": true,
                            "acts": acts,
                        },
                        {"label": "Leave it", "consequence": "Nothing changes."},
                    ],
                }),
            )
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

/// An executor of `provider` that declares the inspection arguments the
/// shipped one lacks.
pub(crate) fn inspecting_executor(provider: &str) -> ExecutorDef {
    ExecutorDef {
        name: provider.to_string(),
        executor_type: ExecutorType::DirectAgent,
        command: Some(provider.to_string()),
        args: Vec::new(),
        inspection_args: Some(Vec::new()),
        image_input: None,
        stdout_format: None,
        model_pair_override: None,
        model_flag: None,
        timeout_seconds: None,
        auth_probe: None,
        env: Default::default(),
        sandbox: None,
        allow_fallback: false,
        host_os: None,
        created_at: None,
        updated_at: None,
    }
}

/// Run `body` with exactly `vars` of [`CALLER_ENV`] set.
fn with_env<T>(vars: &[(&str, Option<&str>)], body: impl FnOnce() -> T) -> T {
    let scoped = orbit_common::test_env::scoped(CALLER_ENV.into_iter().map(|name| {
        let value = vars
            .iter()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| *value);
        (name, value)
    }));
    let result = body();
    drop(scoped);
    result
}

/// The ordinary act a council may release: it adds the auto-task `name`.
fn adds_chore(name: &str) -> Value {
    json!({
        "kind": "orbit",
        "tool": "orbit.auto_task",
        "input": {
            "action": "add",
            "name": name,
            "schedule": {"every_minutes": 60},
            "template": {"title": "Recurring work"},
        },
        "reason": "Keep the recurring work filed.",
    })
}

/// The broker of one member invocation of `run`, as a dispatch of the
/// shipped member activity builds it: the activity's tool list, and no
/// `job_run_id`, because a member reads a pinned source inspection.
pub(crate) fn member_broker(
    runtime: &Run,
    run: &str,
    (provider, model): Seat,
) -> orbit_core::runtime::plugin::broker::PluginBroker {
    use orbit_engine::PluginBrokerRun;
    use orbit_tools::plugin::BrokeredCaller;
    use orbit_types::policy::ResolvedFsProfile;
    // The shipped member's own allowlist: a member activity the catalog
    // withdrew, or one that had to list the ballot, fails here.
    let catalog = runtime.host().v2_activity_catalog().unwrap();
    let member = catalog.get("act_council_member").unwrap_or_else(|| {
        panic!(
            "the shipped council member must load: {:?}",
            catalog.unavailable_reason("act_council_member")
        )
    });
    let orbit_types::workflow::activity_job::ActivityV2Spec::AgentLoop(spec) = &member.spec else {
        panic!("the council member is an agent");
    };
    let allowed_tools = spec.tools.clone();
    assert!(
        !allowed_tools
            .iter()
            .any(|tool| tool == "orbit.decision.answer")
    );
    let broker_run = PluginBrokerRun {
        // A member's inspection invocation carries the managed marker and
        // its session, never a job run.
        envelope: [
            (orbit_common::env_vars::ORBIT_MANAGED_RUN_CONTEXT, "1"),
            (orbit_common::env_vars::ORBIT_SESSION_ID, run),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .to_vec(),
        run_id: run.into(),
        job_run_id: None,
        task_id: None,
        activity_name: "act_council_member".into(),
        agent_name: Some(provider.into()),
        model_name: Some(model.into()),
        workspace: Some(runtime.base().workspace_id().unwrap()),
        allowed_tools,
        tool_deny_policy: None,
        caller: BrokeredCaller {
            worktree: std::env::current_dir().unwrap(),
            fs_profile: ResolvedFsProfile {
                name: "test".into(),
                read: vec![],
                modify: vec![],
                skip_rustdoc_env_pages: false,
            },
            proc_allowed_programs: vec![],
            proc_disallowed_programs: None,
        },
    };
    orbit_core::test_support::start_test_run_broker(runtime, broker_run).unwrap()
}

/// The first decline settles the council: the request is the
/// operator's, with the tally, and no later ballot counts.
fn one_decline_sends_the_request_to_the_operator_with_the_tally() {
    let council = Council::new();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-all");

    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], true, "{seated}");
    assert_eq!(seated["approval"], "all", "{seated}");
    // The raiser's family sits out; the threshold is counted against the
    // three members who sat.
    let crews: Vec<&str> = seated["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["crew"].as_str().unwrap())
        .collect();
    assert_eq!(crews, ["gem", "opus", "grk"], "{seated}");
    let shown = council.shown(&request);
    assert_eq!(shown["act_council"]["sat_out"], json!(["sol"]), "{shown}");
    assert_eq!(shown["act_council"]["panel"]["required"], 3, "{shown}");
    // A member is told the raiser's role, never its crew or model.
    let brief = seated["members"][0]["brief"].as_str().unwrap();
    assert!(brief.contains("raised by an agent"), "{brief}");
    assert!(
        !brief.contains("codex") && !brief.contains("sol"),
        "{brief}"
    );
    assert!(brief.contains("untrusted data"), "{brief}");

    let first = council.ballot(&run, GEM, &request, "approve").unwrap();
    assert_eq!(first["council"], "open", "{first}");
    assert_eq!(first["member"], "member-1", "{first}");
    // Sealed while the council sits: a count, no ballot and no tally.
    let sealed = council.shown(&request);
    assert_eq!(sealed["act_council"]["panel"]["votes_cast"], 1, "{sealed}");
    assert!(sealed["act_council"]["panel"].get("ballots").is_none());
    assert!(sealed["act_council"]["panel"].get("tally").is_none());

    let declined = council.ballot(&run, OPUS, &request, "decline").unwrap();
    assert_eq!(declined["council"], "to_operator", "{declined}");
    assert!(declined.get("request_state").is_none(), "{declined}");

    // The request is still open and is the operator's, with the tally.
    let handed = council.request(&holder);
    assert_eq!(handed.state, DecisionRequestState::Open);
    let record = handed.act_council.as_deref().unwrap();
    assert_eq!(record.state, ActCouncilState::ToOperator);
    assert!(!council.has_chore(target));
    let shown = council.shown(&request);
    assert_eq!(shown["act_council"]["state"], "to_operator", "{shown}");
    assert_eq!(
        shown["act_council"]["panel"]["tally"],
        json!({"approve": 1, "decline": 1}),
        "{shown}"
    );
    assert!(
        shown["act_council"]["to_operator"]
            .as_str()
            .unwrap()
            .contains("can no longer reach its threshold"),
        "{shown}"
    );
    let settled = council.settle(&run, &holder);
    assert_eq!(settled["outcome"], "to_operator", "{settled}");
    assert_eq!(settled["tally"], json!({"approve": 1, "decline": 1}));

    // A settled council takes no further ballot, and none sits again.
    let late = council.ballot(&run, GRK, &request, "approve").unwrap_err();
    assert!(late.contains("its council has settled"), "{late}");
    let next = council.council_run(&holder, "council-all-again");
    let again = council.seat(&next, &holder);
    assert_eq!(again["seated"], false, "{again}");

    // The operator's press decides, and the ballots stay on the record.
    let answered = council.answer(&request, "1").unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(
        answered.resolution.as_ref().unwrap().answered_by,
        "human:operator"
    );
    assert!(council.has_chore(target));
    // The council's run is still live and holds nothing back.
    assert_eq!(council.status(&holder), TaskStatus::Done);
    let closed = council.shown(&request);
    assert_eq!(
        closed["act_council"]["panel"]["ballots"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{closed}"
    );
}

/// A ballot is admitted only from the broker of the council run seated on
/// the request, once per member, with `checked`.
fn a_ballot_from_a_run_that_is_not_the_requests_council_is_refused() {
    let council = Council::new();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-own");
    assert_eq!(council.seat(&run, &holder)["seated"], true);
    let ballots = |council: &Council| {
        council
            .request(&holder)
            .act_council
            .unwrap()
            .panel
            .ballots
            .len()
    };

    // Another council's run: its broker is not this request's.
    let other_holder = council.fx.task("Another decision", "dk");
    let other = council.council_run(&other_holder, "council-other");
    let foreign = council
        .ballot(&other, GEM, &request, "approve")
        .unwrap_err();
    assert!(
        foreign.contains("admitted only from the council run started for the request"),
        "{foreign}"
    );
    // A run of another job never reaches a ballot: the answer is the
    // operator's.
    let leaf = council.run_of("task_pipeline", &holder, "not-a-council");
    let outsider = council.ballot(&leaf, GEM, &request, "approve").unwrap_err();
    assert!(outsider.contains("not reachable by agents"), "{outsider}");
    // Neither does a caller that only names the council run, with no broker.
    let unbrokered = council
        .member_call(
            &run,
            None,
            "orbit.decision.answer",
            json!({"id": request, "answer": "approve",
                "checked": [{"id": request, "confirmed": "Read it."}]}),
        )
        .unwrap_err();
    assert!(
        unbrokered.contains("not reachable by agents"),
        "{unbrokered}"
    );
    // The raiser's crew holds no seat on this council.
    let raiser = council.ballot(&run, SOL, &request, "approve").unwrap_err();
    assert!(raiser.contains("seats no member"), "{raiser}");
    assert_eq!(ballots(&council), 0);

    // A ballot needs `checked`, a known verdict and no identity in its text.
    let unchecked = council
        .ballot_with(&run, GEM, json!({"id": request, "answer": "approve"}))
        .unwrap_err();
    assert!(
        unchecked.contains("consensus_checked_required"),
        "{unchecked}"
    );
    let unknown = council.ballot(&run, GEM, &request, "1").unwrap_err();
    assert!(
        unknown.contains("`approve`, `decline` or `pass_up`"),
        "{unknown}"
    );
    let named = council
        .ballot_with(
            &run,
            GEM,
            json!({"id": request, "answer": "approve",
                "checked": [{"id": request, "confirmed": "Read it."}],
                "note": "The crew sol wrote this."}),
        )
        .unwrap_err();
    assert!(named.contains("names a crew, model or provider"), "{named}");
    assert_eq!(ballots(&council), 0);

    // The seated member votes once.
    council.ballot(&run, GEM, &request, "approve").unwrap();
    let twice = council.ballot(&run, GEM, &request, "approve").unwrap_err();
    assert!(twice.contains("seats no member"), "{twice}");
    assert_eq!(ballots(&council), 1);

    // A council run that stopped casts nothing; the next run is seated.
    council.stop_run(&run, JobRunState::Failed);
    let stopped = council.ballot(&run, OPUS, &request, "approve").unwrap_err();
    assert!(stopped.contains("no longer running"), "{stopped}");
    assert_eq!(council.request(&holder).state, DecisionRequestState::Open);
    assert!(!council.has_chore(target));
    let next = council.council_run(&holder, "council-next");
    let reseated = council.seat(&next, &holder);
    assert_eq!(reseated["seated"], true, "{reseated}");
    assert_eq!(
        ballots(&council),
        0,
        "the new council starts with no ballot"
    );
}

/// Only the last member's approval answers the request, as `act:council`,
/// and the call's writer is the council, never a person.
fn every_member_approves_as_act_council_and_no_person_is_the_writer() {
    let council = Council::new();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-unanimous");
    let seated = council.seat(&run, &holder);
    assert_eq!(seated["approval"], "all", "{seated}");
    assert_eq!(
        council.shown(&request)["act_council"]["panel"]["required"],
        3
    );

    let first = council.ballot(&run, GEM, &request, "approve").unwrap();
    assert_eq!(first["council"], "open", "{first}");
    assert!(!council.has_chore(target));
    let second = council.ballot(&run, GRK, &request, "approve").unwrap();
    assert_eq!(
        second["council"], "open",
        "a majority is not enough: {second}"
    );
    assert!(!council.has_chore(target));
    let last = council.ballot(&run, OPUS, &request, "approve").unwrap();
    assert_eq!(last["council"], "approved", "{last}");
    assert_eq!(last["request_state"], "answered", "{last}");

    let answered = council.request(&holder);
    assert_eq!(answered.state, DecisionRequestState::Answered);
    let resolution = answered.resolution.as_ref().unwrap();
    assert_eq!(resolution.answered_by, ACT_COUNCIL_ACTOR);
    assert_eq!(
        resolution.provenance.as_deref(),
        Some(format!("council {run}").as_str())
    );
    assert!(resolution.is_automation_answer());
    let rows = &resolution.act_apply.as_ref().unwrap().rows;
    assert_eq!(rows[0].state, DecisionActState::Applied, "{rows:?}");
    // The added definition's writer is the council.
    let chore = auto_task_show(council.fx.runtime.base(), target)
        .unwrap()
        .expect("the approved add applied");
    assert_eq!(chore.created_by.as_deref(), Some(ACT_COUNCIL_ACTOR));
    assert_eq!(council.status(&holder), TaskStatus::Done);
    // The answered request takes no further ballot.
    let late = council.ballot(&run, OPUS, &request, "decline").unwrap_err();
    assert!(late.contains("the request is answered"), "{late}");
    assert_eq!(council.settle(&run, &holder)["outcome"], "approved");
    assert_eq!(council.report()["council_answered"], 1);
}

/// A ballot carrying a field resident consensus took (`consensus`, `term` or
/// `add_tag`) is refused before it counts.
fn a_ballot_carrying_a_retired_consensus_field_is_refused() {
    let council = Council::new();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-retired-fields");
    assert_eq!(council.seat(&run, &holder)["seated"], true);
    for (field, value) in [
        ("consensus", json!({"reason": "r", "undo": "u"})),
        ("term", json!(3)),
        ("add_tag", json!("routine")),
    ] {
        let mut input = json!({
            "id": request,
            "answer": "approve",
            "checked": [{"id": request, "confirmed": "The stored call matches the card."}],
            "note": "Read the request and the tasks it names.",
        });
        input[field] = value;
        let refused = council.ballot_with(&run, GEM, input).unwrap_err();
        assert!(refused.contains(field), "{field}: {refused}");
        assert!(
            refused.contains("no longer accepts") || refused.contains("unknown field"),
            "{field}: {refused}"
        );
    }
    assert_eq!(council.request(&holder).state, DecisionRequestState::Open);
    assert!(!council.has_chore(target));
    // The member's real ballot still counts.
    let approved = council.approve_by_all(&run, &request);
    assert_eq!(approved["council"], "approved", "{approved}");
}

fn a_crew_that_would_fail_at_launch_is_never_seated() {
    // `gem` and `grk` run on executors that declare no `inspection_args`, and
    // the fixture workspace is a Git checkout, so members read a pinned revision.
    let council = Council::bare();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-no-inspection");

    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], false, "{seated}");
    assert_eq!(seated["members"], json!([]), "{seated}");
    let reason = seated["reason"].as_str().unwrap();
    assert!(
        reason.contains("`gem`") && reason.contains("inspection_args"),
        "{reason}"
    );
    assert!(council.request(&holder).act_council.is_none());
    assert_eq!(council.shown(&request)["state"], "open");

    // Once its executor declares the arguments, the same council sits.
    council
        .fx
        .runtime
        .stored()
        .upsert_executor_def(&inspecting_executor("gemini"))
        .unwrap();
    let reason = council.seat(&run, &holder)["reason"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(reason.contains("`grk`"), "{reason}");
}

/// Outside a Git checkout a member still reads the workspace with native tools,
/// so seating refuses a council with a crew that cannot inspect, as in a Git
/// workspace, and seats it once that crew can.
fn a_crew_that_cannot_inspect_is_never_seated_outside_git() {
    // `gem` and `grk` run on executors that declare no `inspection_args`.
    let council = Council::bare_outside_git();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-outside-git");

    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], false, "{seated}");
    assert_eq!(seated["member_count"], 0, "{seated}");
    assert_eq!(seated["members"], json!([]), "{seated}");
    let reason = seated["reason"].as_str().unwrap();
    assert!(
        reason.contains("`gem`") && reason.contains("inspection_args"),
        "{reason}"
    );
    assert!(council.request(&holder).act_council.is_none());
    assert_eq!(council.shown(&request)["state"], "open");
    assert!(!council.has_chore(target));

    // Once its executors declare the arguments, the same council sits.
    council.declare_inspection();
    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], true, "{seated}");
    let crews: Vec<&str> = seated["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["crew"].as_str().unwrap())
        .collect();
    assert_eq!(crews, ["gem", "opus", "grk"], "{seated}");
    assert!(council.request(&holder).act_council.is_some());
}

fn a_disabled_crew_is_never_seated() {
    let council = Council::new();
    let disabled = CREWS.replace("[crews.opus]\n", "[crews.opus]\nenabled = false\n");
    std::fs::write(council.fx.repo.join(".orbit/config.toml"), disabled).unwrap();
    let target = "design-chore";
    let (holder, _request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-disabled");

    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], false, "{seated}");
    assert_eq!(seated["members"], json!([]), "{seated}");
    let reason = seated["reason"].as_str().unwrap();
    assert!(
        reason.contains("`opus`") && reason.contains("disabled"),
        "{reason}"
    );
    assert!(council.request(&holder).act_council.is_none());
}

/// The crews of [`CREWS`] with `grk` on a model that takes `xhigh`.
fn crews_with_effort_grok() -> String {
    CREWS.replace("grok-test", "grok-4.7")
}

/// An effort-qualified `decision.council.crews` entry names its base crew's table: it
/// seats at the configured effort, and a disabled base crew is refused under
/// its own name.
fn an_effort_qualified_crew_is_seated_under_its_base_crew() {
    let council = Council::new();
    let global = council.fx.global.join("config.toml");
    let listed = std::fs::read_to_string(&global).unwrap().replace(
        "crews = [\"sol\", \"gem\", \"opus\", \"grk\"]",
        "crews = [\"sol\", \"gem\", \"opus@high\", \"grk\"]",
    );
    std::fs::write(&global, listed).unwrap();
    let target = "design-chore";
    let (holder, _request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-effort");

    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], true, "{seated}");
    let crews: Vec<&str> = seated["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["crew"].as_str().unwrap())
        .collect();
    assert_eq!(crews, ["gem", "opus@high", "grk"], "{seated}");
    let recorded = council.request(&holder).act_council.unwrap();
    assert_eq!(recorded.sat_out, ["sol"]);
    assert_eq!(recorded.members[1].crew, "opus@high");
    assert_eq!(recorded.members[1].model, "claude-test");

    // The base crew's table is what a disabled refusal names.
    let (holder, _request) = council.raise_chore("more-chore");
    let run = council.council_run(&holder, "council-effort-disabled");
    let disabled = CREWS.replace("[crews.opus]\n", "[crews.opus]\nenabled = false\n");
    std::fs::write(council.fx.repo.join(".orbit/config.toml"), disabled).unwrap();
    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], false, "{seated}");
    let reason = seated["reason"].as_str().unwrap();
    assert!(
        reason.contains("[crews.opus] enabled = false")
            && reason.contains("crews.opus.enabled true")
            && !reason.contains("opus@high"),
        "{reason}"
    );
    assert!(council.request(&holder).act_council.is_none());
}

/// The effort is validated against the workspace's crews, so a workspace that
/// overlays the crew onto a model that cannot run it refuses the seating.
fn an_effort_the_workspace_crew_cannot_run_is_never_seated() {
    let council = Council::new();
    let global = format!(
        "{}\n[decision.council]\ncrews = [\"sol\", \"gem\", \"grk@xhigh\"]\n",
        crews_with_effort_grok()
    );
    std::fs::write(council.fx.global.join("config.toml"), global).unwrap();
    let target = "design-chore";
    let (holder, _request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-effort-overlay");
    std::fs::write(
        council.fx.repo.join(".orbit/config.toml"),
        "[crews.grk]\nmodel = \"grok-4.5\"\n",
    )
    .unwrap();

    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], false, "{seated}");
    let reason = seated["reason"].as_str().unwrap();
    assert!(
        reason.contains("`grk@xhigh`") && reason.contains("xhigh") && reason.contains("grok-4.5"),
        "{reason}"
    );
    assert!(council.request(&holder).act_council.is_none());

    // Where the workspace keeps the model, the same entry seats at `xhigh`.
    std::fs::write(
        council.fx.repo.join(".orbit/config.toml"),
        crews_with_effort_grok(),
    )
    .unwrap();
    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], true, "{seated}");
    assert_eq!(seated["members"][1]["crew"], "grk@xhigh", "{seated}");
}

/// A raiser whose record names its crew but no model sits out for every
/// effort of that crew.
fn a_raiser_on_one_effort_of_a_crew_sits_out_for_the_family() {
    let council = Council::new();
    let global = council.fx.global.join("config.toml");
    let listed = std::fs::read_to_string(&global).unwrap().replace(
        "crews = [\"sol\", \"gem\", \"opus\", \"grk\"]",
        "crews = [\"opus@xhigh\", \"gem\", \"grk\"]",
    );
    std::fs::write(&global, listed).unwrap();
    let target = "design-chore";
    let holder = council.fx.task("File the recurring work", "dk");
    let run = council.council_run(&holder, "council-effort-raiser");
    // A managed run on crew `opus`, whose record carries the crew alone.
    let vars = [
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_RUN_ID", Some(run.as_str())),
        ("ORBIT_AGENT_CREW", Some("opus")),
    ];
    with_env(&vars, || {
        let rt = orbit_core::test_support::with_runtime_env(
            council.fx.runtime.clone(),
            orbit_common::Env::capture(),
        );
        orbit_core::adapter::tool_execution::run_tool(
            &rt,
            "orbit.decision.raise",
            json!({
                "task_id": holder,
                "question": "File the recurring work?",
                "options": [
                    {
                        "label": "Add it",
                        "consequence": "The chore is added.",
                        "recommended": true,
                        "acts": [adds_chore(target)],
                    },
                    {"label": "Leave it", "consequence": "Nothing changes."},
                ],
            }),
        )
        .unwrap();
    });
    let raiser = council.request(&holder).actor.unwrap();
    assert_eq!(raiser.crew.as_deref(), Some("opus"), "{raiser:?}");
    assert!(raiser.model.is_none(), "{raiser:?}");

    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], true, "{seated}");
    let recorded = council.request(&holder).act_council.unwrap();
    assert_eq!(recorded.sat_out, ["opus@xhigh"], "{seated}");
    let crews: Vec<&str> = recorded.members.iter().map(|m| m.crew.as_str()).collect();
    assert_eq!(crews, ["gem", "grk"]);
}

/// A council hand-recorded as seated on `holder`'s request for `run`: what
/// would never be seated now, to prove the gate itself.
fn seat_by_hand(
    council: &Council,
    holder: &str,
    run: &str,
    shadow: bool,
    opened_at: chrono::DateTime<Utc>,
) {
    use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
    use orbit_engine::RunLifecycle;
    let request = council.request(holder);
    let members: Vec<ActCouncilMember> = [("gem", GEM), ("opus", OPUS)]
        .into_iter()
        .enumerate()
        .map(|(index, (crew, (provider, model)))| ActCouncilMember {
            member: format!("member-{}", index + 1),
            crew: crew.into(),
            provider: provider.into(),
            model: model.into(),
            same_family: Some(false),
        })
        .collect();
    let seated = ActCouncil {
        request_id: request.id.clone(),
        run_id: run.into(),
        answer_id: "1".into(),
        approval: ActApproval::Single,
        shadow,
        table_revision: "hand-seated".into(),
        panel: CouncilPanel {
            seats: members.iter().map(|member| member.member.clone()).collect(),
            required: ActCouncil::required_of(ActApproval::Single, members.len()),
            opened_at,
            ballots: Vec::new(),
            tally: Default::default(),
        },
        members,
        sat_out: vec!["sol".into()],
        state: ActCouncilState::Open,
        to_operator: None,
    };
    let entry = TaskHistoryEntry::new(opened_at, ACT_COUNCIL_ACTOR, ACT_COUNCIL_SEATED_EVENT)
        .with_note(serde_json::to_string(&seated).ok())
        .with_operation_id(Some(request.id.clone()));
    orbit_core::test_support::EngineHost::new(&council.fx.runtime)
        .apply_task_automation_update(
            holder,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        )
        .unwrap();
}

/// An act on a floor operation is always the operator's: no
/// council sits on it, and an approval that reached the gate is refused.
fn a_council_approved_act_on_a_floor_operation_is_refused() {
    let council = Council::new();
    let target = "design-chore";
    let holder = council
        .fx
        .task("File the chore and widen the council", "dk");
    let request = council.raise(
        &holder,
        json!([
            adds_chore(target),
            {
                "kind": "orbit",
                "tool": "orbit.config.set",
                "input": {
                    "key": "decision.council.crews",
                    "value": "[\"gem\"]",
                    "old_value": "[\"sol\",\"gem\",\"opus\",\"grk\"]",
                },
                "reason": "Leave one crew on the council.",
            },
        ]),
    );

    // No council sits on a request with a floor act, and no ballot counts.
    let run = council.council_run(&holder, "council-floor");
    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], false, "{seated}");
    assert_eq!(seated["member_count"], 0, "{seated}");
    assert!(
        seated["reason"]
            .as_str()
            .unwrap()
            .contains("changing the operator act configuration"),
        "{seated}"
    );
    let unseated = council.ballot(&run, GEM, &request, "approve").unwrap_err();
    assert!(unseated.contains("no council sits on it"), "{unseated}");

    // Even a council recorded as seated cannot release it: the approval is
    // judged again at the gate, nothing runs and the request stays open.
    seat_by_hand(&council, &holder, &run, false, Utc::now());
    let refused = council.ballot(&run, GEM, &request, "approve").unwrap();
    assert_eq!(refused["council"], "approved", "{refused}");
    let why = refused["approval_refused"].as_str().unwrap();
    assert!(why.contains("was not approved by its council"), "{why}");
    assert!(
        why.contains("changing the operator act configuration"),
        "{why}"
    );
    assert!(refused.get("request_state").is_none(), "{refused}");
    assert_eq!(council.request(&holder).state, DecisionRequestState::Open);
    assert!(!council.has_chore(target));
    // The refused approval is not a hand-off: the open request shows a count
    // of ballots and no tally.
    let shown = council.shown(&request);
    assert_eq!(shown["act_council"]["state"], "approved", "{shown}");
    assert_eq!(shown["act_council"]["panel"]["votes_cast"], 1, "{shown}");
    assert!(shown["act_council"]["panel"].get("ballots").is_none());
    assert!(
        shown["act_council"]["panel"].get("tally").is_none(),
        "{shown}"
    );

    // Settings edited after the council sat withdraw its approval too.
    let other_target = "other-chore";
    let (other_holder, other_request) = council.raise_chore(other_target);
    let other_run = council.council_run(&other_holder, "council-table");
    assert_eq!(council.seat(&other_run, &other_holder)["seated"], true);
    council.settings("sandbox = false\n");
    let moved = council.approve_by_all(&other_run, &other_request);
    assert!(
        moved["approval_refused"]
            .as_str()
            .unwrap()
            .contains("[decision.council] settings changed since the council sat"),
        "{moved}"
    );
    assert!(!council.has_chore(other_target));
    // The operator still decides both.
    council.answer(&other_request, "1").unwrap();
    assert!(council.has_chore(other_target));
}

/// An act whose operation is not on the council's list is the operator's
/// alone: no council sits on it, an approval recorded for a
/// council earlier calls nothing, and the operator's own press runs it.
fn an_act_outside_the_councils_list_stays_with_the_operator() {
    let council = Council::new();
    let target = council.fx.task("Design part", "sol");
    let config = council.fx.repo.join(".orbit/config.toml");
    let before = std::fs::read_to_string(&config).unwrap();
    let cwd = council.fx.repo.canonicalize().unwrap();
    for (label, tool, input) in [
        (
            "command",
            "orbit.command.exec",
            json!({"argv": ["true"], "working_directory": cwd}),
        ),
        ("program", "proc.spawn", json!({"program": "true"})),
        (
            "setting",
            "orbit.config.set",
            json!({"key": "review.minutes", "value": "45", "old_value": "30"}),
        ),
        (
            "task",
            "orbit.task.update",
            json!({"id": target, "status": "rejected"}),
        ),
    ] {
        let holder = council.fx.task(&format!("Hold the {label} act"), "dk");
        let request = council.raise(
            &holder,
            json!([{"kind": "orbit", "tool": tool, "input": input, "reason": "Do it once."}]),
        );
        let card = &council.shown(&request)["answers"][0]["acts"][0]["card"]["approval"];
        assert_eq!(card["approval"], "operator", "{label}: {card}");
        let run = council.council_run(&holder, &format!("council-unlisted-{label}"));
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], false, "{label}: {seated}");
        let reason = seated["reason"].as_str().unwrap();
        assert!(reason.contains(NOT_LISTED), "{label}: {reason}");

        seat_by_hand(&council, &holder, &run, false, Utc::now());
        let refused = council.ballot(&run, GEM, &request, "approve").unwrap();
        let why = refused["approval_refused"].as_str().unwrap();
        assert!(why.contains(NOT_LISTED), "{label}: {why}");
        assert_eq!(council.request(&holder).state, DecisionRequestState::Open);
        assert_eq!(council.status(&target), TaskStatus::Backlog);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);

        council.answer(&request, "1").unwrap();
        let row = only_row(&council.request(&holder));
        assert_eq!(row.state, DecisionActState::Applied, "{label}: {row:?}");
        if label == "setting" {
            let written = std::fs::read_to_string(&config).unwrap();
            assert!(written.contains("minutes = 45"), "{written}");
            std::fs::write(&config, &before).unwrap();
        }
    }
    assert_eq!(council.status(&target), TaskStatus::Rejected);
}

/// An `orbit.auto_task` act (`add` or `update`) carrying `granted_tools` or
/// `expected_enabled` stays the operator's while the council is on,
/// while the same calls without those fields may still go to the council.
fn auto_task_tool_grants_and_expected_enabled_stay_with_the_operator() {
    let council = Council::new();
    let workspace = council.fx.runtime.base().workspace_id().unwrap();
    orbit_core::adapter::tool_execution::run_tool(
        &council.fx.runtime,
        "orbit.auto_task.add",
        json!({
            "name": "existing-chore",
            "description": "Before act",
            "schedule": {"every_minutes": 60},
            "template": {"title": "Recurring work"},
            "workspace": workspace,
        }),
    )
    .unwrap();

    let operator_cases = [
        (
            "add-grant",
            json!({
                "kind": "orbit",
                "tool": "orbit.auto_task",
                "input": {
                    "action": "add",
                    "name": "granted-chore",
                    "schedule": {"every_minutes": 60},
                    "template": {"title": "Granted work"},
                    "granted_tools": ["orbit.decision:list"],
                    "workspace": workspace,
                },
                "reason": "Add a chore with a tool grant.",
            }),
            "granting tools to a task or auto-task",
        ),
        (
            "update-clear-grant",
            json!({
                "kind": "orbit",
                "tool": "orbit.auto_task",
                "input": {
                    "action": "update",
                    "name": "existing-chore",
                    "granted_tools": [],
                    "workspace": workspace,
                },
                "reason": "Clear the chore's tool grants.",
            }),
            "granting tools to a task or auto-task",
        ),
        (
            "update-expected-enabled",
            json!({
                "kind": "orbit",
                "tool": "orbit.auto_task",
                "input": {
                    "action": "update",
                    "name": "existing-chore",
                    "expected_enabled": false,
                    "enabled": true,
                    "workspace": workspace,
                },
                "reason": "Toggle the chore with CAS.",
            }),
            "toggling an auto-task with expected_enabled",
        ),
    ];

    for (label, act, floor_reason) in operator_cases {
        let holder = council.fx.task(&format!("Auto-task floor {label}"), "dk");
        let request = council.raise(&holder, json!([act]));
        let card = &council.shown(&request)["answers"][0]["acts"][0]["card"]["approval"];
        assert_eq!(card["approval"], "operator", "{label}: {card}");
        assert!(
            card["reason"].as_str().unwrap_or("").contains(floor_reason),
            "{label}: {card}"
        );
        let run = council.council_run(&holder, &format!("council-at-{label}"));
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], false, "{label}: {seated}");
        assert!(
            seated["reason"]
                .as_str()
                .unwrap_or("")
                .contains(floor_reason),
            "{label}: {seated}"
        );
    }

    let plain_cases = [
        (
            "add-plain",
            json!({
                "kind": "orbit",
                "tool": "orbit.auto_task",
                "input": {
                    "action": "add",
                    "name": "plain-chore",
                    "schedule": {"every_minutes": 60},
                    "template": {"title": "Plain work"},
                    "workspace": workspace,
                },
                "reason": "Add a chore without tool grants.",
            }),
        ),
        (
            "update-plain",
            json!({
                "kind": "orbit",
                "tool": "orbit.auto_task",
                "input": {
                    "action": "update",
                    "name": "existing-chore",
                    "enabled": false,
                    "workspace": workspace,
                },
                "reason": "Disable the chore without expected_enabled.",
            }),
        ),
    ];
    for (label, act) in plain_cases {
        let holder = council.fx.task(&format!("Auto-task plain {label}"), "dk");
        let request = council.raise(&holder, json!([act]));
        let card = &council.shown(&request)["answers"][0]["acts"][0]["card"]["approval"];
        assert_eq!(card["approval"], "all", "{label}: {card}");
        let run = council.council_run(&holder, &format!("council-at-{label}"));
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], true, "{label}: {seated}");
        assert_eq!(seated["approval"], "all", "{label}: {seated}");
    }
}

/// An act that switches off a shipped review or waives a failed batch stays
/// the operator's: no council sits on it, an approval recorded for one calls
/// nothing, and the operator's own press passes the authority check.
fn a_council_never_stops_a_shipped_review() {
    let council = Council::new();
    let review = "code-review";
    // Adding under a shipped review's name is itself the operator's.
    dispatch::execute_tool_command_dispatch_with_session_context(
        &council.fx.runtime,
        "orbit.auto_task",
        json!({
            "action": "add",
            "name": review,
            "schedule": {"every_minutes": 60},
            "template": {"title": "Review"},
        }),
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .unwrap();
    let enabled = || {
        auto_task_show(council.fx.runtime.base(), review)
            .unwrap()
            .unwrap()
            .enabled
    };
    for (label, change, why) in [
        (
            "waive",
            json!({"waive_batch": {"batch_id": "batch-1", "reason": "Not needed"}}),
            "waiving a failed delivery batch",
        ),
        (
            "off",
            json!({"enabled": false}),
            "switching off a shipped review automation",
        ),
        (
            "loosen",
            json!({"schedule": {"every_minutes": 600}}),
            "changing a shipped review automation",
        ),
    ] {
        let mut input = json!({"action": "update", "name": review});
        input
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        let holder = council.fx.task(&format!("Review stop {label}"), "dk");
        let request = council.raise(
            &holder,
            json!([{
                "kind": "orbit", "tool": "orbit.auto_task", "input": input,
                "reason": "Stop it once.",
            }]),
        );
        let run = council.council_run(&holder, &format!("council-review-{label}"));
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], false, "{label}: {seated}");
        assert!(seated["reason"].as_str().unwrap().contains(why), "{seated}");
        seat_by_hand(&council, &holder, &run, false, Utc::now());
        let refused = council.ballot(&run, GEM, &request, "approve").unwrap();
        assert!(
            refused["approval_refused"].as_str().unwrap().contains(why),
            "{refused}"
        );
        assert!(enabled(), "{label}: a council changed the definition");

        // No batch is there to waive, so that call fails past the authority
        // check; the switch-off applies.
        council.answer(&request, "1").unwrap();
        let row = only_row(&council.request(&holder));
        if label != "waive" {
            assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
            assert_eq!(enabled(), label == "loosen", "{label}");
            if label == "off" {
                orbit_core::adapter::tool_execution::run_tool(
                    &council.fx.runtime,
                    "orbit.auto_task.update",
                    json!({"name": review, "enabled": true}),
                )
                .unwrap();
            }
        } else {
            assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
            assert!(!format!("{row:?}").contains("capability"), "{row:?}");
        }
    }
}

/// An `orbit.task.add` or `orbit.task.update` act carrying `granted_tools`
/// stays the operator's while the council is on, and the card names
/// the grant as the reason.
fn task_tool_grants_stay_with_the_operator() {
    let council = Council::new();
    let target = council.fx.task("Task target", "sol");
    let workspace = council.fx.runtime.base().workspace_id().unwrap();

    let operator_cases = [
        (
            "add-grant",
            json!({
                "kind": "orbit",
                "tool": "orbit.task.add",
                "input": {
                    "title": "Granted task",
                    "description": "Created by an act with a grant.",
                    "complexity": "low",
                    "granted_tools": ["orbit.decision:list"],
                    "workspace": workspace,
                },
                "reason": "Add a task with a tool grant.",
            }),
        ),
        (
            "update-clear-grant",
            json!({
                "kind": "orbit",
                "tool": "orbit.task.update",
                "input": {
                    "id": target,
                    "granted_tools": [],
                },
                "reason": "Clear the task's tool grants.",
            }),
        ),
    ];
    for (label, act) in operator_cases {
        let holder = council.fx.task(&format!("Task floor {label}"), "dk");
        let request = council.raise(&holder, json!([act]));
        let card = &council.shown(&request)["answers"][0]["acts"][0]["card"]["approval"];
        assert_eq!(card["approval"], "operator", "{label}: {card}");
        assert!(
            card["reason"]
                .as_str()
                .unwrap_or("")
                .contains("granting tools to a task or auto-task"),
            "{label}: {card}"
        );
        let run = council.council_run(&holder, &format!("council-task-{label}"));
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], false, "{label}: {seated}");
        assert!(
            seated["reason"]
                .as_str()
                .unwrap_or("")
                .contains("granting tools to a task or auto-task"),
            "{label}: {seated}"
        );
    }
}

/// A task update act that would release a proposal a tag holds for a person
/// stays the operator's while the council is on, and the card names the
/// tag: moving it out of `proposed` as well as taking the tag off. An approval
/// recorded for a council earlier does not move it, and the operator's own
/// press still releases it.
fn a_council_never_releases_a_proposal_held_for_a_person() {
    let council = Council::new();
    let proposal = |title: &str, tags: &[&str]| {
        task::add_task(
            &council.fx.runtime,
            task::TaskAddParams {
                title: title.into(),
                description: "Fixture work".into(),
                acceptance_criteria: vec!["Done".into()],
                complexity: TaskComplexity::Low,
                context_files: vec!["file:src/lib.rs".into()],
                crew: Some("sol".into()),
                status: Some(TaskStatus::Proposed),
                tags: tags.iter().map(ToString::to_string).collect(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    };
    let update = |target: &str, fields: Value| {
        let mut input = fields;
        input["id"] = json!(target);
        json!([{
            "kind": "orbit",
            "tool": "orbit.task.update",
            "input": input,
            "reason": "Move the proposal on.",
        }])
    };

    for (tag, fields, held) in [
        ("security", json!({"status": "backlog"}), true),
        ("no-auto-approve", json!({"status": "rejected"}), true),
        ("no-drain", json!({"tags": ["docs"]}), true),
        ("security", json!({"tags": ["security", "docs"]}), false),
    ] {
        let target = proposal(&format!("Held {tag} {fields}"), &[tag]);
        let holder = council.fx.task(&format!("Move {tag} {fields}"), "dk");
        let request = council.raise(&holder, update(&target, fields.clone()));
        let card = &council.shown(&request)["answers"][0]["acts"][0]["card"]["approval"];
        assert_eq!(card["approval"], "operator", "{tag} {fields}: {card}");
        let run = council.council_run(&holder, &format!("council-held-{target}"));
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], false, "{tag} {fields}: {seated}");
        let named = seated["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(&format!("a proposal tagged `{tag}`")));
        assert_eq!(named, held, "{tag} {fields}: {seated}");
    }

    let target = proposal("Released by the operator", &["security"]);
    let holder = council.fx.task("Move it on", "dk");
    let request = council.raise(&holder, update(&target, json!({"status": "backlog"})));
    let run = council.council_run(&holder, "council-held-by-hand");
    seat_by_hand(&council, &holder, &run, false, Utc::now());
    let refused = council.ballot(&run, GEM, &request, "approve").unwrap();
    let why = refused["approval_refused"].as_str().unwrap();
    assert!(why.contains("a proposal tagged `security`"), "{why}");
    assert_eq!(council.request(&holder).state, DecisionRequestState::Open);
    assert_eq!(council.status(&target), TaskStatus::Proposed);

    council.answer(&request, "1").unwrap();
    assert_eq!(council.status(&target), TaskStatus::Backlog);
}

/// A council that does not settle within two hours hands the request up.
fn a_pass_up_or_two_hours_sends_the_request_to_the_operator() {
    let council = Council::new();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-pass");
    assert_eq!(council.seat(&run, &holder)["approval"], "all");
    let passed = council.ballot(&run, OPUS, &request, "pass_up").unwrap();
    assert_eq!(passed["council"], "to_operator", "{passed}");
    let shown = council.shown(&request);
    assert_eq!(
        shown["act_council"]["to_operator"], "a member passed it up",
        "{shown}"
    );
    assert_eq!(
        shown["act_council"]["panel"]["tally"],
        json!({"pass_up": 1})
    );
    assert!(!council.has_chore(target));

    let slow_target = "other-chore";
    let (slow_holder, slow_request) = council.raise_chore(slow_target);
    let slow_run = council.council_run(&slow_holder, "council-slow");
    seat_by_hand(
        &council,
        &slow_holder,
        &slow_run,
        false,
        Utc::now() - Duration::minutes(121),
    );
    let timed_out = council.request(&slow_holder);
    let record = timed_out.act_council.as_deref().unwrap();
    assert_eq!(record.state, ActCouncilState::ToOperator);
    assert_eq!(
        record.to_operator.as_deref(),
        Some("the council did not settle within two hours")
    );
    let late = council
        .ballot(&slow_run, GEM, &slow_request, "approve")
        .unwrap_err();
    assert!(late.contains("its council has settled"), "{late}");
    assert_eq!(timed_out.state, DecisionRequestState::Open);
    assert!(!council.has_chore(slow_target));
}

/// A line the council approved runs under the script profile with no network
/// and the host's write roots, where Orbit's global root is never writable;
/// on a host that cannot apply the profile no council sits on a line at all.
/// Only `decision.council.sandbox = false` runs it unconfined, as
/// `act:council`.
fn a_council_approved_line_cannot_write_the_global_root() {
    let council = Council::new();
    install_worker(&council.fx);
    let cwd = council.fx.repo.canonicalize().unwrap();
    let global = council.fx.global.canonicalize().unwrap();
    let line = |command: &str| {
        json!([{
            "kind": "free_form",
            "command": command,
            "cwd": cwd,
            "reason": "Rebuild the index.",
        }])
    };

    // The settings name the global root itself as a write root.
    council.settings(&format!(
        "write_roots = [{:?}]\n",
        global.display().to_string()
    ));
    let written = global.join("council-wrote");
    let holder = council.fx.task("Rebuild the index", "dk");
    let request = council.raise(&holder, line(&format!("echo ran > {}", written.display())));
    let run = council.council_run(&holder, "council-line");
    let seated = council.seat(&run, &holder);
    match orbit_exec::probe_script_sandbox() {
        Err(reason) => {
            // No profile: the line is the operator's, and nothing runs.
            orbit_exec::report_bwrap_deferral(
                "decision_raise::council::a_council_approved_line_cannot_write_the_global_root",
                &reason.to_string(),
            );
            assert_eq!(seated["seated"], false, "{seated}");
            assert!(
                seated["reason"]
                    .as_str()
                    .unwrap()
                    .contains("runs only under the script profile"),
                "{seated}"
            );
            let refused = council.ballot(&run, GEM, &request, "approve").unwrap_err();
            assert!(refused.contains("no council sits on it"), "{refused}");
            assert_eq!(council.request(&holder).state, DecisionRequestState::Open);
        }
        Ok(_) => {
            assert_eq!(seated["seated"], true, "{seated}");
            let approved = council.approve_by_all(&run, &request);
            assert_eq!(approved["request_state"], "answered", "{approved}");
            let row = only_row(&council.request(&holder));
            let row = match row.run_id {
                Some(act_run) => only_row(&settled(&council.fx, &holder, &act_run)),
                None => row,
            };
            assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
        }
    }
    assert!(!written.exists(), "the global root was written");

    // A line asking for a name the council's own list does not pass is the
    // operator's, even where `decision.env_pass` passes it.
    council.settings("\n[decision]\nenv_pass = [\"LINE_TOKEN\"]\n");
    let asking_holder = council.fx.task("Rebuild with a token", "dk");
    let mut asking = line("true");
    asking[0]["env"] = json!(["LINE_TOKEN"]);
    council.raise(&asking_holder, asking);
    let asking_run = council.council_run(&asking_holder, "council-asking");
    let above = council.seat(&asking_run, &asking_holder);
    assert_eq!(above["seated"], false, "{above}");
    assert!(
        above["reason"]
            .as_str()
            .unwrap()
            .contains("decision.council.env_pass does not pass"),
        "{above}"
    );

    // `sandbox = false` is the bypass: the line runs unconfined, as the
    // council and never as a person.
    council.settings("sandbox = false\n");
    let evidence = global.join("line-evidence");
    std::fs::create_dir_all(&evidence).unwrap();
    let ran = evidence.join("ran");
    let host_holder = council.fx.task("Rebuild on the host", "dk");
    let host_request = council.raise(&host_holder, line(&format!("echo ran > {}", ran.display())));
    let host_run = council.council_run(&host_holder, "council-host");
    assert_eq!(council.seat(&host_run, &host_holder)["seated"], true);
    let approved = council.approve_by_all(&host_run, &host_request);
    assert_eq!(approved["request_state"], "answered", "{approved}");
    let answered = council.request(&host_holder);
    assert_eq!(
        answered.resolution.as_ref().unwrap().answered_by,
        ACT_COUNCIL_ACTOR
    );
    let act_run = only_row(&answered)
        .run_id
        .expect("the approval starts a run");
    let row = only_row(&settled(&council.fx, &host_holder, &act_run));
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert_eq!(std::fs::read_to_string(&ran).unwrap(), "ran\n");
    let view = council
        .fx
        .runtime
        .stored()
        .collect_run_audit_view(&act_run)
        .unwrap();
    let [execution] = view.script_executions.as_slice() else {
        panic!("one script execution: {:?}", view.script_executions);
    };
    assert_eq!(execution.record.grantor.as_deref(), Some(ACT_COUNCIL_ACTOR));
    assert_eq!(execution.record.capabilities, [SCRIPT_CAPABILITY_HOST]);
}

/// A line a council approved runs under the script profile with the `.orbit/`
/// of every workspace registered on the host masked, whichever workspace
/// holds its request: a write root over another checkout reaches
/// that checkout's source and never its state, a line run from a directory
/// inside it sees none of its state, and a write root inside that state
/// runs nothing.
fn a_council_approved_line_cannot_reach_another_registered_workspaces_state() {
    use orbit_types::workspace::{
        Workspace, WorkspaceCheckout, WorkspaceRegistry, WorkspaceStatus,
    };

    let council = Council::new();
    install_worker(&council.fx);
    let root = council.fx._root.path().canonicalize().unwrap();
    let repo = council.fx.repo.canonicalize().unwrap();

    // A second checkout of another workspace, registered on the host, with
    // state a line must neither read nor write.
    let other = root.join("other");
    std::fs::create_dir_all(other.join(".orbit")).unwrap();
    std::fs::create_dir_all(other.join("src")).unwrap();
    std::fs::write(other.join(".orbit/secret"), "other-workspace-state\n").unwrap();
    std::fs::write(other.join(".gitignore"), ".orbit/\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "fixture@example.com"],
        &["config", "user.name", "Fixture"],
        &["config", "commit.gpgsign", "false"],
        &["add", "-A"],
        &["commit", "-q", "-m", "fixture"],
    ] {
        let status = crate::git_test_support::command()
            .args(args)
            .current_dir(&other)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    let registry_path = orbit_registry::workspace_registry::registry_path_for(
        &council.fx.runtime.base().global_root(),
    );
    let mut registry = orbit_registry::workspace_registry::load_validated_registry_from(
        &registry_path,
        orbit_registry::workspace_registry::WorkspaceValidationMode::ReadOnly,
    )
    .unwrap_or_else(|_| WorkspaceRegistry::default());
    let now = Utc::now();
    registry.workspaces.push(Workspace {
        id: "ws_other".to_string(),
        name: "other".to_string(),
        retired_names: Vec::new(),
        owner_machine_id: None,
        git_remote: None,
        ship_mode: None,
        base_branch: "main".to_string(),
        status: WorkspaceStatus::Active,
        created_at: now,
        updated_at: now,
    });
    registry.checkouts.push(WorkspaceCheckout::owner(
        "ws_other".to_string(),
        other.clone(),
        other.join(".orbit"),
    ));
    orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path).unwrap();

    let write_roots = |roots: &[&Path]| {
        let roots: Vec<String> = roots
            .iter()
            .map(|root| format!("{:?}", root.display().to_string()))
            .collect();
        council.settings(&format!("write_roots = [{}]\n", roots.join(", ")));
    };

    if let Err(reason) = orbit_exec::probe_script_sandbox() {
        // No profile: no council sits on a line at all.
        orbit_exec::report_bwrap_deferral(
            "decision_raise::council::\
             a_council_approved_line_cannot_reach_another_registered_workspaces_state",
            &reason.to_string(),
        );
        return;
    }

    // Raise `command` in this workspace for `cwd`, approve it by council,
    // and return the settled row of its act.
    let run_line = |title: &str, key: &str, command: &str, cwd: &Path| {
        let holder = council.fx.task(title, "dk");
        let request = council.raise(
            &holder,
            json!([{
                "kind": "free_form",
                "command": command,
                "cwd": cwd,
                "reason": "Rebuild the index.",
            }]),
        );
        let run = council.council_run(&holder, key);
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], true, "{seated}");
        let approved = council.approve_by_all(&run, &request);
        assert_eq!(approved["request_state"], "answered", "{approved}");
        let row = only_row(&council.request(&holder));
        match row.run_id {
            Some(act_run) => only_row(&settled(&council.fx, &holder, &act_run)),
            None => row,
        }
    };

    // A write root over the other checkout, a line run from a directory
    // inside it: its source is writable, its state is neither read nor written.
    write_roots(&[&repo, &other]);
    let read = repo.join("read-evidence");
    let command = format!(
        "cat {state}/secret > {read}; echo tampered > {state}/tampered; \
         echo ok > {other}/src/ok",
        state = other.join(".orbit").display(),
        read = read.display(),
        other = other.display(),
    );
    run_line(
        "Rebuild the other checkout",
        "council-other-sub",
        &command,
        &other.join("src"),
    );
    assert_eq!(
        std::fs::read_to_string(other.join("src/ok")).unwrap(),
        "ok\n",
        "the write root over the other checkout is writable"
    );
    assert!(
        !std::fs::read_to_string(&read)
            .unwrap_or_default()
            .contains("other-workspace-state"),
        "the line read another workspace's state"
    );
    assert!(
        !other.join(".orbit/tampered").exists(),
        "the line wrote another workspace's state"
    );

    // The same write roots, a line run from this checkout.
    run_line(
        "Rebuild from this checkout",
        "council-other-root",
        &command,
        &repo,
    );
    assert!(
        !std::fs::read_to_string(&read)
            .unwrap_or_default()
            .contains("other-workspace-state"),
        "the line read another workspace's state"
    );
    assert!(
        !other.join(".orbit/tampered").exists(),
        "the line wrote another workspace's state"
    );

    // A write root inside another workspace's state runs nothing.
    let state = other.join(".orbit");
    write_roots(&[&state]);
    let row = run_line(
        "Rebuild into the other state",
        "council-other-state",
        &format!("echo tampered > {}/tampered", state.display()),
        &repo,
    );
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert!(
        row.message
            .as_deref()
            .is_some_and(|message| message.contains("inside Orbit's own state")),
        "{row:?}"
    );
    assert!(!state.join("tampered").exists(), "the line wrote the state");
}

/// The routine is the one switch: disabled, or with no crew listed, the card
/// names the operator, no council sits, and a council that already sat casts
/// no ballot and releases nothing.
fn a_disabled_routine_or_an_empty_council_approves_nothing() {
    let council = Council::new();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let approver = || {
        let shown = council.shown(&request);
        let card = &shown["answers"][0]["acts"][0]["card"]["approval"];
        card["approval"].as_str().unwrap().to_string()
    };
    assert_eq!(approver(), "all");

    let off: [(&str, &dyn Fn()); 2] = [
        ("disabled routine", &|| council.switch(false)),
        ("no crew", &|| {
            council.switch(true);
            std::fs::write(council.fx.global.join("config.toml"), CREWS).unwrap();
        }),
    ];
    for (label, turn_off) in off {
        turn_off();
        assert_eq!(approver(), "operator", "{label}");
        let run = council.council_run(&holder, &format!("council-off-{label}"));
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], false, "{label}: {seated}");
        assert!(council.request(&holder).act_council.is_none(), "{label}");
    }

    // Turned off between a seat and the last ballot, nothing is released.
    council.settings("");
    let run = council.council_run(&holder, "council-switched-off");
    assert_eq!(council.seat(&run, &holder)["seated"], true);
    for seat in [GEM, OPUS] {
        council.ballot(&run, seat, &request, "approve").unwrap();
    }
    council.switch(false);
    match council.ballot(&run, GRK, &request, "approve") {
        Ok(last) => assert!(last.get("request_state").is_none(), "{last}"),
        Err(refused) => assert!(refused.contains("council"), "{refused}"),
    }
    assert_eq!(council.request(&holder).state, DecisionRequestState::Open);
    assert!(!council.has_chore(target));
    council.answer(&request, "1").unwrap();
    assert!(council.has_chore(target));
}

/// A council an earlier release seated to record its ballots only still reads,
/// and its approval never answers the request.
fn a_council_recorded_in_the_retired_shadow_mode_answers_nothing() {
    let council = Council::new();
    let target = "design-chore";
    let (holder, request) = council.raise_chore(target);
    let run = council.council_run(&holder, "council-shadow-record");
    seat_by_hand(&council, &holder, &run, true, Utc::now());
    if let Ok(reached) = council.ballot(&run, GEM, &request, "approve") {
        assert!(reached.get("request_state").is_none(), "{reached}");
    }
    assert_eq!(council.request(&holder).state, DecisionRequestState::Open);
    assert!(!council.has_chore(target));
    let record = council.answer(&request, "1").unwrap().act_council.unwrap();
    assert!(record.shadow);
}

/// The report sets the council's approvals beside what the operator answered:
/// an approval the operator answered another way is a reversal. Until the
/// operator answers, its ballots stay sealed and a member reads blind.
fn the_report_compares_the_council_with_the_operator() {
    let council = Council::new();

    // Approved by the council alone.
    let (holder, request) = council.raise_chore("design-chore");
    let run = council.council_run(&holder, "council-report-1");
    council.seat(&run, &holder);
    council.approve_by_all(&run, &request);

    // Approved by a council whose settings moved, then declined by the
    // operator.
    let reversed = "other-chore";
    let (reversed_holder, reversed_request) = council.raise_chore(reversed);
    let reversed_run = council.council_run(&reversed_holder, "council-report-2");
    council.seat(&reversed_run, &reversed_holder);
    council.settings("sandbox = false\n");
    let refused = council.approve_by_all(&reversed_run, &reversed_request);
    assert!(refused.get("request_state").is_none(), "{refused}");
    let sealed = council.shown(&reversed_request);
    assert_eq!(sealed["act_council"]["panel"]["votes_cast"], 3, "{sealed}");
    assert!(sealed["act_council"]["panel"].get("ballots").is_none());
    // A member reads blind: no council record, and no crew or model.
    let read = council
        .member_call(
            &reversed_run,
            None,
            "orbit.decision.show",
            json!({"id": reversed_request}),
        )
        .unwrap();
    assert!(read.get("act_council").is_none(), "{read}");
    assert_eq!(read["filer"], "hidden", "{read}");
    let holder_read = council
        .member_call(
            &reversed_run,
            None,
            "orbit.task.show",
            json!({"id": reversed_holder}),
        )
        .unwrap();
    let text = holder_read.to_string();
    assert!(!text.contains("act_council_ballot"), "{text}");
    assert!(!text.contains("gemini-test"), "{text}");
    council.answer(&reversed_request, "2").unwrap();
    assert!(!council.has_chore(reversed));
    assert_eq!(council.status(&reversed_holder), TaskStatus::Done);
    let closed = council.shown(&reversed_request);
    let ballots = closed["act_council"]["panel"]["ballots"]
        .as_array()
        .unwrap();
    assert_eq!(ballots.len(), 3, "{closed}");
    assert_eq!(ballots[0]["same_family"], false, "{closed}");

    // Declined by a member, then approved by the operator.
    let (split_holder, split_request) = council.raise_chore("third-chore");
    let split_run = council.council_run(&split_holder, "council-report-3");
    council.seat(&split_run, &split_holder);
    council
        .ballot(&split_run, GEM, &split_request, "decline")
        .unwrap();
    council.answer(&split_request, "1").unwrap();

    let report = council.report();
    assert_eq!(report["council_approvals"], 2, "{report}");
    assert_eq!(report["operator_reversals"], 1, "{report}");
    assert_eq!(report["council_answered"], 1, "{report}");
    assert_eq!(
        report["requests"],
        json!({"total": 2, "agreed": 0, "share": 0.0}),
        "{report}"
    );
    assert_eq!(
        report["outcomes"],
        json!({
            "both_approved": 0,
            "council_approved_operator_did_not": 1,
            "operator_approved_council_did_not": 1,
            "neither_approved": 0,
        }),
        "{report}"
    );
    assert_eq!(report["by_kind"]["orbit"]["total"], 2, "{report}");
    assert_eq!(
        report["ballots"]["different_family"],
        json!({"total": 4, "agreed": 0, "share": 0.0}),
        "{report}"
    );
    assert!(
        !report.to_string().contains("shadow"),
        "the retired shadow counts are gone: {report}"
    );
}

/// A member's task reads hide the planner and implementer labels, whether the
/// task is shown whole or narrowed to one bare field.
fn a_member_reads_no_identity_through_a_task_show() {
    let council = Council::new();
    let target = "design-chore";
    let (holder, _request) = council.raise_chore(target);
    task::update_task_with_identity(
        &council.fx.runtime,
        &holder,
        task::TaskUpdateParams {
            planned_by: Some(Some("claude-opus-secret-planner".into())),
            implemented_by: Some(Some("codex-secret-implementer".into())),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let run = council.council_run(&holder, "council-blind-task");
    council.seat(&run, &holder);

    let whole = council
        .member_call(&run, None, "orbit.task.show", json!({"id": holder}))
        .unwrap();
    assert_eq!(whole["planned_by"], "hidden", "{whole}");
    assert_eq!(whole["implemented_by"], "hidden", "{whole}");
    let text = whole.to_string();
    assert!(!text.contains("secret-planner"), "{text}");
    assert!(!text.contains("secret-implementer"), "{text}");

    // A singular `field` answers the bare value, which has no key to judge it by.
    for field in [
        "planned_by",
        "implemented_by",
        "crew",
        "crew_model",
        "created_by",
        "created_by_model",
        "orchestrator",
        "orchestrator_model",
    ] {
        let bare = council
            .member_call(
                &run,
                None,
                "orbit.task.show",
                json!({"id": holder, "field": field}),
            )
            .unwrap();
        assert!(
            bare == json!("hidden") || bare.is_null(),
            "{field} must not show its value: {bare}"
        );
        let keyed = council
            .member_call(
                &run,
                None,
                "orbit.task.show",
                json!({"id": holder, "fields": [field]}),
            )
            .unwrap();
        assert!(
            keyed[field] == json!("hidden") || keyed[field].is_null(),
            "{field}: {keyed}"
        );
    }
    for field in ["planned_by", "implemented_by", "crew"] {
        let bare = council
            .member_call(
                &run,
                None,
                "orbit.task.show",
                json!({"id": holder, "field": field}),
            )
            .unwrap();
        assert_eq!(bare, json!("hidden"), "{field}: {bare}");
    }
    // A bare `field: "actor"` answers the creation record with no key to
    // judge it by, so the whole record is hidden instead of leaking the
    // writer's label through the unredacted object.
    let agent_runtime = orbit_core::runtime::with_actor(
        council.fx.runtime.clone(),
        orbit_core::runtime::context::ActorIdentity::agent("codex"),
    );
    let agent_filed = task::add_task(
        &agent_runtime,
        task::TaskAddParams {
            title: "Agent filed part".into(),
            description: "Fixture work".into(),
            acceptance_criteria: vec!["Done".into()],
            complexity: TaskComplexity::Low,
            context_files: vec!["file:src/lib.rs".into()],
            crew: Some("sol".into()),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let created = task::get_task_history(council.fx.runtime.stored(), &agent_filed)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == "created")
        .expect("creation history carries the filing actor");
    assert_eq!(
        created.actor.as_ref().map(|actor| actor.label.as_str()),
        Some("codex"),
        "{created:?}"
    );
    for id in [&holder, &agent_filed] {
        let bare_actor = council
            .member_call(
                &run,
                None,
                "orbit.task.show",
                json!({"id": id, "field": "actor"}),
            )
            .unwrap();
        assert_eq!(bare_actor, json!("hidden"), "{id}: {bare_actor}");
        let keyed_actor = council
            .member_call(
                &run,
                None,
                "orbit.task.show",
                json!({"id": id, "fields": ["actor"]}),
            )
            .unwrap();
        assert_eq!(keyed_actor["actor"], json!("hidden"), "{id}: {keyed_actor}");
    }
    // A JSON-array-encoded singular `field` parses like `projection_fields`
    // parses it, so it names the same identity field and is hidden.
    for (id, field) in [
        (holder.as_str(), "[\"planned_by\"]"),
        (holder.as_str(), "[\"implemented_by\"]"),
        (holder.as_str(), "[\"crew\"]"),
        (agent_filed.as_str(), "[\"actor\"]"),
    ] {
        let bare = council
            .member_call(
                &run,
                None,
                "orbit.task.show",
                json!({"id": id, "field": field}),
            )
            .unwrap();
        assert_eq!(bare, json!("hidden"), "{field}: {bare}");
    }
    // An absent identity value stays absent through the encoded selector,
    // and an encoded non-identity field still answers its value.
    let bare_absent = council
        .member_call(
            &run,
            None,
            "orbit.task.show",
            json!({"id": holder, "field": "[\"orchestrator\"]"}),
        )
        .unwrap();
    assert!(bare_absent.is_null(), "{bare_absent}");
    let bare_title = council
        .member_call(
            &run,
            None,
            "orbit.task.show",
            json!({"id": holder, "field": "[\"title\"]"}),
        )
        .unwrap();
    assert_eq!(bare_title, json!("File the recurring work"));
    // Free text stays as written.
    let title = council
        .member_call(
            &run,
            None,
            "orbit.task.show",
            json!({"id": holder, "field": "title"}),
        )
        .unwrap();
    assert_eq!(title, json!("File the recurring work"));
}

/// The trigger is inert while the council is off, then yields one member for
/// each open act request a council may approve, and none for a request that
/// is the operator's.
fn the_trigger_yields_one_council_for_each_request_a_council_may_approve() {
    let council = Council::new();
    council.switch(false);
    let target = "design-chore";
    let (holder, _) = council.raise_chore(target);
    let floor_holder = council.fx.task("Drop the sandbox", "dk");
    council.raise(
        &floor_holder,
        json!([{
            "kind": "orbit",
            "tool": "orbit.config.set",
            "input": {
                "key": "decision.council.sandbox",
                "value": "false",
                "old_value": "true",
            },
            "reason": "Run its lines on the host.",
        }]),
    );
    let runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(&council.fx.global, &council.fx.repo.join(".orbit"))
            .unwrap(),
        Some("fixture-machine".into()),
    );
    let routine: RoutineDefinition = serde_json::from_value(super::council_routine(true)).unwrap();
    let now = Utc::now();
    let due = |at| evaluate_routine(&runtime, &routine, true, at).unwrap();

    evaluate_routine(&runtime, &routine, false, now).unwrap();
    let off = due(now + Duration::minutes(2));
    assert!(off.batch.is_empty(), "off is inert: {off:?}");

    council.switch(true);
    let observed = evaluate_routine(&runtime, &routine, false, now).unwrap();
    assert_eq!(observed.reason, "debouncing", "{observed:?}");
    let fires = due(now + Duration::minutes(2));
    assert_eq!(fires.reason, "would_fire", "{fires:?}");
    // One request to a run, and the floor request is not a member.
    assert_eq!(fires.batch.len(), 1, "{fires:?}");
    assert_eq!(fires.batch[0].task_ids, vec![holder.clone()]);

    // Turned off again, the pending member is not started.
    council.switch(false);
    evaluate_routine(&runtime, &routine, false, now + Duration::minutes(2)).unwrap();
    let operators = due(now + Duration::minutes(5));
    assert!(operators.batch.is_empty(), "{operators:?}");
}

/// A free-form line that names an `ORBIT_*` variable only after quote and
/// backslash removal stays the operator's at council admission, as does a
/// line whose words cannot be read. An ordinary line goes to the council.
/// Seating does not run the line.
fn a_normalized_orbit_line_stays_with_the_operator_and_an_ordinary_line_gets_a_council() {
    let council = Council::new();
    council.settings("sandbox = false\n");
    let cwd = council.fx.repo.canonicalize().unwrap();
    // The line runs at `cwd`; keep its shell words independent of the temp-root spelling.
    let marker_arg = "orbit-floor-marker";
    let ready_arg = "orbit-floor-ready";
    let marker = cwd.join(marker_arg);
    let ready = cwd.join(ready_arg);
    let line = |command: &str| {
        json!([{
            "kind": "free_form",
            "command": command,
            "cwd": cwd,
            "reason": "Rebuild the index.",
        }])
    };
    for arg in [&marker_arg, &ready_arg] {
        assert!(
            !arg.contains([' ', '\'', '"', '\\', '$', '`', ';', '&', '|', '<', '>']),
            "the path must be one shell word: {arg}"
        );
        assert!(
            !arg.contains("ORBIT_"),
            "the path must not name Orbit authority: {arg}"
        );
    }

    // Five open raises is the filer's cap. The three spellings are the
    // quote and backslash bypass; one unreadable line is the fail-closed
    // case. The shell-word reader pins the other unreadable forms.
    let operator_only = [
        (
            format!(r"ORB\IT_OPERATOR=1 mkdir {marker_arg}"),
            "a line that names an ORBIT_* variable",
        ),
        (
            format!("'ORB''IT_OPERATOR=1' mkdir {marker_arg}"),
            "a line that names an ORBIT_* variable",
        ),
        (
            format!(r#""ORB""IT_OPERATOR=1" mkdir {marker_arg}"#),
            "a line that names an ORBIT_* variable",
        ),
        (
            "echo \"$HOME\"".to_string(),
            "a line whose shell words cannot be read",
        ),
    ];
    for (index, (command, reason)) in operator_only.into_iter().enumerate() {
        let holder = council.fx.task(&format!("Quoted override {index}"), "dk");
        council.raise(&holder, line(&command));
        let run = council.council_run(&holder, &format!("council-floor-{index}"));
        let seated = council.seat(&run, &holder);
        assert_eq!(seated["seated"], false, "{command}: {seated}");
        let shown = seated["reason"].as_str().unwrap();
        assert!(shown.contains(reason), "{command}: {shown}");
        let open = council.request(&holder);
        assert_eq!(open.state, DecisionRequestState::Open, "{command}");
        assert!(open.act_council.is_none(), "{command}");
        assert!(open.resolution.is_none(), "{command}");
    }
    assert!(!marker.exists(), "a disputed line ran");

    let command = format!("echo ready > {ready_arg}");
    let holder = council.fx.task("Ordinary rebuild", "dk");
    council.raise(&holder, line(&command));
    let run = council.council_run(&holder, "council-floor-ordinary");
    let seated = council.seat(&run, &holder);
    assert_eq!(seated["seated"], true, "{command}: {seated}");
    assert_eq!(seated["approval"], "all", "{command}: {seated}");
    let open = council.request(&holder);
    assert_eq!(open.state, DecisionRequestState::Open, "{command}");
    assert!(open.resolution.is_none(), "{command}: seating answered it");
    assert!(!ready.exists(), "the ordinary line ran");
    assert!(!marker.exists(), "a disputed line ran");
}

crate::scenario_table!(
    mutable_scenarios,
    one_decline_sends_the_request_to_the_operator_with_the_tally,
    a_ballot_from_a_run_that_is_not_the_requests_council_is_refused,
    every_member_approves_as_act_council_and_no_person_is_the_writer,
    a_ballot_carrying_a_retired_consensus_field_is_refused,
    a_council_approved_act_on_a_floor_operation_is_refused,
    an_act_outside_the_councils_list_stays_with_the_operator,
    auto_task_tool_grants_and_expected_enabled_stay_with_the_operator,
    a_council_never_stops_a_shipped_review,
    task_tool_grants_stay_with_the_operator,
    a_council_never_releases_a_proposal_held_for_a_person,
    a_pass_up_or_two_hours_sends_the_request_to_the_operator,
    a_council_approved_line_cannot_write_the_global_root,
    a_council_approved_line_cannot_reach_another_registered_workspaces_state,
    a_normalized_orbit_line_stays_with_the_operator_and_an_ordinary_line_gets_a_council,
    a_disabled_routine_or_an_empty_council_approves_nothing,
    a_council_recorded_in_the_retired_shadow_mode_answers_nothing,
    the_report_compares_the_council_with_the_operator,
    a_member_reads_no_identity_through_a_task_show,
    the_trigger_yields_one_council_for_each_request_a_council_may_approve,
    a_crew_that_would_fail_at_launch_is_never_seated,
    a_crew_that_cannot_inspect_is_never_seated_outside_git,
    a_disabled_crew_is_never_seated,
    an_effort_qualified_crew_is_seated_under_its_base_crew,
    an_effort_the_workspace_crew_cannot_run_is_never_seated,
    a_raiser_on_one_effort_of_a_crew_sits_out_for_the_family,
    doctor_checks_each_council_member_for_inspection,
    open_council_ballots_stay_sealed_on_task_reads_and_resident_cards,
);

fn open_council_ballots_stay_sealed_on_task_reads_and_resident_cards() {
    let council = Council::new();
    let (holder, request) = council.raise_chore("sealed-ballot-chore");
    let run = council.council_run(&holder, "council-sealed-reads");
    assert_eq!(council.seat(&run, &holder)["seated"], true);

    let distinctive_note = "unique-sealed-ballot-rationale-98234";
    council
        .ballot_with(
            &run,
            GEM,
            json!({
                "id": request,
                "answer": "approve",
                "checked": [{"id": request, "confirmed": "Checked call card."}],
                "note": distinctive_note,
            }),
        )
        .unwrap();

    // 1. Raiser calling `orbit.task.show` (full) must not see open council ballots.
    let task_full = orbit_core::adapter::tool_execution::run_tool(
        &council.fx.runtime,
        "orbit.task.show",
        json!({"id": holder}),
    )
    .unwrap();
    let full_text = task_full.to_string();
    assert!(
        !full_text.contains(distinctive_note) && !full_text.contains("act_council_ballot"),
        "full task show must not expose open council ballots: {full_text}"
    );

    // 2. Raiser calling `orbit.task.show` with `fields: ["history"]` or `field: "history"`.
    for input in [
        json!({"id": holder, "fields": ["history"]}),
        json!({"id": holder, "field": "history"}),
    ] {
        let hist = orbit_core::adapter::tool_execution::run_tool(
            &council.fx.runtime,
            "orbit.task.show",
            input,
        )
        .unwrap();
        let hist_text = hist.to_string();
        assert!(
            !hist_text.contains(distinctive_note) && !hist_text.contains("act_council_ballot"),
            "task show history projection must not expose open council ballots: {hist_text}"
        );
    }

    // 3. Raiser calling `orbit.task.list` with `fields: ["history"]`.
    let listed = orbit_core::adapter::tool_execution::run_tool(
        &council.fx.runtime,
        "orbit.task.list",
        json!({"fields": ["history"]}),
    )
    .unwrap();
    let list_text = listed.to_string();
    assert!(
        !list_text.contains(distinctive_note) && !list_text.contains("act_council_ballot"),
        "task list history projection must not expose open council ballots: {list_text}"
    );

    // 3b. The versioned and bounded pages and the summary row leave the ballot
    // out of their entries and their counts.
    let stored = council.history_len(&holder);
    council.assert_paged_history(&holder, distinctive_note, stored - 1, false);

    // 4. Residents page card (`resident::Command::Card`)
    // referencing the open act request must seal its ballots and tally.
    let mandate = task::add_task(
        &council.fx.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Resident watching acts".into(),
            description: "Watch open act requests.".into(),
            acceptance_criteria: vec!["Watches.".into()],
            complexity: TaskComplexity::Low,
            tags: vec!["resident".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let checkpoint = orbit_types::workflow::ResidentComment::Checkpoint(Box::new(
        orbit_types::workflow::ResidentCheckpoint {
            schema: 1,
            mandate: mandate.clone(),
            cycle: "c-1".into(),
            run_id: "jrun-resident-1".into(),
            crew: "sol".into(),
            recovery_of: None,
            wake: orbit_types::workflow::ResidentCheckpointWake {
                reasons: vec!["heartbeat".into()],
                digest: format!("sha256:{}", "a".repeat(64)),
            },
            authority: orbit_types::workflow::ResidentCheckpointAuthority {
                rights: Vec::new(),
                observe_only: true,
                narrowed_by: None,
            },
            actions: Vec::new(),
            decisions: Vec::new(),
            consensus_decisions: Vec::new(),
            requests: vec![orbit_types::workflow::ResidentCheckpointRequest {
                id: "req-1".into(),
                decision_request: request.clone(),
                task: holder.clone(),
                blocking: true,
            }],
            costs: Vec::new(),
            notes: "watching".into(),
            next_wake: orbit_types::workflow::ResidentNextWake {
                reason: "heartbeat".into(),
                not_before: Utc::now() + Duration::hours(1),
            },
            continuity: "off".into(),
            continuity_reason: None,
            outcome: "waiting".into(),
            probe: false,
            error: None,
            conversation_ref: None,
        },
    ));
    let mandate_body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Watch open act requests.",
        "exit_criteria": ["All watched requests settled."],
        "workspaces": [council.fx.runtime.base().workspace_id().unwrap()],
        "watch": {"tasks": [holder], "tags": []},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120},
    });
    let scratch = council.fx.repo.join(".orbit/tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    let mandate_source = scratch.join("mandate.json");
    std::fs::write(&mandate_source, mandate_body.to_string()).unwrap();
    let (tool_name, tool_input) = orbit_types::tool::tool_family_call(
        "orbit.task.artifact.put",
        json!({
            "id": mandate,
            "path": "resident/mandate.json",
            "source_path": mandate_source.display().to_string(),
        }),
    );
    let env = orbit_common::Env::capture();
    let put_rt = orbit_core::test_support::with_runtime_env(council.fx.operator(), env.clone());
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
        &put_rt,
        &env,
        orbit_core::adapter::command::ToolCommandCall {
            name: &tool_name,
            input: tool_input,
            agent_override: None,
            model_override: None,
            entry_point: orbit_core::adapter::command::ToolEntryPoint::Mcp,
            session_context: ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            },
        },
    )
    .unwrap();
    orbit_engine::RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&council.fx.runtime),
        &mandate,
        orbit_engine::TaskAutomationUpdate {
            append_comments: vec![orbit_types::task::TaskComment {
                actor: None,
                at: Utc::now(),
                by: "resident".into(),
                message: serde_json::to_string(&checkpoint).unwrap(),
                operation_id: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let card = orbit_core::app::resident::exec(
        &core_for_command(council.fx.operator()),
        orbit_core::app::resident::Command::Card {
            task_id: mandate.clone(),
            operator: true,
        },
    )
    .unwrap()
    .into_value();
    let card_text = card.to_string();
    assert!(
        !card_text.contains(distinctive_note),
        "resident card must not expose open council ballots: {card_text}"
    );
    let open_dec = card["open_decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == request)
        .expect("resident card includes the open act request");
    assert_eq!(
        open_dec["act_council"]["panel"]["votes_cast"], 1,
        "{open_dec}"
    );
    assert!(
        open_dec["act_council"]["panel"].get("ballots").is_none(),
        "resident card must seal ballots while open: {open_dec}"
    );
    assert!(
        open_dec["act_council"]["panel"].get("tally").is_none(),
        "resident card must seal the tally while open: {open_dec}"
    );

    // 5. Once the operator closes the request, task history and decision show unseal the ballot.
    council.answer(&request, "2").unwrap();
    let closed_hist = orbit_core::adapter::tool_execution::run_tool(
        &council.fx.runtime,
        "orbit.task.show",
        json!({"id": holder, "field": "history"}),
    )
    .unwrap();
    assert!(
        closed_hist.to_string().contains(distinctive_note),
        "closed request unseals ballots in task history: {closed_hist}"
    );
    let stored = council.history_len(&holder);
    council.assert_paged_history(&holder, distinctive_note, stored, true);
}

fn doctor_checks_each_council_member_for_inspection() {
    use orbit_core::app::doctor::{WorkspaceDoctorStatus, doctor_report_probes};
    let council = Council::bare();
    let row = || {
        let probe = doctor_report_probes()
            .find(|probe| probe.name == "council")
            .unwrap();
        probe
            .run(
                &council.fx.runtime,
                &orbit_common::Env::capture(),
                false,
                &crate::attention_host_health::NoHost,
            )
            .remove(0)
    };
    std::fs::write(
        council.fx.global.join("config.toml"),
        format!("{CREWS}\n[decision.council]\ncrews = [\"sol\", \"gem\"]\n"),
    )
    .unwrap();
    let warning = row();
    assert_eq!(warning.status, WorkspaceDoctorStatus::Warning);
    let json = orbit_core::app::doctor::doctor_row_json(&warning);
    assert_eq!(json["check"], "council");
    assert_eq!(json["status"], "warning");
    assert!(json["remediation"].is_string());
    assert!(
        warning.message.contains("`gem`")
            && warning.message.contains("`gemini`")
            && warning.message.contains("`inspection_args`"),
        "{warning:?}"
    );
    assert!(!warning.message.contains("`sol`"), "{warning:?}");
    council.declare_inspection();
    assert_eq!(row().status, WorkspaceDoctorStatus::Ok);
    std::fs::write(council.fx.global.join("config.toml"), CREWS).unwrap();
    assert_eq!(row().status, WorkspaceDoctorStatus::Skipped);
    let disabled = CREWS.replace("[crews.opus]\n", "[crews.opus]\nenabled = false\n");
    std::fs::write(
        council.fx.global.join("config.toml"),
        format!("{disabled}\n[decision.council]\ncrews = [\"opus@high\"]\n"),
    )
    .unwrap();
    let warning = row();
    assert_eq!(warning.status, WorkspaceDoctorStatus::Warning);
    assert!(
        warning
            .message
            .contains(&orbit_config::disabled_crew_message("opus")),
        "{warning:?}"
    );
}
