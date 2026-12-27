//! `ci_red` and `friction_untriaged` at the public `orbit.attention` boundary.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::attention::{AttentionWaitOutcome, AttentionWaitStatus};
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_types::record::FrictionStatus;
use orbit_types::task::{Task, TaskStatus};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::attention_wait::wait_with_grant;

const AUTH_OK: &str = "exit 0";

/// `run list` arm serving `history.json` to per-workflow reads, else `runs.json`.
const SERVE: &str = "case \"$*\" in *--workflow*) cat \"$state/history.json\" ;; \
                     *) cat \"$state/runs.json\" ;; esac";

/// The list entries of an attention response.
trait Answer {
    fn items(&self) -> &[Value];
    fn degraded(&self) -> &[Value];
}

impl Answer for Value {
    fn items(&self) -> &[Value] {
        self["items"]
            .as_array()
            .unwrap_or_else(|| panic!("no items: {self}"))
    }

    fn degraded(&self) -> &[Value] {
        self["degraded"]
            .as_array()
            .unwrap_or_else(|| panic!("no degraded: {self}"))
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    runtime: Run,
    repo: PathBuf,
    head: String,
    state: PathBuf,
    now: String,
}

impl Fixture {
    fn new(auth_ok: bool) -> Self {
        crate::scenarios::require_isolated_mutable_fixture("attention_provider::Fixture::new");
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let (global, workspace) = seed_roots(root.path());
        let repo = root.path().join("repo");
        let state = root.path().join("gh-state");
        std::fs::create_dir_all(&state).unwrap();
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
        let head = git(&repo, &["rev-parse", "HEAD"]);
        // The fetched remote-tracking ref starts at the local head; a
        // scenario advances it to model a fetched base moving ahead.
        git(&repo, &["update-ref", "refs/remotes/origin/main", &head]);
        // Fake `gh` first on PATH for this isolated scenario process.
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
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
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let fixture = Self {
            _root: root,
            runtime,
            repo,
            head,
            state,
            now: chrono::Utc::now().to_rfc3339(),
        };
        fixture.script_gh(if auth_ok { AUTH_OK } else { "exit 1" }, SERVE);
        fixture
    }

    /// An authenticated fixture whose head has the standard failed run 42.
    fn failing() -> Self {
        let fixture = Self::new(true);
        fixture.fail_head(42, &fixture.head);
        fixture
    }

    /// Serve one run, `id`, failed just now on `sha`.
    fn fail_head(&self, id: u64, sha: &str) {
        self.set_runs(json!([self.run_now(id, "failure", sha)]));
    }

    fn ci_red(&self) -> Value {
        call(&self.runtime, json!({"kind": "ci_red"}))
    }

    /// A new commit with the head tree on `parent`, moving no ref.
    fn commit_on(&self, parent: &str, message: &str) -> String {
        let args = ["commit-tree", "HEAD^{tree}", "-p", parent, "-m", message];
        git(&self.repo, &args)
    }

    fn set_remote_head(&self, sha: &str) {
        git(&self.repo, &["update-ref", "refs/remotes/origin/main", sha]);
    }

    /// Advance only the remote-tracking base ref to a new commit on top
    /// of the current head, leaving the local base branch behind.
    fn advance_remote_head(&self) -> String {
        let advanced = self.commit_on("HEAD", "advance remote base");
        self.set_remote_head(&advanced);
        advanced
    }

    /// Advance the local and remote base together, so each advance chains
    /// on the previous one and every head is distinct.
    fn advance_base(&self) -> String {
        let head = self.advance_remote_head();
        git(&self.repo, &["update-ref", "refs/heads/main", &head]);
        head
    }

    /// Replace fake `gh` with one whose `auth status` and `run list` arms run
    /// the given shell.
    fn script_gh(&self, auth: &str, list: &str) {
        let gh = self.repo.parent().unwrap().join("bin/gh");
        let script = format!(
            "#!/bin/sh\nstate='{}'\nprintf '%s\\n' \"$*\" >> \"$state/calls\"\ncase \"$1 ${{2:-}}\" in\n  \"auth status\") {auth} ;;\n  \"run list\") {list} ;;\n  *) echo \"fake gh: unsupported: $*\" >&2; exit 2 ;;\nesac\n",
            self.state.display()
        );
        std::fs::write(&gh, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// Wait for a slow fake `gh` call to leave marker `name`.
    fn wait_for_marker(&self, name: &str) {
        let path = self.state.join(name);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !path.exists() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for marker {name}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn count_calls(&self, needle: &str) -> usize {
        self.calls()
            .lines()
            .filter(|line| line.contains(needle))
            .count()
    }

    fn write_state(&self, name: &str, body: &str) {
        std::fs::write(self.state.join(name), body).unwrap();
    }

    fn set_runs(&self, runs: Value) {
        self.write_state("runs.json", &runs.to_string());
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

    fn run_now(&self, id: u64, conclusion: &str, sha: &str) -> Value {
        self.run(id, conclusion, &self.now, sha)
    }

    /// A run that has not completed, in `status`.
    fn unfinished(&self, id: u64, status: &str, updated: &str, sha: &str) -> Value {
        with(self.run(id, "", updated, sha), json!({"status": status}))
    }

    /// Pad `runs` with green runs carrying `filler` up to a full 100-run page.
    fn full_page(&self, mut runs: Vec<Value>, sha: &str, filler: Value) -> Value {
        for id in 1..=(100 - runs.len() as u64) {
            runs.push(with(self.run_now(id, "success", sha), filler.clone()));
        }
        json!(runs)
    }
}

/// A provider phase that outlives the caller's budget.
struct SlowPhase {
    name: &'static str,
    auth: &'static str,
    list: &'static str,
    budget_ms: u64,
    /// Marker the slow call leaves when it finishes.
    done: &'static str,
    /// Serve the full page with pending history instead of failed run 42.
    history: bool,
    /// Space-separated needles the diagnostic must carry.
    diagnostic: &'static str,
}

fn session() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    }
}

fn call(runtime: &Run, input: Value) -> Value {
    call_with(runtime, input, session())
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

/// A query with a `ci_ms` provider budget; the workspace read gets at least 2s.
fn timed(runtime: &Run, input: Value, ci_ms: u64) -> Value {
    orbit_core::app::attention::query_with_timeouts_for_test(
        runtime.clone(),
        input,
        &session(),
        Duration::from_millis(ci_ms.max(2000)),
        Duration::from_millis(ci_ms),
    )
    .unwrap_or_else(|error| panic!("attention call failed: {error}"))
}

/// The single item of `response`, which must report run `run_id`.
#[track_caller]
fn only_item(response: &Value, run_id: &str, why: &str) -> Value {
    let items = response.items();
    assert_eq!(items.len(), 1, "{why}: {response}");
    assert_eq!(items[0]["refs"]["run_id"], run_id, "{why}: {response}");
    items[0].clone()
}

#[track_caller]
fn assert_no_items(response: &Value, why: &str) {
    assert!(response.items().is_empty(), "{why}: {response}");
}

#[track_caller]
fn assert_healthy(response: &Value, why: &str) {
    assert!(response.degraded().is_empty(), "{why}: {response}");
}

/// Some `ci_red` entry is `source_unavailable` with `needle` in its message.
#[track_caller]
fn assert_unavailable(response: &Value, needle: &str, why: &str) {
    let found = response.degraded().iter().any(|entry| {
        entry["kind"] == "ci_red"
            && entry["code"] == "source_unavailable"
            && entry["message"]
                .as_str()
                .is_some_and(|message| message.contains(needle))
    });
    assert!(found, "{why}: {response}");
}

fn message_of(response: &Value) -> &str {
    response["degraded"][0]["message"].as_str().unwrap()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap().to_owned()
}

fn minutes_ago(minutes: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339()
}

/// `run` with each member of `fields` replaced.
fn with(mut run: Value, fields: Value) -> Value {
    for (key, value) in fields.as_object().unwrap() {
        run[key] = value.clone();
    }
    run
}

fn add_friction(runtime: &Run, title: &str, status: FrictionStatus) -> String {
    use orbit_store::contract::FrictionAddParams;
    let store = orbit_core::runtime::stored::friction::store_for(runtime.stored()).unwrap();
    store
        .add(FrictionAddParams {
            actor: None,
            model: "test".into(),
            title: Some(title.into()),
            body: format!("{title} body"),
            tags: vec!["other".into()],
            status,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: chrono::Utc::now(),
        })
        .unwrap()
        .record
        .id
}

/// Run `git` in `repo` under the local deadline; returns its trimmed stdout.
fn git(repo: &Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    command.args(args).current_dir(repo);
    let timeout = orbit_common::fs::git::GIT_LOCAL_TIMEOUT;
    let output = orbit_common::process::run_bounded(&mut command, timeout).unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Global and workspace roots under `root`, with an empty workspace config.
fn seed_roots(root: &Path) -> (PathBuf, PathBuf) {
    let global = root.join("home/.orbit");
    let workspace = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("config.toml"), "").unwrap();
    (global, workspace)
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

/// A `CI` repair whose creation identity names run `run_id` at the fixture head.
fn repair_params(fixture: &Fixture, run_id: u64) -> task::TaskAddParams {
    task::TaskAddParams {
        title: "Repair CI".into(),
        description: "Repair.".into(),
        acceptance_criteria: vec!["CI green.".into()],
        status: Some(TaskStatus::Proposed),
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
                    run_id: run_id.to_string(),
                    job_id: "1".into(),
                    checkout: fixture.head.clone(),
                }],
            },
        )),
        ..Default::default()
    }
}

