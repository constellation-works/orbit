//! Pre-approved lines: a `free_form` act whose line matches a live standing
//! act settles in the call that raised it, as `act:allow`, and its run
//! executes the matched words with no shell. Any other line, directory,
//! caller or standing act waits for its approval and runs nothing.

use chrono::Utc;
use orbit_core::adapter::command::{
    ToolEntryPoint, execute_tool_command_dispatch_with_session_context,
};
use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_core::app::task::{
    StandingActChange, StandingActCommand, StandingActFields, StandingActList, TaskAddParams,
    TaskUpdateParams,
};
use orbit_core::test_support::{EngineHost, start_test_run_broker};
use orbit_engine::{PluginBrokerHandle as _, PluginBrokerRun, RunLifecycle as _};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_tools::plugin::BrokeredCaller;
use orbit_types::policy::ResolvedFsProfile;
use orbit_types::task::{
    ACT_ALLOW_ACTOR, ActAllowCitation, DECISION_ANSWERED_EVENT, DecisionActRow, DecisionActState,
    DecisionGate, DecisionRequest, DecisionRequestState, TASK_EVENTS_FILE_NAME, TaskArtifact,
    TaskStatus,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::ActivityToolDenyPolicy;
use orbit_types::workflow::activity_job::script_refusal;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::Fixture;
use super::script_act::{install_gated_worker, install_worker, only_row, settled, status};
use super::standing_act::{list_standing_acts, standing_act};

/// What a spawn should find in the stored citation.
#[derive(Clone, Copy)]
enum StoredOrigin {
    /// The flag this binary writes for a resident settlement.
    True,
    /// An explicit `false`, which this binary omits when it writes.
    False,
    /// The field absent, as a citation written before it existed.
    Missing,
}

/// The fixture checkout's `src` directory on its physical path: the
/// directory every entry here names.
fn src(fx: &Fixture) -> PathBuf {
    fx.repo.canonicalize().unwrap().join("src")
}

/// Make the host's standing acts exactly `entries`, in order, as the operator
/// would: each existing one is updated in place, then the rest are added or
/// removed.
fn allow(fx: &Fixture, entries: &[StandingActFields]) {
    let StandingActList { acts, .. } = list_standing_acts(fx);
    for (act, entry) in acts.iter().zip(entries) {
        let entry = entry.clone();
        standing_act(
            fx,
            StandingActCommand::Update {
                id: act.id,
                change: StandingActChange {
                    line: Some(entry.line),
                    cwd: Some(entry.cwd.into()),
                    branch: Some(entry.branch),
                    resident_only: Some(entry.resident_only),
                    require_approval: Some(entry.require_approval),
                    timeout_seconds: Some(entry.timeout_seconds),
                },
            },
        )
        .unwrap();
    }
    for entry in entries.iter().skip(acts.len()) {
        standing_act(fx, StandingActCommand::Add(entry.clone())).unwrap();
    }
    for act in acts.iter().skip(entries.len()) {
        standing_act(fx, StandingActCommand::Remove { id: act.id }).unwrap();
    }
}

/// A standing act for `line` in [`src`].
fn entry(fx: &Fixture, line: &str, resident_only: bool) -> StandingActFields {
    StandingActFields {
        enabled: true,
        line: line.to_string(),
        cwd: src(fx).display().to_string(),
        branch: None,
        resident_only,
        require_approval: false,
        timeout_seconds: None,
    }
}

/// Raise `command` in `cwd` on a new holder, as an agent over the tool
/// entry: no resident cycle makes the call.
fn raise_line(fx: &Fixture, title: &str, command: &str, cwd: &Path) -> (String, Value) {
    let holder = fx.task(title, "dk");
    let raised = fx
        .raise(
            "codex",
            json!({
                "task_id": holder,
                "question": format!("{title}?"),
                "options": [{
                    "label": title,
                    "consequence": "The line runs once.",
                    "acts": [{"kind": "free_form", "command": command, "cwd": cwd,
                        "reason": "Fixture work."}],
                }],
            }),
        )
        .unwrap();
    (holder, raised)
}

/// Raise `command` in `cwd` on a new holder as a brokered call from a resident
/// cycle whose mandate lives in this workspace, so the settlement records
/// `by_resident: true`. The broker is `start_test_run_broker`, the production
/// dispatch behind a Unix socket, as `notice_authority::managed_run` uses it.
fn raise_line_as_resident(fx: &Fixture, title: &str, command: &str, cwd: &Path) -> (String, Value) {
    let holder = fx.task(title, "dk");
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let mandate = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: format!("[orchestration]: {title} - sol"),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Run the pre-approved line",
        "exit_criteria": ["The line ran"],
        "workspaces": [workspace],
        "watch": {"tasks": [], "tags": []},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &fx.runtime,
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    execute_tool_command_dispatch_with_session_context(
        &fx.runtime,
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["dispatch"], "workspaces": [workspace]}),
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .unwrap();
    let cycle = EngineHost::new(&fx.runtime)
        .insert_job_run(
            "resident_cycle_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [mandate]})),
            None,
        )
        .unwrap()
        .run_id;
    resident::begin_resident_cycle(&fx.runtime, &cycle, Utc::now()).unwrap();
    let broker = start_test_run_broker(
        &fx.runtime,
        PluginBrokerRun {
            envelope: orbit_engine::test_support::managed_run_envelope(
                &cycle,
                Some(mandate.as_str()),
            ),
            run_id: cycle.clone(),
            job_run_id: Some(cycle.clone()),
            task_id: Some(mandate),
            activity_name: "resident_cycle".into(),
            agent_name: Some("codex".into()),
            model_name: None,
            workspace: None,
            // A resident cycle runs under a deny policy, not an allowlist.
            allowed_tools: Vec::new(),
            tool_deny_policy: Some(ActivityToolDenyPolicy {
                activity: "resident_cycle".into(),
                disallow_list: vec!["orbit.command.exec".into()],
            }),
            caller: BrokeredCaller {
                worktree: cwd.to_path_buf(),
                fs_profile: ResolvedFsProfile {
                    name: "broker-loosened".into(),
                    read: vec!["/**".into()],
                    modify: vec![format!("{}/**", cwd.display())],
                    skip_rustdoc_env_pages: false,
                },
                proc_allowed_programs: Vec::new(),
                proc_disallowed_programs: None,
            },
        },
    )
    .unwrap();
    let reply = broker_call(
        broker.socket_path(),
        json!({
            "schema_version": 1,
            "tool": "orbit.decision.raise",
            "input": {
                "task_id": holder,
                "question": format!("{title}?"),
                "options": [{
                    "label": title,
                    "consequence": "The line runs once.",
                    "acts": [{"kind": "free_form", "command": command, "cwd": cwd,
                        "reason": "Fixture work."}],
                }],
            },
            "cwd": cwd,
            "workspace": null,
            "entry_point": "cli",
            "dry_run": false,
        }),
    );
    assert_eq!(reply["ok"], true, "{title}: {reply}");
    (holder, reply["output"].clone())
}

