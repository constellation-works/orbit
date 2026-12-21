//! `ci_red` and `friction_untriaged` at the public `orbit.attention` boundary.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::attention_wait::wait_with_grant;

fn session() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    }
}

fn call(runtime: &Run, input: Value) -> Value {
    call_with(runtime, input, session())
}

fn aggregator_session() -> ToolSessionContext {
    let mut session = session();
    session.mcp_client_name = Some("orbit-federated-mux".into());
    session
}

fn call_with(runtime: &Run, input: Value, session: ToolSessionContext) -> Value {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        "orbit.attention",
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        session,
    )
    .map(|outcome| outcome.value)
    .unwrap_or_else(|error| panic!("attention call failed: {error}"))
}

fn add_open_friction(runtime: &Run) -> String {
    use orbit_store::contract::FrictionAddParams;
    let store = orbit_core::runtime::stored::friction::store_for(runtime.stored()).unwrap();
    store
        .add(FrictionAddParams {
            actor: None,
            model: "test".into(),
            title: Some("Open friction".into()),
            body: "Open friction body".into(),
            tags: vec!["other".into()],
            status: orbit_types::record::FrictionStatus::Open,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: chrono::Utc::now(),
        })
        .unwrap()
        .record
        .id
}

fn git(repo: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

struct Fixture {
    _root: tempfile::TempDir,
    runtime: Run,
    repo: PathBuf,
    head: String,
    state: PathBuf,
}

impl Fixture {
    fn new(auth_ok: bool) -> Self {
        crate::scenarios::require_isolated_mutable_fixture("attention_provider::Fixture::new");
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let state = root.path().join("gh-state");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(repo.join(".orbit/config.toml"), "").unwrap();
        std::fs::write(repo.join("file.txt"), "hello\n").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@example.test"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "initial"]);
        git(
            &repo,
            &["remote", "add", "origin", "git@github.com:acme/orbit.git"],
        );
        let head = String::from_utf8(
            std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();
        // The fetched remote-tracking ref starts at the local head; a
        // scenario advances it to model a fetched base moving ahead.
        git(&repo, &["update-ref", "refs/remotes/origin/main", &head]);
        // Fake `gh` first on PATH for this isolated scenario process.
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let auth_exit = if auth_ok { 0 } else { 1 };
        let script = format!(
            "#!/bin/sh\nstate='{state_dir}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") exit {auth_exit} ;;\n  \"run list\") cat \"$state/runs.json\" ;;\n  *) echo \"fake gh: unsupported: $*\" >&2; exit 2 ;;\nesac\n",
            state_dir = state.display()
        );
        let gh = bin.join("gh");
        std::fs::write(&gh, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        // SAFETY: scenario tables run in an isolated child process.
        unsafe {
            std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        }
        std::fs::write(state.join("calls"), "").unwrap();
        std::fs::write(state.join("runs.json"), "[]").unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
        Self {
            _root: root,
            runtime,
            repo,
            head,
            state,
        }
    }

    /// Advance only the remote-tracking base ref to a new commit on top
    /// of the current head, leaving the local base branch behind.
    fn advance_remote_head(&self) -> String {
        let output = std::process::Command::new("git")
            .args([
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                "HEAD",
                "-m",
                "advance remote base",
            ])
            .current_dir(&self.repo)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git commit-tree: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let advanced = String::from_utf8(output.stdout).unwrap().trim().to_string();
        git(
            &self.repo,
            &["update-ref", "refs/remotes/origin/main", &advanced],
        );
        advanced
    }

    fn write_gh_script(&self, body: &str) {
        let gh = self.repo.parent().unwrap().join("bin/gh");
        let script = format!("#!/bin/sh\nstate='{}'\n{body}\n", self.state.display());
        std::fs::write(&gh, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn wait_for_marker(&self, name: &str) {
        let path = self.state.join(name);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !path.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for marker {name}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn count_calls(&self, needle: &str) -> usize {
        self.calls()
            .lines()
            .filter(|line| line.contains(needle))
            .count()
    }

    fn delete_remote_head(&self) {
        git(
            &self.repo,
            &["update-ref", "-d", "refs/remotes/origin/main"],
        );
    }

    fn set_runs(&self, runs: Value) {
        std::fs::write(
            self.state.join("runs.json"),
            serde_json::to_string(&runs).unwrap(),
        )
        .unwrap();
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.state.join("calls")).unwrap_or_default()
    }

    fn run(&self, id: u64, conclusion: &str, updated: &str, sha: &str) -> Value {
        json!({
            "databaseId": id, "number": id, "workflowName": "CI",
            "displayTitle": "CI failed", "status": "completed",
            "conclusion": conclusion, "event": "push", "headBranch": "main",
            "headSha": sha, "createdAt": updated, "startedAt": updated,
            "updatedAt": updated, "url": "https://example.test/run"
        })
    }
}

fn journal_state(runtime: &Run, journal_id: &str) -> Option<String> {
    let connection =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    connection
        .query_row(
            "SELECT state FROM task_commit_journal WHERE journal_id = ?1",
            [journal_id],
            |row| row.get(0),
        )
        .ok()
}

fn ci_red_pending_commit_skips_repair_lookup_and_preserves_journal() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    let task = task::add_task(
        &fixture.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Repair CI".into(),
            description: "Repair.".into(),
            acceptance_criteria: vec!["CI green.".into()],
            status: Some(orbit_types::task::TaskStatus::Proposed),
            creation_decision: Some(orbit_types::task::TaskDecision::CiFailureIdentity(
                orbit_types::task::CiFailureIdentity {
                    failure_key: "key".into(),
                    compiler_cause_digest: None,
                    open_compiler_set: None,
                    checks: Vec::new(),
                    signature: None,
                    excerpt_signature: None,
                    tested_commit: fixture.head.clone(),
                    sources: vec![orbit_types::task::CiFailureSource {
                        run_id: "42".into(),
                        job_id: "1".into(),
                        checkout: fixture.head.clone(),
                    }],
                },
            )),
            ..Default::default()
        },
    )
    .unwrap();
    let workspace_id = fixture.runtime.base().workspace_id().unwrap();
    {
        let connection =
            rusqlite::Connection::open(fixture.runtime.base().global_root().join("orbit.db"))
                .unwrap();
        connection
            .execute(
                "INSERT INTO task_commit_journal \
                     (journal_id, workspace_id, task_id, state, intent_json, created_at) \
                 VALUES (?1, ?2, ?3, 'prepared', '{}', ?4)",
                rusqlite::params![
                    "attention-ci-pending-1",
                    workspace_id,
                    task.id,
                    chrono::Utc::now().to_rfc3339()
                ],
            )
            .unwrap();
    }
    assert_eq!(
        journal_state(&fixture.runtime, "attention-ci-pending-1").as_deref(),
        Some("prepared")
    );
    let before = task::observe_task_metadata(fixture.runtime.stored()).unwrap();
    assert!(task::inspect_execution_claims(fixture.runtime.stored()).is_err());

    // Fresh and cached provider reads alike: the CI evidence is reported,
    // the repair-task association degrades explicitly, and neither the
    // journal nor task/claim state is settled by the query.
    for attempt in ["fresh", "cached"] {
        let calls_before = fixture.calls();
        let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
        let items = response["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{attempt}: {response}");
        assert_eq!(items[0]["refs"]["run_id"], "42", "{attempt}: {response}");
        assert!(
            items[0]["refs"].get("task_id").is_none(),
            "{attempt}: pending lookup must not link a repair task: {response}"
        );
        assert_eq!(
            items[0]["next"]["tool"], "github.run.view",
            "{attempt}: {response}"
        );
        assert!(
            response["degraded"].as_array().unwrap().iter().any(|d| {
                d["kind"] == "ci_red"
                    && d["code"] == "source_unavailable"
                    && d["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("pending commit"))
            }),
            "{attempt}: repair lookup must degrade explicitly: {response}"
        );
        assert_eq!(
            journal_state(&fixture.runtime, "attention-ci-pending-1").as_deref(),
            Some("prepared"),
            "{attempt}: attention must not abort or replay the pending commit"
        );
        assert_eq!(
            task::observe_task_metadata(fixture.runtime.stored()).unwrap(),
            before
        );
        assert!(
            task::inspect_execution_claims(fixture.runtime.stored()).is_err(),
            "{attempt}: attention left the pending commit for an ordinary read"
        );
        if attempt == "cached" {
            assert_eq!(
                fixture.calls(),
                calls_before,
                "cached provider read must not call the provider again"
            );
        }
    }

    // Ordinary operational history reads retain recovery semantics, and
    // once settled the repair-task link works again.
    task::get_task_history(fixture.runtime.stored(), &task.id).unwrap();
    assert_eq!(
        journal_state(&fixture.runtime, "attention-ci-pending-1").as_deref(),
        Some("aborted"),
        "an ordinary history read aborts the prepared journal row"
    );
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(items[0]["refs"]["task_id"], task.id, "{response}");
    assert_eq!(items[0]["next"]["tool"], "orbit.task.show", "{response}");
}

fn ci_red_lists_newest_failed_run_on_head() {
    let fixture = Fixture::new(true);
    let hours_ago = |hours: i64| (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339();
    // An older failure that a newer success on the same workflow and head
    // supersedes is not red.
    fixture.set_runs(json!([
        fixture.run(41, "failure", &hours_ago(200), &fixture.head),
        fixture.run(42, "success", &hours_ago(100), &fixture.head),
    ]));
    let superseded = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        superseded["items"].as_array().unwrap().is_empty(),
        "an older failure must not survive a newer success: {superseded}"
    );

    // Advancing the base head invalidates the CI run cache the first read
    // filled. Here an older success sits beneath a newer failure: only the
    // failure surfaces.
    let head = fixture.advance_remote_head();
    fixture.set_runs(json!([
        fixture.run(44, "failure", &hours_ago(100), &head),
        fixture.run(43, "success", &hours_ago(200), &head),
    ]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(items[0]["kind"], "ci_red");
    assert_eq!(
        items[0]["severity"], "critical",
        "both age thresholds passed: {response}"
    );
    assert_eq!(items[0]["refs"]["run_id"], "44", "{response}");
    assert_eq!(items[0]["next"]["tool"], "github.run.view");
    assert!(items[0]["fingerprint"].as_str().unwrap().starts_with("fp_"));
}

/// `detail.since_source` names the timestamp `since` was taken from: the
/// run's `updated_at` when usable, otherwise its `created_at`.
fn ci_red_since_source_names_the_timestamp_used() {
    let fixture = Fixture::new(true);
    let hours_ago = |hours: i64| (chrono::Utc::now() - chrono::Duration::hours(hours)).to_rfc3339();
    let instant = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap();

    // The projection passes a missing `updatedAt` through as null, so the
    // onset falls back to the creation time and the label must say so.
    let created = hours_ago(30);
    let mut without_update = fixture.run(42, "failure", &created, &fixture.head);
    without_update["updatedAt"] = Value::Null;
    fixture.set_runs(json!([without_update]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(
        items[0]["detail"]["since_source"], "created_at",
        "{response}"
    );
    assert_eq!(
        instant(items[0]["since"].as_str().unwrap()),
        instant(created.as_str()),
        "{response}"
    );

    // A usable update time keeps updated_at provenance and wins over creation.
    let head = fixture.advance_remote_head();
    let updated = hours_ago(5);
    let mut with_update = fixture.run(43, "failure", &hours_ago(30), &head);
    with_update["updatedAt"] = json!(updated);
    fixture.set_runs(json!([with_update]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(
        items[0]["detail"]["since_source"], "updated_at",
        "{response}"
    );
    assert_eq!(
        instant(items[0]["since"].as_str().unwrap()),
        instant(updated.as_str()),
        "{response}"
    );
}

fn ci_red_exclude_kind_makes_no_provider_call() {
    let fixture = Fixture::new(true);
    fixture.set_runs(json!([fixture.run(
        42,
        "failure",
        &chrono::Utc::now().to_rfc3339(),
        &fixture.head
    )]));
    let response = call(
        &fixture.runtime,
        json!({"kind": ["pilot_warning"], "exclude_kind": ["ci_red"]}),
    );
    assert!(
        response["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["kind"] != "ci_red")
    );
    assert_eq!(
        fixture.calls(),
        "",
        "--exclude-kind ci_red must skip the provider read"
    );
    // Explicit ci_red does call the provider.
    let _ = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        fixture.calls().contains("run list"),
        "calls: {}",
        fixture.calls()
    );
}

fn ci_red_missing_auth_degrades_without_failing() {
    let fixture = Fixture::new(false);
    fixture.set_runs(json!([fixture.run(
        42,
        "failure",
        &chrono::Utc::now().to_rfc3339(),
        &fixture.head
    )]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "{response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        degraded
            .iter()
            .any(|d| d["kind"] == "ci_red" && d["code"] == "source_unavailable"),
        "{response}"
    );
}

fn ci_red_ignores_a_failed_run_on_a_stale_head() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    // Failure on a different (older) head is not current.
    fixture.set_runs(json!([fixture.run(
        42,
        "failure",
        &now,
        "0".repeat(40).as_str()
    )]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "stale head: {response}"
    );
}

fn ci_red_folds_into_existing_repair_task() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    let task = task::add_task(
        &fixture.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Repair CI".into(),
            description: "Repair.".into(),
            acceptance_criteria: vec!["CI green.".into()],
            status: Some(orbit_types::task::TaskStatus::Proposed),
            creation_decision: Some(orbit_types::task::TaskDecision::CiFailureIdentity(
                orbit_types::task::CiFailureIdentity {
                    failure_key: "key".into(),
                    compiler_cause_digest: None,
                    open_compiler_set: None,
                    checks: Vec::new(),
                    signature: None,
                    excerpt_signature: None,
                    tested_commit: fixture.head.clone(),
                    sources: vec![orbit_types::task::CiFailureSource {
                        run_id: "42".into(),
                        job_id: "1".into(),
                        checkout: fixture.head.clone(),
                    }],
                },
            )),
            ..Default::default()
        },
    )
    .unwrap();
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(items[0]["refs"]["task_id"], task.id);
    assert_eq!(items[0]["next"]["tool"], "orbit.task.show");
    assert_eq!(items[0]["severity"], "high");
}

/// The `os:` tag no host of this test's platform serves, and the one it serves.
fn foreign_and_local_os_tags() -> (&'static str, &'static str) {
    if cfg!(target_os = "macos") {
        ("os:linux", "os:macos")
    } else {
        ("os:macos", "os:linux")
    }
}

/// A backlog `ci-failure-sweep` repair whose immutable creation identity
/// records only `recorded_run` of workflow `CI` on `main`, created `age` ago.
fn add_sweep_repair(
    fixture: &Fixture,
    os_tag: &str,
    recorded_run: u64,
    age: chrono::Duration,
) -> orbit_types::task::Task {
    let task = task::add_task(
        &fixture.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Repair CI".into(),
            description: "Repair.".into(),
            acceptance_criteria: vec!["CI green.".into()],
            status: Some(orbit_types::task::TaskStatus::Backlog),
            tags: vec!["ci-failure-sweep".into(), os_tag.into()],
            creation_decision: Some(orbit_types::task::TaskDecision::CiFailureIdentity(
                orbit_types::task::CiFailureIdentity {
                    failure_key: "key".into(),
                    compiler_cause_digest: None,
                    open_compiler_set: None,
                    checks: vec![orbit_types::task::CiFailureCheck {
                        branch: "main".into(),
                        workflow: "CI".into(),
                        job: "build".into(),
                        run_id: recorded_run,
                        job_id: 1,
                        created_at: chrono::Utc::now() - age,
                    }],
                    signature: None,
                    excerpt_signature: None,
                    tested_commit: fixture.head.clone(),
                    sources: vec![orbit_types::task::CiFailureSource {
                        run_id: recorded_run.to_string(),
                        job_id: "1".into(),
                        checkout: fixture.head.clone(),
                    }],
                },
            )),
            ..Default::default()
        },
    )
    .unwrap();
    let global = fixture.runtime.base().global_root();
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(&global),
    )
    .unwrap();
    let path = registry
        .canonical_task_bundle_path(&fixture.runtime.base().workspace_id().unwrap(), &task.id)
        .unwrap()
        .join(orbit_types::task::TASK_ENVELOPE_FILE_NAME);
    let mut envelope: orbit_types::task::TaskEnvelopeV2 =
        serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    envelope.created_at = chrono::Utc::now() - age;
    let replacement = path.with_extension("test-aging");
    std::fs::write(&replacement, serde_yaml::to_string(&envelope).unwrap()).unwrap();
    std::fs::rename(replacement, path).unwrap();
    task
}

fn only_ci_red_item(fixture: &Fixture) -> Value {
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    items[0].clone()
}

/// The repair's creation identity names run 41; the base now fails under run
/// 42 of the same workflow on the same branch. An aged `os:` repair that no
/// live host of its OS can start stays visible on the newer run.
fn ci_red_keeps_stranded_repair_visible_on_a_newer_run() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    let (foreign, _) = foreign_and_local_os_tags();
    let task = add_sweep_repair(&fixture, foreign, 41, chrono::Duration::hours(2));
    let item = only_ci_red_item(&fixture);
    assert_eq!(item["refs"]["run_id"], "42", "{item}");
    assert_eq!(item["refs"]["task_id"], task.id, "{item}");
    let stranded = &item["detail"]["os_stranded_repair"];
    assert_eq!(stranded["task_id"], task.id, "{item}");
    assert_eq!(stranded["required_os"], json!([&foreign[3..]]), "{item}");
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains(&format!("repair {} waits for", task.id)),
        "{item}"
    );
    assert_eq!(item["next"]["tool"], "orbit.workflow", "{item}");
    assert_eq!(item["next"]["also"][0]["tool"], "orbit.task.show", "{item}");
    assert!(!item["fingerprint"].as_str().unwrap().is_empty(), "{item}");
}

/// The newer-run association must not invent a stranded repair: a live host
/// of the task's OS, or a task younger than the wait, leaves the item without
/// `os_stranded_repair`, yet still names the task.
fn ci_red_omits_stranded_repair_when_matching_host_is_live_or_task_is_young() {
    // (name, os tag is the local host's, age)
    let cases = [
        ("live matching-OS host", false, chrono::Duration::hours(2)),
        ("not yet stranded", true, chrono::Duration::minutes(5)),
    ];
    for (name, tag_is_foreign, age) in cases {
        let fixture = Fixture::new(true);
        let now = chrono::Utc::now().to_rfc3339();
        fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
        let (foreign, local) = foreign_and_local_os_tags();
        let tag = if tag_is_foreign { foreign } else { local };
        let task = add_sweep_repair(&fixture, tag, 41, age);
        let item = only_ci_red_item(&fixture);
        assert_eq!(item["refs"]["task_id"], task.id, "{name}: {item}");
        assert!(
            item["detail"].get("os_stranded_repair").is_none(),
            "{name}: {item}"
        );
        assert_eq!(item["next"]["tool"], "orbit.task.show", "{name}: {item}");
        assert!(
            !item["reason"].as_str().unwrap().contains("waits for"),
            "{name}: {item}"
        );
    }
}

/// A proposed `ci-failure-sweep` repair for `recorded_run` of workflow `CI`
/// on `main`, backdated by `age`: open, but never stranded (stranding
/// requires `backlog`). Backdating keeps the newest-first listing order
/// deterministic.
fn add_proposed_repair(
    fixture: &Fixture,
    recorded_run: u64,
    age: chrono::Duration,
) -> orbit_types::task::Task {
    let task = task::add_task(
        &fixture.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Repair CI".into(),
            description: "Repair.".into(),
            acceptance_criteria: vec!["CI green.".into()],
            status: Some(orbit_types::task::TaskStatus::Proposed),
            tags: vec!["ci-failure-sweep".into()],
            creation_decision: Some(orbit_types::task::TaskDecision::CiFailureIdentity(
                orbit_types::task::CiFailureIdentity {
                    failure_key: "key".into(),
                    compiler_cause_digest: None,
                    open_compiler_set: None,
                    checks: vec![orbit_types::task::CiFailureCheck {
                        branch: "main".into(),
                        workflow: "CI".into(),
                        job: "build".into(),
                        run_id: recorded_run,
                        job_id: 1,
                        created_at: chrono::Utc::now() - age,
                    }],
                    signature: None,
                    excerpt_signature: None,
                    tested_commit: fixture.head.clone(),
                    sources: vec![orbit_types::task::CiFailureSource {
                        run_id: recorded_run.to_string(),
                        job_id: "1".into(),
                        checkout: fixture.head.clone(),
                    }],
                },
            )),
            ..Default::default()
        },
    )
    .unwrap();
    let global = fixture.runtime.base().global_root();
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(&global),
    )
    .unwrap();
    let path = registry
        .canonical_task_bundle_path(&fixture.runtime.base().workspace_id().unwrap(), &task.id)
        .unwrap()
        .join(orbit_types::task::TASK_ENVELOPE_FILE_NAME);
    let mut envelope: orbit_types::task::TaskEnvelopeV2 =
        serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    envelope.created_at = chrono::Utc::now() - age;
    let replacement = path.with_extension("test-aging");
    std::fs::write(&replacement, serde_yaml::to_string(&envelope).unwrap()).unwrap();
    std::fs::rename(replacement, path).unwrap();
    task
}

/// The stranded repair every assertion below expects on the item.
fn assert_stranded_repair_item(item: Value, stranded_id: &str) {
    assert_eq!(item["refs"]["task_id"], stranded_id, "{item}");
    let stranded = &item["detail"]["os_stranded_repair"];
    assert_eq!(stranded["task_id"], stranded_id, "{item}");
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains(&format!("repair {stranded_id} waits for")),
        "{item}"
    );
    assert_eq!(item["next"]["tool"], "orbit.workflow", "{item}");
    assert_eq!(item["next"]["also"][0]["tool"], "orbit.task.show", "{item}");
    assert!(!item["fingerprint"].as_str().unwrap().is_empty(), "{item}");
}

/// A newer non-stranded open repair for the same `(branch, workflow)` must
/// not shadow an aged OS-stranded backlog repair: the stranded repair stays
/// attached both when the newer task names the failing run by `run_id` and
/// on a later run matched via `(branch, workflow)`.
fn ci_red_newer_non_stranded_repair_does_not_shadow_stranded_alert() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    // Newer proposed repair naming the failing run: open and non-stranded,
    // so the item starts without stranded state.
    let newer = add_proposed_repair(&fixture, 42, chrono::Duration::zero());
    let unstranded = only_ci_red_item(&fixture);
    assert_eq!(unstranded["refs"]["task_id"], newer.id, "{unstranded}");
    assert!(
        unstranded["detail"].get("os_stranded_repair").is_none(),
        "{unstranded}"
    );
    assert_eq!(
        unstranded["next"]["tool"], "orbit.task.show",
        "{unstranded}"
    );
    // Aged stranded backlog repair for the same `(branch, workflow)`,
    // recorded against the earlier run. Backdated, so the newest-first
    // listing still visits the newer repair first.
    let (foreign, _) = foreign_and_local_os_tags();
    let stranded = add_sweep_repair(&fixture, foreign, 41, chrono::Duration::hours(2));
    // The failing run names the newer task by run id, yet the stranded
    // repair wins — and its presence changes the fingerprint.
    let item = only_ci_red_item(&fixture);
    assert_eq!(item["refs"]["run_id"], "42", "{item}");
    assert_stranded_repair_item(item.clone(), &stranded.id);
    assert_ne!(
        item["fingerprint"], unstranded["fingerprint"],
        "os_stranded_repair must feed the fingerprint: {item}"
    );
    // A subsequent failing run no task names still resolves via
    // `(branch, workflow)` to the stranded repair.
    let head = fixture.advance_remote_head();
    fixture.set_runs(json!([fixture.run(43, "failure", &now, &head)]));
    let later = only_ci_red_item(&fixture);
    assert_eq!(later["refs"]["run_id"], "43", "{later}");
    assert_stranded_repair_item(later, &stranded.id);
}

