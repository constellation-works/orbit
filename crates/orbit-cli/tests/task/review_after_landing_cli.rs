//! After-landing review is the shipped `delivery-code-review` auto-task's
//! own `enabled` flag [ORB-13992], and `orbit doctor` fails while an enabled
//! consumer cannot run [ORB-13896]: a disabled, unowned or wedged consumer
//! once looked healthy for weeks.

use chrono::Utc;
use orbit_core::app::auto_task::{AutoTaskTemplatePatch, AutoTaskUpdateParams};
use orbit_core::app::automation::{consumer_key, evaluate_auto_task};
use orbit_types::workflow::automation::{
    BatchAttempt, BatchState, CoverageBatch, Delivery, SourceRevision, UNATTRIBUTED_NO_LANDING_TASK,
};
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::PathBuf;

use crate::auto_task_lifecycle_cli::{git, operator_json};
use crate::isolated_cli_fixture::Fixture;

const CONSUMER: &str = "delivery-code-review";

const REVIEW_CREW: &str = "sonnet";

struct DoctorOutput {
    rows: Value,
    review_row: Value,
    success: bool,
    exit_code: Option<i32>,
    stderr: String,
}

impl DoctorOutput {
    fn diagnostics(&self) -> String {
        format!(
            "doctor JSON/check statuses: {}; exit code: {:?}; stderr: {}",
            self.rows, self.exit_code, self.stderr
        )
    }
}

/// Runtime writes, as well as CLI writes, belong in an isolated child. Returns
/// true inside that child; the parent asserts the child passed.
pub(super) fn in_isolated_child(test: &str) -> bool {
    const CHILD: &str = "ORBIT_TEST_REVIEW_AFTER_LANDING_CHILD";
    if std::env::var(CHILD).ok().as_deref() == Some(test) {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    let output = command
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, test)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path())
        .output()
        .unwrap();
    orbit_common::test_env::assert_child_test_passed(
        test,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    false
}

/// Run the before-PR route case with both an isolated provider-only PATH and
/// the host PATH. Each child owns its fixture and installs the same inert
/// launcher before asking doctor to resolve the routed review crew.
fn in_isolated_child_with_provider_paths(test: &str) -> bool {
    const CHILD: &str = "ORBIT_TEST_REVIEW_AFTER_LANDING_CHILD";
    if std::env::var(CHILD).ok().as_deref() == Some(test) {
        return true;
    }
    for mode in ["clean", "normal"] {
        let home = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let output = command
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, test)
            .env("ORBIT_TEST_REVIEW_PROVIDER_PATH_MODE", mode)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .current_dir(home.path())
            .output()
            .unwrap();
        orbit_common::test_env::assert_child_test_passed(
            test,
            output.status,
            &output.stdout,
            &output.stderr,
        );
    }
    false
}

pub(super) fn open_runtime(fixture: &Fixture) -> orbit_core::runtime::Run {
    use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
    use orbit_core::runtime::context::ActorIdentity;

    let roots = RegisteredRuntimeFactory::resolve_roots_for_cwd(
        &orbit_common::Env::capture(),
        &fixture.repo,
        Some(&fixture.root),
    )
    .unwrap();
    assert!(roots.global_root.starts_with(fixture._temp.path()));
    orbit_core::runtime::with_actor(
        orbit_cmd::test_support::open_resolved_roots(roots)
            .and_then(orbit_core::composition::Opening::into_run)
            .unwrap(),
        ActorIdentity::human("fixture"),
    )
}

pub(super) fn set_policy(fixture: &Fixture, key: &str, value: &str) {
    fixture
        .command(&["config", "set", "--global", key, value])
        .assert()
        .success();
}

