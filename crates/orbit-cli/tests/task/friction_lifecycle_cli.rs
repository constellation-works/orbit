#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use isolated_cli_fixture::Fixture;
use serde_json::json;
use std::path::PathBuf;

use crate::{git_repo, isolated_cli_fixture};

fn friction_update_empty_title_restores_derivation_like_the_tool() {
    let fixture = Fixture::new();
    let created = fixture.json(&[
        "friction",
        "add",
        "--body",
        "Derived friction title\n\nDetails.",
        "--title",
        "Explicit title",
        "--model",
        "codex",
        "--json",
    ]);
    let id = created["id"].as_str().unwrap();
    let input = json!({"action": "update", "id": id, "title": "", "model": "codex"}).to_string();
    let tool_cleared = fixture.json(&["tool", "run", "orbit.friction", "--input", &input]);
    assert_eq!(tool_cleared["title"], "Derived friction title");

    for value in ["", " \t "] {
        fixture.json(&[
            "friction",
            "update",
            id,
            "--title",
            "Replacement title",
            "--json",
        ]);
        let cleared = fixture.json(&["friction", "update", id, "--title", value, "--json"]);
        assert_eq!(cleared["title"], tool_cleared["title"]);
        assert_eq!(
            fixture.json(&["friction", "show", id, "--json"])["title"],
            tool_cleared["title"]
        );
    }
}

fn friction_update_empty_rehome_to_clears_alone_and_with_other_edits() {
    let fixture = Fixture::new();
    let created = fixture.json(&[
        "friction",
        "add",
        "--body",
        "Disposition fixture",
        "--model",
        "codex",
        "--json",
    ]);
    let id = created["id"].as_str().unwrap();
    for (value, other_flags, status) in [
        ("", vec![], "open"),
        ("", vec!["--status", "triaged"], "triaged"),
        (" \t ", vec![], "triaged"),
    ] {
        let recorded = fixture.json(&[
            "friction",
            "update",
            id,
            "--rehome-to",
            "unregistered-owner",
            "--move",
            "false",
            "--json",
        ]);
        assert_eq!(recorded["rehome_to"], "unregistered-owner");
        let mut args = vec!["friction", "update", id, "--rehome-to", value, "--json"];
        args.extend(other_flags);
        let cleared = fixture.json(&args);
        assert!(cleared["rehome_to"].is_null());
        assert_eq!(cleared["status"], status);
        let stored = fixture.json(&["friction", "show", id, "--json"]);
        assert!(stored["rehome_to"].is_null());
        assert_eq!(stored["status"], status);
    }
}

fn friction_optional_blank_strings_without_clear_semantics_remain_omitted() {
    let fixture = Fixture::new();
    let created = fixture.json(&[
        "friction",
        "add",
        "--body",
        "Blank omission fixture",
        "--title",
        " \t ",
        "--during-task",
        " \t ",
        "--model",
        "codex",
        "--json",
    ]);
    let id = created["id"].as_str().unwrap();
    assert_eq!(created["title"], "Blank omission fixture");
    assert!(created["during_task"].is_null());
    fixture
        .command(&[
            "friction", "update", id, "--status", " \t ", "--body", " \t ", "--json",
        ])
        .assert()
        .failure();
    let updated = fixture.json(&[
        "friction", "update", id, "--status", "triaged", "--body", " \t ", "--json",
    ]);
    assert_eq!(updated["status"], "triaged");
    assert_eq!(updated["body"], created["body"]);
    assert_eq!(updated["title"], created["title"]);
    let listed = fixture.json(&[
        "friction", "list", "--status", " \t ", "--model", " \t ", "--month", " \t ", "--json",
    ]);
    assert!(listed.as_array().unwrap().iter().any(|row| row["id"] == id));
}