/// A `ci-failure-sweep` repair whose immutable creation identity records only
/// `recorded_run` of workflow `CI` on `main`, created `age` ago. A `proposed`
/// one is open but never stranded (stranding requires `backlog`); backdating it
/// keeps the newest-first listing order deterministic.
fn add_sweep_repair(
    fixture: &Fixture,
    status: TaskStatus,
    os_tag: Option<&str>,
    recorded_run: u64,
    age: chrono::Duration,
) -> Task {
    let mut params = repair_params(fixture, recorded_run);
    params.status = Some(status);
    params.tags = std::iter::once("ci-failure-sweep")
        .chain(os_tag)
        .map(str::to_owned)
        .collect();
    let Some(orbit_types::task::TaskDecision::CiFailureIdentity(identity)) =
        &mut params.creation_decision
    else {
        unreachable!("repair_params records a CI failure identity");
    };
    identity.checks = vec![orbit_types::task::CiFailureCheck {
        branch: "main".into(),
        workflow: "CI".into(),
        job: "build".into(),
        run_id: recorded_run,
        job_id: 1,
        created_at: chrono::Utc::now() - age,
    }];
    let task = task::add_task(&fixture.runtime, params).unwrap();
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

fn ci_red_pending_commit_skips_repair_lookup_and_preserves_journal() {
    const JOURNAL: &str = "attention-ci-pending-1";
    let fixture = Fixture::failing();
    let task = task::add_task(&fixture.runtime, repair_params(&fixture, 42)).unwrap();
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
                rusqlite::params![JOURNAL, workspace_id, task.id, fixture.now],
            )
            .unwrap();
    }
    assert_eq!(
        journal_state(&fixture.runtime, JOURNAL).as_deref(),
        Some("prepared")
    );
    let before = task::observe_task_metadata(fixture.runtime.stored()).unwrap();
    assert!(task::inspect_execution_claims(fixture.runtime.stored()).is_err());

    // Fresh and cached provider reads alike: the CI evidence is reported,
    // the repair-task association degrades explicitly, and neither the
    // journal nor task/claim state is settled by the query.
    for attempt in ["fresh", "cached"] {
        let calls_before = fixture.calls();
        let response = fixture.ci_red();
        let item = only_item(&response, "42", attempt);
        assert!(
            item["refs"].get("task_id").is_none(),
            "{attempt}: pending lookup must not link a repair task: {response}"
        );
        assert_eq!(
            item["next"]["tool"], "github.run.view",
            "{attempt}: {response}"
        );
        let why = format!("{attempt}: repair lookup must degrade explicitly");
        assert_unavailable(&response, "pending commit", &why);
        assert_eq!(
            journal_state(&fixture.runtime, JOURNAL).as_deref(),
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
        journal_state(&fixture.runtime, JOURNAL).as_deref(),
        Some("aborted"),
        "an ordinary history read aborts the prepared journal row"
    );
    let item = only_item(&fixture.ci_red(), "42", "settled");
    assert_eq!(item["refs"]["task_id"], task.id, "{item}");
    assert_eq!(item["next"]["tool"], "orbit.task.show", "{item}");
    assert_eq!(item["severity"], "high", "{item}");
}

fn ci_red_lists_newest_failed_run_on_head() {
    let fixture = Fixture::new(true);
    // An older failure that a newer success on the same workflow and head
    // supersedes is not red.
    fixture.set_runs(json!([
        fixture.run(41, "failure", &minutes_ago(200 * 60), &fixture.head),
        fixture.run(42, "success", &minutes_ago(100 * 60), &fixture.head),
    ]));
    let superseded = fixture.ci_red();
    assert_no_items(&superseded, "an older failure survived a newer success");

    // Advancing the base head invalidates the CI run cache the first read
    // filled. Here an older success sits beneath a newer failure: only the
    // failure surfaces.
    let head = fixture.advance_remote_head();
    fixture.set_runs(json!([
        fixture.run(44, "failure", &minutes_ago(100 * 60), &head),
        fixture.run(43, "success", &minutes_ago(200 * 60), &head),
    ]));
    let item = only_item(&fixture.ci_red(), "44", "newest failure");
    assert_eq!(item["kind"], "ci_red");
    assert_eq!(
        item["severity"], "critical",
        "both age thresholds passed: {item}"
    );
    assert_eq!(item["next"]["tool"], "github.run.view");
    assert!(item["fingerprint"].as_str().unwrap().starts_with("fp_"));
}

/// `detail.since_source` names the timestamp `since` was taken from: the
/// run's `updated_at` when usable, otherwise its `created_at`.
fn ci_red_since_source_names_the_timestamp_used() {
    let fixture = Fixture::new(true);
    let instant = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap();
    // The projection passes a missing `updatedAt` through as null, so the
    // onset falls back to the creation time and the label must say so. A
    // usable update time keeps updated_at provenance and wins over creation.
    for (run_id, updated) in [(42, None), (43, Some(minutes_ago(5 * 60)))] {
        let head = match updated {
            Some(_) => fixture.advance_remote_head(),
            None => fixture.head.clone(),
        };
        let created = minutes_ago(30 * 60);
        let run = fixture.run(run_id, "failure", &created, &head);
        fixture.set_runs(json!([with(run, json!({"updatedAt": updated}))]));
        let item = only_item(&fixture.ci_red(), &run_id.to_string(), "since");
        let (source, since) = match &updated {
            Some(updated) => ("updated_at", updated),
            None => ("created_at", &created),
        };
        assert_eq!(item["detail"]["since_source"], source, "{item}");
        assert_eq!(
            instant(item["since"].as_str().unwrap()),
            instant(since),
            "{item}"
        );
    }
}