/// Point `workflow.purpose_crews.review` at a crew this host cannot run. A crew the
/// registry does not define is refused at the write, naming it [ORB-15195],
/// so the crew that cannot resolve is a defined one that is disabled.
fn set_unresolvable_review_crew(fixture: &Fixture) {
    let refused = fixture
        .command(&[
            "config",
            "set",
            "--global",
            "workflow.purpose_crews.review",
            "missing-crew",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(stderr.contains("missing-crew"), "{stderr}");
    set_policy(fixture, "crews.haiku.enabled", "false");
    set_policy(fixture, "workflow.purpose_crews.review", "haiku");
}

/// Provider discovery at `orbit init` is host-dependent; these tests need a
/// configured review crew regardless of which provider CLIs are installed.
pub(super) fn enable_review_crew(fixture: &Fixture) {
    set_policy(fixture, "crews.sonnet.enabled", "true");
    set_policy(fixture, "workflow.default_crew", REVIEW_CREW);
    // Init seeds the complexity pools from the detected families, so doctor
    // would also probe every pooled provider CLI of this host [ORB-14671].
    let pooled = format!("[\"{REVIEW_CREW}\"]");
    for pool in ["low", "medium", "hard", "xhard"] {
        set_policy(
            fixture,
            &format!("workflow.{pool}_complexity_crews"),
            &pooled,
        );
    }
    // Init likewise seeds `workflow.purpose_crews.pre_landing_review` from
    // the detected families; on a host that runs all of them the pool is
    // non-empty, so before-PR review would draw from it instead of falling
    // back to `workflow.purpose_crews.review` as these tests arrange. An
    // empty pool keeps that fallback; a test that wants a pre-landing pool
    // sets it after this helper runs.
    set_policy(fixture, "workflow.purpose_crews.pre_landing_review", "[]");
}

/// Toggle the shipped consumer, as an operator switching after-landing
/// review does. Off goes through the runtime: the command is operator only,
/// and a sandboxed test process never counts as an operator.
pub(super) fn toggle(fixture: &Fixture, state: &str) {
    if state == "off" {
        orbit_core::app::auto_task::auto_task_toggle(&open_runtime(fixture), CONSUMER, false)
            .unwrap();
        return;
    }
    fixture
        .command(&["auto-task", "enable", CONSUMER])
        .assert()
        .success();
}

/// Write a deprecated config key the CLI no longer sets, as an existing
/// global `config.toml` still carries it.
fn append_global_config(fixture: &Fixture, toml: &str) {
    use std::io::Write as _;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(fixture.root.join("config.toml"))
        .unwrap();
    file.write_all(toml.as_bytes()).unwrap();
}

/// Land one direct delivery past the trigger's threshold of one and
/// evaluate the consumer until it settles; the review task it minted, if any.
pub(super) fn land_and_evaluate(
    fixture: &Fixture,
    runtime: &orbit_core::runtime::Run,
    content: &str,
) -> Option<String> {
    land_tasks_and_evaluate(fixture, runtime, content, &[])
}

/// [`land_and_evaluate`] for a delivery that landed `task_ids`, or an
/// unattributed one when there are none.
pub(super) fn land_tasks_and_evaluate(
    fixture: &Fixture,
    runtime: &orbit_core::runtime::Run,
    content: &str,
    task_ids: &[String],
) -> Option<String> {
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    evaluate_auto_task(runtime, &definition, false, Utc::now()).unwrap();
    let consumer = consumer_key(runtime.stored(), "auto-task", CONSUMER).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let before = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .map(|state| (state.repository.clone(), state.observed.clone()));
    let landed = commit(fixture, content);
    if let Some((repository, before)) = &before {
        store
            .write(|tx| {
                tx.automation().insert_delivery_intent(&Delivery {
                    key: format!("direct:{repository}:fixture-delivery:{}", landed.commit),
                    repository: repository.clone(),
                    branch: "fixture-delivery".into(),
                    before: before.clone(),
                    after: landed.clone(),
                    commits: vec![landed.commit.clone()],
                    task_ids: task_ids.to_vec(),
                    unattributed: task_ids
                        .is_empty()
                        .then(|| UNATTRIBUTED_NO_LANDING_TASK.into()),
                    evidence_reference: format!("run:fixture-run:{}", landed.commit),
                    evidence_digest: "fixture-digest".into(),
                    landed_at: Utc::now(),
                })
            })
            .unwrap();
    }
    for _ in 0..3 {
        let diagnostic = evaluate_auto_task(runtime, &definition, false, Utc::now()).unwrap();
        if let Some(minted) = diagnostic
            .state
            .and_then(|state| state.active)
            .and_then(|active| active.action_id)
        {
            return Some(minted);
        }
    }
    None
}

/// Point the shipped consumer at `trigger` without touching its `enabled`.
pub(super) fn retarget(fixture: &Fixture, trigger: &Value) {
    let schedule = serde_json::from_value(json!({"deliveries_landed": trigger})).unwrap();
    edit_consumer(
        fixture,
        AutoTaskUpdateParams {
            schedule: Some(schedule),
            ..Default::default()
        },
    );
}

/// Replace the shipped consumer's task tags.
pub(super) fn retag(fixture: &Fixture, tags: &[&str]) {
    edit_consumer(
        fixture,
        AutoTaskUpdateParams {
            template: Some(AutoTaskTemplatePatch {
                tags: Some(tags.iter().map(ToString::to_string).collect()),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
}

/// Edit the shipped consumer as an operator does. It goes through the runtime:
/// loosening a shipped review is operator only, and a sandboxed test process
/// never counts as an operator.
fn edit_consumer(fixture: &Fixture, params: AutoTaskUpdateParams) {
    orbit_core::app::auto_task::auto_task_update(&open_runtime(fixture), CONSUMER, params).unwrap();
}

/// A persisted definition may still name the retired coverage. Add and schedule
/// update refuse to select it, so the doctor case plants the bytes the loader
/// still decodes. A schedule update on the shipped consumer persists in the
/// auto-task settings table, which overrides the body, so plant it there too.
fn plant_retired_coverage(fixture: &Fixture) {
    let shown = fixture.json(&["auto-task", "show", CONSUMER, "--json"]);
    let path = std::path::Path::new(
        shown["definition_source"]["path"]
            .as_str()
            .expect("definition path"),
    );
    let current = fs::read_to_string(path).unwrap();
    let planted = current
        .replace(
            "coverage: landed_code_review_v1",
            "coverage: integrated_qa_v1",
        )
        .replace(
            "coverage: \"landed_code_review_v1\"",
            "coverage: integrated_qa_v1",
        );
    assert!(
        planted.contains("coverage: integrated_qa_v1") && planted != current,
        "the persisted consumer must still be loadable with the retired coverage"
    );
    fs::write(path, planted).unwrap();
    let settings = path
        .parent()
        .unwrap()
        .join(".orbit-auto-task-settings.json");
    if let Ok(table) = fs::read_to_string(&settings) {
        fs::write(
            &settings,
            table.replace(
                "\"coverage\": \"landed_code_review_v1\"",
                "\"coverage\": \"integrated_qa_v1\"",
            ),
        )
        .unwrap();
    }
}

pub(super) fn trigger() -> Value {
    json!({"branch":"fixture-delivery","threshold":1,"max_wait_minutes":60,"coverage":"landed_code_review_v1","max_items":20,"retries":1})
}

pub(super) fn commit(fixture: &Fixture, content: &str) -> SourceRevision {
    fs::write(fixture.repo.join("fixture.txt"), content).unwrap();
    git(fixture, &["add", "fixture.txt"]);
    git(fixture, &["commit", "-m", content.trim()]);
    SourceRevision {
        commit: git(fixture, &["rev-parse", "HEAD"]),
        tree: git(fixture, &["rev-parse", "HEAD^{tree}"]),
    }
}

/// Capture the complete doctor result so failures retain all check statuses,
/// the process result, and stderr rather than only the review row.
fn doctor_output(fixture: &Fixture, path: Option<&OsStr>) -> DoctorOutput {
    let mut command = fixture.command(&["doctor", "--json"]);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let output = command.output().unwrap();
    let rows: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "doctor JSON parse failed: {error}; exit code: {:?}; stdout: {}; stderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let review_row = rows
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["check"] == "review"))
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "no review row in doctor output: {}; exit code: {:?}; stderr: {}",
                rows,
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            )
        });
    DoctorOutput {
        rows,
        review_row,
        success: output.status.success(),
        exit_code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The `review` doctor row and whether doctor exited zero.
pub(super) fn doctor_row(fixture: &Fixture) -> (Value, bool) {
    let output = doctor_output(fixture, None);
    (output.review_row, output.success)
}

fn install_inert_claude_launcher(fixture: &Fixture) -> PathBuf {
    let bin = fixture._temp.path().join("fixture-provider-bin");
    fs::create_dir_all(&bin).unwrap();
    #[cfg(windows)]
    let launcher = bin.join("claude.exe");
    #[cfg(not(windows))]
    let launcher = bin.join("claude");
    fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(&launcher).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&launcher, permissions).unwrap();
    }
    bin
}

fn provider_path(mode: &str, provider_bin: &std::path::Path) -> OsString {
    if mode == "clean" {
        return provider_bin.as_os_str().to_os_string();
    }
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut entries = vec![provider_bin.to_path_buf()];
    entries.extend(std::env::split_paths(&inherited));
    std::env::join_paths(entries).expect("fixture provider PATH")
}

fn doctor_with_fixture_provider(
    fixture: &Fixture,
    path: &OsStr,
    provider_bin: &std::path::Path,
) -> DoctorOutput {
    let output = doctor_output(fixture, Some(path));
    let provider = output
        .rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["check"] == "provider:sonnet")
        .unwrap_or_else(|| panic!("no routed provider row: {}", output.diagnostics()));
    assert_eq!(provider["status"], "ok", "{}", output.diagnostics());
    assert!(
        provider["message"].as_str().is_some_and(|message| {
            message.contains("claude") && message.contains(&provider_bin.display().to_string())
        }),
        "{}",
        output.diagnostics()
    );
    output
}