fn replica_closes_legacy_local_frictions_with_audit_without_owner_mutations() {
    let mut fixture = Fixture::new();
    fixture.root = PathBuf::new();
    fixture
        .command(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "legacy-friction-qa",
            "--task-prefix",
            "LF",
        ])
        .assert()
        .success();
    fixture
        .command(&["workspace", "init", "--name", "legacy-friction"])
        .assert()
        .success();
    let task = fixture.json(&[
        "task",
        "add",
        "--title",
        "Legacy friction task",
        "--complexity",
        "low",
        "--json",
    ]);
    let mut ids = Vec::new();
    for body in ["Legacy open report", "Legacy triaged report"] {
        let created = fixture.json(&[
            "friction",
            "add",
            "--body",
            body,
            "--model",
            "codex",
            "--during-task",
            task["id"].as_str().unwrap(),
            "--json",
        ]);
        ids.push(created["id"].as_str().unwrap().to_string());
    }
    fixture.json(&[
        "friction", "update", &ids[1], "--status", "triaged", "--json",
    ]);
    let before = fixture.json(&["friction", "list", "--status", "all", "--json"]);

    // Monthly IDs may collide with unrelated records on the owner. All writes
    // must stay in the replica's local partition, including a missing-local ID.
    let owner_repo = fixture._temp.path().join("owner-repo");
    git_repo::init(&owner_repo);
    fixture
        .command(&["workspace", "init", "--name", "friction-owner"])
        .current_dir(&owner_repo)
        .assert()
        .success();
    let owner = owner_repo.to_str().unwrap();
    let mut owner_only_id = String::new();
    for _ in 0..3 {
        let created = fixture.json(&[
            "--workspace",
            owner,
            "friction",
            "add",
            "--body",
            "Unrelated owner report",
            "--model",
            "codex",
            "--json",
        ]);
        owner_only_id = created["id"].as_str().unwrap().to_string();
    }
    let owner_before = fixture.json(&[
        "--workspace",
        owner,
        "friction",
        "list",
        "--status",
        "all",
        "--json",
    ]);
    assert!(
        owner_before
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == ids[0])
    );

    // Exercise the supported owner-to-replica registration change, preserving
    // the checkout and its host store instead of seeding replica rows directly.
    fixture
        .command(&["workspace", "remove", "legacy-friction"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    fixture
        .command(&[
            "workspace",
            "init",
            "--name",
            "legacy-friction",
            "--role",
            "replica",
            "--owner",
            "hm_fixture_remote",
        ])
        .assert()
        .success();
    assert_eq!(
        fixture.json(&["friction", "list", "--status", "all", "--json"]),
        before
    );

    for args in [
        vec![
            "friction",
            "add",
            "--body",
            "Refused new report",
            "--model",
            "codex",
            "--json",
        ],
        vec![
            "friction",
            "update",
            &ids[0],
            "--status",
            "triaged",
            "--body",
            "Refused edit",
            "--json",
        ],
        vec![
            "friction",
            "update",
            &ids[0],
            "--body",
            "Refused evidence-only edit",
            "--json",
        ],
        vec![
            "friction",
            "rehome",
            &ids[0],
            "--to-workspace",
            "friction-owner",
            "--json",
        ],
        vec![
            "task",
            "add",
            "--title",
            "Refused replica task",
            "--complexity",
            "low",
            "--json",
        ],
    ] {
        fixture
            .command(&args)
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .failure();
        assert_eq!(
            fixture.json(&["friction", "list", "--status", "all", "--json"]),
            before
        );
    }
    let refused_move = json!({
        "action": "update",
        "id": ids[0], "status": "resolved", "body": "Must remain unchanged",
        "rehome_to": "friction-owner", "model": "codex",
    })
    .to_string();
    fixture
        .command(&["tool", "run", "orbit.friction", "--input", &refused_move])
        .assert()
        .failure();
    fixture
        .command(&["friction", "resolve", &owner_only_id, "--json"])
        .assert()
        .failure();
    assert_eq!(
        fixture.json(&["friction", "list", "--status", "all", "--json"]),
        before
    );
    let prior_audit = fixture.json(&["audit", "list", "--json"]);
    let prior_audit_id = prior_audit
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["id"].as_i64())
        .max()
        .unwrap();

    let evidence = "Legacy open report\n\nDisposition: the covering fix was verified on this host.";
    let update = json!({
        "action": "update",
        "id": ids[0], "status": "resolved", "body": evidence, "model": "codex",
        "rehome_to": "hm_fixture_remote/ws_owner", "move": false,
    })
    .to_string();
    let resolved = fixture.json(&["tool", "run", "orbit.friction", "--input", &update]);
    assert_eq!(resolved["status"], "resolved");
    assert_eq!(resolved["body"], evidence);
    assert_eq!(resolved["rehome_to"], "hm_fixture_remote/ws_owner");
    assert_eq!(resolved["during_task"], task["id"]);
    let first_resolution = resolved["resolved_at"].as_str().unwrap();
    let resolved_again = fixture.json(&["friction", "resolve", &ids[0], "--json"]);
    assert_eq!(resolved_again["resolved_at"], first_resolution);
    let triaged_resolution = fixture.json(&["friction", "resolve", &ids[1], "--json"]);
    assert_eq!(triaged_resolution["status"], "resolved");
    assert!(triaged_resolution["resolved_at"].is_string());
    assert!(
        fixture
            .json(&["friction", "list", "--status", "open", "--json"])
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fixture.json(&["friction", "stats", "--json"])["resolved"],
        2
    );
    let after = fixture.json(&["friction", "list", "--status", "all", "--json"]);
    for status in ["open", "triaged"] {
        fixture
            .command(&["friction", "update", &ids[0], "--status", status, "--json"])
            .assert()
            .failure();
        assert_eq!(
            fixture.json(&["friction", "list", "--status", "all", "--json"]),
            after
        );
    }
    assert_eq!(
        fixture.json(&[
            "--workspace",
            owner,
            "friction",
            "list",
            "--status",
            "all",
            "--json"
        ]),
        owner_before
    );

    let audit = fixture.json(&["audit", "list", "--status", "success", "--json"]);
    let rows = audit.as_array().unwrap();
    assert!(
        rows.iter().any(|row| {
            row["tool_name"] == "orbit.friction.update"
                && row["id"].as_i64().unwrap() > prior_audit_id
        }),
        "the update tool must leave durable audit evidence: {audit}"
    );
    assert!(
        rows.iter().any(|row| {
            row["command"] == "friction"
                && row["subcommand"] == "resolve"
                && row["target_id"] == ids[1]
                && row["id"].as_i64().unwrap() > prior_audit_id
        }),
        "CLI resolution must leave durable audit evidence: {audit}"
    );
}

