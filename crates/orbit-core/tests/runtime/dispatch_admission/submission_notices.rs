//! What a drain start or a ship submission reports while it proceeds, and
//! what a drain stop returns. CLI, MCP and the dashboard render the same
//! `submission_notices` and `DrainAdmissionsStopResult::to_json`.

use chrono::Utc;
use orbit_core::app::run::{
    AutoDrainRequest, AutoDrainSubmissionProfile, AutoDrainSubmissionSource, Command,
    SubmissionKind, SubmissionNotices,
};
use orbit_core::runtime::Run;
use orbit_engine::HostEnvironment;
use orbit_types::task::HostOs;
use orbit_types::workflow::{ChildDispatch, PipelineState};
use serde_json::{Value, json};
use std::path::Path;
use tempfile::TempDir;

use super::{PressureProbe, Seed, as_operator, running_run, seed};

// Not `ORBIT_`-prefixed: those names are never reported unset.
const UNSET_PASS: &str = "FIXTURE_NOTICE_TOKEN";

/// A Linux host under sustained memory pressure, whose operator passes a
/// variable this environment does not hold, configured by `extra`.
fn throttled_runtime(root: &Path, extra: &str) -> Run {
    crate::scenarios::require_isolated_mutable_fixture(
        "dispatch_admission::submission_notices::throttled_runtime",
    );
    let global = root.join("home/.orbit");
    let workspace = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        global.join("config.toml"),
        format!(
            "[execution.env]\npass = [\"HOME\", \"PATH\", \"CLAUDE_CODE_OAUTH_TOKEN\", \"{UNSET_PASS}\"]\n\n{extra}"
        ),
    )
    .unwrap();
    let probe = PressureProbe::calm();
    let runtime = orbit_core::runtime::with_host_os(
        orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots(&global, &workspace).unwrap(),
            probe.clone(),
        ),
        Some(HostOs::Linux),
    );
    probe.sustain_memory(&runtime, 95.0);
    runtime
}

fn receipt(notices: &SubmissionNotices) -> Value {
    let mut receipt = json!({});
    notices.insert_into(&mut receipt);
    receipt
}

fn each_submission_kind_carries_its_notices() {
    // This fixture's host holds its worker credential, so the Claude credential
    // warning [ORB-16663] on macOS stays out of the notices it asserts.
    let _credential =
        orbit_common::test_env::scoped([("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-worker-token"))]);
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = throttled_runtime(root.path(), "");
    let mac = seed(
        &runtime,
        Seed {
            title: "mac only",
            tags: &["os:macos"],
            ..Seed::default()
        },
    );
    let hold = orbit_core::unit::distributed::admission_resource_throttle(runtime.host())
        .throttle
        .expect("sustained memory pressure throttles")
        .hold_reason();

    let drain = orbit_core::app::run::submission_notices(&runtime, SubmissionKind::Drain);
    let warnings = drain.warnings();
    assert_eq!(warnings.len(), 3, "{warnings:#?}");
    assert_eq!(warnings[0], hold);
    assert!(
        warnings[1].contains(&mac.id) && warnings[1].contains("another OS"),
        "{warnings:#?}"
    );
    assert!(
        warnings[2].contains(UNSET_PASS) && warnings[2].contains("execution.env.pass"),
        "the unset pass-listed name is a warning, not a bare stderr line: {warnings:#?}"
    );
    assert_eq!(drain.validation_env_warning, None);
    let notes = drain.notes();
    assert!(
        notes.len() == 1 && notes[0].contains("workflow.required_validation_commands"),
        "{notes:?}"
    );
    let started = receipt(&drain);
    assert_eq!(started["warning"], warnings.join("\n"), "{started}");
    assert_eq!(started["note"], notes[0], "{started}");
    assert_eq!(
        started["resource_throttle"]["resources"][0]["resource"], "memory",
        "a drain's receipt carries the throttle detail: {started}"
    );
    assert!(started.get("validation_env_warning").is_none(), "{started}");

    // The owner orders a pull drain's work, so this host's backlog is not named.
    let pull = orbit_core::app::run::submission_notices(&runtime, SubmissionKind::PullDrain);
    assert_eq!(
        pull.warnings(),
        [warnings[0].clone(), warnings[2].clone()],
        "{pull:#?}"
    );
    assert_eq!(pull.notes(), notes);

    // An explicit ship proceeds under the throttle and says so; discovery is
    // refused while throttled, so it has nothing to warn about. Neither runs
    // a drain, so neither notes the required-validation configuration.
    let explicit =
        orbit_core::app::run::submission_notices(&runtime, SubmissionKind::Ship { explicit: true });
    assert_eq!(
        explicit.warnings(),
        [warnings[0].clone(), warnings[2].clone()]
    );
    assert!(explicit.notes().is_empty());
    let shipped = receipt(&explicit);
    assert!(
        shipped.get("resource_throttle").is_none() && shipped.get("note").is_none(),
        "a ship receipt carries the throttle only as a warning: {shipped}"
    );
    let discovery = orbit_core::app::run::submission_notices(
        &runtime,
        SubmissionKind::Ship { explicit: false },
    );
    assert_eq!(discovery.warnings(), [warnings[2].clone()]);

    // A job start carries only the missing-environment warnings: no throttle,
    // host-OS backlog, validation-env, required-validation or containment notice.
    let job = orbit_core::app::run::submission_notices(&runtime, SubmissionKind::Job);
    assert_eq!(job.warnings(), [warnings[2].clone()], "{job:#?}");
    assert!(job.notes().is_empty(), "{job:#?}");
    let job_receipt = receipt(&job);
    assert_eq!(job_receipt["warning"], warnings[2], "{job_receipt}");
    assert!(
        job_receipt.get("resource_throttle").is_none()
            && job_receipt.get("validation_env_warning").is_none()
            && job_receipt.get("note").is_none(),
        "a job receipt carries only missing-environment warnings: {job_receipt}"
    );
}