fn assert_doctor_fails(fixture: &Fixture, expected: &str) {
    let (row, success) = doctor_row(fixture);
    assert_eq!(row["status"], "error", "{row}");
    assert!(
        !success,
        "an unhealthy after-landing consumer must fail doctor"
    );
    let message = row["message"].as_str().unwrap();
    assert!(message.contains(expected), "{message}");
}

/// [ORB-13992] The auto-task's own flag is the after-landing switch: a
/// landed delivery mints a review batch exactly while it is enabled, whatever
/// `review.timing` says, and the batch carries `workflow.purpose_crews.review`.
#[test]
fn after_landing_review_mints_exactly_when_the_auto_task_is_enabled() {
    const TEST: &str = "review_after_landing_cli::after_landing_review_mints_exactly_when_the_auto_task_is_enabled";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    enable_review_crew(&fixture);
    git(&fixture, &["checkout", "-b", "fixture-delivery"]);
    commit(&fixture, "baseline\n");
    retarget(&fixture, &trigger());
    set_policy(&fixture, "workflow.purpose_crews.review", REVIEW_CREW);
    set_policy(&fixture, "review.timing", "before_pr");

    let shown = fixture.json(&["auto-task", "show", CONSUMER, "--json"]);
    assert_eq!(shown["enabled"], false);
    assert_eq!(shown["effective_enabled"], false);
    assert!(shown.get("enabled_by_review_policy").is_none(), "{shown}");
    let runtime = open_runtime(&fixture);
    assert_eq!(
        land_and_evaluate(&fixture, &runtime, "landed while disabled\n"),
        None,
        "before_pr does not switch after-landing review on"
    );
    let config = fixture.json(&["config", "show", "--json"]);
    assert_eq!(config["review"]["before_pr"]["enabled"], true, "{config}");
    assert_eq!(
        config["review"]["after_landing"]["enabled"], false,
        "{config}"
    );

    toggle(&fixture, "on");
    let runtime = open_runtime(&fixture);
    let listed = orbit_core::adapter::tool_execution::run_tool_as_human(
        &runtime,
        "orbit.auto_task",
        json!({"action": "list"}),
    )
    .unwrap();
    let listed_consumer = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|definition| definition["name"] == CONSUMER)
        .unwrap();
    assert_eq!(listed_consumer["enabled"], true);
    assert_eq!(listed_consumer["effective_enabled"], true);
    assert!(listed_consumer.get("enabled_by_review_policy").is_none());
    let task_id = land_and_evaluate(&fixture, &runtime, "landed while enabled\n")
        .expect("an enabled consumer mints a review task for the landed batch");
    let task = fixture.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(
        task["crew"], REVIEW_CREW,
        "workflow.purpose_crews.review reviews after-landing batches: {task}"
    );
    assert!(
        task["tags"]
            .as_array()
            .unwrap()
            .contains(&json!(format!("auto-task:{CONSUMER}")))
    );

    let (row, _) = doctor_row(&fixture);
    assert_eq!(row["status"], "ok", "{row}");
    let message = row["message"].as_str().unwrap();
    assert!(message.contains("last batch minted"), "{row}");
    let config = fixture.json(&["config", "show", "--json"]);
    let after_landing = &config["review"]["after_landing"];
    assert_eq!(after_landing["enabled"], true, "{config}");
    assert_eq!(after_landing["health"]["crew"], REVIEW_CREW);
    assert!(
        after_landing["health"]["last_batch_minted_at"].is_string(),
        "{config}"
    );
    assert!(after_landing["next_batch_due"].is_string(), "{config}");
    assert_eq!(config["review"]["healthy"], true, "{config}");

    crate::config_show_task_reads::assert_one_config_show_takes_the_task_commit_lock_once(
        &open_runtime(&fixture),
    );

    plant_retired_coverage(&fixture);
    assert_doctor_fails(&fixture, "instead of `landed_code_review_v1`");
    retarget(&fixture, &trigger());

    set_unresolvable_review_crew(&fixture);
    assert_doctor_fails(&fixture, "does not resolve");
}