fn friction_cli_triage_stats_and_rehome_preserve_workspace_ownership() {
    let mut fixture = Fixture::new();
    // Cross-workspace fixtures use the shared HOME registry and distinct checkout data.
    fixture.root = PathBuf::new();
    fixture
        .command(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "friction-qa",
            "--task-prefix",
            "FQ",
        ])
        .assert()
        .success();
    fixture
        .command(&["workspace", "init", "--name", "friction-source"])
        .assert()
        .success();
    let tags = fixture.json(&["friction", "tags", "--json"]);
    let tag = tags.as_array().unwrap()[0].as_str().unwrap();
    let mut created = fixture.json(&[
        "friction",
        "add",
        "--body",
        "Original fixture body",
        "--title",
        "Fixture friction",
        "--model",
        "codex",
        "--tag",
        tag,
        "--json",
    ]);
    // Creation adds redaction diagnostics; persisted reads contain the record itself.
    created.as_object_mut().unwrap().remove("redactions");
    created
        .as_object_mut()
        .unwrap()
        .remove("redactions_applied");
    let id = created["id"].as_str().unwrap();
    assert_eq!(created["status"], "open");
    assert_eq!(fixture.json(&["friction", "show", id, "--json"]), created);
    let stats = fixture.json(&["friction", "stats", "--json"]);
    assert_eq!(stats["total"], 1);
    assert_eq!(stats["open"], 1);
    let listed = fixture.json(&[
        "friction", "list", "--status", "open", "--tag", tag, "--json",
    ]);
    assert!(listed.as_array().unwrap().iter().any(|row| row["id"] == id));
    fixture
        .command(&["friction", "update", id, "--json"])
        .assert()
        .failure();
    fixture
        .command(&[
            "friction",
            "update",
            id,
            "--tag",
            "unknown-isolated-taxonomy-tag",
            "--json",
        ])
        .assert()
        .failure();
    assert_eq!(fixture.json(&["friction", "show", id, "--json"]), created);
    let mut triaged = fixture.json(&[
        "friction",
        "update",
        id,
        "--status",
        "triaged",
        "--title",
        "Triaged fixture",
        "--body",
        "Updated fixture body",
        "--json",
    ]);
    triaged.as_object_mut().unwrap().remove("redactions");
    triaged
        .as_object_mut()
        .unwrap()
        .remove("redactions_applied");
    assert_eq!(triaged["status"], "triaged");
    assert_eq!(triaged["title"], "Triaged fixture");
    assert_eq!(fixture.json(&["friction", "stats", "--json"])["triaged"], 1);
    fixture
        .command(&[
            "friction",
            "rehome",
            id,
            "--to-workspace",
            "missing-fixture-workspace",
            "--json",
        ])
        .assert()
        .failure();
    assert_eq!(fixture.json(&["friction", "show", id, "--json"]), triaged);

    let target_repo = fixture._temp.path().join("target-repo");
    git_repo::init(&target_repo);
    fixture
        .command(&["workspace", "init", "--name", "friction-target"])
        .current_dir(&target_repo)
        .assert()
        .success();
    let target = target_repo.to_str().unwrap();
    assert_eq!(
        fixture.json(&["--workspace", target, "friction", "stats", "--json"])["total"],
        0
    );
    let moved = fixture.json(&[
        "friction",
        "rehome",
        id,
        "--to-workspace",
        "friction-target",
        "--json",
    ]);
    assert_eq!(moved["status"], "resolved");
    let target_id = moved["rehomed_as"]["id"].as_str().unwrap();
    let owner = fixture.json(&[
        "--workspace",
        target,
        "friction",
        "show",
        target_id,
        "--json",
    ]);
    assert_eq!(owner["title"], "Triaged fixture");
    assert_eq!(owner["status"], "triaged");
    assert_eq!(owner["tags"], triaged["tags"]);
    assert!(
        owner["body"]
            .as_str()
            .unwrap()
            .starts_with("Updated fixture body")
    );
    assert_eq!(
        fixture.json(&["friction", "stats", "--json"])["resolved"],
        1
    );
    assert_eq!(
        fixture.json(&["--workspace", target, "friction", "stats", "--json"])["triaged"],
        1
    );
    let resolved = fixture.json(&[
        "--workspace",
        target,
        "friction",
        "resolve",
        target_id,
        "--json",
    ]);
    assert_eq!(resolved["status"], "resolved");
    assert!(resolved["resolved_at"].is_string());
    assert!(
        fixture
            .json(&[
                "--workspace",
                target,
                "friction",
                "list",
                "--status",
                "open",
                "--json"
            ])
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fixture.json(&["--workspace", target, "friction", "stats", "--json"])["resolved"],
        1
    );
    assert_eq!(
        fixture.json(&["friction", "show", id, "--json"])["status"],
        "resolved"
    );
}