/// With no stranded repair in play, the lookup keeps its precedence: a
/// `run_id` match wins over the workflow index, and the newest open repair
/// wins the workflow index.
fn ci_red_lookup_keeps_run_then_newest_precedence_without_stranded() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    let older = add_proposed_repair(&fixture, 41, chrono::Duration::minutes(10));
    let newer = add_proposed_repair(&fixture, 42, chrono::Duration::zero());
    // The failing run names the newer task by run id.
    let item = only_ci_red_item(&fixture);
    assert_eq!(item["refs"]["run_id"], "42", "{item}");
    assert_eq!(item["refs"]["task_id"], newer.id, "{item}");
    assert!(item["detail"].get("os_stranded_repair").is_none(), "{item}");
    assert_eq!(item["next"]["tool"], "orbit.task.show", "{item}");
    // A later run no task names falls back to the workflow index, where the
    // newest open repair wins.
    let head = fixture.advance_remote_head();
    fixture.set_runs(json!([fixture.run(43, "failure", &now, &head)]));
    let later = only_ci_red_item(&fixture);
    assert_eq!(later["refs"]["run_id"], "43", "{later}");
    assert_eq!(later["refs"]["task_id"], newer.id, "{later}");
    assert!(
        later["detail"].get("os_stranded_repair").is_none(),
        "{later}"
    );
    // A failing run naming the older task still resolves by run id. The
    // advance must mint a distinct head: `commit-tree` reuses the parent,
    // tree and message, so a same-second advance reproduces the previous
    // sha and the CI cache would survive it.
    let prev_head = head;
    let mut head = fixture.advance_remote_head();
    while head == prev_head {
        std::thread::sleep(std::time::Duration::from_millis(200));
        head = fixture.advance_remote_head();
    }
    fixture.set_runs(json!([fixture.run(41, "failure", &now, &head)]));
    let older_run = only_ci_red_item(&fixture);
    assert_eq!(older_run["refs"]["run_id"], "41", "{older_run}");
    assert_eq!(older_run["refs"]["task_id"], older.id, "{older_run}");
    assert!(
        older_run["detail"].get("os_stranded_repair").is_none(),
        "{older_run}"
    );
}

