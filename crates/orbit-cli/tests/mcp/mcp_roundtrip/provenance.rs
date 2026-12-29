use serde_json::{Value, json};

use super::{McpClient, McpWorkspace, SpawnPiped, id_of};

#[test]
fn operator_federation_records_agent_session_on_new_records() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::provenance::operator_federation_records_agent_session_on_new_records",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let config = workspace.work.join(".orbit/config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap_or_default();
    text.push_str("\n[crews.provenance-human]\nkind = \"human\"\n");
    std::fs::write(config, text).expect("configure a human crew for the decision fixture");

    let child = workspace
        .cmd()
        .args(["mcp", "serve", "--mode", "federated", "--operator"])
        .env("USER", "provenance-owner")
        .spawn_piped();
    let mut initialize = McpClient::initialize_params("claude-desktop", None);
    initialize["_meta"] = json!({"orbit": {
        "formation_room": "planning",
        "seat": "release-owner",
        "provider": "anthropic",
        "model": "claude-sonnet-5-5"
    }});
    let (mut client, _) = McpClient::initialized(child, initialize);
    let workspaces = client.call_tool_ok("orbit_workspace_list", json!({}));
    let selector = workspaces["workspaces"][0]["selector"]
        .as_str()
        .expect("workspace selector");

    let id = id_of(&client.add_task_with(
        "Decide which schedule to publish",
        json!({"workspace": selector, "crew": "provenance-human"}),
    ));
    client.call_tool_ok(
        "orbit_task_update",
        json!({
            "workspace": selector, "id": id, "comment": "The two schedules are ready."
        }),
    );
    let shown = client.call_tool_ok("orbit_task_show", json!({"workspace": selector, "id": id}));
    let actor = &shown["actor"];
    assert_eq!(shown["created_by"], "claude");
    assert_eq!(shown["comments"][0]["by"], "claude");
    assert_eq!(&shown["comments"][0]["actor"], actor);
    assert_eq!(actor["actor_kind"], "agent_session");
    assert_eq!(actor["formation_room"], "planning");
    assert_eq!(actor["seat"], "release-owner");
    assert_eq!(actor["provider"], "anthropic");
    assert_eq!(actor["model"], "claude-sonnet-5-5");
    assert!(
        actor["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );

    let friction = client.call_tool_ok("orbit_friction", json!({
        "workspace": selector, "action": "add", "body": "The schedule comparison was unavailable.",
        "during_task": id
    }));
    let stored: Value = serde_json::from_slice(
        &workspace
            .run_ok(&[
                "friction",
                "show",
                friction["id"].as_str().expect("friction ID"),
                "--json",
            ])
            .stdout,
    )
    .expect("persisted friction");
    assert_eq!(&stored["actor"], actor);

    let decision = client.call_tool_ok(
        "orbit_decision",
        json!({
            "workspace": selector,
            "action": "raise",
            "task_id": id,
            "question": "Which schedule should we publish?",
            "options": [
                {"label": "Morning", "consequence": "Publish before opening.", "recommended": true},
                {"label": "Evening", "consequence": "Publish after closing."}
            ]
        }),
    );
    let stored = client.call_tool_ok(
        "orbit_decision",
        json!({
            "workspace": selector, "action": "show", "id": decision["id"]
        }),
    );
    assert_eq!(stored["filer"], "claude");
    assert_eq!(&stored["actor"], actor);
    assert_eq!(
        stored.get("resolution").unwrap_or(&Value::Null),
        &Value::Null
    );

    let scratch = workspace.work.join(".orbit/tmp");
    std::fs::create_dir_all(&scratch).expect("artifact scratch");
    std::fs::write(scratch.join("schedules.txt"), "Morning\nEvening\n").expect("artifact bytes");
    workspace.run_ok(&[
        "task",
        "artifact",
        "put",
        &id,
        ".orbit/tmp/schedules.txt",
        "--path",
        "schedules.txt",
        "--model",
        "gpt-6.2-sol",
    ]);
    let shown = client.call_tool_ok("orbit_task_show", json!({"workspace": selector, "id": id}));
    let artifact_actor = &shown["artifacts"][0]["actor"];
    assert_eq!(artifact_actor["actor_kind"], "agent_session");
    assert_eq!(artifact_actor["provider"], "openai");
    assert_eq!(artifact_actor["model"], "gpt-6.2-sol");
}

#[test]
fn native_session_records_provider_session_and_model_without_room_or_seat() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::provenance::native_session_records_provider_session_and_model_without_room_or_seat",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let session_id = "native-conversation-17";

    let mut client = workspace.serve_with_args_and_env(
        &[],
        &[
            ("CLAUDE_CODE_SESSION_ID", session_id),
            ("ORBIT_AGENT_MODEL", "claude-sonnet-5-5"),
            ("ORBIT_SESSION_ID", "launch-correlation-18"),
        ],
    );
    let filed = client.add_task_with("Publish the schedule", json!({}));
    let shown = client.show_task(&id_of(&filed));
    let actor = &shown["actor"];
    assert_eq!(actor["actor_kind"], "agent_session");
    assert_eq!(actor["session_id"], session_id);
    assert_eq!(actor["provider"], "anthropic");
    assert_eq!(actor["model"], "claude-sonnet-5-5");
    assert!(actor.get("formation_room").is_none());
    assert!(actor.get("seat").is_none());

    let file_via_cli = |title| {
        let output = workspace
            .cmd()
            .env("CLAUDE_CODE_SESSION_ID", session_id)
            .env("ORBIT_AGENT_MODEL", "claude-sonnet-5-5")
            .args([
                "tool",
                "run",
                "orbit.task.add",
                "--input",
                &json!({
                    "title": title,
                    "description": "Verify attribution on a native command.",
                    "complexity": "low",
                })
                .to_string(),
            ])
            .output()
            .expect("start native CLI");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        id_of(&serde_json::from_slice(&output.stdout).expect("CLI task"))
    };
    let cli_id = file_via_cli("Review the release notes");
    assert_eq!(&client.show_task(&cli_id)["actor"], actor);

    let next = client.add_task_with("Publish the release notes", json!({}));
    assert_eq!(&client.show_task(&id_of(&next))["actor"], actor);

    let cli_id = file_via_cli("Archive the release notes");
    let shown = client.show_task(&cli_id);
    assert_eq!(shown["actor"]["session_id"], session_id);
    assert_eq!(shown["actor"]["provider"], "anthropic");
    assert_eq!(shown["actor"]["model"], "claude-sonnet-5-5");
    assert!(shown["actor"].get("formation_room").is_none());
    assert!(shown["actor"].get("seat").is_none());
}

