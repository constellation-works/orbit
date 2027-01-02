//! Agent-raised decision requests: an agent raises a bounded multiple-choice
//! question on a human-crew task through `orbit.decision.raise`; only the
//! operator answers; the answer lands in the task's history, completes the
//! task and unblocks its `blocked_by` dependents.

mod act;
#[cfg(unix)]
mod allow_act;
#[cfg(unix)]
pub(crate) mod council;
#[cfg(unix)]
mod free_form_act;
mod history;
mod listing;
mod script_act;
#[cfg(unix)]
mod standing_act;

use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DecisionRequestState, DecisionUndoState, TaskRelation,
    TaskRelationType,
};
use orbit_types::task::{TaskComplexity, TaskStatus};
use serde_json::{Value, json};
use std::path::PathBuf;
use tempfile::TempDir;

#[cfg(target_os = "linux")]
use super::scenarios::Outcome;
use crate::git_test_support;

const CONFIG: &str = "[workflow]\ndefault_crew = \"sol\"\n\n\
     [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [crews.dk]\nkind = \"human\"\ndescription = \"Daniel's own work\"\n";

struct Fixture {
    _root: TempDir,
    global: PathBuf,
    repo: PathBuf,
    runtime: Run,
}

impl Fixture {
    fn new() -> Self {
        crate::scenarios::require_isolated_mutable_fixture("decision_raise::Fixture::new");
        // Council and allow-act rows start a plugin broker under the global
        // root; a long ambient TMPDIR would push its socket past sun_path.
        let root = TempDir::new_in(crate::fixture_root::short_root()).unwrap();
        Self::with_root(root, true)
    }

    /// As [`Fixture::new`], in a workspace that is no Git checkout.
    fn new_outside_git() -> Self {
        crate::scenarios::require_isolated_mutable_fixture(
            "decision_raise::Fixture::new_outside_git",
        );
        let root = TempDir::new_in(crate::fixture_root::short_root()).unwrap();
        Self::with_root(root, false)
    }

    /// The workspace under `root`: a Git checkout of its one commit when `git`.
    fn with_root(root: TempDir, git: bool) -> Self {
        orbit_common::test_env::harden_dir_chain(root.path(), "global/state");
        let global = root.path().join("global");
        let repo = root.path().join("repo");
        let workspace = repo.join(".orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("config.toml"), CONFIG).unwrap();
        std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn price() {}\n").unwrap();
        if git {
            for args in [
                &["init", "-q", "-b", "main"][..],
                &["config", "user.email", "fixture@example.com"],
                &["config", "user.name", "Fixture"],
                &["config", "commit.gpgsign", "false"],
                &["add", "-A"],
                &["commit", "-q", "-m", "fixture"],
            ] {
                let status = git_test_support::command()
                    .args(args)
                    .current_dir(&repo)
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?}");
            }
        }
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        Self {
            _root: root,
            global,
            repo,
            runtime,
        }
    }

    fn operator(&self) -> Run {
        orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&self.global, &self.repo.join(".orbit")).unwrap(),
            ActorIdentity::human("human:operator"),
        )
    }

    fn task(&self, title: &str, crew: &str) -> String {
        self.task_with(title, crew, Vec::new())
    }

    fn task_with(&self, title: &str, crew: &str, relations: Vec<TaskRelation>) -> String {
        // Scenarios rewrite the whole global config before they add a task.
        orbit_core::composition::seed_identity(&self.global).unwrap();
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: title.into(),
                description: "Fixture work".into(),
                acceptance_criteria: vec!["Done".into()],
                complexity: TaskComplexity::Low,
                context_files: vec!["file:src/lib.rs".into()],
                crew: Some(crew.into()),
                status: Some(TaskStatus::Backlog),
                relations,
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    }

    /// An agent's `orbit.decision.raise` call.
    fn raise(&self, filer: &str, input: Value) -> Result<Value, OrbitError> {
        let mut input = input;
        input["model"] = json!(filer);
        orbit_core::adapter::tool_execution::run_tool(&self.runtime, "orbit.decision.raise", input)
    }
}

/// The workspace's council routine, enabled or not.
pub(crate) fn council_routine(enabled: bool) -> Value {
    json!({
        "schemaVersion": 1, "name": "act-council-fixture", "enabled": enabled,
        "target": "job:act_council_pipeline",
        "trigger": {"state": {
            "kind": "act_requested", "owner_machine": "fixture-machine", "branch": "main",
            "debounce_minutes": 1, "max_wait_minutes": 5, "max_items": 50,
            "batch_size": 1, "retries": 1, "deadline_minutes": 120,
        }},
    })
}