/// A repair recorded against a different workflow is not attached to a newer
/// failure of this one.
fn ci_red_does_not_attach_a_repair_for_another_workflow() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    let mut other = fixture.run(42, "failure", &now, &fixture.head);
    other["workflowName"] = json!("Other");
    fixture.set_runs(json!([other]));
    let (foreign, _) = foreign_and_local_os_tags();
    add_sweep_repair(&fixture, foreign, 41, chrono::Duration::hours(2));
    let item = only_ci_red_item(&fixture);
    assert!(item["refs"].get("task_id").is_none(), "{item}");
    assert!(item["detail"].get("os_stranded_repair").is_none(), "{item}");
    assert_eq!(item["next"]["tool"], "github.run.view", "{item}");
}

fn friction_untriaged_lists_only_open() {
    crate::scenarios::require_isolated_mutable_fixture(
        "attention_provider::friction_untriaged_lists_only_open",
    );
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), "").unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    let store = orbit_core::runtime::stored::friction::store_for(runtime.stored()).unwrap();
    use orbit_store::contract::FrictionAddParams;
    let open = store
        .add(FrictionAddParams {
            actor: None,
            model: "test".into(),
            title: Some("Open friction".into()),
            body: "Open friction body".into(),
            tags: vec!["other".into()],
            status: orbit_types::record::FrictionStatus::Open,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    store
        .add(FrictionAddParams {
            actor: None,
            model: "test".into(),
            title: Some("Triaged friction".into()),
            body: "Triaged body".into(),
            tags: vec!["other".into()],
            status: orbit_types::record::FrictionStatus::Triaged,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: chrono::Utc::now(),
        })
        .unwrap();
    let response = call(&runtime, json!({"kind": "friction_untriaged"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(items[0]["refs"]["friction_id"], open.record.id);
    assert_eq!(items[0]["severity"], "low");
    assert_eq!(items[0]["next"]["tool"], "orbit.friction");
    assert_eq!(items[0]["next"]["input"]["action"], "update");
    assert_eq!(items[0]["next"]["input"]["status"], "triaged");
}

fn replica_owner_only_candidate_reads_are_silent_and_make_no_provider_call() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    let friction_id = add_open_friction(&fixture.runtime);
    let replica = orbit_core::runtime::with_coordination_write_owner(
        fixture.runtime.clone(),
        Some("hm_owner".into()),
    );
    let candidate = call_with(
        &replica,
        json!({"kind": ["ci_red", "friction_untriaged"], "candidate_read": true}),
        aggregator_session(),
    );
    assert_eq!(candidate["items"], json!([]), "{candidate}");
    assert_eq!(candidate["degraded"], json!([]), "{candidate}");
    assert_eq!(
        fixture.calls(),
        "",
        "replica candidate read must not call the provider: {}",
        fixture.calls()
    );
    // The owner still reports both sources.
    let owner = call(
        &fixture.runtime,
        json!({"kind": ["ci_red", "friction_untriaged"]}),
    );
    let items = owner["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{owner}");
    assert!(
        items
            .iter()
            .any(|item| item["kind"] == "ci_red" && item["refs"]["run_id"] == "42"),
        "{owner}"
    );
    assert!(
        items.iter().any(|item| item["kind"] == "friction_untriaged"
            && item["refs"]["friction_id"] == friction_id),
        "{owner}"
    );
    assert!(fixture.calls().contains("run list"), "{}", fixture.calls());
}

fn replica_direct_reads_identify_owner_only_sources_without_provider_call() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    add_open_friction(&fixture.runtime);
    let replica = orbit_core::runtime::with_coordination_write_owner(
        fixture.runtime.clone(),
        Some("hm_owner".into()),
    );
    let direct = call(&replica, json!({"kind": ["ci_red", "friction_untriaged"]}));
    assert_eq!(direct["items"], json!([]), "{direct}");
    for kind in ["ci_red", "friction_untriaged"] {
        let entry = direct["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == kind)
            .unwrap_or_else(|| panic!("missing degraded for {kind}: {direct}"));
        assert_eq!(entry["code"], "source_unavailable", "{direct}");
        assert!(
            entry["message"]
                .as_str()
                .unwrap()
                .contains("read the workspace owner"),
            "{direct}"
        );
    }
    assert_eq!(
        fixture.calls(),
        "",
        "direct replica read must not call the provider: {}",
        fixture.calls()
    );
}

fn ci_red_reports_remote_head_when_local_behind() {
    let fixture = Fixture::new(true);
    let remote_head = fixture.advance_remote_head();
    assert_ne!(remote_head, fixture.head);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(43, "failure", &now, &remote_head)]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(items[0]["refs"]["run_id"], "43");
    assert_eq!(items[0]["detail"]["reported_head_sha"], remote_head);
}

fn ci_red_ignores_retained_failure_on_stale_local_head() {
    let fixture = Fixture::new(true);
    fixture.advance_remote_head();
    let now = chrono::Utc::now().to_rfc3339();
    // Retained failure on the stale local head is not current.
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "stale local head must not be reported as current: {response}"
    );
}

fn ci_red_advancing_remote_head_invalidates_cache() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    let first = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert_eq!(first["items"].as_array().unwrap().len(), 1, "{first}");
    let remote_head = fixture.advance_remote_head();
    fixture.set_runs(json!([fixture.run(43, "failure", &now, &remote_head)]));
    let second = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = second["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{second}");
    assert_eq!(items[0]["refs"]["run_id"], "43", "{second}");
}