/// The deprecated `operation.review_policy = "after-landing"` no longer
/// enables the consumer: only the auto-task's own `enabled` flag does.
#[test]
fn deprecated_after_landing_policy_no_longer_enables_the_consumer() {
    const TEST: &str =
        "review_after_landing_cli::deprecated_after_landing_policy_no_longer_enables_the_consumer";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    enable_review_crew(&fixture);
    append_global_config(
        &fixture,
        "\n[operation]\nreview_policy = \"after-landing\"\n",
    );

    let shown = fixture.json(&["auto-task", "show", CONSUMER, "--json"]);
    assert_eq!(shown["enabled"], false, "the seed is not rewritten");
    assert_eq!(shown["effective_enabled"], false, "{shown}");
    let config = fixture.json(&["config", "show", "--json"]);
    assert_eq!(
        config["review"]["after_landing"]["enabled"], false,
        "{config}"
    );
    assert_eq!(config["review"]["before_pr"]["enabled"], false, "{config}");

    toggle(&fixture, "on");
    let shown = fixture.json(&["auto-task", "show", CONSUMER, "--json"]);
    assert_eq!(shown["effective_enabled"], true, "{shown}");
}

#[test]
fn doctor_fails_while_the_after_landing_consumer_cannot_review_landed_work() {
    const TEST: &str = "review_after_landing_cli::doctor_fails_while_the_after_landing_consumer_cannot_review_landed_work";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    enable_review_crew(&fixture);
    let (row, _) = doctor_row(&fixture);
    assert_eq!(row["status"], "ok", "both switches off is healthy: {row}");
    toggle(&fixture, "on");

    // The shipped consumer watches the base branch, which has no commit yet.
    assert_doctor_fails(&fixture, "does not resolve");

    git(&fixture, &["checkout", "-b", "fixture-delivery"]);
    commit(&fixture, "baseline\n");
    retarget(&fixture, &trigger());
    let (row, _) = doctor_row(&fixture);
    assert_eq!(row["status"], "ok", "{row}");

    let mut elsewhere = trigger();
    elsewhere["owner_machine"] = json!("hm_elsewhere");
    retarget(&fixture, &elsewhere);
    assert_doctor_fails(&fixture, "owned_elsewhere");
    retarget(&fixture, &trigger());

    // An admitted review task that closed without coverage wedges it.
    let runtime = open_runtime(&fixture);
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    evaluate_auto_task(&runtime, &definition, false, Utc::now()).unwrap();
    let consumer = consumer_key(runtime.stored(), "auto-task", CONSUMER).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let baselined = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();
    let landed = commit(&fixture, "landed\n");
    let action_id = fixture.json(&[
        "task",
        "add",
        "--title",
        "Review the frozen batch",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Attach coverage evidence",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let now = Utc::now();
    let mut admitted = baselined.clone();
    admitted.generation += 1;
    admitted.observed = landed.clone();
    admitted.pending_commits = vec![landed.commit.clone()];
    admitted.active = Some(BatchAttempt {
        batch: CoverageBatch {
            schema_version: 1,
            id: "fixture-batch".into(),
            consumer: consumer.clone(),
            epoch: baselined.epoch.clone(),
            repository: baselined.repository.clone(),
            branch: baselined.branch.clone(),
            coverage: baselined.trigger.as_ref().unwrap().coverage,
            from_exclusive: baselined.covered.clone(),
            through_inclusive: landed.clone(),
            commits: vec![landed.commit.clone()],
            deliveries: vec![],
            exclusions: vec![],
            created_at: now,
            max_attempts: 2,
            retry_until: now + chrono::Duration::hours(24),
            security: None,
        },
        input_digest: "fixture-input".into(),
        attempt: 1,
        action_key: "automation:fixture-batch:1".into(),
        action_id: Some(action_id.clone()),
        state: BatchState::Admitted,
        reason: None,
        retry_after: None,
        reissue: None,
    });
    assert!(
        store
            .write(
                |tx| orbit_core::test_support::automation_checkpoint::commit_state(
                    tx, &baselined, &admitted, None
                )
            )
            .unwrap()
    );
    assert_eq!(doctor_row(&fixture).0["status"], "ok", "an open action");
    if crate::confined_answer::defer_confined_answer(
        "review_after_landing_cli::doctor_fails_while_the_after_landing_consumer_cannot_review_landed_work",
    ) {
        return;
    }

    fixture.json_as_operator(&[
        "task", "update", &action_id, "--status", "rejected", "--force", "--json",
    ]);
    assert_doctor_fails(&fixture, "wedged");

    operator_json(
        &fixture,
        &[
            "auto-task",
            "remove",
            CONSUMER,
            "--reason",
            "Disposable opt-out",
            "--json",
        ],
    );
    let (row, _) = doctor_row(&fixture);
    assert_eq!(row["status"], "ok", "deleting the consumer opts out: {row}");
    // The deprecated policy no longer asks for after-landing review, so a
    // deleted consumer is not a doctor problem.
    append_global_config(
        &fixture,
        "\n[operation]\nreview_policy = \"after-landing\"\n",
    );
    assert_eq!(doctor_row(&fixture).0["status"], "ok");

    fixture.json(&["auto-task", "restore", CONSUMER, "--json"]);
    toggle(&fixture, "off");
    assert_eq!(doctor_row(&fixture).0["status"], "ok");

    set_policy(&fixture, "review.timing", "before_pr");
    set_unresolvable_review_crew(&fixture);
    assert_doctor_fails(&fixture, "does not resolve");
}

/// [ORB-14033] Retuning the after-landing consumer no longer holds it for an
/// operator: the next evaluation adopts the edit under a `system:automation`
/// recovery record and one friction, keeps admitting, and `orbit doctor` stays
/// healthy throughout. An edit that changes what the debt means is still held,
/// and doctor names why it was not adopted.
#[test]
fn a_settings_only_edit_is_adopted_without_an_operator() {
    const TEST: &str =
        "review_after_landing_cli::a_settings_only_edit_is_adopted_without_an_operator";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    enable_review_crew(&fixture);
    git(&fixture, &["checkout", "-b", "fixture-delivery"]);
    commit(&fixture, "baseline\n");
    retarget(&fixture, &trigger());
    toggle(&fixture, "on");
    let runtime = open_runtime(&fixture);
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    evaluate_auto_task(&runtime, &definition, false, Utc::now()).unwrap();
    let consumer = consumer_key(runtime.stored(), "auto-task", CONSUMER).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let baselined = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();

    let mut retuned = trigger();
    retuned["max_wait_minutes"] = json!(30);
    retarget(&fixture, &retuned);
    let (row, _) = doctor_row(&fixture);
    assert_eq!(
        row["status"], "ok",
        "an edit the next tick adopts is not an error: {row}"
    );

    let runtime = open_runtime(&fixture);
    let minted = land_and_evaluate(&fixture, &runtime, "landed after retuning\n");
    assert!(minted.is_some(), "the retuned consumer keeps admitting");
    let adopted = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();
    assert_ne!(adopted.epoch, baselined.epoch);
    assert_eq!(adopted.trigger.as_ref().unwrap().max_wait_minutes, 30);
    assert_eq!(adopted.baseline, baselined.baseline);
    assert_eq!(adopted.covered, baselined.covered);

    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    evaluate_auto_task(&runtime, &definition, false, Utc::now()).unwrap();
    let recoveries = store
        .read()
        .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
        .unwrap();
    assert_eq!(recoveries.len(), 1, "{recoveries:?}");
    assert_eq!(recoveries[0].by, "system:automation");
    assert!(recoveries[0].adopted_settings);
    assert_eq!(recoveries[0].previous_epoch, baselined.epoch);
    assert!(
        recoveries[0].reason.contains("max_wait_minutes"),
        "{}",
        recoveries[0].reason
    );
    let frictions = fixture.json(&["friction", "list", "--status", "all", "--json"]);
    let adoption = frictions
        .as_array()
        .unwrap()
        .iter()
        .find(|friction| {
            friction["title"]
                .as_str()
                .is_some_and(|title| title.contains("adopted changed settings"))
        })
        .expect("the automatic adoption notice is listed");
    assert_eq!(adoption["status"], "resolved", "{adoption}");
    assert_eq!(
        adoption["resolved_at"], adoption["created_at"],
        "informational notices resolve at creation"
    );

    let friction_id = adoption["id"].as_str().expect("friction id");
    let search = fixture.json(&[
        "search",
        "automation-settings-adopted",
        "--kind",
        "friction",
        "--all",
        "--json",
    ]);
    assert!(
        search["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| { hit["id"] == friction_id && hit["status"] == "resolved" }),
        "resolved automation notices remain discoverable with --all: {search}"
    );

    let preview = fixture.json(&["auto-task", "recover", CONSUMER, "--json"]);
    assert!(
        preview["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|recovery| {
                recovery["by"] == "system:automation" && recovery["adopted_settings"] == true
            }),
        "the automatically adopted notice remains visible in recovery preview history: {preview}"
    );
    assert_eq!(doctor_row(&fixture).0["status"], "ok");

    let mut moved = retuned.clone();
    moved["branch"] = json!("another-branch");
    retarget(&fixture, &moved);
    assert_doctor_fails(&fixture, "not adopted automatically: branch_changed");
    let runtime = open_runtime(&fixture);
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    let held = evaluate_auto_task(&runtime, &definition, false, Utc::now()).unwrap();
    assert_eq!(held.reason, "definition_changed");
    assert!(held.refusals.contains(&"branch_changed".to_string()));
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().recoveries(&consumer, 10))
            .unwrap()
            .len(),
        1
    );
}