/// Write [`council_routine`], the council's one switch, in `fx`'s workspace.
#[cfg(unix)]
fn write_council_routine(fx: &Fixture, enabled: bool) {
    let routines = fx.repo.join(".orbit/routines");
    std::fs::create_dir_all(&routines).unwrap();
    std::fs::write(
        routines.join("act-council-fixture.yaml"),
        council_routine(enabled).to_string(),
    )
    .unwrap();
}

fn options() -> Value {
    json!([
        {"label": "Keep the price", "consequence": "No change to model_prices.yaml."},
        {"label": "Raise the price 10%", "consequence": "The unblocked task edits model_prices.yaml.", "recommended": true},
        {"label": "Drop the model", "consequence": "The unblocked task removes the entry."},
    ])
}

fn raise_input(task: &str, question: &str) -> Value {
    json!({"task_id": task, "question": question, "options": options(), "topic": "pricing/sign-off"})
}

#[cfg(target_os = "linux")]
fn managed_raise_keeps_shared_root_read_only() -> Outcome {
    use orbit_engine::Dispatch;

    use orbit_exec::{LinuxBwrapMountAuthority, LinuxBwrapSpawnRequest};
    use std::process::Stdio;

    const CHILD: &str = "ORBIT_DECISION_SANDBOX_ROOT";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = PathBuf::from(root);
        let workspace = root.join("repo/.orbit");
        let runtime =
            orbit_core::composition::from_roots(&root.join("global"), &workspace).unwrap();
        let denied = std::fs::write(workspace.join("unlisted-file"), b"denied")
            .expect_err("the shared Orbit root must remain read-only");
        assert!(matches!(
            denied.raw_os_error(),
            Some(libc::EROFS | libc::EACCES)
        ));
        let task = std::env::var("ORBIT_DECISION_SANDBOX_TASK").unwrap();
        let mut input = raise_input(&task, "Which price do we ship?");
        input["action"] = json!("raise");
        input["model"] = json!("claude");
        // No Orbit store is granted to the sandbox: a raise made here, not
        // through the run's broker, cannot create its request.
        let unwritable =
            orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.decision", input)
                .expect_err("a sandboxed raise must not write the task store directly");
        assert!(
            matches!(&unwritable, OrbitError::StorageAccessDenied { .. }),
            "{unwritable:?}"
        );
        let refused = orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.decision",
            json!({
                "action": "answer", "model": "claude", "id": "decision-fixture",
                "channel": "fixture", "answer": "1", "token": "fixture"
            }),
        )
        .expect_err("answer is not an action of the decision family");
        assert!(
            matches!(&refused, OrbitError::InvalidInput(message)
                if message.contains("unknown `orbit.decision` action `answer`")),
            "{refused:?}"
        );
        assert!(
            task::get_task_decision_requests(&runtime, &task)
                .unwrap()
                .is_empty(),
            "the refused raise must leave no request"
        );
        return Outcome::Passed;
    }
    // Bubblewrap replaces /tmp; keep the fixture and executable visible.
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let fx = Fixture::with_root(root, true);
    let task = fx.task("Sandboxed owner decision", "dk");
    let worktree = fx.repo.join(".orbit/state/worktrees/orbit-jrun-decision");
    std::fs::create_dir_all(&worktree).unwrap();
    fx.runtime
        .stored()
        .upsert_executor_def(&orbit_types::workflow::ExecutorDef {
            name: "codex".into(),
            executor_type: orbit_types::workflow::ExecutorType::DirectAgent,
            command: Some("codex".into()),
            args: Vec::new(),
            inspection_args: None,
            image_input: None,
            stdout_format: None,
            model_pair_override: None,
            model_flag: None,
            timeout_seconds: None,
            auth_probe: None,
            env: Default::default(),
            sandbox: Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
            allow_fallback: false,
            host_os: None,
            created_at: None,
            updated_at: None,
        })
        .unwrap();
    let resolved = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .resolve_executor_sandbox("codex", Some("implementer"), Some(&worktree))
        .unwrap()
        .expect("shipped Codex sandbox");
    assert!(resolved.managed_worktree);
    let binary = fx._root.path().join("decision-probe");
    std::fs::copy(std::env::current_exe().unwrap(), &binary).unwrap();
    orbit_exec::prepare_linux_bwrap_write_grants(&resolved.fs_profile, &worktree).unwrap();
    let authority = resolved
        .runtime_write_authority
        .iter()
        .map(|grant| LinuxBwrapMountAuthority {
            destination: grant.path.clone(),
            source: grant.handle.clone(),
        })
        .collect();
    let args = [
        "--exact".into(),
        "decision_raise::managed_scenarios".into(),
        "--nocapture".into(),
    ];
    let command = orbit_exec::LinuxBwrapCommand {
        program: binary.to_str().unwrap(),
        args: &args,
        cwd: Some(&worktree),
        managed_worktree: true,
    };
    let compile_env = orbit_common::Env::capture();
    let probe = orbit_exec::probe_bwrap();
    // Without Bubblewrap the plan is never launched, only its post-run guard is
    // used, so render it without requiring a root-owned `/`.
    let mut plan = if probe.available {
        orbit_exec::compile_linux_bwrap_argv_with_authority(
            &compile_env,
            &resolved.fs_profile,
            &command,
            authority,
            None,
        )
    } else {
        orbit_exec::compile_linux_bwrap_golden_argv(
            &compile_env,
            &resolved.fs_profile,
            &command,
            authority,
            None,
            None,
        )
    }
    .unwrap();
    let guard = plan.take_post_run_guard();
    let env = vec![
        (CHILD.into(), fx._root.path().display().to_string()),
        ("ORBIT_DECISION_SANDBOX_TASK".into(), task.clone()),
        (
            "ORBIT_RUNTIME_SCENARIO_ROW".into(),
            "managed_raise_keeps_shared_root_read_only".into(),
        ),
        ("HOME".into(), std::env::var("HOME").unwrap()),
    ];
    let child = if probe.available {
        orbit_exec::spawn_under_linux_bwrap(LinuxBwrapSpawnRequest {
            plan: &plan,
            env: &env,
            cwd: Some(&worktree),
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
        })
        .unwrap()
    } else {
        // Exercise the same resolved runtime write roots even on hosts that
        // cannot nest mount namespaces. This proves the write boundary, not
        // Bubblewrap mount enforcement (reported separately).
        orbit_exec::report_bwrap_deferral(
            "managed_raise_keeps_shared_root_read_only",
            &probe.detail,
        );
        let boundary = orbit_exec::LandlockBoundary {
            read: vec![PathBuf::from("/")],
            write: resolved
                .runtime_write_authority
                .iter()
                .map(|grant| grant.path.clone())
                .collect(),
            ..Default::default()
        };
        orbit_exec::spawn_under_linux_landlock_boundary(
            &orbit_common::Env::capture(),
            &orbit_exec::ExecRequest {
                program: binary.display().to_string(),
                args: args.to_vec(),
                current_dir: Some(worktree.display().to_string()),
                timeout_ms: Some(60_000),
                stdin_mode: orbit_exec::StdinMode::Null,
                environment_mode: orbit_exec::EnvironmentMode::ClearAndSet(env),
                debug: false,
            },
            &boundary,
            &[],
        )
        .expect("Landlock must enforce the resolved runtime write roots")
    };
    let outcome =
        orbit_exec::supervise_child(&orbit_common::Env::capture(), child, Some(60_000), None)
            .unwrap();
    assert!(!outcome.timed_out, "sandboxed raise timed out");
    assert_eq!(outcome.result.exit_code, Some(0), "{:?}", outcome.result);
    if let Some(guard) = guard {
        guard.verify(None).unwrap();
    }
    assert!(
        task::get_task_decision_requests(&fx.runtime, &task)
            .unwrap()
            .is_empty(),
        "a sandboxed raise that bypasses the run's broker must leave no request on the host"
    );
    assert!(!fx.repo.join(".orbit/unlisted-file").exists());
    Outcome::Passed
}

