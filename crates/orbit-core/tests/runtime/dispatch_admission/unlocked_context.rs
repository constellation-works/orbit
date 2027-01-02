//! Declared context that takes no context lock
//! (`workflow.unlocked_context_paths`, default `["**/*.md"]`).
//!
//! Two tasks that share only a Markdown file beside their own code are
//! admitted together; the agent still receives the file as context. A task
//! that declares only matching paths still locks them, the build and CI
//! definitions keep locking, and `[]` restores the lock on every entry but the
//! generated paths. The doctor repair moves the removed `[[workflow.lock_modes]]`
//! table there.

use orbit_core::app::doctor::remove_retired_config_keys;
use orbit_core::runtime::Run;
use orbit_engine::{Dispatch, RunLifecycle};
use orbit_tools::ToolContext;
use orbit_types::task::TaskStatus;
use serde_json::{Value, json};
use std::path::PathBuf;
use tempfile::TempDir;

use super::follower_claims::seed_follower_claim_over;
use super::{
    PressureProbe, Seed, admitted, as_operator, list_backlog_tasks, readiness_task, reserve_locks,
    running_run, runtime, seed, write_files,
};

const GUIDE: &str = "file:docs/guide.md";

const DK_SERVER_2_GLOBAL_CONFIG: &str = r#"[workflow]
unlocked_context_paths = ["**/*.txt", "**/*.md", "**/mod.rs", "**/*.toml"]
"#;

/// The 12 paths the 8 anchored regexes of [`WS_ORBIT_LOCK_MODES`] match, in the
/// order the repair writes them.
const WS_ORBIT_TWELVE_PATHS: &[&str] = &[
    "crates/orbit-core/src/app/mod.rs",
    "crates/orbit-core/src/app/port.rs",
    "crates/orbit-core/src/lib.rs",
    "crates/orbit-core/src/application/mod.rs",
    "scripts/architecture-ratchet-baseline.json",
    "scripts/architecture/architecture-ratchet-baseline.json",
    "scripts/check-dependency-direction.sh",
    "scripts/architecture/check-dependency-direction.sh",
    "scripts/test-check-dependency-direction.py",
    "scripts/architecture/test-check-dependency-direction.py",
    "scripts/unit-test-baseline.json",
    "scripts/test-guards/unit-test-baseline.json",
];

const WS_ORBIT_GENERATED_PATHS: &[&str] = &[
    "crates/orbit-core/assets/auto_tasks/body-history.json",
    "crates/orbit-cli/tests/fixtures/auto-task-body-history/sources.json",
];

const WS_ORBIT_GENERATED_PATHS_TOML: &str = r#"
[workflow.generated_paths]
"crates/orbit-core/assets/auto_tasks/body-history.json" = "python3 update.py"
"crates/orbit-cli/tests/fixtures/auto-task-body-history/sources.json" = "python3 update.py"
"#;

/// The one live `[[workflow.lock_modes]]` table, as its workspace wrote it.
const WS_ORBIT_LOCK_MODES: &str = r#"[workflow]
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
"#;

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

/// A runtime over one workspace whose two config files hold these bodies.
fn runtime_with_configs(global_toml: &str, workspace_toml: &str) -> (TempDir, Run, PathBuf) {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    for (dir, body) in [
        ("home/.orbit", global_toml),
        ("repo/.orbit", workspace_toml),
    ] {
        let dir = root.path().join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), body).unwrap();
    }
    let runtime = open(&root);
    let repo = root.path().join("repo");
    (root, runtime, repo)
}

fn open(root: &TempDir) -> Run {
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).expect("build runtime"),
        PressureProbe::calm(),
    )
}