/// [ORB-14168] A local-only workspace with `review.timing = before_pr` is not a
/// healthy review setup, and readiness holds the backlog before a drain
/// would spawn a delivery that admission refuses. A PR workspace with the
/// same switch stays healthy. This fixture's `--root` is a single config
/// layer, so the global/workspace override is covered by the runtime test.
#[test]
fn doctor_and_readiness_hold_a_local_workspace_when_before_pr_is_on() {
    const TEST: &str = "review_after_landing_cli::doctor_and_readiness_hold_a_local_workspace_when_before_pr_is_on";
    if !in_isolated_child_with_provider_paths(TEST) {
        return;
    }

    let fixture = Fixture::new();
    // CLI children cannot inherit an in-process probe; this case tests routing.
    set_policy(&fixture, "workflow.resource_throttle.enabled", "false");
    let provider_bin = install_inert_claude_launcher(&fixture);
    let path_mode = std::env::var("ORBIT_TEST_REVIEW_PROVIDER_PATH_MODE")
        .expect("isolated test child selects a provider PATH mode");
    let doctor_path = provider_path(&path_mode, &provider_bin);
    enable_review_crew(&fixture);
    set_policy(&fixture, "workflow.purpose_crews.review", REVIEW_CREW);
    set_policy(&fixture, "review.timing", "before_pr");

    let doctor = doctor_with_fixture_provider(&fixture, &doctor_path, &provider_bin);
    let row = &doctor.review_row;
    assert_eq!(row["status"], "ok", "{}", doctor.diagnostics());
    assert!(
        doctor.success,
        "a PR workspace may hold PR creation for review; {}",
        doctor.diagnostics()
    );
    assert!(
        !row["message"]
            .as_str()
            .unwrap()
            .contains("local-only delivery"),
        "{}",
        doctor.diagnostics()
    );

    fixture
        .command(&[
            "workspace",
            "init",
            "--name",
            "audit-qa",
            "--ship-mode",
            "local",
            "--force",
        ])
        .assert()
        .success();
    let shown = fixture.command(&["workspace", "show"]).output().unwrap();
    assert!(shown.status.success(), "{shown:?}");
    let shown = String::from_utf8(shown.stdout).unwrap();
    assert!(
        shown
            .lines()
            .any(|line| line.contains("ship_mode:") && line.contains("local")),
        "{shown}"
    );

    let doctor = doctor_with_fixture_provider(&fixture, &doctor_path, &provider_bin);
    let row = &doctor.review_row;
    assert_eq!(row["status"], "error", "{}", doctor.diagnostics());
    assert!(
        !doctor.success,
        "doctor must fail while every local delivery would; {}",
        doctor.diagnostics()
    );
    let message = row["message"].as_str().unwrap();
    assert!(
        message.contains("review.timing = before_pr (global)")
            && message.contains("local-only delivery"),
        "{}",
        doctor.diagnostics()
    );
    let remediation = row["remediation"].as_str().unwrap();
    assert!(
        remediation.contains("`orbit config set review.timing off`"),
        "{}",
        doctor.diagnostics()
    );

    set_policy(&fixture, "review.timing", "off");
    let doctor = doctor_with_fixture_provider(&fixture, &doctor_path, &provider_bin);
    let row = &doctor.review_row;
    assert_eq!(
        row["status"],
        "ok",
        "turning the switch off clears the local-route failure: {}",
        doctor.diagnostics()
    );
    assert!(doctor.success, "{}", doctor.diagnostics());

    set_policy(&fixture, "review.timing", "before_pr");
    let doctor = doctor_with_fixture_provider(&fixture, &doctor_path, &provider_bin);
    let row = &doctor.review_row;
    assert_eq!(row["status"], "error", "{}", doctor.diagnostics());
    assert!(
        row["message"]
            .as_str()
            .unwrap()
            .contains("review.timing = before_pr (global)"),
        "{}",
        doctor.diagnostics()
    );

    let added = fixture.json(&[
        "task",
        "add",
        "--title",
        "local hold",
        "--description",
        "Held before a local delivery.",
        "--type",
        "chore",
        "--context",
        "dir:.",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Readiness names the hold.",
        "--json",
    ]);
    let task_id = added["id"].as_str().unwrap().to_string();
    fixture
        .command(&["task", "update", &task_id, "--status", "backlog"])
        .assert()
        .success();
    let readiness = fixture.json(&["run", "readiness", &task_id, "--json"]);
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task_id)
        .unwrap_or_else(|| panic!("{task_id} missing: {readiness}"));
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "local_route_before_pr", "{entry}");
    assert!(
        entry["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("review.timing = before_pr (global)")),
        "{entry}"
    );
    let text = fixture.command(&["run", "readiness"]).output().unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains(&task_id)
            && text.contains("local_route_before_pr")
            && text.contains("review.timing = before_pr (global)"),
        "{text}"
    );

    // PR admission needs a remote on a forge host; this one is never contacted.
    git(
        &fixture,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/orbit-test/audit-qa.git",
        ],
    );
    fixture
        .command(&[
            "workspace",
            "init",
            "--name",
            "audit-qa",
            "--ship-mode",
            "pr",
            "--force",
        ])
        .assert()
        .success();
    let readiness = fixture.json(&["run", "readiness", &task_id, "--json"]);
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task_id)
        .unwrap_or_else(|| panic!("{task_id} missing: {readiness}"));
    assert_eq!(entry["eligible"], true, "{entry}");
    assert_eq!(entry["reason"], "ready", "{entry}");
    let doctor = doctor_with_fixture_provider(&fixture, &doctor_path, &provider_bin);
    assert_eq!(
        doctor.review_row["status"],
        "ok",
        "{}",
        doctor.diagnostics()
    );
    assert!(
        doctor.success,
        "the PR route keeps before-PR review eligible; {}",
        doctor.diagnostics()
    );
}