#[cfg(target_os = "linux")]
crate::scenario_table!(managed_scenarios, managed_raise_keeps_shared_root_read_only);

fn raised_decision_risk_and_category_are_stored_and_exposed() {
    let fx = Fixture::new();
    let task = fx.task("Risk decision", "dk");
    let mut input = raise_input(&task, "Choose a risk?");
    input["options"][0]["risk_tier"] = json!("routine");
    input["options"][1]["risk_tier"] = json!("reversible");
    input["options"][2]["risk_tier"] = json!("irreversible");
    let mut invalid = input.clone();
    invalid["options"][0]["risk_tier"] = json!("bogus");
    let refused = fx.raise("claude", invalid).unwrap_err();
    assert!(
        matches!(&refused, OrbitError::InvalidInput(message) if message.contains("risk tier") && message.contains("bogus")),
        "{refused:?}"
    );
    let raised = fx.raise("claude", input).unwrap();
    assert_eq!(raised["risk_tier"], "irreversible");
    assert_eq!(raised["answers"][0]["risk_tier"], "reversible");
    let category = format!(
        "{}/agent_request/pricing",
        fx.runtime.base().workspace_id().unwrap()
    );
    assert_eq!(raised["category"], category);
    let shown = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.show",
        json!({"id": raised["id"]}),
    )
    .unwrap();
    assert_eq!(shown["risk_tier"], "irreversible");
    assert_eq!(shown["category"], category);
    let list = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.list",
        json!({"task_id": task}),
    )
    .unwrap();
    assert_eq!(list["requests"][0]["category"], category);
    let other = fx.task("Undeclared risk", "dk");
    let mut untopiced = raise_input(&other, "Another risk?");
    untopiced.as_object_mut().unwrap().remove("topic");
    let omitted = fx.raise("claude", untopiced).unwrap();
    assert_eq!(
        omitted["category"],
        format!(
            "{}/agent_request/untopiced",
            fx.runtime.base().workspace_id().unwrap()
        )
    );
    assert_eq!(omitted["risk_tier"], "unknown");
    assert_eq!(omitted["answers"][0]["risk_tier"], "unknown");
}