fn a_validation_environment_warning_reaches_every_kind() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    // A fixture HOME whose shell profiles all exit makes the login-shell
    // probe fail, which is the validation-environment warning.
    let home = root.path().join("shell-home");
    std::fs::create_dir_all(home.join(".config/fish")).unwrap();
    for profile in [
        ".zprofile",
        ".zshrc",
        ".bash_profile",
        ".bashrc",
        ".profile",
        ".config/fish/config.fish",
    ] {
        std::fs::write(home.join(profile), "exit 42\n").unwrap();
    }
    let _env = orbit_common::test_env::scoped([
        ("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-worker-token")),
        ("HOME", Some(home.to_str().unwrap())),
    ]);
    let runtime = throttled_runtime(
        root.path(),
        "[workflow]\nrequired_validation_commands = [\"make ci-fast\"]\n",
    );
    let warning = runtime
        .base()
        .validation_env_preflight_warning()
        .expect("a failing login-shell probe warns");
    for kind in [
        SubmissionKind::Drain,
        SubmissionKind::PullDrain,
        SubmissionKind::Ship { explicit: true },
        SubmissionKind::Ship { explicit: false },
    ] {
        let notices = orbit_core::app::run::submission_notices(&runtime, kind);
        assert!(
            notices.warnings().contains(&warning),
            "{kind:?}: {notices:#?}"
        );
        assert!(
            notices.notes().is_empty(),
            "{kind:?}: configured required validation needs no note"
        );
        let receipt = receipt(&notices);
        assert_eq!(receipt["validation_env_warning"], warning, "{kind:?}");
        assert!(
            receipt["warning"]
                .as_str()
                .is_some_and(|lines| lines.split('\n').any(|line| line == warning)),
            "{kind:?}: {receipt}"
        );
    }
    // Validation-environment preflight warnings stay drain and ship only.
    let job = orbit_core::app::run::submission_notices(&runtime, SubmissionKind::Job);
    assert_eq!(job.validation_env_warning, None, "{job:#?}");
    assert!(
        !job.warnings().contains(&warning),
        "job starts do not carry validation_env_warning: {job:#?}"
    );
}