fn ci_red_unavailable_base_head_degrades() {
    let fixture = Fixture::new(true);
    fixture.delete_remote_head();
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "unavailable head must not be treated as a known current head: {response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        degraded
            .iter()
            .any(|d| d["kind"] == "ci_red" && d["code"] == "source_unavailable"),
        "{response}"
    );
}

fn ci_red_survives_a_pending_run_on_a_newer_base_head() {
    // Reproduces a base that keeps landing while red: completed failures on
    // older heads and a pending run on the newest head. The red result must
    // not vanish behind the pending run; a newer green completion clears it.
    let fixture = Fixture::new(true);
    // Chain each advance on the previous one so every head is distinct.
    let advance = || {
        let head = fixture.advance_remote_head();
        git(&fixture.repo, &["update-ref", "refs/heads/main", &head]);
        head
    };
    let older = fixture.head.clone();
    let middle = advance();
    let newest = advance();
    let minutes_ago =
        |minutes: i64| (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
    let mut pending = fixture.run(53, "", &minutes_ago(1), &newest);
    pending["status"] = json!("in_progress");
    pending["conclusion"] = json!("");
    fixture.set_runs(json!([
        pending,
        fixture.run(52, "failure", &minutes_ago(5), &middle),
        fixture.run(51, "failure", &minutes_ago(9), &older),
    ]));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "red base behind a pending head: {response}");
    assert_eq!(items[0]["refs"]["run_id"], "52", "{response}");
    assert_eq!(
        items[0]["detail"]["reported_head_sha"], middle,
        "{response}"
    );

    // A newer head whose run completed green clears the red result, even
    // while the head after it is pending.
    let green = newest;
    let pending_head = advance();
    let mut pending = fixture.run(54, "", &minutes_ago(0), &pending_head);
    pending["status"] = json!("queued");
    pending["conclusion"] = json!("");
    fixture.set_runs(json!([
        pending,
        fixture.run(53, "success", &minutes_ago(1), &green),
        fixture.run(52, "failure", &minutes_ago(5), &middle),
        fixture.run(51, "failure", &minutes_ago(9), &older),
    ]));
    let cleared = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        cleared["items"].as_array().unwrap().is_empty(),
        "a newer green completion must clear ci_red: {cleared}"
    );
}

fn ci_red_degrades_when_full_page_omits_pending_workflow_history() {
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    let mut pending = fixture.run(101, "", &now, &fixture.head);
    pending["status"] = json!("queued");
    let mut runs = vec![pending];
    for id in 1..100 {
        let mut run = fixture.run(id, "success", &now, &fixture.head);
        run["workflowName"] = json!("Other");
        runs.push(run);
    }
    fixture.set_runs(json!(runs));
    let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        response["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry["kind"] == "ci_red"
                    && entry["code"] == "source_unavailable"
                    && entry["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("CI"))
            }),
        "missing CI history must be reported: {response}"
    );
}

fn ci_red_recovers_filtered_workflow_history() {
    let fixture = Fixture::new(true);
    let older = fixture.head.clone();
    let head = fixture.advance_remote_head();
    let now = chrono::Utc::now().to_rfc3339();
    let mut pending = fixture.run(101, "", &now, &head);
    pending["status"] = json!("queued");
    pending["workflowDatabaseId"] = json!(7);
    let mut runs = vec![pending];
    for id in 1..100 {
        let mut run = fixture.run(id, "success", &now, &head);
        run["workflowDatabaseId"] = json!(8);
        runs.push(run);
    }
    fixture.set_runs(json!(runs));
    let gh = fixture.repo.parent().unwrap().join("bin/gh");
    let script = format!(
        "#!/bin/sh\nstate='{}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  'auth status') exit 0 ;;\n  'run list') case \"$*\" in\n    *--workflow*) case \"$*\" in *'--branch main --workflow 7 --status completed'*) cat \"$state/history.json\" ;; *) exit 2 ;; esac ;;\n    *) cat \"$state/runs.json\" ;; esac ;;\n  *) exit 2 ;;\nesac\n",
        fixture.state.display()
    );
    std::fs::write(gh, script).unwrap();
    for (index, conclusion) in ["success", "failure", "timed_out", "unavailable"]
        .iter()
        .enumerate()
    {
        let current = if index == 0 {
            head.clone()
        } else {
            let output = std::process::Command::new("git")
                .args([
                    "commit-tree",
                    "HEAD^{tree}",
                    "-p",
                    &older,
                    "-m",
                    &format!("head {index}"),
                ])
                .current_dir(&fixture.repo)
                .output()
                .unwrap()
                .stdout
                .iter()
                .map(|b| *b as char)
                .collect::<String>()
                .trim()
                .to_owned();
            git(
                &fixture.repo,
                &["update-ref", "refs/remotes/origin/main", &output],
            );
            output
        };
        let mut listing = runs.clone();
        listing[0]["headSha"] = json!(current);
        fixture.set_runs(json!(listing));
        let mut historic = fixture.run(777, conclusion, &now, &older);
        historic["workflowDatabaseId"] = json!(if *conclusion == "unavailable" { 9 } else { 7 });
        std::fs::write(
            fixture.state.join("history.json"),
            json!([historic]).to_string(),
        )
        .unwrap();
        let response = call(&fixture.runtime, json!({"kind": "ci_red"}));
        let items = response["items"].as_array().unwrap();
        let degraded = response["degraded"].as_array().unwrap();
        if *conclusion == "unavailable" {
            assert!(
                degraded.iter().any(|e| e["subject"] == "id:7"),
                "{response}"
            );
        } else {
            assert!(degraded.is_empty(), "{response}");
            if *conclusion == "success" {
                assert!(items.is_empty(), "{response}");
            } else {
                assert_eq!(items[0]["refs"]["run_id"], "777", "{response}");
            }
        }
    }
    let calls = fixture.calls();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.contains("--workflow 7 --status completed"))
            .count(),
        4,
        "{calls}"
    );
    let before = calls.lines().count();
    call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert_eq!(
        fixture.calls().lines().count(),
        before,
        "cached reads must not call provider"
    );
}