fn ci_red_exclude_kind_makes_no_provider_call() {
    let fixture = Fixture::failing();
    let response = call(
        &fixture.runtime,
        json!({"kind": ["pilot_warning"], "exclude_kind": ["ci_red"]}),
    );
    assert!(response.items().iter().all(|i| i["kind"] != "ci_red"));
    assert_eq!(
        fixture.calls(),
        "",
        "--exclude-kind ci_red must skip the provider read"
    );
    // Explicit ci_red does call the provider.
    let _ = fixture.ci_red();
    assert!(
        fixture.calls().contains("run list"),
        "calls: {}",
        fixture.calls()
    );
}

fn ci_red_reports_no_item_without_a_current_head_failure() {
    type Change = fn(&Fixture);
    let keep: Change = |_| {};
    let drop_head: Change = |f| {
        drop(git(
            &f.repo,
            &["update-ref", "-d", "refs/remotes/origin/main"],
        ))
    };
    let advance: Change = |f| drop(f.advance_remote_head());
    // (case, provider authenticated, base change, run on a foreign sha, degrades)
    let cases = [
        ("missing auth", false, keep, false, true),
        ("unavailable base head", true, drop_head, false, true),
        ("failure on another head", true, keep, true, false),
        ("stale local head", true, advance, false, false),
    ];
    for (name, auth_ok, change, foreign_sha, degrades) in cases {
        let fixture = Fixture::new(auth_ok);
        change(&fixture);
        let foreign = "0".repeat(40);
        let sha = if foreign_sha { &foreign } else { &fixture.head };
        fixture.fail_head(42, sha);
        let response = fixture.ci_red();
        assert_no_items(&response, name);
        if degrades {
            assert_unavailable(&response, "", name);
        }
    }
}

/// The `os:` tag no host of this test's platform serves, and the one it serves.
fn foreign_and_local_os_tags() -> (&'static str, &'static str) {
    if cfg!(target_os = "macos") {
        ("os:linux", "os:macos")
    } else {
        ("os:macos", "os:linux")
    }
}

fn only_ci_red_item(fixture: &Fixture) -> Value {
    let response = fixture.ci_red();
    assert_eq!(response.items().len(), 1, "{response}");
    response.items()[0].clone()
}

#[track_caller]
fn assert_unstranded(item: &Value, why: &str) {
    let stranded = item["detail"].get("os_stranded_repair");
    assert!(stranded.is_none(), "{why}: {item}");
}