/// Sends one framed request to a served run's broker and returns its reply.
fn broker_call(socket: &Path, request: Value) -> Value {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let mut stream = UnixStream::connect(socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .expect("read timeout");
    let body = request.to_string().into_bytes();
    stream
        .write_all(&u32::try_from(body.len()).expect("length").to_be_bytes())
        .expect("send length");
    stream.write_all(&body).expect("send body");
    let mut header = [0u8; 4];
    stream.read_exact(&mut header).expect("response length");
    let mut response = vec![0u8; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut response).expect("response body");
    serde_json::from_slice(&response).expect("response is JSON")
}

fn request(fx: &Fixture, holder: &str) -> DecisionRequest {
    task::get_task_decision_requests(&fx.runtime, holder)
        .unwrap()
        .remove(0)
}

/// The citation the holder's settlement stored, as a later read reloads it.
fn stored_citation(fx: &Fixture, holder: &str) -> ActAllowCitation {
    request(fx, holder)
        .resolution
        .expect("the settlement answered the request")
        .allowed
        .expect("the settlement recorded the entry")
}

fn events_log(fx: &Fixture, holder: &str) -> PathBuf {
    let root = fx.runtime.base().global_root();
    let registry = TaskRegistryStore::open(&task_registry_path(&root)).unwrap();
    registry
        .canonical_task_bundle_path(&fx.runtime.base().workspace_id().unwrap(), holder)
        .unwrap()
        .join(TASK_EVENTS_FILE_NAME)
}

/// Rewrite the settled citation's `by_resident` flag in the holder's event
/// log, then leave the worker to reload that record.
fn plant_stored_origin(fx: &Fixture, holder: &str, origin: StoredOrigin) {
    let path = events_log(fx, holder);
    let text = std::fs::read_to_string(&path).unwrap();
    let mut planted = false;
    let mut lines = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let mut row: Value = serde_json::from_str(line).unwrap();
        if row.get("type").and_then(Value::as_str) == Some(DECISION_ANSWERED_EVENT) {
            let note = row["note"]
                .as_str()
                .expect("the answer carries its resolution")
                .to_string();
            let mut resolution: Value = serde_json::from_str(&note).unwrap();
            let allowed = resolution
                .get_mut("allowed")
                .and_then(Value::as_object_mut)
                .expect("the answer recorded the entry");
            assert_eq!(
                allowed.get("by_resident"),
                Some(&json!(true)),
                "a resident settlement stores the flag"
            );
            match origin {
                StoredOrigin::True => {}
                StoredOrigin::False => {
                    allowed.insert("by_resident".to_string(), json!(false));
                }
                StoredOrigin::Missing => {
                    allowed.remove("by_resident");
                }
            }
            row["note"] = json!(serde_json::to_string(&resolution).unwrap());
            planted = true;
        }
        lines.push(serde_json::to_string(&row).unwrap());
    }
    assert!(planted, "no {DECISION_ANSWERED_EVENT} event in {text}");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
}