#[test]
fn a_session_id_that_a_secret_variable_repeats_stays_distinguishable() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::provenance::a_session_id_that_a_secret_variable_repeats_stays_distinguishable",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let recorded = |id: &str, secret: Option<&str>| {
        let mut env = vec![("CLAUDE_CODE_SESSION_ID", id)];
        env.extend(secret.map(|value| ("EXAMPLE_ACCESS_TOKEN", value)));
        let mut client = workspace.serve_with_args_and_env(&[], &env);
        let filed = client.add_task_with("Publish the schedule", json!({}));
        let task = client.show_task(&id_of(&filed));
        let text = task["actor"]["session_id"]
            .as_str()
            .expect("a recorded session")
            .to_owned();
        assert!(secret.is_none_or(|secret| !task.to_string().contains(secret)));
        text
    };
    let first = "0a7a2f0e-3c56-4a0e-9d43-6f1f6f0b7c11";
    let second = "5d2f9c84-70be-4f0a-8a55-1be2c9d6e022";
    let first_digest = recorded(first, Some(first));
    assert!(
        first_digest.starts_with("session-digest-"),
        "{first_digest}"
    );
    assert_eq!(recorded(first, Some(first)), first_digest);
    assert_ne!(recorded(second, Some(second)), first_digest);
    assert_eq!(recorded(first, None), first);
    assert_eq!(
        recorded("not-a-uuid-token-17", Some("not-a-uuid-token-17")),
        "[REDACTED_ENV]"
    );

    // A digest copied from a record does not pass for the session it names.
    let copied = recorded(&first_digest, None);
    assert_ne!(copied, first_digest);

    // One audit filter finds the session in both forms.
    let rows = super::audit_rows(
        &workspace,
        &["--tool", "orbit.task.add", "--origin-session", first],
    );
    let mut forms: Vec<&str> = rows
        .as_array()
        .expect("audit rows")
        .iter()
        .map(|row| row["origin_session_id"].as_str().expect("a session"))
        .collect();
    forms.sort_unstable();
    assert_eq!(forms, [first, &first_digest, &first_digest]);
}