fn equivalent_questions_are_deduplicated_only_within_their_task() {
    let fx = Fixture::new();
    let first = fx.task("First decision", "dk");
    let second = fx.task("Second decision", "dk");
    let dependent = |title: &str, decision: &str| {
        fx.task_with(
            title,
            "sol",
            vec![TaskRelation {
                relation_type: TaskRelationType::BlockedBy,
                target: decision.into(),
                regression: None,
            }],
        )
    };
    let first_dependent = dependent("First dependent", &first);
    let second_dependent = dependent("Second dependent", &second);
    let first_request = fx
        .raise("claude", raise_input(&first, "Approve the price?"))
        .unwrap();
    let retry = fx
        .raise("codex", raise_input(&first, "  APPROVE the price? "))
        .unwrap();
    assert_eq!(retry["deduplicated"], true);
    assert_eq!(retry["id"], first_request["id"]);
    let second_request = fx
        .raise("claude", raise_input(&second, "  APPROVE the price? "))
        .unwrap();
    assert_eq!(second_request["deduplicated"], false, "{second_request}");
    assert_ne!(second_request["id"], first_request["id"]);
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &first)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &second)
            .unwrap()
            .len(),
        1
    );

    task::answer_decision_request_as_human(
        &fx.operator(),
        first_request["id"].as_str().unwrap(),
        "1",
        None,
        "human:operator".into(),
        None,
    )
    .unwrap();
    assert_eq!(
        task::get_task(fx.runtime.stored(), &first).unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &second).unwrap().status,
        TaskStatus::Backlog
    );
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &second).unwrap()[0].state,
        DecisionRequestState::Open
    );
    for (dependent, decision, expected) in [
        (&first_dependent, &first, TaskStatus::Done),
        (&second_dependent, &second, TaskStatus::Backlog),
    ] {
        let task = task::get_task(fx.runtime.stored(), dependent).unwrap();
        assert_eq!(
            task::dependency_status_index(fx.runtime.stored(), [&task])
                .unwrap()
                .get(decision)
                .copied(),
            Some(expected)
        );
    }
}