/// MCP returns the stop projection CLI and the dashboard return, inside its
/// own envelope.
fn an_mcp_stop_returns_the_shared_projection() {
    let (_root, runtime, _repo) = super::runtime();
    let drain = running_run(&runtime, "workspace_auto_pipeline", json!({}));
    let child = running_run(&runtime, "task_auto_pipeline", json!({}));
    let mut state = PipelineState::new(drain.clone(), "workspace_auto_pipeline".into(), json!({}));
    state.record_child_dispatch(ChildDispatch::submitted(
        child.clone(),
        "task_auto_pipeline".into(),
        "invoke_detached".into(),
        false,
        false,
        Utc::now(),
    ));
    orbit_core::app::run::write_run_state(runtime.stored(), &drain, &state).unwrap();
    let workspace = runtime.base().workspace_id().unwrap();

    let stopped = as_operator(
        &runtime,
        "orbit.workflow.auto",
        json!({"workspace": workspace, "action": "stop"}),
    );
    assert_eq!(stopped["action"], "stop", "{stopped}");
    assert_eq!(stopped["schema_version"], 1, "{stopped}");
    assert_eq!(stopped["outcome"], "stopped", "{stopped}");
    assert_eq!(stopped["pull_settlements"], json!([]), "{stopped}");
    assert_eq!(
        stopped["coordinators"],
        json!([{
            "run_id": drain,
            "job_id": "workspace_auto_pipeline",
            "outcome": "stopped",
            "remaining_children": [{
                "run_id": child,
                "job_name": "task_auto_pipeline",
                "phase": "submitted",
                "child_status": "running",
            }],
            "forced_runs": [],
        }]),
        "{stopped:#}"
    );
}

fn local_drain_start(runtime: &Run, slots: u32, profile: AutoDrainSubmissionProfile) -> Value {
    match profile {
        AutoDrainSubmissionProfile::Tool => {
            let workspace = runtime.base().workspace_id().unwrap();
            orbit_core::test_support::EngineHost::new(runtime)
                .run_tool_with_context(
                    "orbit.workflow.auto",
                    json!({
                        "workspace": workspace,
                        "action": "start",
                        "for_seconds": 60,
                        "concurrency": slots,
                    }),
                    orbit_tools::ToolContext {
                        session_context: orbit_types::tool::ToolSessionContext {
                            transport: Some(orbit_types::tool::McpTransport::Local),
                            origin_session_id: Some("pilot-note-fixture".into()),
                            effective_capabilities: std::collections::BTreeSet::from([
                                orbit_types::tool::McpCapability::Operator,
                            ]),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                )
                .expect("start Tool-profile drain")
        }
        AutoDrainSubmissionProfile::Cli => {
            let core = orbit_core::composition::core_for_command(runtime.clone());
            orbit_core::app::run::exec(
                &core,
                Command::auto(
                    AutoDrainRequest {
                        for_seconds: Some(60),
                        max_active_leaf_runs: Some(slots),
                        actor: Some("fixture"),
                        trigger: orbit_types::workflow::JobRunTrigger::cli(),
                        ..Default::default()
                    },
                    profile,
                ),
            )
            .expect("start CLI-profile drain")
            .value
            .to_json()
        }
        AutoDrainSubmissionProfile::Http => {
            let core = orbit_core::composition::core_for_service(runtime.clone());
            orbit_core::app::run::exec(
                &core,
                Command::dashboard_auto(AutoDrainRequest {
                    for_seconds: Some(60),
                    max_active_leaf_runs: Some(slots),
                    actor: Some("fixture"),
                    trigger: orbit_types::workflow::JobRunTrigger::dashboard(),
                    ..Default::default()
                }),
            )
            .expect("start HTTP-profile drain")
            .value
            .to_json()
        }
    }
}

/// One local drain start under an owned substitute worker. The guard settles
/// the launched worker and its startup observer before the fixture workspace
/// goes, on a passing run, a failed receipt assertion or a start that errors
/// after launch; when settling fails it keeps the workspace. `started`
/// receives the workspace root and run ID as soon as the start returns.
fn check_drain_receipt_pilot_note(
    profile: AutoDrainSubmissionProfile,
    slots: u32,
    expected_note: bool,
    started: &mut Option<(std::path::PathBuf, String)>,
) {
    let (root, runtime, repo) = super::runtime();
    let root = std::sync::Arc::new(root);
    let jobs = root.path().join("home/.orbit/resources/jobs");
    orbit_common::fs::io::create_private_dir_all(&jobs).unwrap();
    orbit_common::fs::io::atomic_write_text(
        &jobs.join("workspace_auto_pipeline.yaml"),
        include_str!("../../../assets/jobs/workspace_auto_pipeline.yaml"),
    )
    .unwrap();
    let mut owned =
        crate::worker_fixture::install_owned_workers(&root.path().join("release-workers"), repo);
    owned.retain_workspace(root.clone());

    let receipt = local_drain_start(&runtime, slots, profile);
    let run_id = receipt["run_id"].as_str().expect("started run id");
    *started = Some((root.path().to_path_buf(), run_id.to_string()));
    let notes = receipt["note"].as_str().unwrap_or_default();
    let has_pilot_note = notes
        .lines()
        .any(|note| note.starts_with("Task pilot is off:"));
    assert_eq!(
        has_pilot_note, expected_note,
        "{profile:?} start with {slots} slots: {receipt:#}"
    );
    owned.release_and_wait(&[run_id.to_string()]);
}

/// Local drain receipts use their recorded slot count for the task-pilot-off note.
fn drain_receipt_profiles_use_recorded_slots_for_the_task_pilot_note() {
    for profile in [
        AutoDrainSubmissionProfile::Cli,
        AutoDrainSubmissionProfile::Tool,
        AutoDrainSubmissionProfile::Http,
    ] {
        for (slots, expected_note) in [(1, false), (3, true)] {
            check_drain_receipt_pilot_note(profile, slots, expected_note, &mut None);
        }
    }
}

/// A receipt assertion that fails after the launch unwinds through the guard,
/// which settles the worker and observer, so the fixture workspace is gone
/// afterwards rather than kept for a worker still using it.
fn a_failed_receipt_assertion_settles_the_worker_before_the_workspace_goes() {
    type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>;
    struct PanicHookGuard(Option<std::sync::Arc<PanicHook>>);
    impl Drop for PanicHookGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                drop(std::panic::take_hook());
                if let Ok(original) = std::sync::Arc::try_unwrap(previous) {
                    std::panic::set_hook(original);
                }
            }
        }
    }

    const EXPECTED_MESSAGE: &str = "Tool start with 1 slots";
    let mut started = None;
    let unwound = {
        // This table runs sequentially in an isolated `--test-threads=1` child.
        // Filter only the intentional assertion panic so passing CI logs do
        // not emit a spurious panic line while unexpected panics still print.
        let previous = std::sync::Arc::new(std::panic::take_hook());
        let fallback = std::sync::Arc::clone(&previous);
        std::panic::set_hook(Box::new(move |info| {
            let text = info
                .payload()
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| info.payload().downcast_ref::<&str>().copied())
                .unwrap_or_default();
            if !text.contains(EXPECTED_MESSAGE) {
                fallback(info);
            }
        }));
        let _restore_hook = PanicHookGuard(Some(previous));
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // One slot carries no pilot note, so expecting one fails the receipt.
            check_drain_receipt_pilot_note(AutoDrainSubmissionProfile::Tool, 1, true, &mut started);
        }))
    };
    let payload = unwound.expect_err("the wrong pilot-note expectation fails");
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(
        message.contains(EXPECTED_MESSAGE),
        "expected wrong pilot-note assertion panic, got: {message}"
    );
    let (root, run_id) = started.expect("the drain started before the assertion failed");
    assert!(
        !root.exists(),
        "a settled worker releases the workspace of {run_id}"
    );
}