fn ci_red_uses_workflow_run_order_when_created_at_ties() {
    let fixture = Fixture::new(true);
    let advance = || {
        let head = fixture.advance_remote_head();
        git(&fixture.repo, &["update-ref", "refs/heads/main", &head]);
        head
    };
    let older = fixture.head.clone();
    let middle = advance();
    let pending_head = advance();
    let minutes_ago =
        |minutes: i64| (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
    let run_with_times = |id: u64, conclusion: &str, created: &str, updated: &str, sha: &str| {
        let mut entry = fixture.run(id, conclusion, updated, sha);
        entry["createdAt"] = json!(created);
        entry["startedAt"] = json!(created);
        entry
    };

    // Older failure (run 51) finished after newer green (run 52), both sharing
    // createdAt, with a pending run on the current head: the newer green wins.
    let shared_created = minutes_ago(10);
    let mut pending = fixture.run(53, "", &minutes_ago(1), &pending_head);
    pending["status"] = json!("in_progress");
    pending["conclusion"] = json!("");
    fixture.set_runs(json!([
        pending,
        run_with_times(51, "failure", &shared_created, &minutes_ago(3), &older),
        run_with_times(52, "success", &shared_created, &minutes_ago(6), &middle),
    ]));
    let cleared = call(&fixture.runtime, json!({"kind": "ci_red"}));
    assert!(
        cleared["items"].as_array().unwrap().is_empty(),
        "older failure that finished later must not override newer green run: {cleared}"
    );

    // Advance the remote head to invalidate the CI cache and check the inverse:
    // older green (run 54) finished after newer failure (run 55), both sharing
    // createdAt, with a pending run on the current head: the newer failure wins.
    let newer_middle = pending_head;
    let next_pending_head = advance();
    let shared_created_2 = minutes_ago(5);
    let mut next_pending = fixture.run(56, "", &minutes_ago(0), &next_pending_head);
    next_pending["status"] = json!("queued");
    next_pending["conclusion"] = json!("");
    fixture.set_runs(json!([
        next_pending,
        run_with_times(
            55,
            "failure",
            &shared_created_2,
            &minutes_ago(4),
            &newer_middle
        ),
        run_with_times(54, "success", &shared_created_2, &minutes_ago(2), &middle),
    ]));
    let red = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = red["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        1,
        "older green that finished later must not hide newer failure: {red}"
    );
    assert_eq!(items[0]["refs"]["run_id"], "55", "{red}");
    assert_eq!(
        items[0]["detail"]["reported_head_sha"], newer_middle,
        "{red}"
    );
}

fn ci_red_keeps_same_named_workflows_apart() {
    let fixture = Fixture::new(true);
    let advance = || {
        let head = fixture.advance_remote_head();
        git(&fixture.repo, &["update-ref", "refs/heads/main", &head]);
        head
    };
    let older = fixture.head.clone();
    let pending_head = advance();
    let minutes_ago =
        |minutes: i64| (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
    // Two workflow files that both declare `name: CI`; run numbers are
    // per workflow, so B's counter is far ahead of A's.
    let workflow_run = |id: u64,
                        number: u64,
                        workflow_id: u64,
                        conclusion: &str,
                        created: &str,
                        updated: &str,
                        sha: &str| {
        let mut entry = fixture.run(id, conclusion, updated, sha);
        entry["number"] = json!(number);
        entry["workflowDatabaseId"] = json!(workflow_id);
        entry["createdAt"] = json!(created);
        entry["startedAt"] = json!(created);
        entry
    };

    // Current head pending: A's failure (updated later) and B's success share
    // a creation time. B's higher number must not suppress A's failure.
    let shared_created = minutes_ago(10);
    let mut pending = workflow_run(
        103,
        2,
        1,
        "",
        &minutes_ago(1),
        &minutes_ago(1),
        &pending_head,
    );
    pending["status"] = json!("in_progress");
    let mut pending_b = workflow_run(
        104,
        193,
        2,
        "",
        &minutes_ago(1),
        &minutes_ago(1),
        &pending_head,
    );
    pending_b["status"] = json!("in_progress");
    fixture.set_runs(json!([
        pending,
        pending_b,
        workflow_run(
            101,
            1,
            1,
            "failure",
            &shared_created,
            &minutes_ago(3),
            &older
        ),
        workflow_run(
            102,
            192,
            2,
            "success",
            &shared_created,
            &minutes_ago(4),
            &older
        ),
    ]));
    let red = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = red["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        1,
        "a same-named workflow's success must not hide the failure: {red}"
    );
    assert_eq!(items[0]["refs"]["run_id"], "101", "{red}");
    assert_eq!(items[0]["detail"]["workflow"], "CI", "{red}");

    // Both completed on the current head with tied update times: the other
    // workflow's higher number must not replace the failure.
    let head = advance();
    let tied = minutes_ago(2);
    fixture.set_runs(json!([
        workflow_run(201, 3, 1, "failure", &tied, &tied, &head),
        workflow_run(202, 194, 2, "success", &tied, &tied, &head),
    ]));
    let red = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = red["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        1,
        "tied same-named success must not hide the failure: {red}"
    );
    assert_eq!(items[0]["refs"]["run_id"], "201", "{red}");
}

fn ci_red_keeps_id_workflow_apart_from_name_spelling_its_key() {
    // Workflow id 7 (display name CI) and a workflow with no provider id
    // whose display name is `id:7`: distinct workflows that must not share a
    // CI decision.
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    let run_for = |id: u64,
                   number: u64,
                   workflow_id: Option<u64>,
                   name: &str,
                   conclusion: &str,
                   sha: &str| {
        let mut entry = fixture.run(id, conclusion, &now, sha);
        entry["number"] = json!(number);
        entry["workflowName"] = json!(name);
        if let Some(workflow_id) = workflow_id {
            entry["workflowDatabaseId"] = json!(workflow_id);
        }
        entry
    };

    // The name-only success, at the same timestamp with the higher run
    // number, must not hide the id-7 failure.
    fixture.set_runs(json!([
        run_for(101, 1, Some(7), "CI", "failure", &fixture.head),
        run_for(102, 99, None, "id:7", "success", &fixture.head),
    ]));
    let red = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = red["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        1,
        "a name-only success must not hide the id-7 failure: {red}"
    );
    assert_eq!(items[0]["refs"]["run_id"], "101", "{red}");

    // Both fail on a fresh head: two distinct items, each keeping its own
    // display name.
    let head = fixture.advance_remote_head();
    fixture.set_runs(json!([
        run_for(201, 1, Some(7), "CI", "failure", &head),
        run_for(202, 99, None, "id:7", "failure", &head),
    ]));
    let red = call(&fixture.runtime, json!({"kind": "ci_red"}));
    let items = red["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "both workflows failed: {red}");
    assert_ne!(items[0]["id"], items[1]["id"], "{red}");
    let mut names: Vec<&str> = items
        .iter()
        .map(|item| item["detail"]["workflow"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["CI", "id:7"], "{red}");
}

/// A wait on `ci_red` wakes with `degraded_changed` when the set of workflows
/// with missing history shrinks but one stays degraded, and keeps waiting
/// while that membership holds.
fn ci_red_wait_wakes_when_degraded_workflow_membership_changes() {
    use orbit_core::app::attention::AttentionWaitStatus;
    let fixture = Fixture::new(true);
    let minted = call_with(
        &fixture.runtime,
        json!({"wait_grant": true}),
        ToolSessionContext {
            effective_capabilities: [McpCapability::Agent].into(),
            ..Default::default()
        },
    );
    let token = minted["wait_grant"]["token"].as_str().unwrap().to_owned();
    let cursor = minted["cursor"]["next"].as_str().unwrap().to_owned();

    let commit_on = |parent: &str, message: &str| {
        let mut command = std::process::Command::new("git");
        command
            .args(["commit-tree", "HEAD^{tree}", "-p", parent, "-m", message])
            .current_dir(&fixture.repo);
        let output = orbit_common::process::run_bounded(
            &mut command,
            orbit_common::fs::git::GIT_LOCAL_TIMEOUT,
        )
        .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let first_head = commit_on(&fixture.head, "first remote head");
    let second_head = commit_on(&first_head, "second remote head");
    git(
        &fixture.repo,
        &["update-ref", "refs/remotes/origin/main", &first_head],
    );

    // A full listing page, so a pending workflow without a completed run in it
    // is reported as missing history. `a_done` turns workflow A green.
    let now = chrono::Utc::now().to_rfc3339();
    let listing = |head: &str, a_done: bool| {
        let mut a = fixture.run(101, if a_done { "success" } else { "" }, &now, head);
        a["workflowName"] = json!("CI-A");
        a["workflowDatabaseId"] = json!(1);
        if !a_done {
            a["status"] = json!("queued");
        }
        let mut b = fixture.run(102, "", &now, head);
        b["workflowName"] = json!("CI-B");
        b["workflowDatabaseId"] = json!(2);
        b["status"] = json!("queued");
        let mut runs = vec![a, b];
        for id in 1..99 {
            let mut other = fixture.run(id, "success", &now, head);
            other["workflowName"] = json!("Other");
            other["workflowDatabaseId"] = json!(3);
            runs.push(other);
        }
        json!(runs)
    };
    fixture.set_runs(listing(&first_head, false));
    std::fs::write(
        fixture.state.join("next-runs.json"),
        serde_json::to_string(&listing(&second_head, true)).unwrap(),
    )
    .unwrap();
    std::fs::write(fixture.state.join("next-head"), &second_head).unwrap();
    // The first `gh run list` after this answers with the current runs, then
    // publishes the next listing and moves the fetched base head, so the
    // following poll reads a refreshed full listing.
    let gh = fixture.repo.parent().unwrap().join("bin/gh");
    let script = format!(
        "#!/bin/sh\nstate='{state}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") case \"$*\" in *--workflow*) echo '[]'; exit 0 ;; esac; cat \"$state/runs.json\"\n    if [ -f \"$state/next-runs.json\" ]; then\n      mv \"$state/next-runs.json\" \"$state/runs.json\"\n      git -C '{repo}' update-ref refs/remotes/origin/main \"$(cat \"$state/next-head\")\"\n    fi ;;\n  *) echo \"fake gh: unsupported: $*\" >&2; exit 2 ;;\nesac\n",
        state = fixture.state.display(),
        repo = fixture.repo.display()
    );
    std::fs::write(&gh, script).unwrap();

    let outcome = wait_with_grant(
        &fixture.runtime,
        &token,
        json!({"since": cursor, "kind": "ci_red"}),
        "20s",
        Some("5s"),
    )
    .unwrap();
    assert_eq!(
        outcome.status,
        AttentionWaitStatus::DegradedChanged,
        "one workflow leaving the degraded set must wake the wait: {:?}",
        outcome.response
    );
    let response = outcome.response.unwrap();
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "{response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert_eq!(degraded.len(), 1, "{response}");
    assert!(
        degraded[0]["message"].as_str().unwrap().contains("CI-B"),
        "{response}"
    );

    // The same membership and no new item keeps waiting to the deadline.
    let cursor = response["cursor"]["next"].as_str().unwrap().to_owned();
    let outcome = wait_with_grant(
        &fixture.runtime,
        &token,
        json!({"since": cursor, "kind": "ci_red"}),
        "6s",
        Some("5s"),
    )
    .unwrap();
    assert_eq!(outcome.status, AttentionWaitStatus::TimedOut);
}

/// A grant-backed `ci_red` wait keeps polling when consecutive provider
/// failures differ only in diagnostic text, and surfaces the latest
/// diagnostic on timeout.
fn ci_red_wait_keeps_polling_when_provider_diagnostic_changes() {
    use orbit_core::app::attention::AttentionWaitStatus;
    let fixture = Fixture::new(true);
    let minted = call_with(
        &fixture.runtime,
        json!({"wait_grant": true}),
        ToolSessionContext {
            effective_capabilities: [McpCapability::Agent].into(),
            ..Default::default()
        },
    );
    let token = minted["wait_grant"]["token"].as_str().unwrap().to_owned();
    let cursor = minted["cursor"]["next"].as_str().unwrap().to_owned();
    // Advance the remote head so the wait's first poll does not reuse the
    // empty run list cached while minting the grant.
    fixture.advance_remote_head();

    let gh = fixture.repo.parent().unwrap().join("bin/gh");
    let script = format!(
        "#!/bin/sh\nstate='{state}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\")\n    n=1\n    if [ -f \"$state/served\" ]; then\n      n=$(($(wc -l < \"$state/served\") + 1))\n    fi\n    marker=\"req-$n\"\n    printf '%s\\n' \"$marker\" >> \"$state/served\"\n    echo \"HTTP 503 Service Unavailable (request=$marker)\" >&2\n    exit 1 ;;\n  *) echo \"fake gh: unsupported: $*\" >&2; exit 2 ;;\nesac\n",
        state = fixture.state.display(),
    );
    std::fs::write(&gh, script).unwrap();

    let outcome = wait_with_grant(
        &fixture.runtime,
        &token,
        json!({"since": cursor, "kind": "ci_red"}),
        "6s",
        Some("5s"),
    )
    .unwrap();
    assert_eq!(
        outcome.status,
        AttentionWaitStatus::TimedOut,
        "diagnostic-only changes in repeated provider failures must keep polling: {:?}",
        outcome.response
    );
    let served: Vec<String> = std::fs::read_to_string(fixture.state.join("served"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        served.len() >= 2,
        "wait must poll at least twice before timing out: {served:?}"
    );
    let response = outcome.response.unwrap();
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "{response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert_eq!(degraded.len(), 1, "{response}");
    assert_eq!(degraded[0]["kind"], "ci_red", "{response}");
    assert_eq!(degraded[0]["code"], "source_unavailable", "{response}");
    assert!(
        degraded[0].get("subject").is_none(),
        "workspace-level provider failure must not carry a workflow subject: {response}"
    );
    let message = degraded[0]["message"].as_str().unwrap();
    let first = &served[0];
    let latest = served.last().unwrap();
    assert_ne!(first, latest, "{served:?}");
    assert!(
        message.contains(latest) && !message.contains(first),
        "timeout must keep the latest diagnostic ({latest}), got: {message}"
    );
}

/// Two workflows sharing one display name use their stable workflow identity
/// when swapping degraded membership, so the wait still wakes with
/// `degraded_changed`.
fn ci_red_wait_wakes_when_same_named_degraded_workflows_swap() {
    use orbit_core::app::attention::AttentionWaitStatus;
    let fixture = Fixture::new(true);
    let minted = call_with(
        &fixture.runtime,
        json!({"wait_grant": true}),
        ToolSessionContext {
            effective_capabilities: [McpCapability::Agent].into(),
            ..Default::default()
        },
    );
    let token = minted["wait_grant"]["token"].as_str().unwrap().to_owned();
    let cursor = minted["cursor"]["next"].as_str().unwrap().to_owned();

    let first_head = fixture.advance_remote_head();
    let second_head = {
        let output = std::process::Command::new("git")
            .args([
                "commit-tree",
                "HEAD^{tree}",
                "-p",
                &first_head,
                "-m",
                "second remote head",
            ])
            .current_dir(&fixture.repo)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(
        &fixture.repo,
        &["update-ref", "refs/remotes/origin/main", &first_head],
    );

    let now = chrono::Utc::now().to_rfc3339();
    let listing = |head: &str, pending_workflow_id: u64| {
        let mut pending = fixture.run(101, "", &now, head);
        pending["workflowName"] = json!("CI");
        pending["workflowDatabaseId"] = json!(pending_workflow_id);
        pending["status"] = json!("queued");
        let mut runs = vec![pending];
        for id in 1..100 {
            let mut other = fixture.run(id, "success", &now, head);
            other["workflowName"] = json!("Other");
            other["workflowDatabaseId"] = json!(3);
            runs.push(other);
        }
        json!(runs)
    };
    fixture.set_runs(listing(&first_head, 1));
    std::fs::write(
        fixture.state.join("next-runs.json"),
        serde_json::to_string(&listing(&second_head, 2)).unwrap(),
    )
    .unwrap();
    std::fs::write(fixture.state.join("next-head"), &second_head).unwrap();

    let gh = fixture.repo.parent().unwrap().join("bin/gh");
    let script = format!(
        "#!/bin/sh\nstate='{state}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") case \"$*\" in *--workflow*) echo '[]'; exit 0 ;; esac; cat \"$state/runs.json\"\n    if [ -f \"$state/next-runs.json\" ]; then\n      mv \"$state/next-runs.json\" \"$state/runs.json\"\n      git -C '{repo}' update-ref refs/remotes/origin/main \"$(cat \"$state/next-head\")\"\n    fi ;;\n  *) echo \"fake gh: unsupported: $*\" >&2; exit 2 ;;\nesac\n",
        state = fixture.state.display(),
        repo = fixture.repo.display()
    );
    std::fs::write(&gh, script).unwrap();

    let outcome = wait_with_grant(
        &fixture.runtime,
        &token,
        json!({"since": cursor, "kind": "ci_red"}),
        "20s",
        Some("5s"),
    )
    .unwrap();
    assert_eq!(
        outcome.status,
        AttentionWaitStatus::DegradedChanged,
        "swapping same-named degraded workflows must wake the wait: {:?}",
        outcome.response
    );
    let response = outcome.response.unwrap();
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "{response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert_eq!(degraded.len(), 1, "{response}");
    assert_eq!(degraded[0]["subject"], "id:2", "{response}");
}

fn call_with_timeouts(
    runtime: &Run,
    input: Value,
    workspace_read_timeout: std::time::Duration,
    ci_source_timeout: std::time::Duration,
) -> Value {
    orbit_core::app::attention::query_with_timeouts_for_test(
        runtime.clone(),
        input,
        &session(),
        workspace_read_timeout,
        ci_source_timeout,
    )
    .unwrap_or_else(|error| panic!("attention call failed: {error}"))
}

fn wait_for_ci_waiters(ws_id: &str, expected: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while orbit_core::app::attention::ci_in_flight_waiter_count_for_test(ws_id) != expected {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {expected} in-flight ci_red waiter(s) on {ws_id}, saw {}",
            orbit_core::app::attention::ci_in_flight_waiter_count_for_test(ws_id)
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn fixture_workspace_id(fixture: &Fixture) -> String {
    call(&fixture.runtime, json!({"kind": "friction_untriaged"}))["filters"]["workspace"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn setup_history_fixture(fixture: &Fixture) {
    let now = chrono::Utc::now().to_rfc3339();
    let mut failing = fixture.run(90, "failure", &now, &fixture.head);
    failing["workflowDatabaseId"] = json!(9);
    failing["workflowName"] = json!("FastCI");
    let mut pending = fixture.run(101, "", &now, &fixture.head);
    pending["status"] = json!("queued");
    pending["workflowDatabaseId"] = json!(7);
    pending["workflowName"] = json!("SlowHistoryCI");
    let mut runs = vec![failing, pending];
    for id in 1..99 {
        let mut other = fixture.run(id, "success", &now, &fixture.head);
        other["workflowDatabaseId"] = json!(8);
        other["workflowName"] = json!("Other");
        runs.push(other);
    }
    fixture.set_runs(json!(runs));
    let mut green_history = fixture.run(77, "success", &now, &fixture.head);
    green_history["workflowDatabaseId"] = json!(7);
    green_history["workflowName"] = json!("SlowHistoryCI");
    std::fs::write(
        fixture.state.join("history.json"),
        serde_json::to_string(&json!([green_history])).unwrap(),
    )
    .unwrap();
}

fn ci_red_longer_budget_waiter_crosses_auth_to_list_boundary() {
    use std::time::{Duration, Instant};
    let fixture = Fixture::new(true);
    let ws_id = fixture_workspace_id(&fixture);
    let release_auth = fixture.state.join("release-auth");
    orbit_common::test_env::create_fixture_fifo(&release_auth).expect("create release-auth FIFO");
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") touch \"$state/auth-started\"; read -r _ < \"$state/release-auth\"; touch \"$state/auth-done\"; exit 0 ;;\n  \"run list\") cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac",
    );

    let short_runtime = fixture.runtime.clone();
    let short_handle = std::thread::spawn(move || {
        call_with_timeouts(
            &short_runtime,
            json!({"kind": "ci_red"}),
            Duration::from_secs(2),
            Duration::from_millis(200),
        )
    });
    fixture.wait_for_marker("auth-started");
    let first = short_handle.join().unwrap();
    let first_msg = first["degraded"][0]["message"].as_str().unwrap();
    assert!(first_msg.contains("phase=auth"), "{first_msg}");
    assert!(!first_msg.contains("in_flight=true"), "{first_msg}");
    wait_for_ci_waiters(&ws_id, 0);

    // A longer-budget caller joining before auth completes must keep the
    // single-flight worker alive past the auth-to-list boundary.
    let long_runtime = fixture.runtime.clone();
    let long_handle = std::thread::spawn(move || {
        call_with_timeouts(
            &long_runtime,
            json!({"kind": "ci_red"}),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
    });
    wait_for_ci_waiters(&ws_id, 1);
    orbit_common::test_env::release_fixture_fifo(
        &release_auth,
        Instant::now() + Duration::from_secs(3),
    )
    .expect("release release-auth FIFO");

    let second = long_handle.join().unwrap();
    assert!(
        second["degraded"].as_array().unwrap().is_empty(),
        "longer-budget waiter must not inherit starter's auth timeout: {second}"
    );
    let items = second["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{second}");
    assert_eq!(items[0]["refs"]["run_id"], "42", "{second}");
    assert_eq!(items[0]["detail"]["freshness"], "live", "{second}");
    assert_eq!(
        fixture.count_calls("auth status"),
        1,
        "longer-budget waiter must reuse the in-flight auth call: {}",
        fixture.calls()
    );
    assert_eq!(
        fixture.count_calls("run list"),
        1,
        "worker must advance to run list for the live waiter: {}",
        fixture.calls()
    );
}

fn ci_red_longer_budget_waiter_crosses_list_to_history_boundary() {
    use std::time::{Duration, Instant};
    let fixture = Fixture::new(true);
    let ws_id = fixture_workspace_id(&fixture);
    let release_list = fixture.state.join("release-list");
    orbit_common::test_env::create_fixture_fifo(&release_list).expect("create release-list FIFO");
    setup_history_fixture(&fixture);
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") case \"$*\" in *--workflow*) touch \"$state/history-started\"; cat \"$state/history.json\" ;; *) touch \"$state/list-started\"; read -r _ < \"$state/release-list\"; touch \"$state/list-done\"; cat \"$state/runs.json\" ;; esac ;;\n  *) exit 2 ;;\nesac",
    );

    let short_runtime = fixture.runtime.clone();
    let short_handle = std::thread::spawn(move || {
        call_with_timeouts(
            &short_runtime,
            json!({"kind": "ci_red"}),
            Duration::from_secs(2),
            Duration::from_millis(200),
        )
    });
    fixture.wait_for_marker("list-started");
    let first = short_handle.join().unwrap();
    let first_msg = first["degraded"][0]["message"].as_str().unwrap();
    assert!(first_msg.contains("phase=list"), "{first_msg}");
    wait_for_ci_waiters(&ws_id, 0);

    // A longer-budget caller joining before initial listing finishes must
    // keep the worker alive through workflow history enrichment.
    let long_runtime = fixture.runtime.clone();
    let long_handle = std::thread::spawn(move || {
        call_with_timeouts(
            &long_runtime,
            json!({"kind": "ci_red"}),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
    });
    wait_for_ci_waiters(&ws_id, 1);
    orbit_common::test_env::release_fixture_fifo(
        &release_list,
        Instant::now() + Duration::from_secs(3),
    )
    .expect("release release-list FIFO");

    let second = long_handle.join().unwrap();
    assert!(
        second["degraded"].as_array().unwrap().is_empty(),
        "longer-budget waiter must receive complete history enrichment: {second}"
    );
    let items = second["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{second}");
    assert_eq!(items[0]["refs"]["run_id"], "90", "{second}");
    assert_eq!(items[0]["detail"]["freshness"], "live", "{second}");
    assert_eq!(
        fixture.count_calls("auth status"),
        1,
        "longer-budget waiter must reuse the in-flight worker: {}",
        fixture.calls()
    );
    assert_eq!(
        fixture.count_calls("--workflow"),
        1,
        "worker must run history enrichment for the live waiter: {}",
        fixture.calls()
    );

    // Complete history result must be cached.
    let cached = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        cached["degraded"].as_array().unwrap().is_empty(),
        "{cached}"
    );
    assert_eq!(
        cached["items"][0]["detail"]["freshness"], "cached",
        "{cached}"
    );
    assert_eq!(fixture.count_calls("auth status"), 1, "{}", fixture.calls());
}

fn ci_red_worker_stops_before_history_when_all_waiters_expired() {
    use std::time::{Duration, Instant};
    let fixture = Fixture::new(true);
    let ws_id = fixture_workspace_id(&fixture);
    let release_list = fixture.state.join("release-list");
    orbit_common::test_env::create_fixture_fifo(&release_list).expect("create release-list FIFO");
    setup_history_fixture(&fixture);
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") case \"$*\" in *--workflow*) touch \"$state/history-started\"; cat \"$state/history.json\" ;; *) touch \"$state/list-started\"; read -r _ < \"$state/release-list\"; touch \"$state/list-done\"; cat \"$state/runs.json\" ;; esac ;;\n  *) exit 2 ;;\nesac",
    );

    let first_runtime = fixture.runtime.clone();
    let first_handle = std::thread::spawn(move || {
        call_with_timeouts(
            &first_runtime,
            json!({"kind": "ci_red"}),
            Duration::from_secs(2),
            Duration::from_millis(200),
        )
    });
    fixture.wait_for_marker("list-started");
    let first = first_handle.join().unwrap();
    let first_msg = first["degraded"][0]["message"].as_str().unwrap();
    assert!(first_msg.contains("phase=list"), "{first_msg}");

    let second = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_millis(100),
    );
    let second_msg = second["degraded"][0]["message"].as_str().unwrap();
    assert!(second_msg.contains("phase=list"), "{second_msg}");
    assert!(second_msg.contains("in_flight=true"), "{second_msg}");
    wait_for_ci_waiters(&ws_id, 0);

    orbit_common::test_env::release_fixture_fifo(
        &release_list,
        Instant::now() + Duration::from_secs(3),
    )
    .expect("release release-list FIFO");
    fixture.wait_for_marker("list-done");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        fixture.count_calls("auth status"),
        1,
        "must not spawn overlapping auth calls: {}",
        fixture.calls()
    );
    assert_eq!(
        fixture.count_calls("--workflow"),
        0,
        "worker must skip history enrichment once every waiter expired: {}",
        fixture.calls()
    );
}

fn ci_red_timeout_distinguishes_delayed_auth_and_prevents_overlap() {
    use std::time::Duration;
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") sleep 0.7; echo done > \"$state/auth-done\"; exit 0 ;;\n  \"run list\") cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac",
    );

    let first = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_millis(200),
    );
    assert!(first["items"].as_array().unwrap().is_empty(), "{first}");
    let degraded = first["degraded"].as_array().unwrap();
    assert_eq!(degraded.len(), 1, "{first}");
    let msg = degraded[0]["message"].as_str().unwrap();
    assert_eq!(degraded[0]["kind"], "ci_red", "{first}");
    assert_eq!(degraded[0]["code"], "source_unavailable", "{first}");
    assert!(msg.contains("phase=auth"), "{msg}");
    assert!(!msg.contains("phase=list"), "{msg}");

    // A second read while the first auth call is still running must wait on
    // the in-flight slot instead of spawning an overlapping provider call.
    let second = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_millis(100),
    );
    let second_msg = second["degraded"][0]["message"].as_str().unwrap();
    assert!(second_msg.contains("phase=auth"), "{second_msg}");
    assert!(second_msg.contains("in_flight=true"), "{second_msg}");
    assert_eq!(
        fixture.count_calls("auth status"),
        1,
        "must not spawn overlapping auth calls: {}",
        fixture.calls()
    );

    fixture.wait_for_marker("auth-done");
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        fixture.count_calls("run list"),
        0,
        "worker must stop before run list once auth exceeded deadline: {}",
        fixture.calls()
    );

    // Next healthy read clears degradation and surfaces current failure.
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac",
    );
    let recovered = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        recovered["degraded"].as_array().unwrap().is_empty(),
        "healthy read must clear degradation: {recovered}"
    );
    let items = recovered["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{recovered}");
    assert_eq!(items[0]["refs"]["run_id"], "42", "{recovered}");
    assert_eq!(items[0]["detail"]["freshness"], "live", "{recovered}");
}