/// The stranded repair every assertion below expects on the item.
#[track_caller]
fn assert_stranded_repair_item(item: &Value, stranded_id: &str) {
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

/// The repair's creation identity names run 41; the base now fails under run
/// 42. An aged `os:` repair of that workflow that no live host of its OS can
/// start stays visible on the newer run. The association must not invent a
/// stranded repair for a live host or a young task, nor cross workflows.
fn ci_red_newer_run_association_flags_only_stranded_repairs() {
    let (foreign, local) = foreign_and_local_os_tags();
    let (aged, young) = (chrono::Duration::hours(2), chrono::Duration::minutes(5));
    // (case, failing workflow, repair os tag, repair age, names task, stranded)
    let cases = [
        ("no live matching-OS host", "CI", foreign, aged, true, true),
        ("live matching-OS host", "CI", local, aged, true, false),
        ("not yet stranded", "CI", foreign, young, true, false),
        ("another workflow", "Other", foreign, aged, false, false),
    ];
    for (name, workflow, tag, age, names_task, is_stranded) in cases {
        let fixture = Fixture::new(true);
        let run = fixture.run_now(42, "failure", &fixture.head);
        fixture.set_runs(json!([with(run, json!({"workflowName": workflow}))]));
        let task = add_sweep_repair(&fixture, TaskStatus::Backlog, Some(tag), 41, age);
        let item = only_ci_red_item(&fixture);
        assert_eq!(item["refs"]["run_id"], "42", "{name}: {item}");
        if is_stranded {
            assert_stranded_repair_item(&item, &task.id);
            let required = &item["detail"]["os_stranded_repair"]["required_os"];
            assert_eq!(*required, json!([&tag[3..]]), "{name}: {item}");
            continue;
        }
        assert_unstranded(&item, name);
        assert!(
            !item["reason"].as_str().unwrap().contains("waits for"),
            "{name}: {item}"
        );
        if names_task {
            assert_eq!(item["refs"]["task_id"], task.id, "{name}: {item}");
            assert_eq!(item["next"]["tool"], "orbit.task.show", "{name}: {item}");
        } else {
            assert!(item["refs"].get("task_id").is_none(), "{name}: {item}");
            assert_eq!(item["next"]["tool"], "github.run.view", "{name}: {item}");
        }
    }
}

/// A newer non-stranded open repair for the same `(branch, workflow)` must
/// not shadow an aged OS-stranded backlog repair: the stranded repair stays
/// attached both when the newer task names the failing run by `run_id` and
/// on a later run matched via `(branch, workflow)`.
fn ci_red_newer_non_stranded_repair_does_not_shadow_stranded_alert() {
    let fixture = Fixture::failing();
    // Newer proposed repair naming the failing run: open and non-stranded,
    // so the item starts without stranded state.
    let zero = chrono::Duration::zero();
    let newer = add_sweep_repair(&fixture, TaskStatus::Proposed, None, 42, zero);
    let unstranded = only_ci_red_item(&fixture);
    assert_eq!(unstranded["refs"]["task_id"], newer.id, "{unstranded}");
    assert_unstranded(&unstranded, "newer repair only");
    assert_eq!(
        unstranded["next"]["tool"], "orbit.task.show",
        "{unstranded}"
    );
    // Aged stranded backlog repair for the same `(branch, workflow)`,
    // recorded against the earlier run. Backdated, so the newest-first
    // listing still visits the newer repair first.
    let (foreign, _) = foreign_and_local_os_tags();
    let age = chrono::Duration::hours(2);
    let stranded = add_sweep_repair(&fixture, TaskStatus::Backlog, Some(foreign), 41, age);
    // The failing run names the newer task by run id, yet the stranded
    // repair wins — and its presence changes the fingerprint.
    let item = only_ci_red_item(&fixture);
    assert_eq!(item["refs"]["run_id"], "42", "{item}");
    assert_stranded_repair_item(&item, &stranded.id);
    assert_ne!(
        item["fingerprint"], unstranded["fingerprint"],
        "os_stranded_repair must feed the fingerprint: {item}"
    );
    // A subsequent failing run no task names still resolves via
    // `(branch, workflow)` to the stranded repair.
    fixture.fail_head(43, &fixture.advance_remote_head());
    let later = only_ci_red_item(&fixture);
    assert_eq!(later["refs"]["run_id"], "43", "{later}");
    assert_stranded_repair_item(&later, &stranded.id);
}

/// With no stranded repair in play, the lookup keeps its precedence: a
/// `run_id` match wins over the workflow index, and the newest open repair
/// wins the workflow index.
fn ci_red_lookup_keeps_run_then_newest_precedence_without_stranded() {
    let fixture = Fixture::failing();
    let proposed = |run_id, minutes| {
        let age = chrono::Duration::minutes(minutes);
        add_sweep_repair(&fixture, TaskStatus::Proposed, None, run_id, age)
    };
    let older = proposed(41, 10);
    let newer = proposed(42, 0);
    let expect = |run_id: &str, task_id: &str| {
        let item = only_ci_red_item(&fixture);
        assert_eq!(item["refs"]["run_id"], run_id, "{item}");
        assert_eq!(item["refs"]["task_id"], task_id, "{item}");
        assert_unstranded(&item, run_id);
        item
    };
    // The failing run names the newer task by run id.
    let item = expect("42", &newer.id);
    assert_eq!(item["next"]["tool"], "orbit.task.show", "{item}");
    // A later run no task names falls back to the workflow index, where the
    // newest open repair wins.
    let head = fixture.advance_remote_head();
    fixture.fail_head(43, &head);
    expect("43", &newer.id);
    // A failing run naming the older task still resolves by run id. Commit
    // on the previous head: a same-second advance from the local head would
    // reproduce its sha and the CI cache would survive it.
    let distinct = fixture.commit_on(&head, "third remote head");
    fixture.set_remote_head(&distinct);
    fixture.fail_head(41, &distinct);
    expect("41", &older.id);
}

fn friction_untriaged_lists_only_open() {
    crate::scenarios::require_isolated_mutable_fixture(
        "attention_provider::friction_untriaged_lists_only_open",
    );
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let (global, workspace) = seed_roots(root.path());
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let open = add_friction(&runtime, "Open friction", FrictionStatus::Open);
    add_friction(&runtime, "Triaged friction", FrictionStatus::Triaged);
    let response = call(&runtime, json!({"kind": "friction_untriaged"}));
    let items = response.items();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(items[0]["refs"]["friction_id"], open);
    assert_eq!(items[0]["severity"], "low");
    assert_eq!(items[0]["next"]["tool"], "orbit.friction");
    assert_eq!(items[0]["next"]["input"]["action"], "update");
    assert_eq!(items[0]["next"]["input"]["status"], "triaged");
}

fn replica_reads_of_owner_only_sources_make_no_provider_call() {
    let fixture = Fixture::failing();
    let friction_id = add_friction(&fixture.runtime, "Open friction", FrictionStatus::Open);
    let replica = orbit_core::runtime::with_coordination_write_owner(
        fixture.runtime.clone(),
        Some("hm_owner".into()),
    );
    let both = json!({"kind": ["ci_red", "friction_untriaged"]});

    // A direct read identifies the owner-only sources.
    let direct = call(&replica, both.clone());
    assert_eq!(direct["items"], json!([]), "{direct}");
    for kind in ["ci_red", "friction_untriaged"] {
        let entry = direct
            .degraded()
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
        "direct replica read must not call the provider"
    );
    // A candidate read is silent.
    let candidate = call_with(
        &replica,
        with(both.clone(), json!({"candidate_read": true})),
        ToolSessionContext {
            mcp_client_name: Some("orbit-federated-mux".into()),
            ..session()
        },
    );
    assert_eq!(candidate["items"], json!([]), "{candidate}");
    assert_eq!(candidate["degraded"], json!([]), "{candidate}");
    assert_eq!(
        fixture.calls(),
        "",
        "replica candidate read must not call the provider"
    );
    // The owner still reports both sources.
    let owner = call(&fixture.runtime, both);
    let items = owner.items();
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

fn ci_red_advancing_remote_head_invalidates_cache() {
    let fixture = Fixture::failing();
    only_item(&fixture.ci_red(), "42", "first read");
    // The fetched base moves ahead of the local branch.
    let remote_head = fixture.advance_remote_head();
    assert_ne!(remote_head, fixture.head);
    fixture.fail_head(43, &remote_head);
    let item = only_item(&fixture.ci_red(), "43", "advanced head");
    assert_eq!(item["detail"]["reported_head_sha"], remote_head);
}

fn ci_red_survives_a_pending_run_on_a_newer_base_head() {
    // Reproduces a base that keeps landing while red: completed failures on
    // older heads and a pending run on the newest head. The red result must
    // not vanish behind the pending run; a newer green completion clears it.
    let fixture = Fixture::new(true);
    let older = fixture.head.clone();
    let middle = fixture.advance_base();
    let newest = fixture.advance_base();
    let older_failures = [
        fixture.run(52, "failure", &minutes_ago(5), &middle),
        fixture.run(51, "failure", &minutes_ago(9), &older),
    ];
    let pending = fixture.unfinished(53, "in_progress", &minutes_ago(1), &newest);
    fixture.set_runs(json!([pending, older_failures[0], older_failures[1]]));
    let response = fixture.ci_red();
    let item = only_item(&response, "52", "red base behind a pending head");
    assert_eq!(item["detail"]["reported_head_sha"], middle, "{response}");

    // A newer head whose run completed green clears the red result, even
    // while the head after it is pending.
    let pending_head = fixture.advance_base();
    fixture.set_runs(json!([
        fixture.unfinished(54, "queued", &minutes_ago(0), &pending_head),
        fixture.run(53, "success", &minutes_ago(1), &newest),
        older_failures[0],
        older_failures[1],
    ]));
    assert_no_items(&fixture.ci_red(), "a newer green completion must clear");
}

fn ci_red_degrades_when_full_page_omits_pending_workflow_history() {
    let fixture = Fixture::new(true);
    let pending = fixture.unfinished(101, "queued", &fixture.now, &fixture.head);
    let other = json!({"workflowName": "Other"});
    fixture.set_runs(fixture.full_page(vec![pending], &fixture.head, other));
    assert_unavailable(&fixture.ci_red(), "CI", "missing CI history");
}

fn ci_red_recovers_filtered_workflow_history() {
    let fixture = Fixture::new(true);
    let older = fixture.head.clone();
    let head = fixture.advance_remote_head();
    let pending = with(
        fixture.unfinished(101, "queued", &fixture.now, &head),
        json!({"workflowDatabaseId": 7}),
    );
    let page = fixture.full_page(vec![pending], &head, json!({"workflowDatabaseId": 8}));
    fixture.script_gh(
        AUTH_OK,
        "case \"$*\" in\n    *--workflow*) case \"$*\" in *'--branch main --workflow 7 --status completed'*) cat \"$state/history.json\" ;; *) exit 2 ;; esac ;;\n    *) cat \"$state/runs.json\" ;; esac",
    );
    for (index, conclusion) in ["success", "failure", "timed_out", "unavailable"]
        .into_iter()
        .enumerate()
    {
        let current = if index == 0 {
            head.clone()
        } else {
            let next = fixture.commit_on(&older, &format!("head {index}"));
            fixture.set_remote_head(&next);
            next
        };
        let mut listing = page.clone();
        listing[0]["headSha"] = json!(current);
        fixture.set_runs(listing);
        let id = if conclusion == "unavailable" { 9 } else { 7 };
        let historic = with(
            fixture.run_now(777, conclusion, &older),
            json!({"workflowDatabaseId": id}),
        );
        fixture.write_state("history.json", &json!([historic]).to_string());
        let response = fixture.ci_red();
        if conclusion == "unavailable" {
            assert!(
                response.degraded().iter().any(|e| e["subject"] == "id:7"),
                "{response}"
            );
        } else {
            assert_healthy(&response, conclusion);
            if conclusion == "success" {
                assert_no_items(&response, conclusion);
            } else {
                assert_eq!(response["items"][0]["refs"]["run_id"], "777", "{response}");
            }
        }
    }
    assert_eq!(
        fixture.count_calls("--workflow 7 --status completed"),
        4,
        "{}",
        fixture.calls()
    );
    let before = fixture.calls().lines().count();
    fixture.ci_red();
    assert_eq!(
        fixture.calls().lines().count(),
        before,
        "cached reads must not call provider"
    );
}

/// A failed history request is not cached: the next read of the same head
/// retries it at once.
fn ci_red_retries_history_after_a_failed_request() {
    let fixture = Fixture::new(true);
    setup_history_fixture(&fixture);
    let current = with(
        fixture.run_now(77, "failure", &fixture.head),
        json!({"workflowName": "SlowHistoryCI", "workflowDatabaseId": 7}),
    );
    fixture.write_state("history.json", &json!([current]).to_string());
    fixture.write_state("history-down", "");
    fixture.script_gh(
        AUTH_OK,
        "case \"$*\" in\n    *--workflow*) [ ! -f \"$state/history-down\" ] || exit 1; cat \"$state/history.json\" ;;\n    *) cat \"$state/runs.json\" ;; esac",
    );

    let first = fixture.ci_red();
    only_item(&first, "90", "other CI results are preserved");
    assert_eq!(first["degraded"][0]["subject"], "id:7", "{first}");

    std::fs::remove_file(fixture.state.join("history-down")).unwrap();
    let second = fixture.ci_red();
    assert_healthy(&second, "recovered history");
    assert!(
        second
            .items()
            .iter()
            .any(|item| item["refs"]["run_id"] == "77"),
        "the retried history is shown: {second}"
    );
    assert_eq!(
        fixture.count_calls("--workflow 7"),
        2,
        "{}",
        fixture.calls()
    );
}

fn ci_red_uses_workflow_run_order_when_created_at_ties() {
    let fixture = Fixture::new(true);
    let older = fixture.head.clone();
    let middle = fixture.advance_base();
    let pending_head = fixture.advance_base();
    let run_created = |id: u64, conclusion: &str, created: &str, updated: i64, sha: &str| {
        with(
            fixture.run(id, conclusion, &minutes_ago(updated), sha),
            json!({"createdAt": created, "startedAt": created}),
        )
    };

    // Older failure (run 51) finished after newer green (run 52), both sharing
    // createdAt, with a pending run on the current head: the newer green wins.
    let shared = minutes_ago(10);
    fixture.set_runs(json!([
        fixture.unfinished(53, "in_progress", &minutes_ago(1), &pending_head),
        run_created(51, "failure", &shared, 3, &older),
        run_created(52, "success", &shared, 6, &middle),
    ]));
    assert_no_items(
        &fixture.ci_red(),
        "older failure that finished later must not override newer green run",
    );

    // Advance the remote head to invalidate the CI cache and check the inverse:
    // older green (run 54) finished after newer failure (run 55), both sharing
    // createdAt, with a pending run on the current head: the newer failure wins.
    let next_pending_head = fixture.advance_base();
    let shared = minutes_ago(5);
    fixture.set_runs(json!([
        fixture.unfinished(56, "queued", &minutes_ago(0), &next_pending_head),
        run_created(55, "failure", &shared, 4, &pending_head),
        run_created(54, "success", &shared, 2, &middle),
    ]));
    let why = "older green that finished later must not hide newer failure";
    let item = only_item(&fixture.ci_red(), "55", why);
    assert_eq!(item["detail"]["reported_head_sha"], pending_head, "{item}");
}

fn ci_red_keeps_same_named_workflows_apart() {
    let fixture = Fixture::new(true);
    let older = fixture.head.clone();
    let pending_head = fixture.advance_base();
    // Two workflow files that both declare `name: CI`; run numbers are
    // per workflow, so B's counter is far ahead of A's.
    let of = |run: Value, number: u64, workflow_id: u64| {
        with(
            run,
            json!({"number": number, "workflowDatabaseId": workflow_id}),
        )
    };
    let completed = |id, conclusion, created: &str, updated: &str, sha| {
        with(
            fixture.run(id, conclusion, updated, sha),
            json!({"createdAt": created, "startedAt": created}),
        )
    };

    // Current head pending: A's failure (updated later) and B's success share
    // a creation time. B's higher number must not suppress A's failure.
    let shared = minutes_ago(10);
    let pending = |id| fixture.unfinished(id, "in_progress", &minutes_ago(1), &pending_head);
    fixture.set_runs(json!([
        of(pending(103), 2, 1),
        of(pending(104), 193, 2),
        of(
            completed(101, "failure", &shared, &minutes_ago(3), &older),
            1,
            1
        ),
        of(
            completed(102, "success", &shared, &minutes_ago(4), &older),
            192,
            2
        ),
    ]));
    let why = "a same-named workflow's success must not hide the failure";
    let item = only_item(&fixture.ci_red(), "101", why);
    assert_eq!(item["detail"]["workflow"], "CI", "{item}");

    // Both completed on the current head with tied update times: the other
    // workflow's higher number must not replace the failure.
    let head = fixture.advance_base();
    let tied = minutes_ago(2);
    fixture.set_runs(json!([
        of(fixture.run(201, "failure", &tied, &head), 3, 1),
        of(fixture.run(202, "success", &tied, &head), 194, 2),
    ]));
    let why = "tied same-named success must not hide the failure";
    only_item(&fixture.ci_red(), "201", why);
}

fn ci_red_keeps_id_workflow_apart_from_name_spelling_its_key() {
    // Workflow id 7 (display name CI) and a workflow with no provider id
    // whose display name is `id:7`: distinct workflows that must not share a
    // CI decision.
    let fixture = Fixture::new(true);
    let by_id = |id, sha: &str| {
        with(
            fixture.run_now(id, "failure", sha),
            json!({"number": 1, "workflowDatabaseId": 7}),
        )
    };
    let by_name = |id, conclusion, sha: &str| {
        with(
            fixture.run_now(id, conclusion, sha),
            json!({"number": 99, "workflowName": "id:7"}),
        )
    };

    // The name-only success, at the same timestamp with the higher run
    // number, must not hide the id-7 failure.
    fixture.set_runs(json!([
        by_id(101, &fixture.head),
        by_name(102, "success", &fixture.head),
    ]));
    let why = "a name-only success must not hide the id-7 failure";
    only_item(&fixture.ci_red(), "101", why);

    // Both fail on a fresh head: two distinct items, each keeping its own
    // display name.
    let head = fixture.advance_remote_head();
    fixture.set_runs(json!([by_id(201, &head), by_name(202, "failure", &head)]));
    let red = fixture.ci_red();
    let items = red.items();
    assert_eq!(items.len(), 2, "both workflows failed: {red}");
    assert_ne!(items[0]["id"], items[1]["id"], "{red}");
    let mut names: Vec<&str> = items
        .iter()
        .map(|item| item["detail"]["workflow"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["CI", "id:7"], "{red}");
}

/// Mint a wait grant; returns its token and starting cursor.
fn mint_wait_grant(fixture: &Fixture) -> (String, String) {
    let agent = ToolSessionContext {
        effective_capabilities: [McpCapability::Agent].into(),
        ..Default::default()
    };
    let minted = call_with(&fixture.runtime, json!({"wait_grant": true}), agent);
    (
        text(&minted["wait_grant"]["token"]),
        text(&minted["cursor"]["next"]),
    )
}

fn wait_ci_red(fixture: &Fixture, grant: &str, since: &str, timeout: &str) -> AttentionWaitOutcome {
    let input = json!({"since": since, "kind": "ci_red"});
    wait_with_grant(&fixture.runtime, grant, input, timeout, Some("5s")).unwrap()
}

/// Serve `listing(first_head, false)`; after that listing, publish
/// `listing(second_head, true)` and move the fetched base head, so the next poll
/// reads a refreshed full page. The wait must wake with `degraded_changed`,
/// no item and one degraded entry; returns that response.
fn wake_on_degraded_change(
    fixture: &Fixture,
    (token, cursor): &(String, String),
    listing: impl Fn(&str, bool) -> Value,
    why: &str,
) -> Value {
    let first_head = fixture.commit_on(&fixture.head, "first remote head");
    let second_head = fixture.commit_on(&first_head, "second remote head");
    fixture.set_remote_head(&first_head);
    fixture.set_runs(listing(&first_head, false));
    fixture.write_state("next-runs.json", &listing(&second_head, true).to_string());
    fixture.write_state("next-head", &second_head);
    fixture.script_gh(
        AUTH_OK,
        &format!(
            "case \"$*\" in *--workflow*) echo '[]'; exit 0 ;; esac; cat \"$state/runs.json\"\n    if [ -f \"$state/next-runs.json\" ]; then\n      mv \"$state/next-runs.json\" \"$state/runs.json\"\n      git -C '{}' update-ref refs/remotes/origin/main \"$(cat \"$state/next-head\")\"\n    fi",
            fixture.repo.display()
        ),
    );
    let outcome = wait_ci_red(fixture, token, cursor, "20s");
    assert_eq!(
        outcome.status,
        AttentionWaitStatus::DegradedChanged,
        "{why} must wake the wait: {:?}",
        outcome.response
    );
    let response = outcome.response.unwrap();
    assert_no_items(&response, why);
    assert_eq!(response.degraded().len(), 1, "{response}");
    response
}

/// A wait on `ci_red` wakes with `degraded_changed` when the set of workflows
/// with missing history shrinks but one stays degraded, and keeps waiting
/// while that membership holds.
fn ci_red_wait_wakes_when_degraded_workflow_membership_changes() {
    let fixture = Fixture::new(true);
    let grant = mint_wait_grant(&fixture);
    // A full listing page, so a pending workflow without a completed run in it
    // is reported as missing history. `a_done` turns workflow A green.
    let listing = |head: &str, a_done: bool| {
        let of = |run, name: &str, id: u64| {
            with(run, json!({"workflowName": name, "workflowDatabaseId": id}))
        };
        let queued = |id| fixture.unfinished(id, "queued", &fixture.now, head);
        let a = if a_done {
            fixture.run_now(101, "success", head)
        } else {
            queued(101)
        };
        let runs = vec![of(a, "CI-A", 1), of(queued(102), "CI-B", 2)];
        let other = json!({"workflowName": "Other", "workflowDatabaseId": 3});
        fixture.full_page(runs, head, other)
    };
    let why = "one workflow leaving the degraded set";
    let response = wake_on_degraded_change(&fixture, &grant, listing, why);
    assert!(message_of(&response).contains("CI-B"), "{response}");

    // The same membership and no new item keeps waiting to the deadline.
    let cursor = text(&response["cursor"]["next"]);
    let outcome = wait_ci_red(&fixture, &grant.0, &cursor, "6s");
    assert_eq!(outcome.status, AttentionWaitStatus::TimedOut);
}

/// A grant-backed `ci_red` wait keeps polling when consecutive provider
/// failures differ only in diagnostic text, and surfaces the latest
/// diagnostic on timeout.
fn ci_red_wait_keeps_polling_when_provider_diagnostic_changes() {
    let fixture = Fixture::new(true);
    let (token, cursor) = mint_wait_grant(&fixture);
    // Advance the remote head so the wait's first poll does not reuse the
    // empty run list cached while minting the grant.
    fixture.advance_remote_head();
    fixture.script_gh(
        AUTH_OK,
        "\n    n=1\n    if [ -f \"$state/served\" ]; then\n      n=$(($(wc -l < \"$state/served\") + 1))\n    fi\n    marker=\"req-$n\"\n    printf '%s\\n' \"$marker\" >> \"$state/served\"\n    echo \"HTTP 503 Service Unavailable (request=$marker)\" >&2\n    exit 1",
    );
    let outcome = wait_ci_red(&fixture, &token, &cursor, "9s");
    assert_eq!(
        outcome.status,
        AttentionWaitStatus::TimedOut,
        "diagnostic-only changes in repeated provider failures must keep polling: {:?}",
        outcome.response
    );
    let served = std::fs::read_to_string(fixture.state.join("served")).unwrap();
    let served: Vec<&str> = served.lines().collect();
    assert!(
        served.len() >= 2,
        "wait must poll at least twice before timing out: {served:?}"
    );
    let response = outcome.response.unwrap();
    assert_no_items(&response, "every provider read failed");
    let degraded = response.degraded();
    assert_eq!(degraded.len(), 1, "{response}");
    assert_eq!(degraded[0]["kind"], "ci_red", "{response}");
    assert_eq!(degraded[0]["code"], "source_unavailable", "{response}");
    assert!(
        degraded[0].get("subject").is_none(),
        "workspace-level provider failure must not carry a workflow subject: {response}"
    );
    let message = message_of(&response);
    let first = served[0];
    let latest = served[served.len() - 1];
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
    let fixture = Fixture::new(true);
    let grant = mint_wait_grant(&fixture);
    let listing = |head: &str, swapped: bool| {
        let id = if swapped { 2 } else { 1 };
        let pending = with(
            fixture.unfinished(101, "queued", &fixture.now, head),
            json!({"workflowDatabaseId": id}),
        );
        let other = json!({"workflowName": "Other", "workflowDatabaseId": 3});
        fixture.full_page(vec![pending], head, other)
    };
    let why = "swapping same-named degraded workflows";
    let response = wake_on_degraded_change(&fixture, &grant, listing, why);
    assert_eq!(response["degraded"][0]["subject"], "id:2", "{response}");
}

fn wait_for_ci_waiters(ws_id: &str, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while orbit_core::app::attention::ci_in_flight_waiter_count_for_test(ws_id) != expected {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} in-flight ci_red waiter(s) on {ws_id}, saw {}",
            orbit_core::app::attention::ci_in_flight_waiter_count_for_test(ws_id)
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A full page with failed `FastCI` run 90 and a pending `SlowHistoryCI`
/// whose per-workflow history is green.
fn setup_history_fixture(fixture: &Fixture) {
    let of = |run, name: &str, id: u64| {
        with(run, json!({"workflowName": name, "workflowDatabaseId": id}))
    };
    let failing = fixture.run_now(90, "failure", &fixture.head);
    let pending = fixture.unfinished(101, "queued", &fixture.now, &fixture.head);
    let runs = vec![of(failing, "FastCI", 9), of(pending, "SlowHistoryCI", 7)];
    let other = json!({"workflowName": "Other", "workflowDatabaseId": 8});
    fixture.set_runs(fixture.full_page(runs, &fixture.head, other));
    let green = fixture.run_now(77, "success", &fixture.head);
    let green_history = json!([of(green, "SlowHistoryCI", 7)]);
    fixture.write_state("history.json", &green_history.to_string());
}

/// Block fake `gh` in `phase` (`auth` or `list`) until the returned FIFO is
/// released, and let a 200ms caller time out there, abandoning the worker.
/// Also returns the workspace id and that caller's diagnostic.
fn abandon_blocked_worker(fixture: &Fixture, phase: &str) -> (PathBuf, String, String) {
    let workspace = call(&fixture.runtime, json!({"kind": "friction_untriaged"}));
    let ws_id = text(&workspace["filters"]["workspace"][0]["id"]);
    let release = fixture.state.join(format!("release-{phase}"));
    orbit_common::test_env::create_fixture_fifo(&release).expect("create release FIFO");
    let block = format!(
        "touch \"$state/{phase}-started\"; read -r _ < \"$state/release-{phase}\"; \
         touch \"$state/{phase}-done\""
    );
    if phase == "auth" {
        fixture.script_gh(&format!("{block}; {AUTH_OK}"), SERVE);
    } else {
        let list = format!(
            "case \"$*\" in *--workflow*) cat \"$state/history.json\" ;; \
             *) {block}; cat \"$state/runs.json\" ;; esac"
        );
        fixture.script_gh(AUTH_OK, &list);
    }
    let first = timed(&fixture.runtime, json!({"kind": "ci_red"}), 200);
    fixture.wait_for_marker(&format!("{phase}-started"));
    let message = message_of(&first).to_owned();
    assert!(message.contains(&format!("phase={phase}")), "{message}");
    (release, ws_id, message)
}

fn release_worker(release: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    orbit_common::test_env::release_fixture_fifo(release, deadline).expect("release FIFO");
}

fn ci_red_longer_budget_waiter_crosses_phase_boundaries() {
    // (blocked phase, reported run, call the worker must still reach)
    for (phase, run_id, next_call) in [("auth", "42", "run list"), ("list", "90", "--workflow")] {
        let fixture = Fixture::failing();
        if phase == "list" {
            setup_history_fixture(&fixture);
        }
        let (release, ws_id, first) = abandon_blocked_worker(&fixture, phase);
        assert!(!first.contains("in_flight=true"), "{phase}: {first}");
        wait_for_ci_waiters(&ws_id, 0);

        // A longer-budget caller joining before the phase completes must keep
        // the single-flight worker alive past that boundary.
        let long_runtime = fixture.runtime.clone();
        let long =
            std::thread::spawn(move || timed(&long_runtime, json!({"kind": "ci_red"}), 5000));
        wait_for_ci_waiters(&ws_id, 1);
        release_worker(&release);

        let second = long.join().unwrap();
        let why = format!("{phase}: longer-budget waiter must not inherit the starter's timeout");
        assert_healthy(&second, &why);
        let item = only_item(&second, run_id, &why);
        assert_eq!(item["detail"]["freshness"], "live", "{why}: {second}");
        assert_eq!(
            fixture.count_calls("auth status"),
            1,
            "{phase}: longer-budget waiter must reuse the in-flight worker: {}",
            fixture.calls()
        );
        assert_eq!(
            fixture.count_calls(next_call),
            1,
            "{phase}: worker must advance for the live waiter: {}",
            fixture.calls()
        );
        if phase == "list" {
            // Complete history result must be cached.
            let cached = timed(&fixture.runtime, json!({"kind": "ci_red"}), 2000);
            assert_healthy(&cached, "cached history result");
            assert_eq!(
                cached["items"][0]["detail"]["freshness"], "cached",
                "{cached}"
            );
            assert_eq!(fixture.count_calls("auth status"), 1, "{}", fixture.calls());
        }
    }
}

fn ci_red_worker_stops_before_history_when_all_waiters_expired() {
    let fixture = Fixture::new(true);
    setup_history_fixture(&fixture);
    let (release, ws_id, _) = abandon_blocked_worker(&fixture, "list");

    let second = timed(&fixture.runtime, json!({"kind": "ci_red"}), 100);
    let second_msg = message_of(&second);
    assert!(second_msg.contains("phase=list"), "{second_msg}");
    assert!(second_msg.contains("in_flight=true"), "{second_msg}");
    wait_for_ci_waiters(&ws_id, 0);

    release_worker(&release);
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

fn ci_red_timeout_names_the_slow_phase_and_recovers() {
    let cases = [
        SlowPhase {
            name: "delayed auth",
            auth: "sleep 0.7; echo done > \"$state/auth-done\"; exit 0",
            list: SERVE,
            budget_ms: 200,
            done: "auth-done",
            history: false,
            diagnostic: "phase=auth",
        },
        SlowPhase {
            name: "delayed initial listing",
            auth: AUTH_OK,
            list: "sleep 0.7; echo done > \"$state/list-done\"; cat \"$state/runs.json\"",
            budget_ms: 250,
            done: "list-done",
            history: false,
            diagnostic: "phase=list auth_ms=",
        },
        SlowPhase {
            name: "slow history",
            auth: AUTH_OK,
            list: "case \"$*\" in *--workflow*) sleep 0.7; echo done > \"$state/history-done\"; \
                   cat \"$state/history.json\" ;; *) cat \"$state/runs.json\" ;; esac",
            budget_ms: 250,
            done: "history-done",
            history: true,
            diagnostic: "phase=history auth_ms= list_ms= history_ms= timed_out=true",
        },
    ];
    let ci_red = || json!({"kind": "ci_red"});
    for case in cases {
        let name = case.name;
        let fixture = Fixture::failing();
        if case.history {
            setup_history_fixture(&fixture);
        }
        fixture.script_gh(case.auth, case.list);

        let first = timed(&fixture.runtime, ci_red(), case.budget_ms);
        if case.history {
            only_item(&first, "90", "initial failing run must remain");
            assert_eq!(first["degraded"][0]["subject"], "id:7", "{name}: {first}");
        } else {
            assert_no_items(&first, name);
        }
        let degraded = first.degraded();
        assert_eq!(degraded.len(), 1, "{name}: {first}");
        assert_eq!(degraded[0]["kind"], "ci_red", "{name}: {first}");
        assert_eq!(degraded[0]["code"], "source_unavailable", "{name}: {first}");
        let msg = message_of(&first);
        for needle in case.diagnostic.split(' ') {
            assert!(msg.contains(needle), "{name}: {msg}");
        }
        if name == "delayed auth" {
            assert!(!msg.contains("phase=list"), "{msg}");
            // A second read while the first auth call is still running must
            // wait on the in-flight slot instead of spawning an overlapping call.
            let second = timed(&fixture.runtime, ci_red(), 100);
            let second_msg = message_of(&second);
            assert!(second_msg.contains("phase=auth"), "{second_msg}");
            assert!(second_msg.contains("in_flight=true"), "{second_msg}");
            assert_eq!(
                fixture.count_calls("auth status"),
                1,
                "must not spawn overlapping auth calls: {}",
                fixture.calls()
            );
        }
        if name == "delayed initial listing" {
            assert!(
                text(&first["message"]).starts_with("No items found; 1 sources could not be read"),
                "unknown CI must not look green: {first}"
            );
        }

        fixture.wait_for_marker(case.done);
        std::thread::sleep(Duration::from_millis(80));
        if name == "delayed auth" {
            assert_eq!(
                fixture.count_calls("run list"),
                0,
                "worker must stop before run list once auth exceeded deadline: {}",
                fixture.calls()
            );
        }
        // The next healthy read clears degradation and surfaces the current
        // failure; an incomplete result must not have poisoned the cache.
        fixture.script_gh(AUTH_OK, SERVE);
        let recovered = timed(&fixture.runtime, ci_red(), 2000);
        assert_healthy(&recovered, name);
        let item = only_item(&recovered, if case.history { "90" } else { "42" }, name);
        if name == "delayed auth" {
            assert_eq!(item["detail"]["freshness"], "live", "{recovered}");
        }
    }
}

fn ci_red_partial_and_full_failure_contract_preserves_healthy_items_and_cursor() {
    let fixture = Fixture::failing();
    let blocked_task = task::add_task(
        &fixture.runtime,
        task::TaskAddParams {
            title: "Blocked task".into(),
            description: "Waiting on operator decision.".into(),
            acceptance_criteria: vec!["Unblock.".into()],
            status: Some(TaskStatus::InProgress),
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
    let slow_list = "sleep 0.7; echo done > \"$state/list-done\"; cat \"$state/runs.json\"";
    fixture.script_gh(AUTH_OK, slow_list);
    let healthy = |input| {
        let response = timed(&fixture.runtime, input, 2000);
        assert_healthy(&response, "healthy read");
        response
    };

    // Partial failure contract: mirrors the supplied Formation 0.6.0 consumer
    // evidence where Orbit returns a healthy blocked item alongside explicit
    // ci_red source_unavailable degradation. Formation fails closed on any
    // degradation; Orbit must preserve both the healthy item and degradation.
    let both = json!({"kind": ["blocked", "ci_red"]});
    let partial = timed(&fixture.runtime, both.clone(), 250);
    let partial_items = partial.items();
    assert_eq!(partial_items.len(), 1, "{partial}");
    assert_eq!(partial_items[0]["kind"], "blocked", "{partial}");
    assert_eq!(
        partial_items[0]["refs"]["task_id"], blocked_task.id,
        "{partial}"
    );
    let blocked_fp = text(&partial_items[0]["fingerprint"]);
    let degraded = partial.degraded();
    assert_eq!(degraded.len(), 1, "only ci_red should degrade: {partial}");
    assert_eq!(degraded[0]["kind"], "ci_red", "{partial}");
    assert_eq!(degraded[0]["code"], "source_unavailable", "{partial}");
    assert!(message_of(&partial).contains("phase=list"), "{partial}");
    assert!(
        partial
            .degraded()
            .iter()
            .all(|d| d["code"] != "source_timeout"),
        "slow CI must not collapse healthy workspace into source_timeout rows: {partial}"
    );

    // Recovery read using cursor from the partial failure response:
    // degradation clears, already-seen blocked item stays silent, and the
    // previously unseen ci_red failure surfaces without watch restart.
    fixture.wait_for_marker("list-done");
    std::thread::sleep(Duration::from_millis(80));
    fixture.script_gh(AUTH_OK, SERVE);
    let since = |response: &Value| {
        with(
            both.clone(),
            json!({"since": text(&response["cursor"]["next"])}),
        )
    };
    let recovered = healthy(since(&partial));
    let item = only_item(&recovered, "42", "only unseen ci_red failure should appear");
    assert_eq!(item["kind"], "ci_red", "{recovered}");

    // Repeating the healthy read produces no duplicate incidents.
    let quiet = healthy(since(&recovered));
    assert_no_items(&quiet, "nothing new");
    assert_eq!(quiet["counts"]["unchanged"], 2, "{quiet}");

    // Full healthy contract: same blocked item fingerprint as in partial read.
    let full_healthy = healthy(json!({"kind": "blocked"}));
    assert_eq!(
        full_healthy["items"][0]["fingerprint"], blocked_fp,
        "{full_healthy}"
    );

    // Full failure contract: no healthy items, explicit incomplete status.
    fixture.advance_remote_head();
    fixture.script_gh(
        "sleep 0.7; echo done > \"$state/auth-done\"; exit 0",
        "exit 2",
    );
    let full_failure = timed(&fixture.runtime, json!({"kind": "ci_red"}), 200);
    assert_no_items(&full_failure, "full failure");
    assert_eq!(
        full_failure["degraded"][0]["code"], "source_unavailable",
        "{full_failure}"
    );
    assert!(
        text(&full_failure["message"]).starts_with("No items found; 1 sources could not be read"),
        "{full_failure}"
    );
    fixture.wait_for_marker("auth-done");
}

fn ci_red_preserves_stale_same_head_with_explicit_freshness_and_never_substitutes_other_head() {
    let fixture = Fixture::failing();
    let read = || timed(&fixture.runtime, json!({"kind": "ci_red"}), 2000);
    let initial = read();
    assert_healthy(&initial, "initial read");
    let item = only_item(&initial, "42", "initial read");
    assert_eq!(item["detail"]["freshness"], "live", "{initial}");
    let fp = text(&item["fingerprint"]);
    let cursor = text(&initial["cursor"]["next"]);
    let ws_id = text(&initial["filters"]["workspace"][0]["id"]);

    // Expire cache and inject a provider error carrying a fake GitHub token.
    orbit_core::app::attention::expire_ci_cache_for_test(&ws_id);
    let secret = format!("{}{}", "ghp_", "abcdefghijklmnopqrstuvwxyz1234567890");
    fixture.script_gh(
        AUTH_OK,
        &format!("echo \"HTTP 503 failed bearer={secret}\" >&2; exit 1"),
    );

    let stale = read();
    assert_eq!(stale.degraded().len(), 1, "{stale}");
    let msg = message_of(&stale);
    assert!(
        !msg.contains(&secret),
        "secret must be redacted from diagnostic: {msg}"
    );
    assert!(msg.contains("phase=list"), "{msg}");
    assert!(
        msg.contains("preserved stale cached evidence for current head"),
        "{msg}"
    );
    let item = only_item(&stale, "42", "stale read");
    assert_eq!(
        item["fingerprint"], fp,
        "stale same-head evidence must keep fingerprint stable: {stale}"
    );
    assert_eq!(item["detail"]["freshness"], "stale_cached", "{stale}");
    assert_eq!(item["detail"]["refresh_incomplete"], true, "{stale}");
    assert!(item["detail"]["cached_at"].as_str().is_some(), "{stale}");
    assert!(
        item["detail"]["cache_age_seconds"].as_u64().unwrap() >= 60,
        "{stale}"
    );

    // Next healthy read clears degradation without duplicating the item.
    fixture.script_gh(AUTH_OK, SERVE);
    let delta = timed(
        &fixture.runtime,
        json!({"kind": "ci_red", "since": cursor}),
        2000,
    );
    assert_healthy(&delta, "recovery delta");
    assert_no_items(
        &delta,
        "already-seen failure must not duplicate on recovery",
    );
    let full = read();
    assert_healthy(&full, "recovery full read");
    let detail = &full["items"][0]["detail"];
    assert_eq!(
        detail["freshness"], "cached",
        "immediate follow-up reads from the refreshed cache: {full}"
    );
    assert!(detail["cached_at"].as_str().is_some(), "{full}");
    assert!(detail["cache_age_seconds"].as_u64().is_some(), "{full}");

    // Advancing the remote head invalidates prior-head evidence: on failure,
    // no stale run from the old head may be substituted as current.
    fixture.advance_remote_head();
    fixture.script_gh(AUTH_OK, "echo \"HTTP 503 unavailable\" >&2; exit 1");
    let other_head = read();
    assert_no_items(
        &other_head,
        "old-head CI must never substitute for a newer head",
    );
    assert_eq!(
        other_head["degraded"][0]["code"], "source_unavailable",
        "{other_head}"
    );
}

crate::scenario_table!(
    attention_provider,
    replica_reads_of_owner_only_sources_make_no_provider_call,
    ci_red_lists_newest_failed_run_on_head,
    ci_red_since_source_names_the_timestamp_used,
    ci_red_exclude_kind_makes_no_provider_call,
    ci_red_reports_no_item_without_a_current_head_failure,
    ci_red_pending_commit_skips_repair_lookup_and_preserves_journal,
    ci_red_advancing_remote_head_invalidates_cache,
    ci_red_survives_a_pending_run_on_a_newer_base_head,
    ci_red_degrades_when_full_page_omits_pending_workflow_history,
    ci_red_recovers_filtered_workflow_history,
    ci_red_retries_history_after_a_failed_request,
    ci_red_uses_workflow_run_order_when_created_at_ties,
    ci_red_keeps_same_named_workflows_apart,
    ci_red_keeps_id_workflow_apart_from_name_spelling_its_key,
    ci_red_wait_wakes_when_degraded_workflow_membership_changes,
    ci_red_wait_keeps_polling_when_provider_diagnostic_changes,
    ci_red_wait_wakes_when_same_named_degraded_workflows_swap,
    ci_red_longer_budget_waiter_crosses_phase_boundaries,
    ci_red_worker_stops_before_history_when_all_waiters_expired,
    ci_red_timeout_names_the_slow_phase_and_recovers,
    ci_red_partial_and_full_failure_contract_preserves_healthy_items_and_cursor,
    ci_red_preserves_stale_same_head_with_explicit_freshness_and_never_substitutes_other_head,
    ci_red_newer_run_association_flags_only_stranded_repairs,
    ci_red_newer_non_stranded_repair_does_not_shadow_stranded_alert,
    ci_red_lookup_keeps_run_then_newest_precedence_without_stranded,
    friction_untriaged_lists_only_open,
);
