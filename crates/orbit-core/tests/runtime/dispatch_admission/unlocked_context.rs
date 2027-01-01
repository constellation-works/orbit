//! Declared context that takes no context lock
//! (`workflow.unlocked_context_paths`, default `["**/*.md"]`).
//!
//! Two tasks that share only a Markdown file beside their own code are
//! admitted together; the agent still receives the file as context. A task
//! that declares only matching paths still locks them, the build and CI
//! definitions keep locking, and `[]` restores the lock on every entry.

use chrono::Utc;
use orbit_common::fs::path_filter::PathFilter;
use orbit_common::fs::path_glob::RelativePathGlob;
use orbit_core::runtime::Run;
use orbit_engine::{Dispatch, RunLifecycle};
use orbit_store::contract::{
    AdmissionRunContext, ExecutionClaim, ExecutionClaimPhase, ExecutionLocation,
};
use orbit_tools::ToolContext;
use orbit_types::task::TaskStatus;
use serde_json::{Value, json};
use std::path::PathBuf;
use tempfile::TempDir;

use super::{
    PressureProbe, Seed, admitted, list_backlog_tasks, readiness_task, reserve_locks, running_run,
    runtime, seed, write_files,
};

const GUIDE: &str = "file:docs/guide.md";

fn task(runtime: &Run, title: &str, status: TaskStatus, files: &[&str]) -> String {
    seed(
        runtime,
        Seed {
            title,
            status,
            context_files: Some(files),
            ..Seed::default()
        },
    )
    .id
}

fn wave(runtime: &Run) -> Value {
    let drain = running_run(runtime, "workspace_auto_pipeline", json!({}));
    orbit_core::test_support::EngineHost::new(runtime)
        .run_deterministic(
            "classify_workspace_auto_tasks",
            &json!({}),
            &json!({"run_id": drain, "max_active_leaf_runs": 4}),
            ToolContext::default(),
        )
        .expect("classify")
}

fn conflicts_of<'a>(output: &'a Value, task: &str) -> &'a Value {
    &output["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task)
        .unwrap_or_else(|| panic!("{task} is not excluded: {output:#}"))["conflicts"]
}

/// Under the default, two backlog tasks sharing only a Markdown file beside
/// distinct code share one wave and are both ready; an active holder of that
/// file excludes neither, a reservation holds only the code, and the agent
/// envelope still lists the Markdown file.
fn shared_markdown_beside_distinct_code_admits_both_and_stays_in_context() {
    let (_root, runtime, repo) = runtime();
    write_files(
        &repo,
        &["docs/guide.md", "src/a.rs", "src/b.rs", "src/held.rs"],
    );
    let first = task(
        &runtime,
        "first",
        TaskStatus::Backlog,
        &[GUIDE, "file:src/a.rs"],
    );
    let second = task(
        &runtime,
        "second",
        TaskStatus::Backlog,
        &[GUIDE, "file:src/b.rs"],
    );

    let wave = wave(&runtime);
    assert_eq!(
        wave["loose_task_ids"],
        json!([first, second]),
        "a shared Markdown file must not serialize the wave: {wave:#}"
    );
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&runtime, &[], None, 50, &[])
            .unwrap();
    for id in [&first, &second] {
        let ready = readiness_task(&readiness, id);
        assert_eq!(ready["eligible"], true, "{ready}");
        assert_eq!(ready["reason"], "ready", "{ready}");
    }

    task(
        &runtime,
        "holder",
        TaskStatus::InProgress,
        &[GUIDE, "file:src/held.rs"],
    );
    let output = list_backlog_tasks(&runtime, json!({}));
    assert_eq!(admitted(&output), vec![first.clone(), second.clone()]);
    assert_eq!(output["excluded"], json!([]), "{output:#}");

    let grant = reserve_locks(&runtime, &first);
    assert_eq!(grant["reserved"], true, "{grant}");
    assert_eq!(grant["reserved_files"], json!(["file:src/a.rs"]), "{grant}");
    let grant = reserve_locks(&runtime, &second);
    assert_eq!(
        grant["reserved"], true,
        "the first reservation holds no Markdown: {grant}"
    );

    let envelope = Dispatch::task_context_for_agent_input(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "jrun-envelope",
        "implement",
        &json!({"task_id": first}),
    )
    .unwrap()
    .expect("a task envelope");
    assert_eq!(
        envelope["context_files"],
        json!([GUIDE, "file:src/a.rs"]),
        "an unlocked entry stays in the agent's context: {envelope:#}"
    );
}