fn an_agent_raises_a_decision_and_only_the_operator_answers_it() {
    let fx = Fixture::new();
    let decision = fx.task("Sign off the price", "dk");
    let dependent = fx.task_with(
        "Apply the price",
        "sol",
        vec![TaskRelation {
            relation_type: TaskRelationType::BlockedBy,
            target: decision.clone(),
            regression: None,
        }],
    );

    // Raise: the recommended option is first and marked.
    let raised = fx
        .raise("claude", raise_input(&decision, "Which price do we ship?"))
        .unwrap();
    assert_eq!(raised["deduplicated"], false, "{raised}");
    assert_eq!(raised["gate"], "agent_request");
    assert_eq!(raised["state"], "open");
    assert_eq!(raised["recommended"], "1");
    assert_eq!(raised["topic"], "pricing/sign-off");
    assert_eq!(raised["answers"].as_array().unwrap().len(), 3);
    assert_eq!(raised["answers"][0]["label"], "Raise the price 10%");
    let id = raised["id"].as_str().unwrap().to_string();

    // An agent that borrows the name of an Orbit pass still speaks for itself.
    let borrowed = fx.task("Drop the old records", "dk");
    let shown = task::raise_agent_decision_request(
        &fx.runtime,
        task::AgentDecisionRaise {
            task_id: borrowed,
            question: "Drop the records?".into(),
            options: serde_json::from_value(options()).unwrap(),
            topic: None,
            filer: "owner-landing".into(),
        },
    )
    .unwrap()
    .request;
    let shown = task::get_decision_request(&fx.runtime, &shown.id)
        .unwrap()
        .unwrap();
    assert_eq!(shown.filer.as_deref(), Some("owner-landing"));
    for undo in shown.marks.undo.values() {
        assert_eq!(undo.state, DecisionUndoState::NotStated, "{undo:?}");
    }
    assert_eq!(shown.marks.undo.len(), 3);

    // The same open question is deduplicated, with different spacing and case.
    let again = fx
        .raise(
            "codex",
            raise_input(&decision, "  which PRICE do we   ship? "),
        )
        .unwrap();
    assert_eq!(again["deduplicated"], true, "{again}");
    assert_eq!(again["id"], id.as_str());
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &decision)
            .unwrap()
            .len(),
        1
    );

    // A task holds one open request: a different question is refused.
    let second = fx
        .raise("claude", raise_input(&decision, "Another question?"))
        .expect_err("one open request per task");
    assert!(second.to_string().contains("already holds"), "{second}");

    // The topic is an exact filter.
    let by_topic = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.list",
        json!({"topic": "pricing/sign-off"}),
    )
    .unwrap();
    assert_eq!(by_topic["count"], 1, "{by_topic}");
    let other_topic = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.list",
        json!({"topic": "pricing"}),
    )
    .unwrap();
    assert_eq!(other_topic["count"], 0, "{other_topic}");

    // An agent cannot answer, as a tool or as a writer label.
    let tool = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.answer",
        json!({"id": id, "answer": "1"}),
    );
    assert!(
        matches!(&tool, Err(OrbitError::PolicyDenied(message)) if message.contains("operator")),
        "answer is refused to agents as an operator-only verb: {tool:?}"
    );
    let as_agent =
        task::answer_decision_request_as_human(&fx.runtime, &id, "1", None, "claude".into(), None)
            .expect_err("an agent label is refused");
    assert!(as_agent.to_string().contains("automation"), "{as_agent}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &decision)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );

    // The dependent waits while the decision is open.
    let blocker = |fx: &Fixture| {
        let task = task::get_task(fx.runtime.stored(), &dependent).unwrap();
        task::dependency_status_index(fx.runtime.stored(), [&task])
            .unwrap()
            .get(&decision)
            .copied()
    };
    assert_eq!(blocker(&fx), Some(TaskStatus::Backlog));

    // The operator answers: recorded, task done, dependent's blocker satisfied.
    let answered = task::answer_decision_request_as_human(
        &fx.operator(),
        &id,
        "2",
        Some("Ship it.".into()),
        "human:operator".into(),
        Some("cli".into()),
    )
    .unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    let resolution = answered.resolution.unwrap();
    assert_eq!(resolution.answer_id, "2");
    assert_eq!(resolution.answered_by, "human:operator");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &decision)
            .unwrap()
            .status,
        TaskStatus::Done
    );
    assert_eq!(blocker(&fx), Some(TaskStatus::Done));

    let history = task::get_task_history(fx.runtime.stored(), &decision).unwrap();
    let entry = history
        .iter()
        .find(|entry| entry.event == DECISION_ANSWERED_EVENT)
        .expect("the answer is in the task history");
    assert_eq!(entry.by, "human:operator");
    let comments = task::get_task_comments(fx.runtime.stored(), &decision).unwrap();
    let comment = comments
        .iter()
        .find(|comment| comment.message.starts_with("Decision answer:"))
        .expect("the chosen option is commented");
    assert!(
        comment.message.contains("Keep the price")
            && comment.message.contains("No change to model_prices.yaml."),
        "{}",
        comment.message
    );
    assert!(comment.message.contains("Ship it."), "{}", comment.message);

    // A closed request cannot be answered again.
    let again = task::answer_decision_request_as_human(
        &fx.operator(),
        &id,
        "1",
        None,
        "human:operator".into(),
        None,
    )
    .expect_err("already answered");
    assert!(again.to_string().contains("answered"), "{again}");
}

fn concurrent_raises_for_distinct_tasks_do_not_deadlock_on_bundle_locks() {
    use std::sync::{Arc, Barrier};

    let fx = Fixture::new();
    let first = fx.task("First concurrent decision", "dk");
    let second = fx.task("Second concurrent decision", "dk");
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for (task, question) in [
        (first.clone(), "First concurrent question?"),
        (second.clone(), "Second concurrent question?"),
    ] {
        let runtime = fx.runtime.clone();
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let mut input = raise_input(&task, question);
            input["model"] = json!("claude");
            orbit_core::test_support::with_decision_raise_checkpoint(
                move || {
                    barrier.wait();
                },
                || {
                    orbit_core::adapter::tool_execution::run_tool(
                        &runtime,
                        "orbit.decision.raise",
                        input,
                    )
                },
            )
        }));
    }
    let mut raised = Vec::new();
    for handle in handles {
        let result = handle.join().expect("raise thread panicked");
        let value = result.unwrap_or_else(|error| {
            panic!("concurrent raise must finish without a lock timeout: {error}")
        });
        assert_eq!(value["deduplicated"], false, "{value}");
        raised.push(value);
    }
    assert_ne!(raised[0]["id"], raised[1]["id"]);
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &first)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &second)
            .unwrap()
            .len(),
        1
    );
}