fn friction_rehome_carries_actor_provenance_and_keeps_pre_migration_absence() {
    let mut fixture = Fixture::new();
    // Cross-workspace fixtures use the shared HOME registry and distinct checkout data.
    fixture.root = PathBuf::new();
    fixture
        .command(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "friction-actor",
            "--task-prefix",
            "FA",
        ])
        .assert()
        .success();
    fixture
        .command(&["workspace", "init", "--name", "friction-actor-source"])
        .assert()
        .success();
    let target_repo = fixture._temp.path().join("actor-target-repo");
    git_repo::init(&target_repo);
    fixture
        .command(&["workspace", "init", "--name", "friction-actor-target"])
        .current_dir(&target_repo)
        .assert()
        .success();
    let target = target_repo.to_str().unwrap();

    // A friction filed by an agent session carries a structured actor.
    let session_id = "friction-actor-session";
    let filed = fixture
        .command(&[
            "friction",
            "add",
            "--body",
            "Session-filed body",
            "--title",
            "Session-filed friction",
            "--model",
            "claude-fable-5-2",
            "--json",
        ])
        .env("ORBIT_AGENT_MODEL", "claude-fable-5-2")
        .env("CLAUDE_CODE_SESSION_ID", session_id)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let filed: serde_json::Value = serde_json::from_slice(&filed).unwrap();
    let session_record_id = filed["id"].as_str().unwrap().to_owned();
    let session_record = fixture.json(&["friction", "show", &session_record_id, "--json"]);
    assert_eq!(
        session_record["actor"]["session_id"], session_id,
        "precondition: the session-filed record carries a structured actor: {session_record}"
    );

    // A pre-migration record has no actor_json, as rows written before the column existed do.
    let legacy = fixture.json(&[
        "friction",
        "add",
        "--body",
        "Pre-migration body",
        "--title",
        "Pre-migration friction",
        "--model",
        "codex",
        "--json",
    ]);
    let legacy_id = legacy["id"].as_str().unwrap().to_owned();
    {
        let store = rusqlite::Connection::open(fixture.home.join(".orbit").join("orbit.db"))
            .expect("open the host store");
        let cleared = store
            .execute(
                "UPDATE friction_records SET actor_json = NULL WHERE friction_id = ?1",
                [legacy_id.as_str()],
            )
            .expect("clear actor_json");
        assert_eq!(cleared, 1, "exactly one row is the pre-migration record");
    }
    assert!(
        fixture
            .json(&["friction", "show", &legacy_id, "--json"])
            .get("actor")
            .is_none()
    );

    let moved = fixture.json(&[
        "friction",
        "rehome",
        &session_record_id,
        "--to-workspace",
        "friction-actor-target",
        "--json",
    ]);
    let target_id = moved["rehomed_as"]["id"].as_str().unwrap();
    let owner = fixture.json(&[
        "--workspace",
        target,
        "friction",
        "show",
        target_id,
        "--json",
    ]);
    assert_eq!(
        owner["actor"], session_record["actor"],
        "rehome keeps the structured actor on the owning workspace's record: {owner}"
    );

    let moved = fixture.json(&[
        "friction",
        "rehome",
        &legacy_id,
        "--to-workspace",
        "friction-actor-target",
        "--json",
    ]);
    let legacy_target_id = moved["rehomed_as"]["id"].as_str().unwrap();
    let owner = fixture.json(&[
        "--workspace",
        target,
        "friction",
        "show",
        legacy_target_id,
        "--json",
    ]);
    assert!(
        owner.get("actor").is_none(),
        "a pre-migration record stays unattributed after rehome, not backfilled: {owner}"
    );
}