/// A task that declares only Markdown still locks it against another such
/// task. A Makefile, CI workflow or code entry keeps locking beside Markdown,
/// and a conflict names only that entry.
fn docs_only_tasks_and_build_ci_and_code_paths_keep_their_locks() {
    let (_root, runtime, repo) = runtime();
    write_files(
        &repo,
        &[
            "docs/guide.md",
            "docs/other.md",
            "Makefile",
            ".github/workflows/ci.yml",
            "src/a.rs",
            "src/b.rs",
        ],
    );
    let rewrite = task(&runtime, "rewrite", TaskStatus::InProgress, &[GUIDE]);
    let second_rewrite = task(&runtime, "second rewrite", TaskStatus::Backlog, &[GUIDE]);
    let gates = task(
        &runtime,
        "gates",
        TaskStatus::InProgress,
        &[
            "file:docs/other.md",
            "file:Makefile",
            "file:.github/workflows/ci.yml",
            "file:src/a.rs",
        ],
    );
    let mut locked = Vec::new();
    for file in [
        "file:Makefile",
        "file:.github/workflows/ci.yml",
        "file:src/a.rs",
    ] {
        let id = task(
            &runtime,
            file,
            TaskStatus::Backlog,
            &["file:docs/other.md", file],
        );
        locked.push((id, file));
    }
    let beside_rewrite = task(
        &runtime,
        "beside rewrite",
        TaskStatus::Backlog,
        &[GUIDE, "file:src/b.rs"],
    );

    let output = list_backlog_tasks(&runtime, json!({}));
    assert_eq!(admitted(&output), vec![beside_rewrite], "{output:#}");
    assert_eq!(
        conflicts_of(&output, &second_rewrite),
        &json!([{"requested_file": GUIDE, "locking_task_id": rewrite}]),
        "two docs-only rewrites of one file must not run together"
    );
    for (id, file) in &locked {
        assert_eq!(
            conflicts_of(&output, id),
            &json!([{"requested_file": file, "locking_task_id": gates}]),
            "{file} keeps its lock; the shared Markdown takes none"
        );
    }
    let grant = reserve_locks(&runtime, &second_rewrite);
    assert_eq!(grant["reserved"], false, "{grant}");
}

/// `workflow.unlocked_context_paths = []` locks every declared entry again,
/// so a shared Markdown file serializes the mixed tasks it used to admit.
fn an_empty_unlocked_list_restores_the_markdown_lock() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let repo = root.path().join("repo");
    let workspace = repo.join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[workflow]\nunlocked_context_paths = []\n",
    )
    .unwrap();
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).expect("build runtime"),
        PressureProbe::calm(),
    );
    write_files(
        &repo,
        &["docs/guide.md", "src/a.rs", "src/b.rs", "src/held.rs"],
    );
    let first = task(
        &runtime,
        "first",
        TaskStatus::Backlog,
        &[GUIDE, "file:src/a.rs"],
    );
    let second = task(
        &runtime,
        "second",
        TaskStatus::Backlog,
        &[GUIDE, "file:src/b.rs"],
    );

    let wave = wave(&runtime);
    assert_eq!(wave["loose_task_ids"], json!([first]), "{wave:#}");

    let holder = task(
        &runtime,
        "holder",
        TaskStatus::InProgress,
        &[GUIDE, "file:src/held.rs"],
    );
    let output = list_backlog_tasks(&runtime, json!({}));
    assert_eq!(admitted(&output), Vec::<String>::new(), "{output:#}");
    for id in [&first, &second] {
        assert_eq!(
            conflicts_of(&output, id),
            &json!([{"requested_file": GUIDE, "locking_task_id": holder}])
        );
    }
}

/// A mixed directory/file wave keeps independent work and records each
/// admission's effective footprint in the drain audit.
fn docs_wave_serializes_both_identical_and_contained_files() {
    for order in [false, true] {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let workspace = repo.join(".orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("config.toml"),
            "[workflow]\nunlocked_context_paths = []\n",
        )
        .unwrap();
        let runtime = orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots(&global, &workspace).unwrap(),
            PressureProbe::calm(),
        );
        write_files(
            &repo,
            &[
                "docs/std03/rules.md",
                "docs/std04/rules.md",
                "docs/std14/rules.md",
                "docs/canon.toml",
            ],
        );
        let a = task(
            &runtime,
            "a",
            TaskStatus::Backlog,
            &["file:docs/std04/rules.md"],
        );
        let b_files = &[
            "file:docs/std04/rules.md",
            "file:docs/std03/rules.md",
            "file:docs/std14/rules.md",
        ];
        let c_files = &["file:docs/canon.toml", "dir:docs/std03", "dir:docs/std14"];
        let (b, c) = if order {
            let c = task(&runtime, "c", TaskStatus::Backlog, c_files);
            let b = task(&runtime, "b", TaskStatus::Backlog, b_files);
            (b, c)
        } else {
            let b = task(&runtime, "b", TaskStatus::Backlog, b_files);
            let c = task(&runtime, "c", TaskStatus::Backlog, c_files);
            (b, c)
        };
        let output = wave(&runtime);
        assert_eq!(output["loose_task_ids"], json!([a, c]), "{output:#}");
        let conflicts = &output["deferred_conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == b)
            .unwrap()["conflicts"];
        assert!(
            conflicts
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["blocking_task_id"] == a)
        );
        if order {
            assert!(
                conflicts
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry["blocking_task_id"] == c)
            );
        }
        let events = runtime
            .stored()
            .list_v2_audit_events(orbit_store::V2AuditEventFilter {
                event_type: Some("admission.footprint".into()),
                ..Default::default()
            })
            .unwrap();
        let bodies: Vec<Value> = events
            .iter()
            .map(|event| serde_json::from_str(&event.payload_json).unwrap())
            .collect();
        for id in [&a, &c] {
            assert!(
                bodies.iter().any(|body| body["task_id"] == *id
                    && body["check"] == "checked"
                    && !body["selectors"].as_array().unwrap().is_empty()),
                "{bodies:#?}"
            );
        }
    }
}