/// [ORB-15192] An owner that lists follower machines in
/// `review.before_landing_hosts` keeps its own before-landing review off, and
/// `orbit config show` and `orbit doctor` name the machines whose claims it
/// turns that review on for.
#[test]
fn before_landing_hosts_are_shown_beside_the_switch_they_extend() {
    const TEST: &str =
        "review_after_landing_cli::before_landing_hosts_are_shown_beside_the_switch_they_extend";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    set_policy(&fixture, "workflow.resource_throttle.enabled", "false");
    enable_review_crew(&fixture);
    set_policy(&fixture, "workflow.purpose_crews.review", REVIEW_CREW);
    set_policy(&fixture, "review.before_landing_hosts", "[\"hm_mac\"]");

    let config = fixture.json(&["config", "show", "--json"]);
    let before_landing = &config["review"]["before_landing"];
    assert_eq!(before_landing["enabled"], false, "{config}");
    assert_eq!(before_landing["hosts"], json!(["hm_mac"]), "{config}");
    assert_eq!(before_landing["hosts_source"], "global", "{config}");
    let (row, _) = doctor_row(&fixture);
    assert!(
        row["message"]
            .as_str()
            .unwrap()
            .contains("on for claims from hm_mac (review.before_landing_hosts, global)"),
        "{row}"
    );
}