/// Admit a local drain with `slots` (explicit `Some` or implicit `None`) on a
/// runtime whose job catalog holds the shipped default, returning the invoke
/// receipt inputs and the catalog path so a test can break the catalog
/// between admission and the receipt rebuild.
fn admit_local_drain_for_receipt_rebuild(
    runtime: &Run,
    slots: Option<u32>,
) -> orbit_core::app::run::PipelineInvokeResult {
    orbit_core::app::run::submit_workspace_auto_run(
        runtime,
        AutoDrainRequest {
            for_seconds: Some(60),
            max_active_leaf_runs: slots,
            actor: Some("fixture"),
            trigger: orbit_types::workflow::JobRunTrigger::cli(),
            ..Default::default()
        },
    )
    .expect("admit local drain")
}

/// [ORB-31111] An explicit MCP Tool ceiling survives a catalog reread
/// failure after admission: the persisted run input already carries the
/// ceiling, so the receipt still returns the admitted run ID.
fn tool_receipt_keeps_run_id_when_catalog_unreadable_after_admission() {
    let (root, runtime, repo) = super::runtime();
    let root = std::sync::Arc::new(root);
    let jobs = root.path().join("home/.orbit/resources/jobs");
    orbit_common::fs::io::create_private_dir_all(&jobs).unwrap();
    let catalog_path = jobs.join("workspace_auto_pipeline.yaml");
    orbit_common::fs::io::atomic_write_text(
        &catalog_path,
        include_str!("../../../assets/jobs/workspace_auto_pipeline.yaml"),
    )
    .unwrap();
    let mut owned =
        crate::worker_fixture::install_owned_workers(&root.path().join("release-workers"), repo);
    owned.retain_workspace(root.clone());

    let invoke = admit_local_drain_for_receipt_rebuild(&runtime, Some(1));

    // Break the catalog only after admission committed the run.
    std::fs::write(&catalog_path, "::: not yaml :::\n\t: : :\n").unwrap();
    assert!(
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "workspace_auto_pipeline")
            .is_err(),
        "catalog must be unreadable for the receipt rebuild"
    );

    let receipt = orbit_core::test_support::auto_drain_submission_receipt(
        &runtime,
        &invoke,
        AutoDrainSubmissionSource::Local,
        AutoDrainSubmissionProfile::Tool,
    )
    .expect("Tool receipt still returns the admitted run");
    assert_eq!(receipt.run_id, invoke.run_id);
    let rendered = receipt.to_json();
    assert_eq!(rendered["run_id"], serde_json::json!(invoke.run_id));
    assert!(
        !receipt
            .warnings()
            .iter()
            .any(|warning| warning.contains("could not read recorded drain limit")),
        "explicit ceiling needs no catalog reread: {receipt:#?}"
    );
    assert!(
        !rendered["note"]
            .as_str()
            .unwrap_or_default()
            .lines()
            .any(|note| note.starts_with("Task pilot is off:")),
        "single-slot explicit start adds no pilot-off note: {rendered:#}"
    );
    owned.release_and_wait(std::slice::from_ref(&invoke.run_id));
}