fn ci_red_timeout_distinguishes_delayed_initial_listing() {
    use std::time::Duration;
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") sleep 0.7; echo done > \"$state/list-done\"; cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac",
    );

    let first = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_millis(250),
    );
    assert!(first["items"].as_array().unwrap().is_empty(), "{first}");
    let degraded = first["degraded"].as_array().unwrap();
    assert_eq!(degraded.len(), 1, "{first}");
    let msg = degraded[0]["message"].as_str().unwrap();
    assert!(msg.contains("phase=list"), "{msg}");
    assert!(msg.contains("auth_ms="), "{msg}");
    assert!(
        first["message"]
            .as_str()
            .unwrap()
            .starts_with("No items found; 1 sources could not be read"),
        "unknown CI must not look green: {first}"
    );

    fixture.wait_for_marker("list-done");
    std::thread::sleep(Duration::from_millis(80));
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac",
    );
    let recovered = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        recovered["degraded"].as_array().unwrap().is_empty(),
        "{recovered}"
    );
    assert_eq!(recovered["items"][0]["refs"]["run_id"], "42", "{recovered}");
}

fn ci_red_timeout_distinguishes_slow_history_and_keeps_initial_items() {
    use std::time::Duration;
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    let mut failing = fixture.run(90, "failure", &now, &fixture.head);
    failing["workflowDatabaseId"] = json!(9);
    failing["workflowName"] = json!("FastCI");
    let mut pending = fixture.run(101, "", &now, &fixture.head);
    pending["status"] = json!("queued");
    pending["workflowDatabaseId"] = json!(7);
    pending["workflowName"] = json!("SlowHistoryCI");
    let mut runs = vec![failing, pending];
    for id in 1..99 {
        let mut other = fixture.run(id, "success", &now, &fixture.head);
        other["workflowDatabaseId"] = json!(8);
        other["workflowName"] = json!("Other");
        runs.push(other);
    }
    fixture.set_runs(json!(runs));
    let mut green_history = fixture.run(77, "success", &now, &fixture.head);
    green_history["workflowDatabaseId"] = json!(7);
    green_history["workflowName"] = json!("SlowHistoryCI");
    std::fs::write(
        fixture.state.join("history.json"),
        serde_json::to_string(&json!([green_history])).unwrap(),
    )
    .unwrap();
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") case \"$*\" in *--workflow*) sleep 0.7; echo done > \"$state/history-done\"; cat \"$state/history.json\" ;; *) cat \"$state/runs.json\" ;; esac ;;\n  *) exit 2 ;;\nesac",
    );

    let first = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_millis(250),
    );
    let items = first["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "initial failing run must remain: {first}");
    assert_eq!(items[0]["refs"]["run_id"], "90", "{first}");
    let degraded = first["degraded"].as_array().unwrap();
    assert_eq!(degraded.len(), 1, "{first}");
    assert_eq!(degraded[0]["subject"], "id:7", "{first}");
    let msg = degraded[0]["message"].as_str().unwrap();
    assert!(msg.contains("phase=history"), "{msg}");
    assert!(msg.contains("auth_ms="), "{msg}");
    assert!(msg.contains("list_ms="), "{msg}");
    assert!(msg.contains("history_ms="), "{msg}");
    assert!(msg.contains("timed_out=true"), "{msg}");

    // Wait for the slow history call to exit and verify the next healthy read
    // was not poisoned by caching the incomplete history result.
    fixture.wait_for_marker("history-done");
    std::thread::sleep(Duration::from_millis(80));
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") case \"$*\" in *--workflow*) cat \"$state/history.json\" ;; *) cat \"$state/runs.json\" ;; esac ;;\n  *) exit 2 ;;\nesac",
    );
    let recovered = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        recovered["degraded"].as_array().unwrap().is_empty(),
        "incomplete history timeout must not poison cache: {recovered}"
    );
    let recovered_items = recovered["items"].as_array().unwrap();
    assert_eq!(recovered_items.len(), 1, "{recovered}");
    assert_eq!(recovered_items[0]["refs"]["run_id"], "90", "{recovered}");
}