#[test]
fn managed_record_provenance_keeps_the_source_task_and_run_starter() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::provenance::managed_record_provenance_keeps_the_source_task_and_run_starter",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let source_task = super::author_task(&workspace, "Inspect the publication");
    let job = workspace
        .home
        .join(".orbit/resources/jobs/provenance-fixture.yaml");
    std::fs::write(
        &job,
        "schemaVersion: 2
kind: Job
metadata:
  name: provenance-fixture
spec:
  state: enabled
  steps: []
",
    )
    .expect("write provenance fixture job");
    let started = super::orbit_ok(
        workspace
            .cmd()
            .env("USER", "provenance-owner")
            .env("ORBIT_OPERATOR", "1")
            .args(["run", "job", "provenance-fixture", "--wait", "--json"]),
    );
    let started: Value = serde_json::from_slice(&started.stdout).expect("submitted run");
    let run = started["run_id"].as_str().expect("run ID");
    let shown: Value =
        serde_json::from_slice(&workspace.run_ok(&["run", "show", run, "--json"]).stdout)
            .expect("run detail");
    assert_eq!(shown["run"]["trigger"]["actor"]["actor_kind"], "human");
    assert_eq!(
        shown["run"]["trigger"]["actor"]["label"],
        "human:provenance-owner"
    );

    // Use a live run for the managed write. The completed run above proves
    // admission attribution and is no longer allowed to create tasks.
    let runtime = orbit_core::composition::from_roots(
        &workspace.home.join(".orbit"),
        &workspace.work.join(".orbit"),
    )
    .expect("fixture runtime");
    let jobs = runtime.stored().stores().jobs();
    let now = chrono::Utc::now();
    let managed = jobs
        .insert_job_run(
            "provenance-fixture",
            1,
            now,
            Some(json!({"task_id": source_task})),
            None,
        )
        .expect("admit managed fixture run");
    let run = managed.run_id.as_str();
    jobs.mark_job_run_running(run, now, std::process::id())
        .expect("mark managed fixture run as live");

    let mut client = workspace.serve_with_args_and_env(
        &[],
        &[
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", run),
            ("ORBIT_TASK_ID", &source_task),
            ("ORBIT_AGENT_CREW", "sol@high"),
            ("ORBIT_AGENT_NAME", "codex"),
            ("ORBIT_AGENT_MODEL", "gpt-6.2-sol"),
        ],
    );
    let filed = client.add_task_with("Follow up on the publication", json!({}));
    let actor = &client.show_task(&id_of(&filed))["actor"];
    assert_eq!(actor["actor_kind"], "job_run");
    assert_eq!(actor["job_run_id"], run);
    assert_eq!(actor["task_id"], source_task);
    assert_eq!(actor["crew"], "sol@high");
    assert_eq!(actor["provider"], "openai");
    assert_eq!(actor["model"], "gpt-6.2-sol");
}

#[test]
fn record_write_refuses_an_unregistered_checkout_and_names_its_owner() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::provenance::record_write_refuses_an_unregistered_checkout_and_names_its_owner",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let origin = "https://example.invalid/delivery/orbit.git";
    let path = workspace.home.join(".orbit/workspaces.json");
    let mut registry: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read fixture registry"))
            .expect("fixture registry");
    registry["workspaces"][0]["git_remote"] = json!(origin);
    std::fs::write(
        &path,
        serde_json::to_vec(&registry).expect("serialize fixture registry"),
    )
    .expect("write fixture registry");
    let checkout = workspace.home.join("unregistered-checkout");
    std::fs::create_dir(&checkout).expect("create unrelated checkout");
    crate::git_repo::run(&checkout, &["init", "--quiet"]);
    crate::git_repo::run(&checkout, &["remote", "add", "origin", origin]);

    let output = workspace
        .cmd()
        .current_dir(&checkout)
        .args([
            "tool",
            "run",
            "orbit.friction",
            "--input",
            r#"{"action":"add","body":"Do not write to an unregistered checkout."}"#,
        ])
        .output()
        .expect("run friction filing");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(stderr.contains("unregistered"), "{stderr}");
    assert!(stderr.contains("mcp-roundtrip"), "{stderr}");
}