fn concurrent_same_question_raises_on_one_task_deduplicate() {
    use std::sync::{Arc, Barrier};

    let fx = Fixture::new();
    let task = fx.task("Shared concurrent decision", "dk");
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let runtime = fx.runtime.clone();
        let barrier = Arc::clone(&barrier);
        let task = task.clone();
        handles.push(std::thread::spawn(move || {
            let mut input = raise_input(&task, "Same concurrent question?");
            input["model"] = json!("claude");
            orbit_core::test_support::with_decision_raise_checkpoint(
                move || {
                    barrier.wait();
                },
                || {
                    orbit_core::adapter::tool_execution::run_tool(
                        &runtime,
                        "orbit.decision.raise",
                        input,
                    )
                },
            )
        }));
    }
    let mut raised = Vec::new();
    for handle in handles {
        raised.push(handle.join().expect("raise thread panicked").unwrap());
    }
    assert_eq!(raised[0]["id"], raised[1]["id"], "{raised:?}");
    assert_eq!(
        raised
            .iter()
            .filter(|value| value["deduplicated"] == true)
            .count(),
        1,
        "{raised:?}"
    );
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &task)
            .unwrap()
            .len(),
        1
    );
}

/// Regression (ORB-21414): the `options` schema once advertised a bare array,
/// so an agent sent strings that only the typed parser refused. Entries must
/// be objects, and the refusal says so.
fn string_options_are_refused_as_non_object_entries() {
    let fx = Fixture::new();
    let human = fx.task("Human work", "dk");
    let refused = fx
        .raise(
            "claude",
            json!({"task_id": human, "question": "Q?", "options": ["Keep it", "Drop it"]}),
        )
        .expect_err("string options are not the advertised object form");
    assert!(
        matches!(refused, OrbitError::InvalidInput(_)),
        "invalid_input: {refused:?}"
    );
    assert!(
        refused
            .to_string()
            .contains("`options` entries must be objects"),
        "{refused}"
    );
    assert!(
        task::get_task_decision_requests(&fx.runtime, &human)
            .unwrap()
            .is_empty(),
        "nothing was written"
    );
}

fn raising_is_refused_for_bad_input_agent_crews_and_past_the_caps() {
    let fx = Fixture::new();

    // Not a human-crew task.
    let agent_task = fx.task("Agent work", "sol");
    let refused = fx
        .raise("claude", raise_input(&agent_task, "Who decides?"))
        .expect_err("only a human-crew task holds a decision");
    assert!(refused.to_string().contains("human crew"), "{refused}");

    // Option shapes.
    let human = fx.task("Human work", "dk");
    let option = |label: &str, recommended: bool| json!({"label": label, "consequence": "Does it.", "recommended": recommended});
    for (options, expected) in [
        (json!([option("A", true)]), "two to four options"),
        (
            json!([
                option("A", true),
                option("B", false),
                option("C", false),
                option("D", false),
                option("E", false)
            ]),
            "two to four options",
        ),
        (
            json!([option("A", false), option("B", false)]),
            "exactly one option",
        ),
        (
            json!([option("A", true), option("B", true)]),
            "exactly one option",
        ),
        (
            json!([option("A\nmore", true), option("B", false)]),
            "one line",
        ),
    ] {
        let refused = fx
            .raise(
                "claude",
                json!({"task_id": human, "question": "Q?", "options": options}),
            )
            .expect_err("malformed options are refused");
        assert!(
            refused.to_string().contains(expected),
            "{expected}: {refused}"
        );
    }
    let bad_topic = fx
        .raise(
            "claude",
            json!({"task_id": human, "question": "Q?", "options": options(), "topic": "has space"}),
        )
        .expect_err("a topic is a token");
    assert!(bad_topic.to_string().contains("topic"), "{bad_topic}");
    assert!(
        task::get_task_decision_requests(&fx.runtime, &human)
            .unwrap()
            .is_empty(),
        "nothing was written"
    );

    // Per-filer cap: five open requests, the sixth is refused.
    let mut tasks = Vec::new();
    for index in 0..21 {
        tasks.push(fx.task(&format!("Decision {index}"), "dk"));
    }
    for (index, task) in tasks.iter().take(5).enumerate() {
        fx.raise("claude", raise_input(task, &format!("Question {index}?")))
            .unwrap();
    }
    let capped = fx
        .raise("claude", raise_input(&tasks[5], "Question 5?"))
        .expect_err("per-filer cap");
    assert!(capped.to_string().contains("`claude`"), "{capped}");
    assert!(
        task::get_task_decision_requests(&fx.runtime, &tasks[5])
            .unwrap()
            .is_empty(),
        "a refused raise writes nothing"
    );
    // A repeat of an open question still dedupes past the cap.
    let repeat = fx
        .raise("claude", raise_input(&tasks[0], "Question 0?"))
        .unwrap();
    assert_eq!(repeat["deduplicated"], true, "{repeat}");

    // Per-workspace cap: twenty open requests across filers, the next is refused.
    let mut next = 5;
    for filer in ["codex", "gemini", "grok"] {
        for _ in 0..5 {
            fx.raise(
                filer,
                raise_input(&tasks[next], &format!("Question {next}?")),
            )
            .unwrap();
            next += 1;
        }
    }
    assert_eq!(next, 20);
    let full = fx
        .raise("muse", raise_input(&tasks[20], "Question 20?"))
        .expect_err("per-workspace cap");
    assert!(full.to_string().contains("workspace"), "{full}");

    // Answering one frees a slot.
    let open = task::list_decision_requests(&fx.runtime, None, Some(&tasks[0]), false).unwrap();
    task::answer_decision_request_as_human(
        &fx.operator(),
        &open[0].id,
        "1",
        None,
        "human:operator".into(),
        None,
    )
    .unwrap();
    fx.raise("muse", raise_input(&tasks[20], "Question 20?"))
        .unwrap();
}