const DK_SERVER_2_GLOBAL_CONFIG: &str = r#"[workflow]
unlocked_context_paths = ["**/*.txt", "**/*.md", "**/mod.rs", "**/*.toml"]
"#;

/// Exact 12 paths matched by the 8 anchored `[[workflow.lock_modes]]` regexes
/// in the sole live fleet override (`dk-server-2` `ws_orbit/.orbit/config.toml`).
/// The first 6 exist at `origin/agent-main`; the last 6 are pre-move spellings.
const WS_ORBIT_TWELVE_PATHS: &[&str] = &[
    "crates/orbit-core/src/app/mod.rs",
    "crates/orbit-core/src/app/port.rs",
    "crates/orbit-core/src/lib.rs",
    "scripts/architecture/check-dependency-direction.sh",
    "scripts/architecture/test-check-dependency-direction.py",
    "scripts/test-guards/unit-test-baseline.json",
    "crates/orbit-core/src/application/mod.rs",
    "scripts/architecture-ratchet-baseline.json",
    "scripts/architecture/architecture-ratchet-baseline.json",
    "scripts/check-dependency-direction.sh",
    "scripts/test-check-dependency-direction.py",
    "scripts/unit-test-baseline.json",
];

const WS_ORBIT_GENERATED_PATHS: &[&str] = &[
    "crates/orbit-core/assets/auto_tasks/body-history.json",
    "crates/orbit-cli/tests/fixtures/auto-task-body-history/sources.json",
];

const WS_ORBIT_GENERATED_PATHS_TOML: &str = r#"[workflow.generated_paths]
"crates/orbit-core/assets/auto_tasks/body-history.json" = "if [ -f scripts/assets/update-auto-task-body-history.py ]; then python3 scripts/assets/update-auto-task-body-history.py; else python3 scripts/update-auto-task-body-history.py; fi"
"crates/orbit-cli/tests/fixtures/auto-task-body-history/sources.json" = "if [ -f scripts/assets/update-auto-task-body-history.py ]; then python3 scripts/assets/update-auto-task-body-history.py; else python3 scripts/update-auto-task-body-history.py; fi"
"#;

fn ws_orbit_before_lock_modes_config() -> String {
    format!(
        r#"[workflow]
unlocked_context_paths = []

[[workflow.lock_modes]]
pattern = '^crates/orbit-core/src/app/mod\.rs$'
mode = "shared"

[[workflow.lock_modes]]
pattern = '^crates/orbit-core/src/app/port\.rs$'
mode = "shared"

[[workflow.lock_modes]]
pattern = '^crates/orbit-core/src/lib\.rs$'
mode = "shared"

[[workflow.lock_modes]]
pattern = '^crates/orbit-core/src/application/mod\.rs$'
mode = "shared"

[[workflow.lock_modes]]
pattern = '^scripts/(architecture/)?architecture-ratchet-baseline\.json$'
mode = "shared"

[[workflow.lock_modes]]
pattern = '^scripts/(architecture/)?check-dependency-direction\.sh$'
mode = "shared"

[[workflow.lock_modes]]
pattern = '^scripts/(architecture/)?test-check-dependency-direction\.py$'
mode = "shared"

[[workflow.lock_modes]]
pattern = '^scripts/(test-guards/)?unit-test-baseline\.json$'
mode = "shared"

{WS_ORBIT_GENERATED_PATHS_TOML}"#
    )
}