/// [ORB-31111] A notice-only slot lookup that fails after admission stays
/// best-effort (STD-02 R31): the MCP start still succeeds, and the lookup
/// failure is observable as a receipt warning (R32).
fn tool_receipt_reports_notice_only_limit_failure_and_still_succeeds() {
    let (root, runtime, repo) = super::runtime();
    let root = std::sync::Arc::new(root);
    let jobs = root.path().join("home/.orbit/resources/jobs");
    orbit_common::fs::io::create_private_dir_all(&jobs).unwrap();
    let catalog_path = jobs.join("workspace_auto_pipeline.yaml");
    orbit_common::fs::io::atomic_write_text(
        &catalog_path,
        include_str!("../../../assets/jobs/workspace_auto_pipeline.yaml"),
    )
    .unwrap();
    let mut owned =
        crate::worker_fixture::install_owned_workers(&root.path().join("release-workers"), repo);
    owned.retain_workspace(root.clone());

    let invoke = admit_local_drain_for_receipt_rebuild(&runtime, None);

    std::fs::write(&catalog_path, "::: not yaml :::\n\t: : :\n").unwrap();
    assert!(
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "workspace_auto_pipeline")
            .is_err(),
        "catalog must be unreadable for the receipt rebuild"
    );

    let receipt = orbit_core::test_support::auto_drain_submission_receipt(
        &runtime,
        &invoke,
        AutoDrainSubmissionSource::Local,
        AutoDrainSubmissionProfile::Tool,
    )
    .expect("Tool receipt stays successful when the slot lookup fails");
    assert_eq!(receipt.run_id, invoke.run_id);
    assert!(
        receipt
            .warnings()
            .iter()
            .any(|warning| warning.contains("could not read recorded drain limit")),
        "catalog failure must be observable: {receipt:#?}"
    );
    let rendered = receipt.to_json();
    assert_eq!(rendered["run_id"], serde_json::json!(invoke.run_id));
    assert!(
        rendered["warning"]
            .as_str()
            .unwrap_or_default()
            .contains("could not read recorded drain limit"),
        "Tool JSON must surface the lookup failure: {rendered:#}"
    );
    owned.release_and_wait(std::slice::from_ref(&invoke.run_id));
}