fn replica_answer_refuses_at_public_surface_without_reading_or_applying() {
    use orbit_common::DecisionRefusalCode;
    use orbit_common::governance::decision::DecisionVerb;
    use orbit_core::app::task::{self, Command, Input};
    use orbit_core::composition::core_for_command;
    use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
    use orbit_engine::RunLifecycle;
    use orbit_types::task::{
        DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest, PluginApply,
    };

    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let task_id = fx.task("Replica plugin decision", "dk");
    let request = DecisionRequest::new(
        task_id.clone(),
        DecisionGate::PluginRequest,
        vec![DecisionAnswer::plain("accept", "Accept", "Apply it")],
        DecisionBinding::PluginObject {
            plugin: "fixture".into(),
            subject: "item".into(),
            revision: "rev".into(),
            manifest_digest: "digest".into(),
        },
        "plugin:fixture".into(),
        chrono::Utc::now(),
    )
    .with_plugin_apply(PluginApply {
        plugin: "fixture".into(),
        subject: "item".into(),
        tool: "fixture.apply".into(),
        manifest_digest: "digest".into(),
        input: json!({}),
        revision: "rev".into(),
        requested_by: None,
    });
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("plugin:fixture")],
                ..Default::default()
            },
        )
        .unwrap();
    let before = task::get_task_history(fx.runtime.stored(), &task_id).unwrap();
    let replica = orbit_core::runtime::with_coordination_write_owner(
        fx.operator(),
        Some("owner-machine".into()),
    );
    assert!(
        task::list_decision_requests(&replica, None, None, false)
            .unwrap()
            .is_empty()
    );
    let fields = json!({"id": request.id, "answer": "accept"})
        .as_object()
        .unwrap()
        .clone();
    let error = match task::exec(
        &core_for_command(replica),
        Command::Decision(DecisionVerb::Answer, Input::new(fields)),
    ) {
        Ok(_) => panic!("replica must refuse the answer"),
        Err(error) => error,
    };
    assert!(
        matches!(
            error,
            OrbitError::DecisionRefused {
                code: DecisionRefusalCode::HostNotOwner,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &task_id).unwrap(),
        before
    );
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &task_id).unwrap()[0].state,
        DecisionRequestState::Open
    );
}