/// The refusal for a resident entry whose citation does not store origin.
fn assert_unverified_origin(name: &str, row: &DecisionActRow) {
    assert_eq!(row.state, DecisionActState::Failed, "{name}: {row:?}");
    assert_eq!(
        row.code.as_deref(),
        Some(script_refusal::ACT_UNAVAILABLE),
        "{name}: {row:?}"
    );
    let message = row.message.as_deref().unwrap_or("");
    assert!(
        message.contains("resident origin could not be verified"),
        "{name}: {row:?}"
    );
    assert!(
        message.contains("fresh settlement is required"),
        "{name}: {row:?}"
    );
}

/// The request waits for its approval: open, unanswered, nothing started.
fn assert_waits(fx: &Fixture, holder: &str, raised: &Value) {
    assert_eq!(raised["state"], "open", "{raised}");
    assert!(raised["resolution"].is_null(), "{raised}");
    let stored = request(fx, holder);
    assert_eq!(stored.state, DecisionRequestState::Open, "{stored:?}");
    assert!(stored.resolution.is_none(), "{stored:?}");
}

/// The one `script_execution` entry of `run_id`.
fn execution(
    fx: &Fixture,
    run_id: &str,
) -> orbit_types::workflow::activity_job::ScriptExecutionRecord {
    let view = fx.runtime.stored().collect_run_audit_view(run_id).unwrap();
    let [execution] = view.script_executions.as_slice() else {
        panic!("one script execution: {:?}", view.script_executions);
    };
    execution.record.clone()
}

fn attention(fx: &Fixture, kind: &str) -> Value {
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        &fx.runtime,
        "orbit.attention",
        json!({"kind": kind}),
        None,
        None,
        orbit_core::adapter::command::ToolEntryPoint::Mcp,
        session,
    )
    .map(|outcome| outcome.value)
    .unwrap_or_else(|error| panic!("attention call failed: {error}"))
}

fn a_matching_line_settles_at_its_raise_and_runs_its_words_once_with_no_shell() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    allow(
        &fx,
        &[
            entry(&fx, "mkdir ran-*", false),
            entry(&fx, "echo **", false),
        ],
    );

    let (holder, raised) = raise_line(&fx, "Make the directory", "mkdir ran-one", &cwd);
    assert_eq!(raised["state"], "answered", "{raised}");
    let resolution = &raised["resolution"];
    assert_eq!(resolution["answered_by"], ACT_ALLOW_ACTOR, "{raised}");
    assert_eq!(resolution["provenance"], "standing act 1", "{raised}");
    assert_eq!(
        resolution["allowed"],
        json!({
            "entry": "standing act 1",
            "pattern": "mkdir ran-*",
            "line": "mkdir ran-one",
            "words": ["mkdir", "ran-one"],
            "timeout_seconds": 120,
        }),
        "{raised}"
    );
    let run_id = resolution["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .expect("the settlement started the act's run")
        .to_string();
    let after = settled(&fx, &holder, &run_id);
    let row = only_row(&after);
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert!(cwd.join("ran-one").is_dir());
    assert_eq!(status(&fx, &holder), TaskStatus::Done);

    // The run is the act's run, with no shell: the words are the argv.
    let record = execution(&fx, &run_id);
    assert_eq!(record.argv, ["mkdir", "ran-one"], "{record:?}");
    assert!(record.interpreter_paths.is_empty(), "{record:?}");
    assert_eq!(record.grantor.as_deref(), Some(ACT_ALLOW_ACTOR));
    assert_eq!(record.cwd.as_deref(), Some(cwd.as_path()));
    assert!(record.head.is_some(), "{record:?}");

    // A quoted `&&` reaches the program as an argument and starts nothing.
    let pwned = cwd.join("pwned");
    let quoted = format!("echo \"x && mkdir {}\"", pwned.display());
    let (holder, raised) = raise_line(&fx, "Echo the words", &quoted, &cwd);
    assert_eq!(raised["state"], "answered", "{raised}");
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert!(!pwned.exists(), "no shell read the quoted words");
    let record = execution(&fx, &run_id);
    assert_eq!(
        record.argv,
        [
            "echo".to_string(),
            format!("x && mkdir {}", pwned.display())
        ]
    );

    // Both list with the other settled decisions, as answered by `act:allow`.
    let listed: Vec<DecisionRequest> =
        task::list_decision_requests(&fx.runtime, Some(DecisionGate::ActRequest), None, true)
            .unwrap();
    let settled_by_allow = listed
        .iter()
        .filter(|request| {
            request.state == DecisionRequestState::Answered
                && request
                    .resolution
                    .as_ref()
                    .is_some_and(|resolution| resolution.answered_by == ACT_ALLOW_ACTOR)
        })
        .count();
    assert_eq!(settled_by_allow, 2, "{listed:?}");
}