/// The live workspace after the real repair ran on it, reopened.
fn repaired_ws_orbit() -> (TempDir, Run, PathBuf) {
    let before = format!("{WS_ORBIT_LOCK_MODES}{WS_ORBIT_GENERATED_PATHS_TOML}");
    let (root, runtime, repo) = runtime_with_configs(DK_SERVER_2_GLOBAL_CONFIG, &before);
    let repair = remove_retired_config_keys(runtime.base()).expect("repair");
    let removed = repair.removed.iter().map(|entry| entry.key.as_str());
    assert_eq!(removed.collect::<Vec<_>>(), ["workflow.lock_modes"]);
    let after = std::fs::read_to_string(repo.join(".orbit/config.toml")).unwrap();
    let after: toml::Value = toml::from_str(&after).unwrap();
    assert!(after["workflow"].get("lock_modes").is_none(), "{after}");
    assert_eq!(
        after["workflow"]["unlocked_context_paths"],
        toml::Value::from(WS_ORBIT_TWELVE_PATHS.to_vec()),
    );
    drop(runtime);
    let runtime = open(&root);
    (root, runtime, repo)
}

/// The repaired live workspace admits and reserves two mixed tasks on each of
/// the 12 paths beside an active holder, as its lock modes did, and keeps the
/// files that only the global list unlocks locked.
fn the_repair_keeps_what_the_live_lock_modes_shared() {
    let (_root, runtime, repo) = repaired_ws_orbit();
    let canaries = [
        "docs/notes.md",
        "Cargo.toml",
        "notes.txt",
        "crates/orbit-core/src/other/mod.rs",
    ];
    let code = |role: &str, path: &str| format!("src/{role}_{}.rs", path.replace(['/', '.'], "_"));
    let mut files = Vec::new();
    for path in WS_ORBIT_TWELVE_PATHS.iter().chain(&canaries) {
        files.push((*path).to_string());
        files.extend(["held", "a", "b"].map(|role| code(role, path)));
    }
    write_files(&repo, &files.iter().map(String::as_str).collect::<Vec<_>>());
    let seed = |path: &str, role: &str, status| {
        let selectors = [format!("file:{path}"), format!("file:{}", code(role, path))];
        task(
            &runtime,
            &format!("{role} {path}"),
            status,
            &[&selectors[0], &selectors[1]],
        )
    };
    let candidates = WS_ORBIT_TWELVE_PATHS
        .iter()
        .map(|path| {
            seed(path, "held", TaskStatus::InProgress);
            let pair = ["a", "b"].map(|role| (role, seed(path, role, TaskStatus::Backlog)));
            (path, pair)
        })
        .collect::<Vec<_>>();
    let locked = canaries.map(|path| {
        let holder = seed(path, "held", TaskStatus::InProgress);
        (path, holder, seed(path, "a", TaskStatus::Backlog))
    });

    let output = list_backlog_tasks(&runtime, json!({}));
    for (path, pair) in &candidates {
        for (role, id) in pair {
            assert!(admitted(&output).contains(id), "{path}: {output:#}");
            let grant = reserve_locks(&runtime, id);
            assert_eq!(grant["reserved"], true, "{path}: {grant}");
            let own = format!("file:{}", code(role, path));
            assert_eq!(grant["reserved_files"], json!([own]), "{grant}");
        }
    }
    for (path, holder, candidate) in &locked {
        assert_eq!(
            conflicts_of(&output, candidate),
            &json!([{"requested_file": format!("file:{path}"), "locking_task_id": holder}]),
        );
    }
}