/// [ORB-31111] The CLI receipt's recorded-slot lookup that fails after
/// admission stays best-effort (STD-02 R31): the start still succeeds, the
/// failure is observable as a receipt warning (R32), and the CLI JSON carries
/// that warning.
fn cli_receipt_reports_recorded_slot_failure_and_still_succeeds() {
    let (root, runtime, repo) = super::runtime();
    let root = std::sync::Arc::new(root);
    let jobs = root.path().join("home/.orbit/resources/jobs");
    orbit_common::fs::io::create_private_dir_all(&jobs).unwrap();
    let catalog_path = jobs.join("workspace_auto_pipeline.yaml");
    orbit_common::fs::io::atomic_write_text(
        &catalog_path,
        include_str!("../../../assets/jobs/workspace_auto_pipeline.yaml"),
    )
    .unwrap();
    let mut owned =
        crate::worker_fixture::install_owned_workers(&root.path().join("release-workers"), repo);
    owned.retain_workspace(root.clone());

    let invoke = admit_local_drain_for_receipt_rebuild(&runtime, None);

    std::fs::write(&catalog_path, "::: not yaml :::\n\t: : :\n").unwrap();
    assert!(
        orbit_core::app::run::show_job_catalog_entry(runtime.host(), "workspace_auto_pipeline")
            .is_err(),
        "catalog must be unreadable for the receipt rebuild"
    );

    let receipt = orbit_core::test_support::auto_drain_submission_receipt(
        &runtime,
        &invoke,
        AutoDrainSubmissionSource::Local,
        AutoDrainSubmissionProfile::Cli,
    )
    .expect("CLI receipt stays successful when the slot lookup fails");
    assert_eq!(receipt.run_id, invoke.run_id);
    assert!(
        receipt
            .warnings()
            .iter()
            .any(|warning| warning.contains("could not read recorded drain limit")),
        "catalog failure must be observable: {receipt:#?}"
    );
    let rendered = receipt.to_json();
    assert_eq!(rendered["run_id"], serde_json::json!(invoke.run_id));
    assert!(
        rendered["warning"]
            .as_str()
            .unwrap_or_default()
            .contains("could not read recorded drain limit"),
        "CLI JSON must surface the lookup failure: {rendered:#}"
    );
    owned.release_and_wait(std::slice::from_ref(&invoke.run_id));
}

/// [ORB-31112] An omitted concurrency override inherits the catalog ceiling
/// for the Tool pilot-off note, whether the catalog quotes it or not. An
/// explicit integer override still wins over the catalog.
fn omitted_override_inherits_catalog_ceiling_for_tool_pilot_note() {
    fn tool_pilot_note_present(catalog_literal: &str, explicit: Option<u32>) -> bool {
        let (root, runtime, repo) = super::runtime();
        let root = std::sync::Arc::new(root);
        let jobs = root.path().join("home/.orbit/resources/jobs");
        orbit_common::fs::io::create_private_dir_all(&jobs).unwrap();
        let shipped = include_str!("../../../assets/jobs/workspace_auto_pipeline.yaml");
        let patched = shipped.replacen(
            "    max_active_leaf_runs: 5",
            &format!("    max_active_leaf_runs: {catalog_literal}"),
            1,
        );
        assert_ne!(
            patched, shipped,
            "catalog ceiling literal was not replaced for {catalog_literal}"
        );
        orbit_common::fs::io::atomic_write_text(
            &jobs.join("workspace_auto_pipeline.yaml"),
            &patched,
        )
        .unwrap();
        // Each launch owns its workers: the guard retains the workspace and
        // settles the worker plus its startup observer before the root can go,
        // on success and on unwind after launch.
        let mut owned = crate::worker_fixture::install_owned_workers(
            &root.path().join("release-workers"),
            repo,
        );
        owned.retain_workspace(root.clone());
        let invoke = admit_local_drain_for_receipt_rebuild(&runtime, explicit);
        let receipt = orbit_core::test_support::auto_drain_submission_receipt(
            &runtime,
            &invoke,
            AutoDrainSubmissionSource::Local,
            AutoDrainSubmissionProfile::Tool,
        )
        .expect("Tool receipt for catalog-ceiling pilot note");
        let rendered = receipt.to_json();
        let notes = rendered["note"].as_str().unwrap_or_default().to_string();
        let has_note = notes
            .lines()
            .any(|note| note.starts_with("Task pilot is off:"));
        assert_eq!(
            has_note,
            receipt
                .notes()
                .iter()
                .any(|note| note.starts_with("Task pilot is off:")),
            "rendered note and receipt notes agree for catalog {catalog_literal} explicit {explicit:?}: {rendered:#}"
        );
        owned.release_and_wait(std::slice::from_ref(&invoke.run_id));
        has_note
    }

    for (literal, expected, label) in [
        ("3", true, "numeric three"),
        ("\"3\"", true, "quoted three"),
        ("1", false, "numeric one"),
        ("\"1\"", false, "quoted one"),
        // [ORB-31151] A present-but-empty catalog default is the admission
        // default (five slots), so the pilot-off note matches the default.
        ("null", true, "null default sentinel"),
        ("\"\"", true, "empty-string default sentinel"),
        ("\"   \"", true, "whitespace-only default sentinel"),
        // [ORB-31176] A quoted null renders to the characters `null`, which
        // `render_value` reparses as JSON null before admission, so it
        // resolves to the five-slot default like literal null does.
        ("\"null\"", true, "quoted null default sentinel"),
        ("\" null \"", true, "whitespace-padded quoted null sentinel"),
    ] {
        assert_eq!(
            tool_pilot_note_present(literal, None),
            expected,
            "omitted override with catalog {label}"
        );
    }

    assert!(
        tool_pilot_note_present("1", Some(3)),
        "explicit 3 over catalog 1 notes the pilot is off"
    );
    assert!(
        tool_pilot_note_present("\"1\"", Some(3)),
        "explicit 3 over quoted catalog 1 notes the pilot is off"
    );
    assert!(
        !tool_pilot_note_present("3", Some(1)),
        "explicit 1 over catalog 3 suppresses the note"
    );
    assert!(
        !tool_pilot_note_present("\"3\"", Some(1)),
        "explicit 1 over quoted catalog 3 suppresses the note"
    );
}