fn a_line_that_does_not_match_waits_and_runs_nothing() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    allow(&fx, &[entry(&fx, "mkdir *", false)]);

    // `&&` appended: not plain, so it never matches.
    let (holder, raised) = raise_line(&fx, "Chain", "mkdir one && mkdir two", &cwd);
    assert_waits(&fx, &holder, &raised);
    // An option in place of the wildcard word.
    let (holder, raised) = raise_line(&fx, "Option", "mkdir -p", &cwd);
    assert_waits(&fx, &holder, &raised);
    // The same line in another directory.
    let (holder, raised) = raise_line(
        &fx,
        "Elsewhere",
        "mkdir three",
        &fx.repo.canonicalize().unwrap(),
    );
    assert_waits(&fx, &holder, &raised);
    // A line naming an Orbit variable, even one an entry spells out.
    allow(&fx, &[entry(&fx, "env ORBIT_OPERATOR=1 mkdir four", false)]);
    let (holder, raised) = raise_line(&fx, "Override", "env ORBIT_OPERATOR=1 mkdir four", &cwd);
    assert_waits(&fx, &holder, &raised);

    for name in ["one", "two", "-p", "three", "four"] {
        assert!(!cwd.join(name).exists(), "{name} ran");
    }
    assert!(!fx.repo.join("three").exists());
}

/// Shell-quoted or backslash-escaped spellings of an `ORBIT_*` word parse to
/// the same words, so the guard rejects them even when an entry spells the
/// plain line out.
fn quoted_or_escaped_orbit_words_wait_and_run_nothing() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    allow(&fx, &[entry(&fx, "env ORBIT_OPERATOR=1 mkdir four", false)]);

    for (title, command) in [
        ("Backslash", r"env ORB\IT_OPERATOR=1 mkdir four"),
        ("Single quotes", "env 'ORB''IT_OPERATOR=1' mkdir four"),
        ("Double quotes", r#"env "ORB""IT_OPERATOR=1" mkdir four"#),
    ] {
        let (holder, raised) = raise_line(&fx, title, command, &cwd);
        assert_waits(&fx, &holder, &raised);
    }

    assert!(!cwd.join("four").exists(), "four ran");
}

/// A `**` entry that would otherwise accept the parsed words still settles
/// nothing when the line names an `ORBIT_*` variable, however quoted.
fn star_entry_with_orbit_words_waits_and_runs_nothing() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    allow(&fx, &[entry(&fx, "env ** mkdir four", false)]);

    for (title, command) in [
        ("Star override", "env ORBIT_OPERATOR=1 mkdir four"),
        ("Star backslash", r"env ORB\IT_OPERATOR=1 mkdir four"),
        ("Star single quotes", "env 'ORB''IT_OPERATOR=1' mkdir four"),
        (
            "Star double quotes",
            r#"env "ORB""IT_OPERATOR=1" mkdir four"#,
        ),
    ] {
        let (holder, raised) = raise_line(&fx, title, command, &cwd);
        assert_waits(&fx, &holder, &raised);
    }

    assert!(!cwd.join("four").exists(), "four ran");
}

fn only_the_caller_and_approval_the_entry_names_settle() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);

    // `resident_only`: an agent's raise outside a resident cycle waits.
    allow(&fx, &[entry(&fx, "mkdir *", true)]);
    let (holder, raised) = raise_line(&fx, "Resident only", "mkdir by-resident", &cwd);
    assert_waits(&fx, &holder, &raised);

    // `require_approval`: each use waits for an approval of its own.
    allow(
        &fx,
        &[StandingActFields {
            require_approval: true,
            ..entry(&fx, "mkdir *", false)
        }],
    );
    let (holder, raised) = raise_line(&fx, "Needs approval", "mkdir needs-approval", &cwd);
    assert_waits(&fx, &holder, &raised);

    // `branch`: the checkout must be on it and clean.
    allow(
        &fx,
        &[StandingActFields {
            branch: Some("release".into()),
            ..entry(&fx, "mkdir *", false)
        }],
    );
    let (holder, raised) = raise_line(&fx, "Other branch", "mkdir on-release", &cwd);
    assert_waits(&fx, &holder, &raised);
    allow(
        &fx,
        &[StandingActFields {
            branch: Some("main".into()),
            ..entry(&fx, "mkdir *", false)
        }],
    );
    std::fs::write(cwd.join("dirty.txt"), "uncommitted\n").unwrap();
    let (holder, raised) = raise_line(&fx, "Dirty", "mkdir on-dirty", &cwd);
    assert_waits(&fx, &holder, &raised);
    std::fs::remove_file(cwd.join("dirty.txt")).unwrap();
    let (holder, raised) = raise_line(&fx, "Clean", "mkdir on-main", &cwd);
    assert_eq!(raised["state"], "answered", "{raised}");
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");

    for name in ["by-resident", "needs-approval", "on-release", "on-dirty"] {
        assert!(!cwd.join(name).exists(), "{name} ran");
    }
    assert!(cwd.join("on-main").is_dir());
}

fn a_checkout_naming_another_repositorys_git_dir_waits() {
    let fx = Fixture::new();
    install_worker(&fx);
    // An empty repository outside the registered one, on `main` and clean.
    let outside = fx.global.parent().unwrap().join("outside-repo");
    let init = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(&outside)
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let cwd = src(&fx).join("elsewhere");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(
        cwd.join(".git"),
        format!("gitdir: {}\n", outside.join(".git").display()),
    )
    .unwrap();
    allow(
        &fx,
        &[StandingActFields {
            cwd: cwd.display().to_string(),
            branch: Some("main".into()),
            ..entry(&fx, "mkdir *", false)
        }],
    );

    let (holder, raised) = raise_line(&fx, "Elsewhere", "mkdir from-elsewhere", &cwd);

    assert_waits(&fx, &holder, &raised);
    assert!(!cwd.join("from-elsewhere").exists(), "the line ran");
}