/// The repair never guesses: a table it cannot express exactly stays, with both
/// config files and no backup, and until it is moved its paths just lock.
fn the_repair_refuses_lock_modes_it_cannot_express() {
    let rule = |pattern: &str, mode: &str| {
        format!("[[workflow.lock_modes]]\npattern = '{pattern}'\nmode = \"{mode}\"\n")
    };
    let shared = rule(r"^src/lib\.rs$", "shared");
    let commands = "[workflow]\nunlocked_path_validation_commands = [\"make fast\"]\n";
    let inexact = [
        r"(^|/)mod\.rs$",
        r"^src/lib.rs$",
        r"^src/(a|b)\.rs$",
        r"^src/(a)+\.rs$",
        r"^src/ab?\.rs$",
        r"^src/\w\.rs$",
        r"^src/[ab]\.rs$",
        r"^src/lib\.rs",
        r"^src/\*\.rs$",
    ]
    .map(|pattern| (String::new(), rule(pattern, "shared"), "exact paths"));
    let others = [
        (shared.clone(), String::new(), "global file"),
        (
            String::new(),
            format!("{}{shared}", rule("^src/a$", "exclusive")),
            "shared and exclusive",
        ),
        (commands.into(), shared.clone(), "shorter validation"),
        (
            String::new(),
            format!("{commands}{shared}"),
            "shorter validation",
        ),
        (
            String::new(),
            format!("[workflow]\nunlocked_context_paths = [\"!src/**\"]\n{shared}"),
            "keeps `src/lib.rs` locked",
        ),
        (String::new(), rule("^src/a$", "sometimes"), "unknown mode"),
    ];
    for (global, workspace, reason) in inexact.into_iter().chain(others) {
        let (root, runtime, _repo) = runtime_with_configs(&global, &workspace);
        let files = ["home/.orbit", "repo/.orbit"].map(|dir| root.path().join(dir));
        let read = || {
            files
                .each_ref()
                .map(|dir| std::fs::read_to_string(dir.join("config.toml")).unwrap())
        };
        let before = read();
        let error = remove_retired_config_keys(runtime.base()).expect_err(&workspace);
        let error = error.to_string();
        assert!(error.contains(reason), "{workspace}: {error}");
        assert_eq!(read(), before);
        for dir in &files {
            assert!(!dir.join("config.toml.bak").exists(), "{workspace}");
        }
    }

    // Exclusive entries alone never shared anything, so the key just goes.
    let (_root, runtime, _repo) = runtime_with_configs("", &rule("^src/a$", "exclusive"));
    let repair = remove_retired_config_keys(runtime.base()).unwrap();
    assert!(repair.written.is_empty(), "{repair:?}");
    assert_eq!(repair.removed.len(), 1, "{repair:?}");

    // An unset list means the default, which the written one must keep.
    let (_root, runtime, repo) = runtime_with_configs("", &shared);
    write_files(&repo, &["src/lib.rs", "src/held.rs", "src/a.rs"]);
    let lib = "file:src/lib.rs";
    let held = [lib, "file:src/held.rs"];
    task(&runtime, "holder", TaskStatus::InProgress, &held);
    let waiting = task(&runtime, "a", TaskStatus::Backlog, &[lib, "file:src/a.rs"]);
    let output = list_backlog_tasks(&runtime, json!({}));
    assert!(!admitted(&output).contains(&waiting), "{output:#}");
    remove_retired_config_keys(runtime.base()).unwrap();
    let after = std::fs::read_to_string(repo.join(".orbit/config.toml")).unwrap();
    let after: toml::Value = toml::from_str(&after).unwrap();
    assert_eq!(
        after["workflow"]["unlocked_context_paths"],
        toml::Value::from(vec!["**/*.md", "src/lib.rs"]),
    );
}

/// A task that declares only unlocked paths keeps its locks: it waits for
/// another such task, but not for a mixed one, which took no lock there.
fn tasks_of_only_unlocked_paths_wait_for_each_other() {
    let app_mod = "file:crates/orbit-core/src/app/mod.rs";
    let app_port = "file:crates/orbit-core/src/app/port.rs";
    let (_root, runtime, repo) = repaired_ws_orbit();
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
        "mixed candidate beside all-shared-only holder must admit: {output:#}"
    );
    assert!(
        admitted_ids.contains(&shared_only_beside_mixed),
        "all-shared-only candidate beside mixed holder must admit: {output:#}"
    );
    assert_eq!(
        conflicts_of(&output, &shared_only_cand),
        &json!([{"requested_file": app_mod, "locking_task_id": shared_only_holder}])
    );
    assert_eq!(
        reserve_locks(&runtime, &shared_only_cand)["reserved"],
        false
    );
}