fn ws_orbit_after_unlocked_config() -> String {
    let entries = WS_ORBIT_TWELVE_PATHS
        .iter()
        .map(|path| format!("    \"{path}\","))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "[workflow]\nunlocked_context_paths = [\n{entries}\n]\n\n{WS_ORBIT_GENERATED_PATHS_TOML}"
    )
}

fn runtime_with_configs(
    global_toml: Option<&str>,
    workspace_toml: Option<&str>,
) -> (TempDir, Run, PathBuf) {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let repo = root.path().join("repo");
    let workspace = repo.join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    if let Some(toml) = global_toml {
        std::fs::write(global.join("config.toml"), toml).unwrap();
    }
    if let Some(toml) = workspace_toml {
        std::fs::write(workspace.join("config.toml"), toml).unwrap();
    }
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).expect("build runtime"),
        PressureProbe::calm(),
    );
    (root, runtime, repo)
}

fn seed_follower_claim_over(runtime: &Run, task_id: &str, footprint: &[&str]) -> ExecutionClaim {
    let claim = ExecutionClaim {
        claim_id: format!("fixture-follower-claim-{task_id}"),
        task_id: task_id.to_string(),
        request_id: "fixture-request".into(),
        executed_on: ExecutionLocation {
            machine_id: "fixture-follower".into(),
            machine_name: Some("follower-host".into()),
        },
        run_context: AdmissionRunContext {
            run_id: "fixture-follower-run".into(),
            job_name: "task_pipeline".into(),
            machine_name: Some("follower-host".into()),
        },
        footprint: footprint
            .iter()
            .map(|selector| selector.to_string())
            .collect(),
        reservation_id: "expired-follower-reservation".into(),
        reservation_expires_at: (Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(),
        phase: ExecutionClaimPhase::Running,
        repair: None,
    };
    let workspace_id = runtime.base().workspace_id().unwrap();
    let connection =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    connection
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
            rusqlite::params![
                workspace_id,
                claim.claim_id,
                serde_json::to_string(&claim).unwrap(),
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    claim
}

/// [ORB-44890] Migrating `dk-server-2` `ws_orbit` from `unlocked_context_paths = []`
/// plus the 8 anchored `[[workflow.lock_modes]]` regexes to the 12 exact paths in
/// `workflow.unlocked_context_paths` preserves concurrent mixed-task admission and
/// reservation grants on all 12 paths while keeping unlisted global-pattern files
/// locked. Dropping `unlocked_context_paths` from the workspace file instead of
/// listing the 12 paths silently inherits the host global list and reverses locking.
fn ws_orbit_before_and_after_mixed_tasks_match_across_all_twelve_paths() {
    let canaries = [
        "docs/notes.md",
        "Cargo.toml",
        "notes.txt",
        "crates/orbit-core/src/other/mod.rs",
    ];
    let configs = [
        (
            "before_lock_modes",
            ws_orbit_before_lock_modes_config(),
            false,
        ),
        (
            "after_unlocked_paths",
            ws_orbit_after_unlocked_config(),
            true,
        ),
    ];

    for (label, workspace_toml, strips_reserved_path) in configs {
        let (_root, runtime, repo) =
            runtime_with_configs(Some(DK_SERVER_2_GLOBAL_CONFIG), Some(&workspace_toml));
        let mut fixture_files: Vec<String> = WS_ORBIT_TWELVE_PATHS
            .iter()
            .chain(canaries.iter())
            .map(|path| (*path).to_string())
            .collect();
        for index in 0..WS_ORBIT_TWELVE_PATHS.len() {
            fixture_files.push(format!("src/held_{index}.rs"));
            fixture_files.push(format!("src/a_{index}.rs"));
            fixture_files.push(format!("src/b_{index}.rs"));
        }
        for index in 0..canaries.len() {
            fixture_files.push(format!("src/canary_held_{index}.rs"));
            fixture_files.push(format!("src/canary_a_{index}.rs"));
        }
        let fixture_refs: Vec<&str> = fixture_files.iter().map(String::as_str).collect();
        write_files(&repo, &fixture_refs);

        let mut migrated_pairs = Vec::new();
        for (index, path) in WS_ORBIT_TWELVE_PATHS.iter().enumerate() {
            let shared = format!("file:{path}");
            let held_code = format!("file:src/held_{index}.rs");
            let a_code = format!("file:src/a_{index}.rs");
            let b_code = format!("file:src/b_{index}.rs");
            task(
                &runtime,
                &format!("holder-{index}"),
                TaskStatus::InProgress,
                &[&shared, &held_code],
            );
            let a = task(
                &runtime,
                &format!("cand-a-{index}"),
                TaskStatus::Backlog,
                &[&shared, &a_code],
            );
            let b = task(
                &runtime,
                &format!("cand-b-{index}"),
                TaskStatus::Backlog,
                &[&shared, &b_code],
            );
            migrated_pairs.push((path, a, a_code, b, b_code));
        }

        let mut canary_cases = Vec::new();
        for (index, path) in canaries.iter().enumerate() {
            let locked = format!("file:{path}");
            let held_code = format!("file:src/canary_held_{index}.rs");
            let cand_code = format!("file:src/canary_a_{index}.rs");
            let holder = task(
                &runtime,
                &format!("canary-holder-{index}"),
                TaskStatus::InProgress,
                &[&locked, &held_code],
            );
            let cand = task(
                &runtime,
                &format!("canary-cand-{index}"),
                TaskStatus::Backlog,
                &[&locked, &cand_code],
            );
            canary_cases.push((locked, holder, cand));
        }

        let output = list_backlog_tasks(&runtime, json!({}));
        let admitted_ids = admitted(&output);
        for (path, a, a_code, b, b_code) in &migrated_pairs {
            assert!(
                admitted_ids.contains(a) && admitted_ids.contains(b),
                "{label}: {path} must admit both mixed tasks: {output:#}"
            );
            let grant_a = reserve_locks(&runtime, a);
            let grant_b = reserve_locks(&runtime, b);
            assert_eq!(grant_a["reserved"], true, "{label} {path} a: {grant_a}");
            assert_eq!(grant_b["reserved"], true, "{label} {path} b: {grant_b}");
            if strips_reserved_path {
                assert_eq!(grant_a["reserved_files"], json!([a_code]), "{grant_a}");
                assert_eq!(grant_b["reserved_files"], json!([b_code]), "{grant_b}");
            }
        }
        for (locked, holder, cand) in &canary_cases {
            assert!(
                !admitted_ids.contains(cand),
                "{label}: unlisted {locked} must stay locked: {output:#}"
            );
            assert_eq!(
                conflicts_of(&output, cand),
                &json!([{"requested_file": locked, "locking_task_id": holder}]),
                "{label}: {locked} conflict"
            );
        }
    }

    // Hazard check: omitting `unlocked_context_paths` from `ws_orbit` inherits
    // `dk-server-2` global defaults, unlocking docs/TOML/other `mod.rs` while
    // leaving `crates/orbit-core/src/lib.rs` locked.
    let (_root, runtime, repo) = runtime_with_configs(Some(DK_SERVER_2_GLOBAL_CONFIG), Some(""));
    write_files(
        &repo,
        &[
            "docs/notes.md",
            "crates/orbit-core/src/lib.rs",
            "src/held_md.rs",
            "src/cand_md.rs",
            "src/held_lib.rs",
            "src/cand_lib.rs",
        ],
    );
    task(
        &runtime,
        "md-holder",
        TaskStatus::InProgress,
        &["file:docs/notes.md", "file:src/held_md.rs"],
    );
    let md_cand = task(
        &runtime,
        "md-cand",
        TaskStatus::Backlog,
        &["file:docs/notes.md", "file:src/cand_md.rs"],
    );
    let lib_holder = task(
        &runtime,
        "lib-holder",
        TaskStatus::InProgress,
        &["file:crates/orbit-core/src/lib.rs", "file:src/held_lib.rs"],
    );
    let lib_cand = task(
        &runtime,
        "lib-cand",
        TaskStatus::Backlog,
        &["file:crates/orbit-core/src/lib.rs", "file:src/cand_lib.rs"],
    );
    let output = list_backlog_tasks(&runtime, json!({}));
    assert_eq!(admitted(&output), vec![md_cand], "{output:#}");
    assert_eq!(
        conflicts_of(&output, &lib_cand),
        &json!([{"requested_file": "file:crates/orbit-core/src/lib.rs", "locking_task_id": lib_holder}])
    );
}

/// [ORB-44890] Semantic delta between `lock_modes` and `unlocked_context_paths`:
/// - All-shared-only vs all-shared-only admits under `lock_modes` but serializes
///   under `unlocked_context_paths` (all-matching fallback).
/// - All-shared-only holder vs mixed candidate, and mixed holder vs all-shared-only
///   candidate, admit under both.
fn all_shared_only_vs_mixed_lock_semantics_delta() {
    let app_mod = "file:crates/orbit-core/src/app/mod.rs";
    let app_port = "file:crates/orbit-core/src/app/port.rs";
    let configs = [
        (
            "before_lock_modes",
            ws_orbit_before_lock_modes_config(),
            true,
        ),
        (
            "after_unlocked_paths",
            ws_orbit_after_unlocked_config(),
            false,
        ),
    ];

    for (label, workspace_toml, allows_all_shared_pair) in configs {
        let (_root, runtime, repo) =
            runtime_with_configs(Some(DK_SERVER_2_GLOBAL_CONFIG), Some(&workspace_toml));
        write_files(
            &repo,
            &[
                "crates/orbit-core/src/app/mod.rs",
                "crates/orbit-core/src/app/port.rs",
                "src/b.rs",
                "src/held.rs",
            ],
        );

        let shared_only_holder = task(
            &runtime,
            "shared-only-holder",
            TaskStatus::InProgress,
            &[app_mod],
        );
        let shared_only_cand = task(
            &runtime,
            "shared-only-cand",
            TaskStatus::Backlog,
            &[app_mod],
        );
        let mixed_beside_shared_only = task(
            &runtime,
            "mixed-beside-shared-only",
            TaskStatus::Backlog,
            &[app_mod, "file:src/b.rs"],
        );

        // Separate shared path for mixed holder vs all-shared-only candidate.
        task(
            &runtime,
            "mixed-holder",
            TaskStatus::InProgress,
            &[app_port, "file:src/held.rs"],
        );
        let shared_only_beside_mixed = task(
            &runtime,
            "shared-only-beside-mixed",
            TaskStatus::Backlog,
            &[app_port],
        );

        let output = list_backlog_tasks(&runtime, json!({}));
        let admitted_ids = admitted(&output);
        assert!(
            admitted_ids.contains(&mixed_beside_shared_only),
            "{label}: mixed candidate beside all-shared-only holder must admit: {output:#}"
        );
        assert!(
            admitted_ids.contains(&shared_only_beside_mixed),
            "{label}: all-shared-only candidate beside mixed holder must admit: {output:#}"
        );
        assert_eq!(
            admitted_ids.contains(&shared_only_cand),
            allows_all_shared_pair,
            "{label}: all-shared-only pair admission mismatch: {output:#}"
        );
        assert_eq!(
            reserve_locks(&runtime, &shared_only_cand)["reserved"],
            json!(allows_all_shared_pair),
            "{label}: reservation mismatch"
        );
        if !allows_all_shared_pair {
            assert_eq!(
                conflicts_of(&output, &shared_only_cand),
                &json!([{"requested_file": app_mod, "locking_task_id": shared_only_holder}])
            );
        }
    }
}

/// [ORB-44890] Ancestor/descendant (`dir:` vs `file:`/`symbol:`), anchorless
/// (`module:`/`command:`), and the `PathFilter` `!`-exclusion descendant guard.
fn ancestor_descendant_dir_symbol_anchorless_and_exclusion_guard() {
    let app_dir = "dir:crates/orbit-core/src/app";
    let app_mod = "file:crates/orbit-core/src/app/mod.rs";
    let app_other = "file:crates/orbit-core/src/app/other.rs";
    let app_mod_sym = "symbol:crates/orbit-core/src/app/mod.rs#boot:function";
    let configs = [
        (
            "before_lock_modes",
            ws_orbit_before_lock_modes_config(),
            true,
        ),
        (
            "after_unlocked_paths",
            ws_orbit_after_unlocked_config(),
            false,
        ),
    ];

    for (label, workspace_toml, allows_dir_vs_shared_only) in configs {
        let (_root, runtime, repo) =
            runtime_with_configs(Some(DK_SERVER_2_GLOBAL_CONFIG), Some(&workspace_toml));
        write_files(
            &repo,
            &[
                "crates/orbit-core/src/app/mod.rs",
                "crates/orbit-core/src/app/other.rs",
                "src/b.rs",
                "src/c.rs",
                "src/sym_held.rs",
                "src/sym_b.rs",
                "src/mod_held.rs",
                "src/mod_b.rs",
                "src/cmd_held.rs",
                "src/cmd_b.rs",
            ],
        );

        let dir_holder = task(&runtime, "dir-holder", TaskStatus::InProgress, &[app_dir]);
        let mixed_child = task(
            &runtime,
            "mixed-child",
            TaskStatus::Backlog,
            &[app_mod, "file:src/b.rs"],
        );
        let shared_only_child = task(
            &runtime,
            "shared-only-child",
            TaskStatus::Backlog,
            &[app_mod],
        );
        let exclusive_child = task(
            &runtime,
            "exclusive-child",
            TaskStatus::Backlog,
            &[app_other, "file:src/c.rs"],
        );

        // Symbol selectors anchor to their backing file path in both policies.
        task(
            &runtime,
            "sym-holder",
            TaskStatus::InProgress,
            &[app_mod_sym, "file:src/sym_held.rs"],
        );
        let sym_cand = task(
            &runtime,
            "sym-cand",
            TaskStatus::Backlog,
            &[app_mod, "file:src/sym_b.rs"],
        );

        // Anchorless selectors always stay locked in both policies.
        let mod_holder = task(
            &runtime,
            "mod-holder",
            TaskStatus::InProgress,
            &["module:orbit_core", "file:src/mod_held.rs"],
        );
        let mod_cand = task(
            &runtime,
            "mod-cand",
            TaskStatus::Backlog,
            &["module:orbit_core", "file:src/mod_b.rs"],
        );
        let cmd_holder = task(
            &runtime,
            "cmd-holder",
            TaskStatus::InProgress,
            &["command:cargo-test", "file:src/cmd_held.rs"],
        );
        let cmd_cand = task(
            &runtime,
            "cmd-cand",
            TaskStatus::Backlog,
            &["command:cargo-test", "file:src/cmd_b.rs"],
        );

        let output = list_backlog_tasks(&runtime, json!({}));
        let admitted_ids = admitted(&output);
        assert!(
            admitted_ids.contains(&mixed_child),
            "{label}: mixed child of dir: holder must admit: {output:#}"
        );
        assert!(
            admitted_ids.contains(&sym_cand),
            "{label}: symbol selector on shared file must admit: {output:#}"
        );
        assert_eq!(
            admitted_ids.contains(&shared_only_child),
            allows_dir_vs_shared_only,
            "{label}: dir: vs all-shared-only child delta: {output:#}"
        );
        if !allows_dir_vs_shared_only {
            assert_eq!(
                conflicts_of(&output, &shared_only_child),
                &json!([{"requested_file": app_mod, "locking_task_id": dir_holder}])
            );
        }
        assert_eq!(
            conflicts_of(&output, &exclusive_child),
            &json!([{"requested_file": app_other, "locking_task_id": dir_holder}])
        );
        assert_eq!(
            conflicts_of(&output, &mod_cand),
            &json!([{"requested_file": "module:orbit_core", "locking_task_id": mod_holder}])
        );
        assert_eq!(
            conflicts_of(&output, &cmd_cand),
            &json!([{"requested_file": "command:cargo-test", "locking_task_id": cmd_holder}])
        );
    }

    // Critical ORB-44890 PathFilter invariant: `docs/**` matches the bare
    // directory path `"docs"`, so `PathFilter(["docs/**", "!docs/critical.md"])`
    // returns `true` for `"docs"` even though a descendant is carved out.
    // Unlocking `dir:docs` therefore MUST check `may_match_descendant("docs")`
    // against every `!` exclusion glob so a mixed `["dir:docs", "file:src/a.rs"]`
    // task cannot strip `dir:docs` and race with `["file:docs/critical.md", ...]`.
    let filter = PathFilter::new(
        "workflow.unlocked_context_paths",
        &["docs/**".into(), "!docs/critical.md".into()],
    )
    .unwrap();
    assert!(filter.matches("docs/guide.md"));
    assert!(!filter.matches("docs/critical.md"));
    assert!(
        filter.matches("docs"),
        "RelativePathGlob('docs/**') matches bare 'docs'; dir: unlock must guard against excluded descendants"
    );
    let excluded = RelativePathGlob::new("docs/critical.md").unwrap();
    assert!(excluded.may_match_descendant("docs"));
}

/// [ORB-44890] Baseline for `workflow.generated_paths` admission locking.
/// Before `ORB-44890`, `generated_paths` only runs during conflict recovery and
/// has zero effect at admission (both mixed tasks and all-generated-only tasks
/// block). Once `ORB-44890` auto-unlocks `generated_paths` keys at admission
/// (including when `unlocked_context_paths = []`, unless excluded by `!`), the
/// mixed assertions below flip from blocked to admitted while the all-generated
/// pair stays serialized by the all-matching fallback.
fn generated_paths_admission_baseline_before_auto_unlock() {
    let empty_with_generated =
        format!("[workflow]\nunlocked_context_paths = []\n\n{WS_ORBIT_GENERATED_PATHS_TOML}");
    let configs = [
        (
            "migrated_twelve_plus_generated",
            ws_orbit_after_unlocked_config(),
        ),
        ("empty_unlocked_plus_generated", empty_with_generated),
    ];

    for (label, workspace_toml) in configs {
        let (_root, runtime, repo) =
            runtime_with_configs(Some(DK_SERVER_2_GLOBAL_CONFIG), Some(&workspace_toml));
        write_files(
            &repo,
            &[
                WS_ORBIT_GENERATED_PATHS[0],
                WS_ORBIT_GENERATED_PATHS[1],
                "src/held_0.rs",
                "src/b_0.rs",
                "src/held_1.rs",
                "src/b_1.rs",
            ],
        );

        let mut mixed_cases = Vec::new();
        for (index, path) in WS_ORBIT_GENERATED_PATHS.iter().enumerate() {
            let gen_sel = format!("file:{path}");
            let held_code = format!("file:src/held_{index}.rs");
            let cand_code = format!("file:src/b_{index}.rs");
            let holder = task(
                &runtime,
                &format!("gen-holder-{index}"),
                TaskStatus::InProgress,
                &[&gen_sel, &held_code],
            );
            let cand = task(
                &runtime,
                &format!("gen-cand-{index}"),
                TaskStatus::Backlog,
                &[&gen_sel, &cand_code],
            );
            mixed_cases.push((gen_sel, holder, cand));
        }

        let output = list_backlog_tasks(&runtime, json!({}));
        for (gen_sel, holder, cand) in &mixed_cases {
            // Pre-ORB-44890 baseline: generated_paths do NOT unlock at admission.
            // Flip these to admitted once ORB-44890 auto-unlocks generated_paths.
            assert!(
                !admitted(&output).contains(cand),
                "{label}: pre-ORB-44890 baseline expects {gen_sel} to block: {output:#}"
            );
            assert_eq!(
                conflicts_of(&output, cand),
                &json!([{"requested_file": gen_sel, "locking_task_id": holder}])
            );
            assert_eq!(reserve_locks(&runtime, cand)["reserved"], json!(false));
        }
    }
}

/// [ORB-44890] Distributed follower claim regression gap.
/// Before `ORB-44890`, `orbit-store` and `ClaimHolders` honor `FootprintLockModes`,
/// so a live follower `ExecutionClaim` over `[app/mod.rs, src/held.rs]` admits a
/// mixed candidate `[app/mod.rs, src/b.rs]` in both drain admission and the
/// work-start guard. Moving `app/mod.rs` to `unlocked_context_paths` without
/// wiring the unified unlocked/generated policy into `orbit-store` causes BOTH
/// drain admission and worktree setup to block on `app/mod.rs`.
fn distributed_follower_claim_shared_vs_unlocked_migration_gap() {
    let app_mod = "file:crates/orbit-core/src/app/mod.rs";
    let configs = [
        (
            "before_lock_modes",
            ws_orbit_before_lock_modes_config(),
            true,
        ),
        (
            "pre_orb_44890_unlocked_only_without_store_wiring",
            ws_orbit_after_unlocked_config(),
            false,
        ),
    ];

    for (label, workspace_toml, expected_admitted) in configs {
        let (_root, runtime, repo) =
            runtime_with_configs(Some(DK_SERVER_2_GLOBAL_CONFIG), Some(&workspace_toml));
        write_files(
            &repo,
            &[
                "crates/orbit-core/src/app/mod.rs",
                "src/held.rs",
                "src/b.rs",
            ],
        );
        let holder = task(
            &runtime,
            "follower-holder",
            TaskStatus::Backlog,
            &[app_mod, "file:src/held.rs"],
        );
        let candidate = task(
            &runtime,
            "follower-candidate",
            TaskStatus::Backlog,
            &[app_mod, "file:src/b.rs"],
        );
        seed_follower_claim_over(&runtime, &holder, &[app_mod, "file:src/held.rs"]);

        let listing = list_backlog_tasks(&runtime, json!({"task_ids": [&candidate]}));
        let admitted_by_drain = admitted(&listing).contains(&candidate);
        let start = RunLifecycle::admit_task_for_workflow(
            &orbit_core::test_support::EngineHost::new(&runtime),
            &candidate,
            "worktree_setup",
        );
        // [ORB-23894] invariant: drain admission and work-start guard always agree.
        assert_eq!(
            admitted_by_drain,
            start.is_ok(),
            "{label}: listing={listing:#}, start={start:?}"
        );
        assert_eq!(
            admitted_by_drain, expected_admitted,
            "{label}: unexpected distributed follower admission outcome: {listing:#}"
        );
        if !expected_admitted {
            assert_eq!(
                conflicts_of(&listing, &candidate),
                &json!([{"requested_file": app_mod, "locking_task_id": holder}])
            );
            assert!(
                start
                    .unwrap_err()
                    .to_string()
                    .contains("overlaps an execution claim")
            );
        }
    }
}

crate::scenario_table!(
    unlocked_context_scenarios,
    shared_markdown_beside_distinct_code_admits_both_and_stays_in_context,
    docs_only_tasks_and_build_ci_and_code_paths_keep_their_locks,
    an_empty_unlocked_list_restores_the_markdown_lock,
    docs_wave_serializes_both_identical_and_contained_files,
    ws_orbit_before_and_after_mixed_tasks_match_across_all_twelve_paths,
    all_shared_only_vs_mixed_lock_semantics_delta,
    ancestor_descendant_dir_symbol_anchorless_and_exclusion_guard,
    generated_paths_admission_baseline_before_auto_unlock,
    distributed_follower_claim_shared_vs_unlocked_migration_gap
);