/// [ORB-14849] `orbit config show` and `orbit doctor` print the
/// before-landing switch with its source, an edit that would turn on both
/// review layers before landing is refused naming both keys, and a local-only
/// workspace with it on fails doctor and is held by readiness under its own
/// code.
#[test]
fn before_landing_is_shown_refused_beside_before_pr_and_held_on_a_local_route() {
    const TEST: &str = "review_after_landing_cli::before_landing_is_shown_refused_beside_before_pr_and_held_on_a_local_route";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = Fixture::new();
    set_policy(&fixture, "workflow.resource_throttle.enabled", "false");
    enable_review_crew(&fixture);
    set_policy(&fixture, "workflow.purpose_crews.review", REVIEW_CREW);
    set_policy(&fixture, "review.timing", "before_landing");

    let config = fixture.json(&["config", "show", "--json"]);
    let before_landing = &config["review"]["before_landing"];
    assert_eq!(before_landing["enabled"], true, "{config}");
    assert_eq!(before_landing["source"], "global", "{config}");
    assert_eq!(config["review"]["before_pr"]["enabled"], false, "{config}");
    let text = fixture
        .command(&["config", "show", "--all"])
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("before-landing: on (review.timing, global)"),
        "{text}"
    );
    let default_text = fixture.command(&["config", "show"]).output().unwrap();
    assert!(default_text.status.success(), "{default_text:?}");
    let default_text = String::from_utf8(default_text.stdout).unwrap();
    assert!(
        !default_text.contains("\nReview:\n"),
        "default config show drops the Review summary that restates review.timing: {default_text}"
    );
    let (row, _) = doctor_row(&fixture);
    assert!(
        row["message"]
            .as_str()
            .unwrap()
            .contains("before-landing review: on (review.timing, global)"),
        "{row}"
    );

    // The deprecated switch cannot be set beside the timing; its refusal
    // names the one key that holds the review layer now.
    let refused = fixture
        .command(&["config", "set", "--global", "review.before_pr", "true"])
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("review.before_pr") && stderr.contains("set review.timing"),
        "{stderr}"
    );

    fixture
        .command(&[
            "workspace",
            "init",
            "--name",
            "audit-qa",
            "--ship-mode",
            "local",
            "--force",
        ])
        .assert()
        .success();
    let (row, success) = doctor_row(&fixture);
    assert_eq!(row["status"], "error", "{row}");
    assert!(!success, "{row}");
    assert!(
        row["message"]
            .as_str()
            .unwrap()
            .contains("review.timing = before_landing (global)"),
        "{row}"
    );
    assert!(
        row["remediation"]
            .as_str()
            .unwrap()
            .contains("`orbit config set review.timing off`"),
        "{row}"
    );

    let added = fixture.json(&[
        "task",
        "add",
        "--title",
        "local hold",
        "--description",
        "Held before a local delivery.",
        "--type",
        "chore",
        "--context",
        "dir:.",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Readiness names the hold.",
        "--json",
    ]);
    let task_id = added["id"].as_str().unwrap().to_string();
    fixture
        .command(&["task", "update", &task_id, "--status", "backlog"])
        .assert()
        .success();
    let readiness = fixture.json(&["run", "readiness", &task_id, "--json"]);
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task_id)
        .unwrap_or_else(|| panic!("{task_id} missing: {readiness}"));
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "local_route_before_landing", "{entry}");
    let text = fixture.command(&["run", "readiness"]).output().unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("local_route_before_landing")
            && text.contains("review.timing = before_landing (global)"),
        "{text}"
    );
}