/// A `dir:` holder still covers a task of only unlocked paths below it, symbol
/// selectors follow their file, and selectors with no path always lock.
fn directory_symbol_and_pathless_selectors_against_unlocked_paths() {
    let app_dir = "dir:crates/orbit-core/src/app";
    let app_mod = "file:crates/orbit-core/src/app/mod.rs";
    let app_other = "file:crates/orbit-core/src/app/other.rs";
    let app_mod_sym = "symbol:crates/orbit-core/src/app/mod.rs#boot:function";
    let (_root, runtime, repo) = repaired_ws_orbit();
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
        "mixed child of dir: holder must admit: {output:#}"
    );
    assert!(
        admitted_ids.contains(&sym_cand),
        "symbol selector on shared file must admit: {output:#}"
    );
    assert_eq!(
        conflicts_of(&output, &shared_only_child),
        &json!([{"requested_file": app_mod, "locking_task_id": dir_holder}])
    );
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

/// `docs/**` also matches `docs` itself, so a selector that contains a path a
/// `!` pattern keeps locked must stay locked too.
fn a_selector_over_an_excluded_path_keeps_its_lock() {
    let critical = "file:docs/critical.md";
    for list in [
        r#"["docs/**", "!docs/critical.md"]"#,
        r#"["docs/**", "!**/critical.md"]"#,
    ] {
        let config = format!("[workflow]\nunlocked_context_paths = {list}\n");
        let (_root, runtime, repo) = runtime_with_configs("", &config);
        write_files(
            &repo,
            &[
                "docs/critical.md",
                "docs/guide.md",
                "src/a.rs",
                "src/b.rs",
                "src/c.rs",
            ],
        );
        let over = ["dir:docs", "file:src/a.rs"];
        let holder = task(&runtime, "directory", TaskStatus::InProgress, &over);
        let waits = [critical, "file:src/b.rs"];
        let waits = task(&runtime, "critical", TaskStatus::Backlog, &waits);
        let runs = [GUIDE, "file:src/c.rs"];
        let runs = task(&runtime, "guide", TaskStatus::Backlog, &runs);
        let output = list_backlog_tasks(&runtime, json!({}));
        assert_eq!(admitted(&output), vec![runs], "{list}: {output:#}");
        assert_eq!(
            conflicts_of(&output, &waits),
            &json!([{"requested_file": critical, "locking_task_id": holder}]),
            "{list}"
        );
    }
}