/// Run `git args` in the fixture's checkout, or in `dir`.
fn fixture_git(dir: &Path, args: &[&str]) {
    let status = crate::git_test_support::command()
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// An entry on `main` for `mkdir *`, any caller.
fn on_main(fx: &Fixture) -> StandingActFields {
    StandingActFields {
        branch: Some("main".into()),
        ..entry(fx, "mkdir *", false)
    }
}

/// Commit `data.dat` under a `filter=mark` attribute with no driver yet, so
/// committing runs nothing; return the marker a configured driver would
/// write.
fn commit_filtered_file(fx: &Fixture) -> PathBuf {
    std::fs::write(fx.repo.join(".gitattributes"), "*.dat filter=mark\n").unwrap();
    std::fs::write(fx.repo.join("src/data.dat"), "one\n").unwrap();
    fixture_git(&fx.repo, &["add", "-A"]);
    fixture_git(&fx.repo, &["commit", "-q", "-m", "filtered"]);
    fx.global.parent().unwrap().join("filter-ran")
}

/// Configure `filter=mark`'s clean driver to write `marker`, then change
/// `data.dat` at the same size, so Git would have to read it through the
/// driver to compare it.
fn configure_marking_filter(fx: &Fixture, marker: &Path) {
    let driver = format!("sh -c 'touch {}; cat'", marker.display());
    fixture_git(&fx.repo, &["config", "filter.mark.clean", &driver]);
    std::fs::write(fx.repo.join("src/data.dat"), "two\n").unwrap();
}

/// A dirty submodule is a change `git status --ignore-submodules=dirty`
/// would not report; a checkout with any submodule waits.
fn a_checkout_with_a_dirty_submodule_waits() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    let origin = fx.global.parent().unwrap().join("sub-origin");
    std::fs::create_dir_all(&origin).unwrap();
    std::fs::write(origin.join("README"), "sub\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.email", "fixture@example.com"],
        &["config", "user.name", "Fixture"],
        &["config", "commit.gpgsign", "false"],
        &["add", "-A"],
        &["commit", "-q", "-m", "sub"],
    ] {
        fixture_git(&origin, args);
    }
    let origin = origin.display().to_string();
    fixture_git(
        &fx.repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &origin,
            "vendor/sub",
        ],
    );
    fixture_git(&fx.repo, &["commit", "-q", "-m", "submodule"]);
    std::fs::write(fx.repo.join("vendor/sub/dirty.txt"), "uncommitted\n").unwrap();
    allow(&fx, &[on_main(&fx)]);

    let (holder, raised) = raise_line(&fx, "Dirty submodule", "mkdir with-submodule", &cwd);

    assert_waits(&fx, &holder, &raised);
    assert!(!cwd.join("with-submodule").exists(), "the line ran");
}

/// A file Git is told not to look at (assume-unchanged) cannot show whether
/// the checkout is clean, so the line waits; without the flag and the change,
/// the same line settles.
fn an_assume_unchanged_file_waits_until_the_flag_is_cleared() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    std::fs::write(fx.repo.join("src/kept.txt"), "one\n").unwrap();
    fixture_git(&fx.repo, &["add", "-A"]);
    fixture_git(&fx.repo, &["commit", "-q", "-m", "kept"]);
    fixture_git(
        &fx.repo,
        &["update-index", "--assume-unchanged", "src/kept.txt"],
    );
    std::fs::write(fx.repo.join("src/kept.txt"), "changed\n").unwrap();
    allow(&fx, &[on_main(&fx)]);

    let (holder, raised) = raise_line(&fx, "Assume unchanged", "mkdir with-flag", &cwd);
    assert_waits(&fx, &holder, &raised);
    assert!(!cwd.join("with-flag").exists(), "the line ran");

    fixture_git(
        &fx.repo,
        &["update-index", "--no-assume-unchanged", "src/kept.txt"],
    );
    fixture_git(&fx.repo, &["checkout", "--", "src/kept.txt"]);
    let (holder, raised) = raise_line(&fx, "Flag cleared", "mkdir without-flag", &cwd);
    assert_eq!(raised["state"], "answered", "{raised}");
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert!(cwd.join("without-flag").is_dir());
}

/// The raise reads the checkout in process: a configured clean filter on a
/// changed file is never run, and the line waits.
fn an_external_filter_is_never_run_at_the_raise() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    let marker = commit_filtered_file(&fx);
    configure_marking_filter(&fx, &marker);
    allow(&fx, &[on_main(&fx)]);

    let (holder, raised) = raise_line(&fx, "Filtered", "mkdir filtered", &cwd);

    assert_waits(&fx, &holder, &raised);
    assert!(!marker.exists(), "the clean filter ran at the raise");
    assert!(!cwd.join("filtered").exists(), "the line ran");
}