fn ci_red_partial_and_full_failure_contract_preserves_healthy_items_and_cursor() {
    use std::time::Duration;
    let fixture = Fixture::new(true);
    let blocked_task = task::add_task(
        &fixture.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Blocked task".into(),
            description: "Waiting on operator decision.".into(),
            acceptance_criteria: vec!["Unblock.".into()],
            status: Some(orbit_types::task::TaskStatus::InProgress),
            plan: "Resolve the block.".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let observed = task::final_recovery_revision(fixture.runtime.stored(), &blocked_task).unwrap();
    task::apply_final_recovery(
        &fixture.runtime,
        &task::FinalRecoveryRequest {
            task_id: blocked_task.id.clone(),
            run_id: "jrun-attention-partial-1".into(),
            observed,
            repo_root: fixture.repo.clone(),
            base_ref: "main".into(),
            completion: task::FinalRecoveryCompletion::Review,
            requeue_bound: Default::default(),
        },
        Some(&json!({
            "decision": "escalate",
            "summary": "Blocked with no automatic recovery option."
        })),
    )
    .unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") sleep 0.7; echo done > \"$state/list-done\"; cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac",
    );

    // Partial failure contract: mirrors the supplied Formation 0.6.0 consumer
    // evidence where Orbit returns a healthy blocked item alongside explicit
    // ci_red source_unavailable degradation. Formation fails closed on any
    // degradation; Orbit must preserve both the healthy item and degradation.
    let partial = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": ["blocked", "ci_red"]}),
        Duration::from_secs(2),
        Duration::from_millis(250),
    );
    let partial_items = partial["items"].as_array().unwrap();
    assert_eq!(partial_items.len(), 1, "{partial}");
    assert_eq!(partial_items[0]["kind"], "blocked", "{partial}");
    assert_eq!(
        partial_items[0]["refs"]["task_id"], blocked_task.id,
        "{partial}"
    );
    let blocked_fp = partial_items[0]["fingerprint"].as_str().unwrap().to_owned();
    let degraded = partial["degraded"].as_array().unwrap();
    assert_eq!(degraded.len(), 1, "only ci_red should degrade: {partial}");
    assert_eq!(degraded[0]["kind"], "ci_red", "{partial}");
    assert_eq!(degraded[0]["code"], "source_unavailable", "{partial}");
    assert!(
        degraded[0]["message"]
            .as_str()
            .unwrap()
            .contains("phase=list"),
        "{partial}"
    );
    assert!(
        degraded.iter().all(|d| d["code"] != "source_timeout"),
        "slow CI must not collapse healthy workspace into source_timeout rows: {partial}"
    );
    let cursor_after_partial = partial["cursor"]["next"].as_str().unwrap().to_owned();

    // Recovery read using cursor from the partial failure response:
    // degradation clears, already-seen blocked item stays silent, and the
    // previously unseen ci_red failure surfaces without watch restart.
    fixture.wait_for_marker("list-done");
    std::thread::sleep(Duration::from_millis(80));
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac",
    );
    let recovered = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": ["blocked", "ci_red"], "since": cursor_after_partial}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        recovered["degraded"].as_array().unwrap().is_empty(),
        "{recovered}"
    );
    let recovered_items = recovered["items"].as_array().unwrap();
    assert_eq!(
        recovered_items.len(),
        1,
        "only unseen ci_red failure should appear: {recovered}"
    );
    assert_eq!(recovered_items[0]["kind"], "ci_red", "{recovered}");
    assert_eq!(recovered_items[0]["refs"]["run_id"], "42", "{recovered}");
    let cursor_after_recovery = recovered["cursor"]["next"].as_str().unwrap().to_owned();

    // Repeating the healthy read produces no duplicate incidents.
    let quiet = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": ["blocked", "ci_red"], "since": cursor_after_recovery}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(quiet["degraded"].as_array().unwrap().is_empty(), "{quiet}");
    assert!(quiet["items"].as_array().unwrap().is_empty(), "{quiet}");
    assert_eq!(quiet["counts"]["unchanged"], 2, "{quiet}");

    // Full healthy contract: same blocked item fingerprint as in partial read.
    let full_healthy = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "blocked"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        full_healthy["degraded"].as_array().unwrap().is_empty(),
        "{full_healthy}"
    );
    assert_eq!(
        full_healthy["items"][0]["fingerprint"], blocked_fp,
        "{full_healthy}"
    );

    // Full failure contract: no healthy items, explicit incomplete status.
    fixture.advance_remote_head();
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") sleep 0.7; echo done > \"$state/auth-done\"; exit 0 ;;\n  *) exit 2 ;;\nesac",
    );
    let full_failure = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_millis(200),
    );
    assert!(
        full_failure["items"].as_array().unwrap().is_empty(),
        "{full_failure}"
    );
    assert_eq!(
        full_failure["degraded"][0]["code"], "source_unavailable",
        "{full_failure}"
    );
    assert!(
        full_failure["message"]
            .as_str()
            .unwrap()
            .starts_with("No items found; 1 sources could not be read"),
        "{full_failure}"
    );
    fixture.wait_for_marker("auth-done");
}