fn friction_title_is_redacted_on_add_and_update_before_persistence() {
    let fixture = Fixture::new();
    let add_token = format!("ghp_{}", "a".repeat(36));
    let add_title = format!("CI leaked GITHUB_TOKEN={add_token} in build");
    let safe_add_title = "CI leaked GITHUB_TOKEN=[REDACTED_SECRET] in build";

    // 1. CLI friction add with secret-bearing title
    let created = fixture.json(&[
        "friction",
        "add",
        "--title",
        &add_title,
        "--body",
        "Build failure log excerpt",
        "--model",
        "codex",
        "--json",
    ]);
    assert_eq!(created["title"], safe_add_title);
    assert_eq!(created["redactions_applied"], true);
    let redactions = created["redactions"].as_array().expect("redactions array");
    assert!(
        redactions.iter().any(|r| r["field_path"] == "title"),
        "expected title in redactions report: {redactions:?}"
    );

    let id = created["id"].as_str().expect("friction id");

    // Reading the persisted record via show
    let shown = fixture.json(&["friction", "show", id, "--json"]);
    assert_eq!(shown["title"], safe_add_title);
    assert!(!shown.to_string().contains(&add_token));

    // 2. CLI friction update with secret-bearing title
    let update_token = format!("ghp_{}", "b".repeat(36));
    let update_title = format!("Updated GITHUB_TOKEN={update_token} report");
    let safe_update_title = "Updated GITHUB_TOKEN=[REDACTED_SECRET] report";

    let updated = fixture.json(&["friction", "update", id, "--title", &update_title, "--json"]);
    assert_eq!(updated["title"], safe_update_title);
    assert_eq!(updated["redactions_applied"], true);
    let update_redactions = updated["redactions"].as_array().expect("redactions array");
    assert!(
        update_redactions.iter().any(|r| r["field_path"] == "title"),
        "expected title in redactions report: {update_redactions:?}"
    );

    let shown_after_update = fixture.json(&["friction", "show", id, "--json"]);
    assert_eq!(shown_after_update["title"], safe_update_title);
    assert!(!shown_after_update.to_string().contains(&update_token));

    // 3. Tool run orbit.friction action add with secret-bearing title
    let tool_add_token = format!("ghp_{}", "c".repeat(36));
    let tool_add_title = format!("Tool add GITHUB_TOKEN={tool_add_token}");
    let safe_tool_add_title = "Tool add GITHUB_TOKEN=[REDACTED_SECRET]";
    let tool_add_input = json!({
        "action": "add",
        "title": tool_add_title,
        "body": "Reported via tool host",
        "model": "codex",
    })
    .to_string();

    let tool_created = fixture.json(&["tool", "run", "orbit.friction", "--input", &tool_add_input]);
    assert_eq!(tool_created["title"], safe_tool_add_title);
    assert_eq!(tool_created["redactions_applied"], true);

    let tool_id = tool_created["id"].as_str().expect("tool friction id");
    let tool_shown = fixture.json(&["friction", "show", tool_id, "--json"]);
    assert_eq!(tool_shown["title"], safe_tool_add_title);
    assert!(!tool_shown.to_string().contains(&tool_add_token));

    // 4. Tool run orbit.friction action update with secret-bearing title
    let tool_update_token = format!("ghp_{}", "d".repeat(36));
    let tool_update_title = format!("Tool update GITHUB_TOKEN={tool_update_token}");
    let safe_tool_update_title = "Tool update GITHUB_TOKEN=[REDACTED_SECRET]";
    let tool_update_input = json!({
        "action": "update",
        "id": tool_id,
        "title": tool_update_title,
        "model": "codex",
    })
    .to_string();

    let tool_updated = fixture.json(&[
        "tool",
        "run",
        "orbit.friction",
        "--input",
        &tool_update_input,
    ]);
    assert_eq!(tool_updated["title"], safe_tool_update_title);
    assert_eq!(tool_updated["redactions_applied"], true);

    let tool_shown_after_update = fixture.json(&["friction", "show", tool_id, "--json"]);
    assert_eq!(tool_shown_after_update["title"], safe_tool_update_title);
    assert!(
        !tool_shown_after_update
            .to_string()
            .contains(&tool_update_token)
    );

    // 5. Whole-token credential in title is rejected (same free-text policy as body)
    let whole_token = format!("ghp_{}", "e".repeat(36));
    fixture
        .command(&[
            "friction",
            "add",
            "--title",
            &whole_token,
            "--body",
            "Valid body",
            "--model",
            "codex",
            "--json",
        ])
        .assert()
        .failure();

    fixture
        .command(&["friction", "update", id, "--title", &whole_token, "--json"])
        .assert()
        .failure();

    // 6. Verify neither the audit log nor any file on disk contains the leaked tokens
    let leaked_tokens = [
        add_token.as_str(),
        update_token.as_str(),
        tool_add_token.as_str(),
        tool_update_token.as_str(),
        whole_token.as_str(),
    ];
    let audit = fixture.json(&["audit", "list", "--json"]);
    for token in leaked_tokens {
        assert!(
            !audit.to_string().contains(token),
            "token leaked into audit log"
        );
    }

    fn assert_no_token_in_dir(dir: &std::path::Path, tokens: &[&str]) {
        if !dir.exists() {
            return;
        }
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                assert_no_token_in_dir(&path, tokens);
            } else if path.is_file() {
                let content = std::fs::read(&path).unwrap();
                for token in tokens {
                    assert!(
                        !content.windows(token.len()).any(|w| w == token.as_bytes()),
                        "secret token leaked to persisted file {path:?}"
                    );
                }
            }
        }
    }

    // Persisted Orbit state lives under the fixture's --root (store, friction
    // YAML, audit) and HOME (tracing logs); the checkout holds neither.
    for dir in [&fixture.repo, &fixture.root, &fixture.home] {
        assert_no_token_in_dir(dir, &leaked_tokens);
    }
}