/// A file as new as the index cannot be judged from its recorded time, so
/// with an external filter the line waits. Reading the state must not write
/// the index, whose newer time would then make the file look settled.
fn an_externally_filtered_file_as_new_as_the_index_waits() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    commit_filtered_file(&fx);
    fixture_git(&fx.repo, &["config", "filter.mark.clean", "cat"]);
    let index = fx.repo.join(".git/index");
    std::fs::File::options()
        .write(true)
        .open(&index)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    let before = std::fs::read(&index).unwrap();
    allow(&fx, &[on_main(&fx)]);

    let (holder, raised) = raise_line(&fx, "New as the index", "mkdir unsettled", &cwd);

    assert_waits(&fx, &holder, &raised);
    assert!(
        std::fs::read(&index).unwrap() == before,
        "the check wrote the index"
    );
    assert!(!cwd.join("unsettled").exists(), "the line ran");
}

/// The step's re-check reads the checkout the same way: a filter configured
/// after the raise settled is never run, and the step runs nothing.
fn an_external_filter_is_never_run_at_the_recheck() {
    let fx = Fixture::new();
    let gate = fx.global.join("act-worker-gate");
    let made = std::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo {}", gate.display());
    install_gated_worker(&fx, &gate);
    let cwd = src(&fx);
    let marker = commit_filtered_file(&fx);
    allow(&fx, &[on_main(&fx)]);
    let (holder, raised) = raise_line(&fx, "Rechecked", "mkdir rechecked", &cwd);
    assert_eq!(raised["state"], "answered", "{raised}");
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    configure_marking_filter(&fx, &marker);
    drop(std::fs::OpenOptions::new().write(true).open(&gate).unwrap());
    let row = only_row(&settled(&fx, &holder, &run_id));

    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert!(!marker.exists(), "the clean filter ran at the re-check");
    assert!(!cwd.join("rechecked").exists(), "the line ran");
}

fn a_failed_run_of_a_settled_line_is_an_attention_item() {
    let fx = Fixture::new();
    install_worker(&fx);
    let cwd = src(&fx);
    allow(&fx, &[entry(&fx, "false", false)]);

    let (holder, raised) = raise_line(&fx, "Fail", "false", &cwd);
    assert_eq!(raised["state"], "answered", "{raised}");
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert_ne!(status(&fx, &holder), TaskStatus::Done);

    let response = attention(&fx, "act_failed");
    let items = response["items"].as_array().unwrap();
    let [item] = items.as_slice() else {
        panic!("one act_failed item: {response}");
    };
    let request_id = raised["id"].as_str().unwrap();
    assert_eq!(item["kind"], "act_failed", "{item}");
    assert_eq!(item["refs"]["decision_id"], request_id, "{item}");
    assert_eq!(item["detail"]["entry"], "standing act 1", "{item}");
    assert_eq!(item["detail"]["words"], json!(["false"]), "{item}");
    assert_eq!(item["detail"]["state"], "failed", "{item}");
    assert_eq!(item["detail"]["run_id"], run_id.as_str(), "{item}");
    assert_eq!(item["severity"], "high", "{item}");
    assert!(
        item["next"]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("decision show {request_id}")),
        "{item}"
    );
    let also = item["next"]["also"].as_array().unwrap();
    assert_eq!(also.len(), 1, "{item}");
    assert_eq!(also[0]["tool"], "orbit.task.show", "{item}");
    assert_eq!(also[0]["input"]["id"], holder.as_str(), "{item}");
    // An open act request is not a failure, and a settled one is not open.
    let open = attention(&fx, "act_open");
    assert!(open["items"].as_array().unwrap().is_empty(), "{open}");
}