/// Answered plugin request whose apply still reads pending, written by
/// `writer_pid`, answered `answered_ago` ago with a one-second timeout.
fn seed_pending_apply(
    fx: &Fixture,
    writer_pid: u32,
    answered_ago: chrono::Duration,
    outcome: Option<orbit_types::task::DecisionApplyOutcome>,
) -> String {
    use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
    use orbit_engine::RunLifecycle;
    use orbit_types::task::{
        DECISION_APPLIED_EVENT, DecisionAnswer, DecisionApplied, DecisionApplyRecord,
        DecisionApplyState, DecisionBinding, DecisionGate, DecisionRequest, DecisionResolution,
        PluginApply, TaskHistoryEntry,
    };

    let task_id = fx.task("Pending plugin apply", "dk");
    let answered_at = chrono::Utc::now() - answered_ago;
    let request = DecisionRequest::new(
        task_id.clone(),
        DecisionGate::PluginRequest,
        vec![DecisionAnswer::plain("accept", "Accept", "Apply it")],
        DecisionBinding::PluginObject {
            plugin: "fixture".into(),
            subject: "item".into(),
            revision: "rev".into(),
            manifest_digest: "digest".into(),
        },
        "plugin:fixture".into(),
        answered_at - chrono::Duration::seconds(1),
    )
    .with_plugin_apply(PluginApply {
        plugin: "fixture".into(),
        subject: "item".into(),
        tool: "fixture.apply".into(),
        manifest_digest: "digest".into(),
        input: json!({}),
        revision: "rev".into(),
        requested_by: None,
    });
    let resolution = DecisionResolution {
        actor: None,
        request_id: request.id.clone(),
        answer_id: "accept".into(),
        answered_by: "human:operator".into(),
        provenance: None,
        consensus_source: None,
        note: None,
        answered_at,
        precedent: None,
        model: None,
        confirmation: None,
        apply: Some(DecisionApplyRecord {
            tool: "fixture.apply".into(),
            input_sha256: "0".repeat(64),
            revision: "rev".into(),
            state: DecisionApplyState::Pending,
            timeout_ms: Some(1_000),
            writer_pid: Some(writer_pid),
            code: None,
            summary: None,
            finished_at: None,
        }),
        act_apply: None,
        allowed: None,
    };
    let mut history = vec![
        request.history_entry("plugin:fixture"),
        TaskHistoryEntry::new(answered_at, "human:operator", DECISION_ANSWERED_EVENT)
            .with_note(serde_json::to_string(&resolution).ok())
            .with_operation_id(Some(request.id.clone())),
    ];
    if let Some(outcome) = outcome {
        history.push(
            TaskHistoryEntry::new(chrono::Utc::now(), "plugin:fixture", DECISION_APPLIED_EVENT)
                .with_note(
                    serde_json::to_string(&DecisionApplied {
                        request_id: request.id.clone(),
                        outcome,
                        code: None,
                        summary: None,
                        finished_at: chrono::Utc::now(),
                        acts: Vec::new(),
                    })
                    .ok(),
                ),
        );
    }
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task_id,
            TaskAutomationUpdate {
                append_history: history,
                ..Default::default()
            },
        )
        .unwrap();
    task_id
}

/// A PID that belonged to a process that has exited.
fn dead_pid() -> u32 {
    let mut child = git_test_support::command()
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    pid
}

fn apply_state(runtime: &Run, task_id: &str) -> orbit_types::task::DecisionApplyState {
    task::get_task_decision_requests(runtime, task_id).unwrap()[0]
        .apply()
        .unwrap()
        .state
}

fn pending_apply_reads_by_host_and_outcome() {
    use orbit_types::task::{DecisionApplyOutcome, DecisionApplyState};

    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    let writer = fx.operator();
    let other_host = || {
        orbit_core::runtime::with_coordination_write_owner(
            fx.operator(),
            Some("owner-machine".into()),
        )
    };
    let pid = dead_pid();
    let recent = chrono::Duration::seconds(1);

    // The writer's host sees its own dead writer as unknown, even though the
    // recorded deadline is still ahead.
    let dead_writer = seed_pending_apply(&fx, pid, recent, None);
    assert_eq!(
        apply_state(&writer, &dead_writer),
        DecisionApplyState::Unknown
    );
    // Another machine cannot probe that PID, so the apply stays pending
    // until the recorded deadline.
    assert_eq!(
        apply_state(&other_host(), &dead_writer),
        DecisionApplyState::Pending
    );

    // Past the deadline, both hosts read unknown.
    let expired = seed_pending_apply(&fx, pid, chrono::Duration::seconds(600), None);
    assert_eq!(apply_state(&writer, &expired), DecisionApplyState::Unknown);
    assert_eq!(
        apply_state(&other_host(), &expired),
        DecisionApplyState::Unknown
    );

    // A recorded outcome wins on both hosts.
    let applied = seed_pending_apply(&fx, pid, recent, Some(DecisionApplyOutcome::Applied));
    assert_eq!(apply_state(&writer, &applied), DecisionApplyState::Applied);
    assert_eq!(
        apply_state(&other_host(), &applied),
        DecisionApplyState::Applied
    );
}

crate::scenario_table!(
    mutable_scenarios,
    pending_apply_reads_by_host_and_outcome,
    replica_answer_refuses_at_public_surface_without_reading_or_applying,
    raised_decision_risk_and_category_are_stored_and_exposed,
    equivalent_questions_are_deduplicated_only_within_their_task,
    an_agent_raises_a_decision_and_only_the_operator_answers_it,
    concurrent_raises_for_distinct_tasks_do_not_deadlock_on_bundle_locks,
    concurrent_same_question_raises_on_one_task_deduplicate,
    string_options_are_refused_as_non_object_entries,
    raising_is_refused_for_bad_input_agent_crews_and_past_the_caps,
);