#[test]
fn orchestrator_flag_never_supplies_an_independent_seats_identity() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::provenance::orchestrator_flag_never_supplies_an_independent_seats_identity",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    let chats = [
        ("chat-advisor-1", "0-advisor-1", "gpt-6.2-astra"),
        ("chat-advisor-2", "0-advisor-2", "gpt-6.2-vega"),
    ];
    let mut actors = Vec::new();
    for (origin_session_id, seat, model) in chats {
        let child =
            McpWorkspace::orbit_command(&workspace.scratch("server-scratch"), &workspace.home)
                .args([
                    "mcp",
                    "serve",
                    "--remote-caller-machine-id",
                    "hm_caller",
                    "--orchestrator",
                    "sol",
                ])
                .env(super::SSH_ENV.0, super::SSH_ENV.1)
                .spawn_piped();
        let mut initialize = McpClient::initialize_params("codex", Some("ws_mcp-roundtrip"));
        initialize["_meta"]["orbit"] = json!({
            "workspace": "ws_mcp-roundtrip",
            "origin_session_id": origin_session_id,
            "seat": seat,
            "provider": "openai",
            "model": model,
        });
        let (mut client, _) = McpClient::initialized(child, initialize);
        let filed = client.add_task_with("Advise on the release", json!({"crew": "astra"}));
        actors.push(client.show_task(&id_of(&filed))["actor"].clone());
    }

    for (actor, (origin_session_id, seat, model)) in actors.iter().zip(chats) {
        assert_eq!(actor["actor_kind"], "agent_session", "{actor}");
        assert_eq!(actor["session_id"], origin_session_id, "{actor}");
        assert_eq!(actor["seat"], seat, "{actor}");
        assert_eq!(actor["model"], model, "{actor}");
        assert_eq!(actor["provider"], "openai", "{actor}");
        assert!(
            actor.get("crew").is_none(),
            "--orchestrator must not become the caller crew: {actor}"
        );
    }
    assert_ne!(actors[0]["session_id"], actors[1]["session_id"]);
    assert_ne!(actors[0]["seat"], actors[1]["seat"]);
    assert_ne!(actors[0]["model"], actors[1]["model"]);
}

#[test]
fn absent_seat_proof_leaves_crew_and_model_unset_despite_orchestrator_and_task_crew() {
    if crate::isolated_test::run_in_child(
        "mcp_roundtrip::provenance::absent_seat_proof_leaves_crew_and_model_unset_despite_orchestrator_and_task_crew",
    ) {
        return;
    }
    let workspace = McpWorkspace::init();
    for extra_args in [&[][..], &["--orchestrator", "sol"][..]] {
        let child =
            McpWorkspace::orbit_command(&workspace.scratch("server-scratch"), &workspace.home)
                .args(["mcp", "serve", "--remote-caller-machine-id", "hm_caller"])
                .args(extra_args)
                .env(super::SSH_ENV.0, super::SSH_ENV.1)
                .spawn_piped();
        let mut initialize =
            McpClient::initialize_params("unrecognized-chat-client", Some("ws_mcp-roundtrip"));
        initialize["_meta"]["orbit"]["origin_session_id"] = json!("mcp-session-shared");
        let (mut client, _) = McpClient::initialized(child, initialize);
        let filed = client.add_task_with("Advise without proof", json!({"crew": "astra"}));
        let shown = client.show_task(&id_of(&filed));
        let actor = &shown["actor"];
        assert_eq!(shown["resolved_crew"], "astra", "{shown}");
        assert_eq!(actor["actor_kind"], "unknown", "{extra_args:?}: {actor}");
        assert_eq!(actor["label"], "unknown", "{extra_args:?}: {actor}");
        assert!(actor.get("crew").is_none(), "{extra_args:?}: {actor}");
        assert!(actor.get("model").is_none(), "{extra_args:?}: {actor}");
        assert!(actor.get("provider").is_none(), "{extra_args:?}: {actor}");
    }
}