fn friction_add_description_alias_is_redacted_like_body() {
    let fixture = Fixture::new();
    let token = format!("ghp_{}", "f".repeat(36));
    let input = json!({
        "action": "add",
        "description": format!("Build exported GITHUB_TOKEN={token} into the log"),
        "model": "codex",
    })
    .to_string();

    let created = fixture.json(&["tool", "run", "orbit.friction", "--input", &input]);
    assert_eq!(
        created["body"], "Build exported GITHUB_TOKEN=[REDACTED_SECRET] into the log",
        "the `description` alias for `body` must be redacted before persistence"
    );
    assert_eq!(created["redactions_applied"], true);
    let redactions = created["redactions"].as_array().expect("redactions array");
    // The tool entry renames the alias before redaction, so the report names
    // the canonical field.
    assert!(
        redactions.iter().any(|r| r["field_path"] == "body"),
        "expected body in redactions report: {redactions:?}"
    );

    let id = created["id"].as_str().expect("friction id");
    let shown = fixture.json(&["friction", "show", id, "--json"]);
    assert!(!shown.to_string().contains(&token));
}

fn friction_aliases_behave_as_their_parameters_and_conflicts_are_refused() {
    let fixture = Fixture::new();
    let task = fixture.json(&[
        "task",
        "add",
        "--title",
        "Alias fixture task",
        "--complexity",
        "low",
        "--json",
    ]);
    let task_id = task["id"].as_str().unwrap();

    let input = json!({
        "action": "add",
        "description": "Alias fixture body",
        "task_id": task_id,
        "tag": "tooling",
        "model": "codex",
    })
    .to_string();
    let created = fixture.json(&["tool", "run", "orbit.friction", "--input", &input]);
    assert_eq!(created["body"], "Alias fixture body");
    assert_eq!(created["during_task"], task_id);
    assert_eq!(created["tags"], json!(["tooling"]));
    let id = created["id"].as_str().unwrap();

    let input =
        json!({"action": "update", "id": id, "tag": ["docs"], "model": "codex"}).to_string();
    let updated = fixture.json(&["tool", "run", "orbit.friction", "--input", &input]);
    assert_eq!(updated["tags"], json!(["docs"]));

    for (input, alias, field) in [
        (
            json!({"action": "add", "body": "b", "description": "d", "model": "codex"}),
            "description",
            "body",
        ),
        (
            json!({"action": "add", "body": "b", "tags": "docs", "tag": "build", "model": "codex"}),
            "tag",
            "tags",
        ),
        (
            json!({"action": "add", "body": "b", "during_task": task_id, "task_id": task_id, "model": "codex"}),
            "task_id",
            "during_task",
        ),
    ] {
        let output = fixture
            .command(&[
                "tool",
                "run",
                "orbit.friction",
                "--input",
                &input.to_string(),
            ])
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&output.get_output().stderr).into_owned();
        assert!(
            stderr.contains(&format!("`{alias}`")) && stderr.contains(&format!("`{field}`")),
            "a refusal of both `{alias}` and `{field}` names both: {stderr}"
        );
    }

    let input =
        json!({"action": "add", "body": "b", "model": "codex", "agent": "codex"}).to_string();
    fixture
        .command(&["tool", "run", "orbit.friction", "--input", &input])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "orbit.friction.add no longer accepts `agent`; attribution comes from the session, not an `agent` input",
        ));
}

fn friction_unknown_tool_fields_warn_and_audit_without_refusing() {
    let fixture = Fixture::new();
    let input = json!({"action": "add", "body": "Unknown field fixture", "model": "codex", "severity": "high"});
    let output = fixture
        .command(&[
            "tool",
            "run",
            "orbit.friction",
            "--input",
            &input.to_string(),
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr).into_owned();
    assert!(
        stderr.contains("`orbit.friction` action `add` ignored unknown input field `severity`"),
        "the call warns about the unknown field naming the public tool: {stderr}"
    );
    let created: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(created["body"], "Unknown field fixture");
    assert!(
        created["warnings"].as_array().is_some_and(|warnings| {
            warnings.iter().any(|warning| {
                warning.as_str().is_some_and(|text| {
                    text.contains("`orbit.friction` action `add`") && text.contains("`severity`")
                })
            })
        }),
        "warn-mode response must carry the unknown-field warning: {created}"
    );

    let audit = fixture.json(&["audit", "list", "--json"]);
    let rows = audit
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["command"] == "tool_input")
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "one audit row per unknown field: {audit}");
    assert_eq!(rows[0]["tool_name"], "orbit.friction.add");
    let arguments: serde_json::Value =
        serde_json::from_str(rows[0]["arguments_json"].as_str().unwrap()).unwrap();
    assert_eq!(arguments["field"], "severity");
    assert_eq!(arguments["tool_name"], "orbit.friction.add");
}