/// Direct `orbit.pipeline.invoke` calls (both explicit `input` and
/// `default_input: true`) carry unset `execution.env.pass` and crew `env`
/// warnings in `warning` and omit `warning` when set, while a child admission
/// (`submit_child_pipeline_run`) omits `warning`.
fn job_invoke_tool_reports_unset_env_warnings_and_child_omits_them() {
    const CREW_SOURCE: &str = "FIXTURE_TOOL_CREW_ENV_SOURCE";
    const JOB_NAME: &str = "notice_tool_job";

    let _credential = orbit_common::test_env::scoped([
        ("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-worker-token")),
        (UNSET_PASS, None),
        (CREW_SOURCE, None),
    ]);
    let (root, _initial_runtime, repo) = super::runtime();
    let root = std::sync::Arc::new(root);
    let global = root.path().join("home/.orbit");
    let workspace_dir = root.path().join("repo/.orbit");
    std::fs::write(
        global.join("config.toml"),
        format!(
            "[execution.env]\npass = [\"HOME\", \"PATH\", \"CLAUDE_CODE_OAUTH_TOKEN\", \"{UNSET_PASS}\"]\n\n\
             [workflow]\ndefault_crew = \"sol-credits\"\n\n\
             [crews.sol-credits]\nprovider = \"codex\"\nmodel = \"gpt-6-sol\"\nenv = [\"OPENAI_API_KEY={CREW_SOURCE}\"]\n"
        ),
    )
    .unwrap();
    let jobs = global.join("resources/jobs");
    orbit_common::fs::io::create_private_dir_all(&jobs).unwrap();
    orbit_common::fs::io::atomic_write_text(
        &jobs.join(format!("{JOB_NAME}.yaml")),
        &format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {JOB_NAME}\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        seconds: 0\n      spec:\n        type: deterministic\n        action: sleep\n        config: {{}}\n"
        ),
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace_dir).unwrap();
    let workspace = runtime.base().workspace_id().unwrap();
    let mut owned =
        crate::worker_fixture::install_owned_workers(&root.path().join("release-workers"), repo);
    owned.retain_workspace(root.clone());
    let mut run_ids = Vec::new();

    // 1. Explicit `input` form returns Tool receipt with both warnings.
    let explicit = as_operator(
        &runtime,
        "orbit.pipeline.invoke",
        json!({"job_name": JOB_NAME, "input": {}}),
    );
    let explicit_id = explicit["run_id"].as_str().expect("explicit run id");
    run_ids.push(explicit_id.to_string());
    assert_eq!(explicit["job_name"], JOB_NAME, "{explicit}");
    assert!(explicit.get("note").is_none(), "{explicit}");
    let explicit_warnings: Vec<&str> = explicit["warning"]
        .as_str()
        .expect("explicit invoke carries warning")
        .lines()
        .collect();
    assert_eq!(explicit_warnings.len(), 2, "{explicit}");
    assert!(
        explicit_warnings[0].contains(UNSET_PASS)
            && explicit_warnings[0].contains("execution.env.pass"),
        "{explicit}"
    );
    assert!(
        explicit_warnings[1].contains("sol-credits") && explicit_warnings[1].contains(CREW_SOURCE),
        "{explicit}"
    );

    // 2. `default_input: true` form returns Compact receipt with identical warnings.
    let default_input = orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.pipeline.invoke",
            json!({"workspace": workspace, "job_name": JOB_NAME, "default_input": true}),
            orbit_tools::ToolContext {
                session_context: orbit_types::tool::ToolSessionContext {
                    transport: Some(orbit_types::tool::McpTransport::Local),
                    origin_session_id: Some("job-notice-fixture".into()),
                    effective_capabilities: std::collections::BTreeSet::from([
                        orbit_types::tool::McpCapability::Operator,
                    ]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .expect("default_input invoke");
    let default_id = default_input["run_id"]
        .as_str()
        .expect("default_input run id");
    run_ids.push(default_id.to_string());
    assert_eq!(default_input["schema_version"], 1, "{default_input}");
    assert_eq!(default_input["action"], "run", "{default_input}");
    assert_eq!(default_input["kind"], "job", "{default_input}");
    assert_eq!(default_input["name"], JOB_NAME, "{default_input}");
    assert_eq!(
        default_input["warning"], explicit["warning"],
        "explicit and default_input forms emit identical warnings: {default_input}"
    );

    // 3. Child admission (`submit_child_pipeline_run`) omits `warning`.
    let parent = running_run(&runtime, "workspace_auto_pipeline", json!({}));
    let child = orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.pipeline.invoke",
            json!({"job_name": JOB_NAME, "input": {}}),
            orbit_tools::ToolContext {
                reservation_owner: Some(orbit_tools::ReservationOwnerContext {
                    owner_run_id: parent,
                    owner_metadata: Some(orbit_types::task::ReservationOwnerMetadata {
                        pipeline_child_admission: Some(
                            orbit_types::task::PipelineChildAdmissionMeta {
                                action: "dispatch".to_string(),
                                parent_step_id: None,
                                blocking: false,
                            },
                        ),
                        ..Default::default()
                    }),
                }),
                session_context: orbit_types::tool::ToolSessionContext {
                    effective_capabilities: std::collections::BTreeSet::from([
                        orbit_types::tool::McpCapability::Operator,
                    ]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .expect("child invoke");
    let child_id = child["run_id"].as_str().expect("child run id");
    run_ids.push(child_id.to_string());
    assert!(
        child.get("warning").is_none(),
        "child invoke must omit warning: {child}"
    );

    // 4. Clean environment: `warning` is absent on both forms.
    drop(_credential);
    let _all_set = orbit_common::test_env::scoped([
        ("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-worker-token")),
        (UNSET_PASS, Some("fixture-pass-value")),
        (CREW_SOURCE, Some("fixture-crew-value")),
    ]);
    let runtime = orbit_core::composition::from_roots(&global, &workspace_dir).unwrap();
    let clean_explicit = as_operator(
        &runtime,
        "orbit.pipeline.invoke",
        json!({"job_name": JOB_NAME, "input": {}}),
    );
    run_ids.push(
        clean_explicit["run_id"]
            .as_str()
            .expect("clean explicit run id")
            .to_string(),
    );
    assert!(
        clean_explicit.get("warning").is_none(),
        "clean explicit invoke omits warning: {clean_explicit}"
    );
    let clean_default = orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.pipeline.invoke",
            json!({"workspace": workspace, "job_name": JOB_NAME, "default_input": true}),
            orbit_tools::ToolContext {
                session_context: orbit_types::tool::ToolSessionContext {
                    transport: Some(orbit_types::tool::McpTransport::Local),
                    origin_session_id: Some("job-notice-fixture".into()),
                    effective_capabilities: std::collections::BTreeSet::from([
                        orbit_types::tool::McpCapability::Operator,
                    ]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .expect("clean default_input invoke");
    run_ids.push(
        clean_default["run_id"]
            .as_str()
            .expect("clean default run id")
            .to_string(),
    );
    assert!(
        clean_default.get("warning").is_none(),
        "clean default_input invoke omits warning: {clean_default}"
    );

    owned.release_and_wait(&run_ids);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    each_submission_kind_carries_its_notices_scenarios,
    each_submission_kind_carries_its_notices,
    a_validation_environment_warning_reaches_every_kind,
    an_mcp_stop_returns_the_shared_projection,
    job_invoke_tool_reports_unset_env_warnings_and_child_omits_them,
    drain_receipt_profiles_use_recorded_slots_for_the_task_pilot_note,
    a_failed_receipt_assertion_settles_the_worker_before_the_workspace_goes,
    tool_receipt_keeps_run_id_when_catalog_unreadable_after_admission,
    tool_receipt_reports_notice_only_limit_failure_and_still_succeeds,
    cli_receipt_reports_recorded_slot_failure_and_still_succeeds,
    omitted_override_inherits_catalog_ceiling_for_tool_pilot_note
);