fn ci_red_preserves_stale_same_head_with_explicit_freshness_and_never_substitutes_other_head() {
    use std::time::Duration;
    let fixture = Fixture::new(true);
    let now = chrono::Utc::now().to_rfc3339();
    fixture.set_runs(json!([fixture.run(42, "failure", &now, &fixture.head)]));

    let initial = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        initial["degraded"].as_array().unwrap().is_empty(),
        "{initial}"
    );
    assert_eq!(initial["items"].as_array().unwrap().len(), 1, "{initial}");
    assert_eq!(
        initial["items"][0]["detail"]["freshness"], "live",
        "{initial}"
    );
    let fp = initial["items"][0]["fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    let cursor = initial["cursor"]["next"].as_str().unwrap().to_owned();
    let ws_id = initial["filters"]["workspace"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Expire cache and inject a provider error carrying a fake GitHub token.
    orbit_core::app::attention::expire_ci_cache_for_test(&ws_id);
    let secret = format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz1234567890");
    fixture.write_gh_script(&format!(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") echo \"HTTP 503 failed bearer={secret}\" >&2; exit 1 ;;\n  *) exit 2 ;;\nesac"
    ));

    let degraded_stale = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    let degraded = degraded_stale["degraded"].as_array().unwrap();
    assert_eq!(degraded.len(), 1, "{degraded_stale}");
    let msg = degraded[0]["message"].as_str().unwrap();
    assert!(
        !msg.contains(&secret),
        "secret must be redacted from diagnostic: {msg}"
    );
    assert!(msg.contains("phase=list"), "{msg}");
    assert!(
        msg.contains("preserved stale cached evidence for current head"),
        "{msg}"
    );
    let items = degraded_stale["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{degraded_stale}");
    assert_eq!(
        items[0]["fingerprint"], fp,
        "stale same-head evidence must keep fingerprint stable: {degraded_stale}"
    );
    assert_eq!(
        items[0]["detail"]["freshness"], "stale_cached",
        "{degraded_stale}"
    );
    assert_eq!(
        items[0]["detail"]["refresh_incomplete"], true,
        "{degraded_stale}"
    );
    assert!(
        items[0]["detail"]["cached_at"].as_str().is_some(),
        "{degraded_stale}"
    );
    assert!(
        items[0]["detail"]["cache_age_seconds"].as_u64().unwrap() >= 60,
        "{degraded_stale}"
    );

    // Next healthy read clears degradation without duplicating the item.
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") cat \"$state/runs.json\" ;;\n  *) exit 2 ;;\nesac",
    );
    let recovered_delta = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red", "since": cursor}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        recovered_delta["degraded"].as_array().unwrap().is_empty(),
        "{recovered_delta}"
    );
    assert!(
        recovered_delta["items"].as_array().unwrap().is_empty(),
        "already-seen failure must not duplicate on recovery: {recovered_delta}"
    );
    let recovered_full = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        recovered_full["degraded"].as_array().unwrap().is_empty(),
        "{recovered_full}"
    );
    assert_eq!(
        recovered_full["items"][0]["detail"]["freshness"], "cached",
        "immediate follow-up reads from the refreshed cache: {recovered_full}"
    );
    assert!(
        recovered_full["items"][0]["detail"]["cached_at"]
            .as_str()
            .is_some(),
        "{recovered_full}"
    );
    assert!(
        recovered_full["items"][0]["detail"]["cache_age_seconds"]
            .as_u64()
            .is_some(),
        "{recovered_full}"
    );

    // Advancing the remote head invalidates prior-head evidence: on failure,
    // no stale run from the old head may be substituted as current.
    fixture.advance_remote_head();
    fixture.write_gh_script(
        "printf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${2:-}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") echo \"HTTP 503 unavailable\" >&2; exit 1 ;;\n  *) exit 2 ;;\nesac",
    );
    let other_head = call_with_timeouts(
        &fixture.runtime,
        json!({"kind": "ci_red"}),
        Duration::from_secs(2),
        Duration::from_secs(2),
    );
    assert!(
        other_head["items"].as_array().unwrap().is_empty(),
        "old-head CI must never substitute for a newer head: {other_head}"
    );
    assert_eq!(
        other_head["degraded"][0]["code"], "source_unavailable",
        "{other_head}"
    );
}

crate::scenario_table!(
    attention_provider,
    replica_owner_only_candidate_reads_are_silent_and_make_no_provider_call,
    replica_direct_reads_identify_owner_only_sources_without_provider_call,
    ci_red_lists_newest_failed_run_on_head,
    ci_red_since_source_names_the_timestamp_used,
    ci_red_exclude_kind_makes_no_provider_call,
    ci_red_missing_auth_degrades_without_failing,
    ci_red_ignores_a_failed_run_on_a_stale_head,
    ci_red_folds_into_existing_repair_task,
    ci_red_pending_commit_skips_repair_lookup_and_preserves_journal,
    ci_red_reports_remote_head_when_local_behind,
    ci_red_ignores_retained_failure_on_stale_local_head,
    ci_red_advancing_remote_head_invalidates_cache,
    ci_red_unavailable_base_head_degrades,
    ci_red_survives_a_pending_run_on_a_newer_base_head,
    ci_red_degrades_when_full_page_omits_pending_workflow_history,
    ci_red_recovers_filtered_workflow_history,
    ci_red_uses_workflow_run_order_when_created_at_ties,
    ci_red_keeps_same_named_workflows_apart,
    ci_red_keeps_id_workflow_apart_from_name_spelling_its_key,
    ci_red_wait_wakes_when_degraded_workflow_membership_changes,
    ci_red_wait_keeps_polling_when_provider_diagnostic_changes,
    ci_red_wait_wakes_when_same_named_degraded_workflows_swap,
    ci_red_longer_budget_waiter_crosses_auth_to_list_boundary,
    ci_red_longer_budget_waiter_crosses_list_to_history_boundary,
    ci_red_worker_stops_before_history_when_all_waiters_expired,
    ci_red_timeout_distinguishes_delayed_auth_and_prevents_overlap,
    ci_red_timeout_distinguishes_delayed_initial_listing,
    ci_red_timeout_distinguishes_slow_history_and_keeps_initial_items,
    ci_red_partial_and_full_failure_contract_preserves_healthy_items_and_cursor,
    ci_red_preserves_stale_same_head_with_explicit_freshness_and_never_substitutes_other_head,
    ci_red_keeps_stranded_repair_visible_on_a_newer_run,
    ci_red_omits_stranded_repair_when_matching_host_is_live_or_task_is_young,
    ci_red_does_not_attach_a_repair_for_another_workflow,
    ci_red_newer_non_stranded_repair_does_not_shadow_stranded_alert,
    ci_red_lookup_keeps_run_then_newest_precedence_without_stranded,
    friction_untriaged_lists_only_open,
);