fn friction_update_without_edits_names_flags_on_the_cli_and_fields_over_the_tool() {
    let fixture = Fixture::new();
    let created = fixture.json(&[
        "friction",
        "add",
        "--body",
        "No-edit fixture",
        "--model",
        "codex",
        "--json",
    ]);
    let id = created["id"].as_str().unwrap();
    fixture
        .command(&["friction", "update", id])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "nothing to update; pass at least one of `--status`, `--tag`, `--body`, `--title`, or `--rehome-to`",
        ));
    let input = json!({"action": "update", "id": id, "model": "codex"}).to_string();
    fixture
        .command(&["tool", "run", "orbit.friction", "--input", &input])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "orbit.friction.update requires `status`, `tags`, `body`, `title`, or `rehome_to`",
        ));
}

fn friction_list_defaults_to_unresolved_newest_first_and_labels_plain_columns_on_request() {
    let fixture = Fixture::new();
    let add = |body: &str| {
        fixture.json(&[
            "friction", "add", "--body", body, "--model", "codex", "--json",
        ])["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let oldest = add("Oldest open friction");
    let triaged = add("Triaged friction");
    let resolved = add("Resolved friction");
    let newest = add("Newest open friction");
    fixture.json(&[
        "friction", "update", &triaged, "--status", "triaged", "--json",
    ]);
    fixture.json(&[
        "friction", "update", &resolved, "--status", "resolved", "--json",
    ]);
    let ids = |listed: serde_json::Value| -> Vec<String> {
        listed
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_string())
            .collect()
    };
    let plain = |args: &[&str]| -> String {
        let output = fixture
            .command(args)
            .assert()
            .success()
            .get_output()
            .clone();
        String::from_utf8(output.stdout).unwrap()
    };

    assert_eq!(
        ids(fixture.json(&["friction", "list", "--json"])),
        [newest.as_str(), triaged.as_str(), oldest.as_str()],
        "the default lists open and triaged records, newest first"
    );
    assert_eq!(
        ids(fixture.json(&["friction", "list", "--status", "all", "--json"])),
        [
            newest.as_str(),
            resolved.as_str(),
            triaged.as_str(),
            oldest.as_str()
        ],
        "`--status all` lists every status"
    );
    assert_eq!(
        ids(fixture.json(&[
            "friction", "list", "--status", "all", "--order", "oldest", "--json",
        ])),
        [
            oldest.as_str(),
            triaged.as_str(),
            resolved.as_str(),
            newest.as_str()
        ],
        "`--order oldest` restores creation order"
    );
    assert_eq!(
        ids(fixture.json(&["friction", "list", "--status", "resolved,triaged", "--json",])),
        [resolved.as_str(), triaged.as_str()],
        "a comma-separated status filter admits each named status"
    );
    fixture
        .command(&["friction", "list", "--status", "closed", "--json"])
        .assert()
        .failure();

    let bare = plain(&["friction", "list", "--format", "plain"]);
    let first_fields = bare
        .lines()
        .map(|line| line.split('\t').next().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        first_fields,
        [newest.as_str(), triaged.as_str(), oldest.as_str()],
        "plain output without --header is records only: {bare}"
    );
    let headed = plain(&["friction", "list", "--format", "plain", "--header"]);
    let (header, rows) = headed.split_once('\n').unwrap();
    assert_eq!(header, "ID\tSTATUS\tMODEL\tTAGS\tTASK\tTITLE");
    assert_eq!(rows, bare, "--header only prepends the header row");
}

fn friction_commands_write_one_audit_row_from_the_cli_and_from_the_tool() {
    let fixture = Fixture::new();
    let input = json!({"action": "add", "body": "Audit row fixture", "model": "codex"});
    let created = fixture.json(&[
        "tool",
        "run",
        "orbit.friction",
        "--input",
        &input.to_string(),
    ]);
    let id = created["id"].as_str().unwrap();
    fixture.json(&["friction", "list", "--json"]);
    fixture.json(&["friction", "resolve", id, "--json"]);

    let audit = fixture.json(&["audit", "list", "--json"]);
    let rows = audit.as_array().unwrap();
    let friction_rows = |subcommand: &str| {
        rows.iter()
            .filter(|row| row["command"] == "friction" && row["subcommand"] == subcommand)
            .collect::<Vec<_>>()
    };
    let tool_rows = rows
        .iter()
        .filter(|row| row["tool_name"] == "orbit.friction.add")
        .collect::<Vec<_>>();
    assert_eq!(tool_rows.len(), 1, "one row for the tool call: {audit}");
    assert_eq!(tool_rows[0]["status"], "success");
    assert!(
        friction_rows("add").is_empty(),
        "the tool call writes no command row: {audit}"
    );

    let list = friction_rows("list");
    assert_eq!(list.len(), 1, "a read writes one row: {audit}");
    assert_eq!(list[0]["status"], "success");
    assert_eq!(list[0]["target_type"], "friction");
    assert!(list[0]["tool_name"].is_null(), "{audit}");

    let resolve = friction_rows("resolve");
    assert_eq!(resolve.len(), 1, "a write writes one row: {audit}");
    assert_eq!(resolve[0]["status"], "success");
    assert_eq!(resolve[0]["target_type"], "friction");
    assert_eq!(resolve[0]["target_id"], id);
    assert!(
        rows.iter()
            .all(|row| row["tool_name"] != "orbit.friction.list"
                && row["tool_name"] != "orbit.friction.resolve"),
        "a CLI command writes no tool row: {audit}"
    );
}

#[test]
fn friction_tool_input_is_checked_against_the_spec() {
    for (name, check) in [
        (
            "friction_aliases_behave_as_their_parameters_and_conflicts_are_refused",
            friction_aliases_behave_as_their_parameters_and_conflicts_are_refused as fn(),
        ),
        (
            "friction_unknown_tool_fields_warn_and_audit_without_refusing",
            friction_unknown_tool_fields_warn_and_audit_without_refusing as fn(),
        ),
        (
            "friction_update_without_edits_names_flags_on_the_cli_and_fields_over_the_tool",
            friction_update_without_edits_names_flags_on_the_cli_and_fields_over_the_tool as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[cfg(unix)]
fn friction_list_machine_output_surfaces_incomplete_legacy_coverage_on_stderr() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let month = fixture.root.join("frictions").join("2026-09");
    std::fs::create_dir_all(&month).unwrap();
    std::fs::write(
        month.join("F001.md"),
        "---\nid: F2026-09-001\ntitle: Legacy report\nmodel: codex\n\
         created_at: 2026-09-01T00:00:00Z\nstatus: open\ntags: []\n---\n\nLegacy body\n",
    )
    .unwrap();
    let db = fixture.root.join("orbit.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute("DELETE FROM friction_import_state", [])
        .unwrap();
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM friction_records", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(rows, 0, "the legacy report must not be imported yet");
    drop(conn);
    // Orbit cannot repair a SQLite file's permissions on macOS and refuses one
    // other users can read, so there the fixture is owner-only from the start.
    let (read_only, writable) = if cfg!(target_os = "macos") {
        (0o400, 0o600)
    } else {
        (0o444, 0o644)
    };
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(read_only)).unwrap();
    if std::fs::OpenOptions::new().write(true).open(&db).is_ok() {
        // Permissions are not enforced here (for example, as root).
        return;
    }

    for format in ["--json", "--format=ndjson"] {
        let output = fixture
            .command(&["friction", "list", "--scope", "shared", format])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("incomplete friction coverage"),
            "{format}: the partial read must say so outside stdout: \
             stdout={} stderr={stderr}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("incomplete friction coverage"),
            "{format}: the notice must not corrupt machine output"
        );
    }

    // A writable read imports the corpus, so the bare array stays compatible.
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(writable)).unwrap();
    let listed = fixture.json(&["friction", "list", "--json"]);
    assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
    let output = fixture
        .command(&["friction", "list", "--scope", "shared", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("incomplete friction coverage"),
        "an imported corpus is complete"
    );
}

#[test]
fn friction_clear_semantics_and_replica_admission() {
    for (name, check) in [
        (
            "friction_update_empty_title_restores_derivation_like_the_tool",
            friction_update_empty_title_restores_derivation_like_the_tool as fn(),
        ),
        (
            "friction_update_empty_rehome_to_clears_alone_and_with_other_edits",
            friction_update_empty_rehome_to_clears_alone_and_with_other_edits as fn(),
        ),
        (
            "friction_optional_blank_strings_without_clear_semantics_remain_omitted",
            friction_optional_blank_strings_without_clear_semantics_remain_omitted as fn(),
        ),
        (
            "replica_closes_legacy_local_frictions_with_audit_without_owner_mutations",
            replica_closes_legacy_local_frictions_with_audit_without_owner_mutations as fn(),
        ),
        #[cfg(unix)]
        (
            "friction_list_machine_output_surfaces_incomplete_legacy_coverage_on_stderr",
            friction_list_machine_output_surfaces_incomplete_legacy_coverage_on_stderr as fn(),
        ),
        (
            "friction_list_defaults_to_unresolved_newest_first_and_labels_plain_columns_on_request",
            friction_list_defaults_to_unresolved_newest_first_and_labels_plain_columns_on_request
                as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[test]
fn friction_ownership_and_redaction() {
    for (name, check) in [
        (
            "friction_cli_triage_stats_and_rehome_preserve_workspace_ownership",
            friction_cli_triage_stats_and_rehome_preserve_workspace_ownership as fn(),
        ),
        (
            "friction_rehome_carries_actor_provenance_and_keeps_pre_migration_absence",
            friction_rehome_carries_actor_provenance_and_keeps_pre_migration_absence as fn(),
        ),
        (
            "friction_title_is_redacted_on_add_and_update_before_persistence",
            friction_title_is_redacted_on_add_and_update_before_persistence as fn(),
        ),
        (
            "friction_add_description_alias_is_redacted_like_body",
            friction_add_description_alias_is_redacted_like_body as fn(),
        ),
        (
            "friction_commands_write_one_audit_row_from_the_cli_and_from_the_tool",
            friction_commands_write_one_audit_row_from_the_cli_and_from_the_tool as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}