/// Raise `command` against `before`, hold the run's worker at its gate, edit
/// the host's list to `after`, then release the worker: the step must refuse
/// with `script_act_unavailable` and run nothing.
fn assert_edit_between_raise_and_spawn_refuses(
    fx: &Fixture,
    gate: &Path,
    name: &str,
    before: &[StandingActFields],
    after: &[StandingActFields],
) -> DecisionActRow {
    let cwd = src(fx);
    allow(fx, before);
    let (holder, raised) = raise_line(fx, name, &format!("mkdir {name}"), &cwd);
    assert_eq!(raised["state"], "answered", "{name}: {raised}");
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .expect("the settlement started the act's run")
        .to_string();
    allow(fx, after);
    // Opening the FIFO waits for the worker to read it; closing releases it.
    drop(std::fs::OpenOptions::new().write(true).open(gate).unwrap());
    let row = only_row(&settled(fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Failed, "{name}: {row:?}");
    assert_eq!(
        row.code.as_deref(),
        Some(script_refusal::ACT_UNAVAILABLE),
        "{name}: {row:?}"
    );
    assert!(!cwd.join(name).exists(), "{name} ran");
    row
}

/// Raise `command` against `before`, hold the run's worker at its gate, edit
/// the host's list to `after`, then release the worker: the step must still
/// run the settled words, applying the act's row.
fn assert_edit_between_raise_and_spawn_still_runs(
    fx: &Fixture,
    gate: &Path,
    name: &str,
    before: &[StandingActFields],
    after: &[StandingActFields],
) -> (String, Value) {
    let cwd = src(fx);
    allow(fx, before);
    let (holder, raised) = raise_line(fx, name, &format!("mkdir {name}"), &cwd);
    assert_eq!(raised["state"], "answered", "{name}: {raised}");
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .expect("the settlement started the act's run")
        .to_string();
    allow(fx, after);
    // Opening the FIFO waits for the worker to read it; closing releases it.
    drop(std::fs::OpenOptions::new().write(true).open(gate).unwrap());
    let row = only_row(&settled(fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Applied, "{name}: {row:?}");
    assert!(cwd.join(name).is_dir(), "{name} ran");
    (holder, raised)
}

fn an_entry_edited_between_the_raise_and_the_spawn_runs_nothing() {
    let fx = Fixture::new();
    let gate = fx.global.join("act-worker-gate");
    let made = std::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo {}", gate.display());
    install_gated_worker(&fx, &gate);

    // Removed.
    assert_edit_between_raise_and_spawn_refuses(
        &fx,
        &gate,
        "removed",
        &[entry(&fx, "mkdir *", false)],
        &[],
    );
    // Changed in place to a pattern that still matches the words.
    assert_edit_between_raise_and_spawn_refuses(
        &fx,
        &gate,
        "replaced",
        &[entry(&fx, "mkdir replaced", false)],
        &[entry(&fx, "mkdir *", false)],
    );
    // Tightened to residents only. The citation this binary wrote
    // omits `by_resident`, and the live entry is not proof of origin.
    let tightened = assert_edit_between_raise_and_spawn_refuses(
        &fx,
        &gate,
        "tightened",
        &[entry(&fx, "mkdir *", false)],
        &[entry(&fx, "mkdir *", true)],
    );
    assert_unverified_origin("tightened", &tightened);
    // Tightened while a later resident-only act is removed.
    let shifted = assert_edit_between_raise_and_spawn_refuses(
        &fx,
        &gate,
        "shifted",
        &[entry(&fx, "mkdir *", false), entry(&fx, "mkdir *", true)],
        &[entry(&fx, "mkdir *", true)],
    );
    assert_unverified_origin("shifted", &shifted);
    // A lowered limit, from the act's own to the entry's, and one entry's to another's.
    assert_edit_between_raise_and_spawn_refuses(
        &fx,
        &gate,
        "limited",
        &[entry(&fx, "mkdir *", false)],
        &[StandingActFields {
            timeout_seconds: Some(5),
            ..entry(&fx, "mkdir *", false)
        }],
    );
    assert_edit_between_raise_and_spawn_refuses(
        &fx,
        &gate,
        "lowered",
        &[StandingActFields {
            timeout_seconds: Some(60),
            ..entry(&fx, "mkdir *", false)
        }],
        &[StandingActFields {
            timeout_seconds: Some(30),
            ..entry(&fx, "mkdir *", false)
        }],
    );
}

/// A loosened entry still releases the settled words: clearing
/// `timeout_seconds` keeps the settled limit, and letting others than a
/// resident use it still runs the settled line.
fn a_loosened_entry_between_the_raise_and_the_spawn_still_runs() {
    let fx = Fixture::new();
    let gate = fx.global.join("act-worker-gate");
    let made = std::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo {}", gate.display());
    install_gated_worker(&fx, &gate);

    // A cleared `timeout_seconds` keeps the settled limit: the settlement
    // records the entry's 60 seconds, and the emptied entry still releases
    // the line.
    let limited = StandingActFields {
        timeout_seconds: Some(60),
        ..entry(&fx, "mkdir *", false)
    };
    let plain = entry(&fx, "mkdir *", false);
    let (_, raised) =
        assert_edit_between_raise_and_spawn_still_runs(&fx, &gate, "cleared", &[limited], &[plain]);
    assert_eq!(
        raised["resolution"]["allowed"]["timeout_seconds"], 60,
        "the settlement recorded the entry's limit, which the cleared entry keeps: {raised}"
    );
    let cwd = src(&fx);

    // Dropping `resident_only` still runs the settled words. The
    // line is raised by a resident cycle's brokered call, so the settlement
    // records `by_resident: true` against the resident-only act. Loosening it
    // while the worker is held leaves the spawn's check with
    // nothing to refuse: the act must still apply and run.
    let any = entry(&fx, "mkdir *", false);
    let resident = entry(&fx, "mkdir *", true);
    allow(&fx, std::slice::from_ref(&resident));
    let (holder, raised) = raise_line_as_resident(&fx, "loosened", "mkdir loosened", &cwd);
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(
        raised["resolution"]["allowed"]["by_resident"], true,
        "the resident cycle's raise settled against the resident-only act: {raised}"
    );
    let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
        .as_str()
        .expect("the settlement started the act's run")
        .to_string();
    allow(&fx, &[any]);
    // Opening the FIFO waits for the worker to read it; closing releases it.
    drop(std::fs::OpenOptions::new().write(true).open(&gate).unwrap());
    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert!(cwd.join("loosened").is_dir(), "loosened ran");
}

/// `by_resident` persists only when true. Missing and explicit false both
/// read false and serialize without the field, so a reader cannot tell a
/// legacy citation from one a non-resident raised.
fn a_citation_stores_resident_origin_only_as_true() {
    let base = json!({
        "entry": "standing act 1",
        "pattern": "mkdir *",
        "line": "mkdir one",
        "words": ["mkdir", "one"],
        "timeout_seconds": 120,
    });
    let load = |mut value: Value, flag: Option<bool>| {
        if let Some(flag) = flag {
            value["by_resident"] = json!(flag);
        }
        serde_json::from_value::<ActAllowCitation>(value).unwrap()
    };
    let persisted = |citation: &ActAllowCitation| serde_json::to_value(citation).unwrap();

    let missing = load(base.clone(), None);
    assert!(!missing.by_resident);
    let missing_again = persisted(&missing);
    assert!(missing_again.get("by_resident").is_none());

    let explicit = load(base.clone(), Some(false));
    assert!(!explicit.by_resident);
    assert_eq!(persisted(&explicit), missing_again);

    let resident = load(base, Some(true));
    assert!(resident.by_resident);
    let stored = persisted(&resident);
    assert_eq!(stored["by_resident"], true);
    let reloaded: ActAllowCitation = serde_json::from_value(stored).unwrap();
    assert!(reloaded.by_resident);
}

/// An unchanged resident-only act runs only when the reloaded citation
/// stores `by_resident` true. A missing legacy field and an explicit false
/// both refuse, and the live entry is not used to fill the gap.
fn stored_resident_origin_decides_whether_an_unchanged_entry_runs() {
    let fx = Fixture::new();
    let gate = fx.global.join("act-worker-gate");
    let made = std::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .unwrap();
    assert!(made.success(), "mkfifo {}", gate.display());
    install_gated_worker(&fx, &gate);
    let cwd = src(&fx);
    let resident = entry(&fx, "mkdir *", true);
    allow(&fx, std::slice::from_ref(&resident));

    let release = |name: &str, origin: StoredOrigin, runs: bool| {
        let (holder, raised) = raise_line_as_resident(&fx, name, &format!("mkdir {name}"), &cwd);
        assert_eq!(raised["state"], "answered", "{name}: {raised}");
        assert_eq!(
            raised["resolution"]["allowed"]["by_resident"], true,
            "{name}: {raised}"
        );
        let run_id = raised["resolution"]["act_apply"]["rows"][0]["run_id"]
            .as_str()
            .expect("the settlement started the act's run")
            .to_string();
        plant_stored_origin(&fx, &holder, origin);
        if matches!(origin, StoredOrigin::False) {
            let raw = std::fs::read_to_string(events_log(&fx, &holder)).unwrap();
            assert!(
                raw.contains("\\\"by_resident\\\":false"),
                "the spawn reloads an explicit false, not a missing field: {raw}"
            );
        }
        let citation = stored_citation(&fx, &holder);
        let again = serde_json::to_value(&citation).unwrap();
        if runs {
            assert!(citation.by_resident, "{name}");
            assert_eq!(again["by_resident"], true, "{name}: {again}");
        } else {
            assert!(!citation.by_resident, "{name}");
            assert!(again.get("by_resident").is_none(), "{name}: {again}");
        }
        // Opening the FIFO waits for the worker to read it; closing releases it.
        drop(std::fs::OpenOptions::new().write(true).open(&gate).unwrap());
        let row = only_row(&settled(&fx, &holder, &run_id));
        let made = cwd.join(name);
        if runs {
            assert_eq!(row.state, DecisionActState::Applied, "{name}: {row:?}");
            assert!(made.is_dir(), "{name} ran");
        } else {
            assert_unverified_origin(name, &row);
            assert!(!made.exists(), "{name} ran");
        }
    };

    release("kept", StoredOrigin::True, true);
    release("legacy", StoredOrigin::Missing, false);
    release("explicit", StoredOrigin::False, false);
}

crate::scenario_table!(
    mutable_scenarios,
    a_matching_line_settles_at_its_raise_and_runs_its_words_once_with_no_shell,
    a_line_that_does_not_match_waits_and_runs_nothing,
    quoted_or_escaped_orbit_words_wait_and_run_nothing,
    star_entry_with_orbit_words_waits_and_runs_nothing,
    only_the_caller_and_approval_the_entry_names_settle,
    a_checkout_naming_another_repositorys_git_dir_waits,
    a_checkout_with_a_dirty_submodule_waits,
    an_assume_unchanged_file_waits_until_the_flag_is_cleared,
    an_external_filter_is_never_run_at_the_raise,
    an_externally_filtered_file_as_new_as_the_index_waits,
    an_external_filter_is_never_run_at_the_recheck,
    a_failed_run_of_a_settled_line_is_an_attention_item,
    an_entry_edited_between_the_raise_and_the_spawn_runs_nothing,
    a_loosened_entry_between_the_raise_and_the_spawn_still_runs,
    a_citation_stores_resident_origin_only_as_true,
    stored_resident_origin_decides_whether_an_unchanged_entry_runs,
);