#[test]
fn historical_timing_spellings_keep_task_commands_and_config_writes_usable() {
    const TEST: &str = "review_after_landing_cli::historical_timing_spellings_keep_task_commands_and_config_writes_usable";
    if !in_isolated_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let path = fixture.root.join("config.toml");
    set_policy(&fixture, "review.timing", "off");
    for (spelling, canonical) in [
        ("off", "off"),
        ("none", "off"),
        ("after_landing", "off"),
        ("after-landing", "off"),
        ("before_pr", "before_pr"),
        ("before-pr", "before_pr"),
        ("before_landing", "before_landing"),
        ("before-landing", "before_landing"),
    ] {
        let mut document: toml::Value =
            toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        document["review"]["timing"] = toml::Value::String(spelling.into());
        fs::write(&path, toml::to_string(&document).unwrap()).unwrap();
        let added = fixture.json(&[
            "task",
            "add",
            "--title",
            spelling,
            "--complexity",
            "low",
            "--acceptance-criteria",
            "Configuration remains usable",
            "--json",
        ]);
        let id = added["id"].as_str().unwrap();
        assert_eq!(fixture.json(&["task", "show", id, "--json"])["id"], id);
        let listed = fixture.json(&["task", "list", "--json"]);
        assert!(
            listed
                .as_array()
                .unwrap()
                .iter()
                .any(|task| task["id"] == id)
        );
        set_policy(&fixture, "review.timing", spelling);
        let saved: toml::Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["review"]["timing"].as_str(), Some(canonical));
    }
    let mut document: toml::Value = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    document["review"]["timing"] = toml::Value::String("invalid-timing".into());
    fs::write(&path, toml::to_string(&document).unwrap()).unwrap();
    let output = fixture
        .command(&["task", "list", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    for required in [
        path.display().to_string(),
        "review.timing".into(),
        "invalid-timing".into(),
        "none".into(),
        "before-pr".into(),
        "after_landing".into(),
    ] {
        assert!(error.contains(&required), "{error}");
    }
}

/// Doctor's exported command must preserve policy for every persisted timing
/// spelling and write a file the previous release can still read.
#[test]
fn doctor_timing_alias_rewrite_preserves_policy_and_legacy_readability() {
    use orbit_core::app::doctor::remove_retired_config_keys;

    const TEST: &str = "review_after_landing_cli::doctor_timing_alias_rewrite_preserves_policy_and_legacy_readability";
    if !in_isolated_child(TEST) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let path = workspace.join("config.toml");
    for (alias, canonical) in [
        ("off", "off"),
        ("none", "off"),
        ("after_landing", "off"),
        ("after-landing", "off"),
        ("before_pr", "before_pr"),
        ("before-pr", "before_pr"),
        ("before_landing", "before_landing"),
        ("before-landing", "before_landing"),
    ] {
        std::fs::write(
            &path,
            format!("[review]\ntiming = {alias:?}\n[operation]\nreview_minutes = 30\n"),
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let before = runtime.base().operation_policy().clone();
        let repaired = remove_retired_config_keys(runtime.base()).unwrap();
        assert!(
            repaired
                .removed
                .iter()
                .any(|key| key.key == "operation.review_minutes")
        );
        let document: toml::Value =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(document["review"]["timing"].as_str(), Some(canonical));
        let reloaded = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        assert_eq!(reloaded.base().operation_policy(), &before, "{alias}");
        let saved = std::fs::read(&path).unwrap();
        assert!(
            remove_retired_config_keys(reloaded.base())
                .unwrap()
                .removed
                .is_empty()
        );
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
}