/// An entry frees a folder only when it covers everything below it, whether a
/// person wrote it or the repair did from a rule that named the folder.
fn a_listed_folder_name_keeps_the_folder_locked() {
    let listed = |list: &str| format!("[workflow]\nunlocked_context_paths = {list}\n");
    let rule = "[[workflow.lock_modes]]\npattern = '^src/ui$'\nmode = \"shared\"\n";
    for (config, frees) in [
        (listed(r#"["src/ui"]"#), false),
        (listed(r#"["src/ui/**"]"#), true),
        (format!("{}{rule}", listed("[]")), false),
    ] {
        let (root, runtime, repo) = runtime_with_configs("", &config);
        write_files(&repo, &["src/ui/list.rs", "src/a.rs", "src/b.rs"]);
        remove_retired_config_keys(runtime.base()).unwrap();
        drop(runtime);
        let runtime = open(&root);
        let paths = runtime.base().unlocked_context_paths().patterns();
        assert_eq!(paths.len(), 1, "{config}: {paths:?}");
        let folder = ["dir:src/ui", "file:src/a.rs"];
        let holder = task(&runtime, "folder", TaskStatus::InProgress, &folder);
        let child = ["file:src/ui/list.rs", "file:src/b.rs"];
        let child = task(&runtime, "child", TaskStatus::Backlog, &child);
        let output = list_backlog_tasks(&runtime, json!({}));
        assert_eq!(admitted(&output).contains(&child), frees, "{config}");
        if !frees {
            assert_eq!(
                conflicts_of(&output, &child),
                &json!([{
                    "requested_file": "file:src/ui/list.rs", "locking_task_id": holder
                }]),
                "{config}"
            );
        }
    }
}

/// A generated path takes no lock beside other work, even under `[]`, because
/// recovery regenerates it. A `!` pattern keeps it locked.
fn generated_paths_take_no_lock_unless_excluded() {
    let [first, second] = WS_ORBIT_GENERATED_PATHS else {
        panic!("two generated paths");
    };
    for (list, locked) in [
        ("[]".to_string(), None),
        (format!("[\"!{first}\"]"), Some(first)),
    ] {
        let config =
            format!("[workflow]\nunlocked_context_paths = {list}\n{WS_ORBIT_GENERATED_PATHS_TOML}");
        let (_root, runtime, repo) = runtime_with_configs(DK_SERVER_2_GLOBAL_CONFIG, &config);
        let code = ["src/held_0.rs", "src/b_0.rs", "src/held_1.rs", "src/b_1.rs"];
        write_files(&repo, &[&code[..], &[*first, *second]].concat());
        for (index, path) in [first, second].into_iter().enumerate() {
            let generated = format!("file:{path}");
            let held = format!("file:src/held_{index}.rs");
            let other = format!("file:src/b_{index}.rs");
            let title = format!("holder {index}");
            task(
                &runtime,
                &title,
                TaskStatus::InProgress,
                &[&generated, &held],
            );
            let title = format!("candidate {index}");
            let candidate = task(&runtime, &title, TaskStatus::Backlog, &[&generated, &other]);
            let output = list_backlog_tasks(&runtime, json!({}));
            let waits = locked == Some(path);
            assert_eq!(
                admitted(&output).contains(&candidate),
                !waits,
                "{list}: {output:#}"
            );
            assert_eq!(
                reserve_locks(&runtime, &candidate)["reserved"],
                !waits,
                "{list}"
            );
        }
    }
}

/// A follower's claim keeps its whole footprint, and the drain and the
/// work-start guard read it under the same unlocked paths.
fn follower_claims_take_no_lock_on_unlocked_paths() {
    let app_mod = "file:crates/orbit-core/src/app/mod.rs";
    for (claimed, wanted, waits) in [
        (
            &[app_mod, "file:src/held.rs"][..],
            &[app_mod, "file:src/b.rs"][..],
            false,
        ),
        (&[app_mod], &[app_mod, "file:src/b.rs"], false),
        (&[app_mod, "file:src/held.rs"], &[app_mod], false),
        (&[app_mod], &[app_mod], true),
        (
            &[app_mod, "file:src/held.rs"],
            &[app_mod, "file:src/held.rs"],
            true,
        ),
    ] {
        let (_root, runtime, repo) = repaired_ws_orbit();
        write_files(
            &repo,
            &[
                "crates/orbit-core/src/app/mod.rs",
                "src/held.rs",
                "src/b.rs",
            ],
        );
        let holder = task(&runtime, "holder", TaskStatus::Backlog, claimed);
        let candidate = task(&runtime, "candidate", TaskStatus::Backlog, wanted);
        seed_follower_claim_over(&runtime, &holder, claimed);

        let listing = list_backlog_tasks(&runtime, json!({"task_ids": [&candidate]}));
        let case = format!("{claimed:?} then {wanted:?}: {listing:#}");
        assert_eq!(admitted(&listing).contains(&candidate), !waits, "{case}");
        let start = RunLifecycle::admit_task_for_workflow(
            &orbit_core::test_support::EngineHost::new(&runtime),
            &candidate,
            "worktree_setup",
        );
        assert_eq!(start.is_err(), waits, "{case}: {start:?}");
    }
}

/// Real follower pulls: a claim records its whole footprint but reserves only
/// what it locks, so a second claim on the same unlocked file is granted, and a
/// task of only that file waits for the one before it or a reservation by hand.
fn follower_pulls_reserve_only_what_they_lock() {
    use orbit_core::unit::distributed::{drain_probe, serve_task_pull};
    use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
    let app_mod = "file:crates/orbit-core/src/app/mod.rs";
    let (_root, runtime, repo) = repaired_ws_orbit();
    write_files(
        &repo,
        &["crates/orbit-core/src/app/mod.rs", "src/a.rs", "src/b.rs"],
    );
    let mixed = ["file:src/a.rs", "file:src/b.rs"]
        .map(|code| task(&runtime, code, TaskStatus::Backlog, &[app_mod, code]));
    let only = ["only, first", "only, second"]
        .map(|title| task(&runtime, title, TaskStatus::Backlog, &[app_mod]));
    let session = ToolSessionContext {
        caller_machine_id: Some("hm_follower".into()),
        process_machine_id: Some("hm_fixture".into()),
        transport: Some(McpTransport::SshMcp),
        effective_capabilities: [McpCapability::Agent].into(),
        ..Default::default()
    };
    let pull = |index: usize| {
        let probe = drain_probe(&runtime, &session, &Default::default()).unwrap();
        let request = serde_json::from_value(json!({
            "request_id": format!("pull-{index}"),
            "caller_version": probe.binary_version,
            "caller_schema": probe.protocol_schema,
            "caller_fingerprint": probe.protocol_fingerprint,
            "review_gate": true,
            "ship": probe.ship,
            "run_context": {"run_id": "follower-drain", "job_name": "workspace_pull_pipeline"}
        }));
        let response = serve_task_pull(&runtime, &session, &request.unwrap());
        response.unwrap().receipt.claim
    };
    let by_hand = || {
        let input = json!({"files": [app_mod], "ttl_seconds": 120});
        as_operator(&runtime, "orbit.task.locks.reserve", input)
    };
    // A file reserved by hand holds back only who locks it: another
    // reservation by hand and the tasks of only that file.
    let reserved = by_hand();
    assert_eq!(reserved["reserved"], true, "{reserved}");
    let refused = by_hand();
    assert_eq!(refused["reserved"], false, "{refused}");
    for (index, expected) in mixed.iter().enumerate() {
        let claim = pull(index).unwrap_or_else(|| panic!("pull {index} is idle"));
        assert_eq!(&claim.task_id, expected);
        assert!(claim.footprint.contains(&app_mod.to_string()), "{claim:?}");
    }
    assert!(pull(2).is_none(), "the reservation by hand still holds");
    let release = json!({"reservation_id": reserved["reservation_id"]});
    as_operator(&runtime, "orbit.task.locks.release", release);
    assert_eq!(pull(3).map(|claim| claim.task_id).as_ref(), Some(&only[0]));
    assert!(pull(4).is_none(), "{} must wait for {}", only[1], only[0]);
}

crate::scenario_table!(
    unlocked_context_scenarios,
    shared_markdown_beside_distinct_code_admits_both_and_stays_in_context,
    docs_only_tasks_and_build_ci_and_code_paths_keep_their_locks,
    an_empty_unlocked_list_restores_the_markdown_lock,
    docs_wave_serializes_both_identical_and_contained_files,
    the_repair_keeps_what_the_live_lock_modes_shared,
    the_repair_refuses_lock_modes_it_cannot_express,
    tasks_of_only_unlocked_paths_wait_for_each_other,
    directory_symbol_and_pathless_selectors_against_unlocked_paths,
    a_selector_over_an_excluded_path_keeps_its_lock,
    a_listed_folder_name_keeps_the_folder_locked,
    generated_paths_take_no_lock_unless_excluded,
    follower_claims_take_no_lock_on_unlocked_paths,
    follower_pulls_reserve_only_what_they_lock
);
