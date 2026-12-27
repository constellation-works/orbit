#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! [ORB-11998] Regression coverage for scheduled worktree GC losing its
//! workspace context.
//!
//! Two independent bugs combined to produce the incident's
//! `success, dry_run:false, bytes_reclaimed:0, reports:[]` signature:
//!
//! 1. **Workspace routing.** The routine sweep correctly identifies which
//!    registered workspace owns a due routine and submits its job against
//!    that workspace's own runtime — but the *detached worker subprocess*
//!    that actually executes the job re-resolves its own workspace from
//!    scratch (cwd walk-up), and an `ORBIT_ROOT` value inherited from the
//!    sweep process's own environment outranks that cwd. A stale/ambient
//!    `ORBIT_ROOT` therefore silently redirects every routine-dispatched
//!    worker to one fixed (and usually irrelevant) root, regardless of which
//!    workspace's routine fired.
//! 2. **A field-name collision**, independent of (1) and sufficient on its
//!    own to reproduce the empty-report symptom: the engine's step
//!    dispatcher auto-injects `run_id` (the *dispatching* run's own id) into
//!    every step input that doesn't already declare one
//!    (`activity_job::dispatcher::inject_run_id`). The `worktree_gc`
//!    activity's own input schema also named its "restrict to one historical
//!    run" scoping field `run_id`, so every real job/routine-dispatched run
//!    got that scope silently clobbered with its own id — a run that never
//!    has a worktree of its own — and reaped nothing, every time, regardless
//!    of workspace correctness. Renamed to `target_run_id`.
//!
//! This test builds two independently registered workspaces sharing one
//! global root, each with a real, eligible, terminal-task worktree, then
//! fires workspace B's `worktree_gc_pipeline` routine through `orbit sweep`
//! while `ORBIT_ROOT` in the sweep process's own environment points at a
//! third, unrelated (but validly initialized) root — exactly reproducing the
//! incident's ambient-environment shape. It asserts B's eligible worktree is
//! actually reclaimed and A's is left untouched, proving the dispatch
//! reaches worktree collection with an explicit, correct workspace identity
//! rather than falling back to cwd-losing environment state or another
//! registered workspace.

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod host_output;

use assert_cmd::cargo::cargo_bin_cmd;
use chrono::{Duration as ChronoDuration, Utc};
use orbit_common::test_env;
use orbit_core::app::task;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;

use crate::child_guard::ChildGuard;
use crate::routine_runs::RoutineRuns;
use crate::{fixture_crew, git_repo};

struct Workspace {
    repo: PathBuf,
    orbit_dir: PathBuf,
}

/// The `removed`, `reclaimed`, `kept` and `failed` counts of a worktree GC
/// result or `reap` step output.
fn summary_counts(result: &Value) -> [Option<u64>; 4] {
    ["removed", "reclaimed", "kept", "failed"].map(|key| result[key].as_u64())
}

fn reclaim_dry_run_reports_pattern_bytes_doctor_warns_and_confirm_preserves_the_checkout() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    git_repo::SeededRepo::new(&repo)
        .readme("# worktree gc routing test\n")
        .build();
    run_success(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "reclaim-fixture",
            "--task-prefix",
            "RC",
        ],
    );
    fixture_crew::configure_sol(&home.join(".orbit"));
    let workspace = register_workspace(&repo, &home, "reclaim-fixture");
    let (worktree, _) = seed_eligible_worktree(&workspace, &home, "reclaim");
    run_success(
        &repo,
        &home,
        &[
            "config",
            "set",
            "worktree.reclaim",
            "['target', '.orbit/tmp/codeql-*']",
            "--seed-from-global",
        ],
    );
    fs::create_dir_all(worktree.join("target")).unwrap();
    // Sparse logical bytes exercise the warning without allocating 11 GiB.
    fs::File::create(worktree.join("target/output"))
        .unwrap()
        .set_len(11 * 1024 * 1024 * 1024)
        .unwrap();
    fs::create_dir_all(worktree.join(".orbit/tmp/codeql-fixture")).unwrap();
    fs::write(
        worktree.join(".orbit/tmp/codeql-fixture/database"),
        "database",
    )
    .unwrap();
    fs::write(worktree.join(".orbit/tmp/evidence.json"), "evidence").unwrap();
    let dry = run_json(&repo, &home, &["gc", "worktrees", "--reclaim", "--json"]);
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["bytes_reclaimed"], 11 * 1024 * 1024 * 1024u64 + 8);
    assert_eq!(summary_counts(&dry), [0, 1, 0, 0].map(Some), "{dry}");
    let preview = command(&repo, &home)
        .args(["gc", "worktrees", "--reclaim"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let preview = String::from_utf8(preview).unwrap();
    assert!(
        preview.contains("would_remove=0 would_reclaim=1 kept=0 failed=0"),
        "{preview}"
    );
    let paths = dry["reports"][0]["reclaim"].as_array().unwrap();
    assert!(
        paths.iter().any(|path| path["pattern"] == "target"
            && path["bytes_reclaimed"] == 11 * 1024 * 1024 * 1024u64)
    );
    assert!(
        paths
            .iter()
            .any(|path| path["pattern"] == ".orbit/tmp/codeql-*" && path["bytes_reclaimed"] == 8)
    );
    assert!(worktree.join("target/output").exists());
    let output = command(&repo, &home)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let row = rows
        .iter()
        .find(|row| row["check"] == "worktree-reclaim")
        .unwrap();
    assert_eq!(row["status"], "warning", "{row}");
    let remediation = row["remediation"].as_str().unwrap();
    assert!(remediation.contains("orbit gc worktrees --reclaim"));
    assert!(
        worktree.join("target/output").exists(),
        "doctor never reclaims output"
    );
    // `--confirm` is governed, so the printed command must carry the operator
    // override. Pasted from a plain shell without it, the operator's own
    // command was refused (dk-server-2, 2026-10-09). Run it as printed.
    let printed = remediation
        .split('`')
        .find(|command| command.contains("--confirm"))
        .unwrap_or_else(|| panic!("no confirming command in {remediation}"));
    let mut words = printed.split_whitespace().peekable();
    let mut reclaim = command(&repo, &home);
    while let Some((name, value)) = words.peek().and_then(|word| word.split_once('=')) {
        reclaim.env(name, value);
        words.next();
    }
    assert_eq!(words.next(), Some("orbit"), "{printed}");
    let output = reclaim
        .args(words)
        .arg("--json")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let applied: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(applied["dry_run"], false);
    assert_eq!(applied["bytes_reclaimed"], dry["bytes_reclaimed"]);
    assert_eq!(
        summary_counts(&applied),
        [0, 1, 0, 0].map(Some),
        "{applied}"
    );
    assert!(!worktree.join("target").exists());
    assert!(!worktree.join(".orbit/tmp/codeql-fixture").exists());
    assert!(worktree.join(".git").exists());
    assert_eq!(
        fs::read_to_string(worktree.join(".orbit/tmp/evidence.json")).unwrap(),
        "evidence"
    );
    fs::create_dir_all(worktree.join("target")).unwrap();
    fs::write(worktree.join("target/output"), "rebuilt").unwrap();
    let confirmed = command(&repo, &home)
        .env("ORBIT_OPERATOR", "1")
        .args(["gc", "worktrees", "--reclaim", "--confirm"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let confirmed = String::from_utf8(confirmed).unwrap();
    assert!(
        confirmed.contains("removed=0 reclaimed=1 kept=0 failed=0"),
        "{confirmed}"
    );
}

fn routine_dispatch_ignores_ambient_orbit_root_and_reaps_only_the_owning_workspaces_worktree() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo_a = temp.path().join("workspace-a");
    let repo_b = temp.path().join("workspace-b");
    let decoy_root = temp.path().join("decoy-root");
    fs::create_dir_all(&home).expect("create isolated home");
    fs::create_dir_all(&repo_a).expect("create repo a");
    fs::create_dir_all(&repo_b).expect("create repo b");
    git_repo::SeededRepo::new(&repo_a)
        .readme("# worktree gc routing test\n")
        .build();
    git_repo::SeededRepo::new(&repo_b)
        .readme("# worktree gc routing test\n")
        .build();

    // Host identity lives in the default global root ($HOME/.orbit) — no
    // --root/ORBIT_ROOT override, matching the real split-root production
    // layout the incident happened in.
    run_success(
        &repo_a,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "gc-routing-host",
            "--task-prefix",
            "WG",
        ],
    );
    fixture_crew::configure_sol(&home.join(".orbit"));
    let workspace_a = register_workspace(&repo_a, &home, "workspace-a");
    let workspace_b = register_workspace(&repo_b, &home, "workspace-b");

    // A third, independently initialized (but otherwise irrelevant) pinned
    // root: self-consistent enough that a worker mistakenly pinned to it
    // opens successfully — it just owns none of this test's workspaces or
    // job runs. This is what an ambient ORBIT_ROOT looks like in practice: a
    // valid root, just not the one the firing routine belongs to.
    run_success(
        &repo_a,
        &home,
        &[
            "--root",
            &decoy_root.to_string_lossy(),
            "init",
            "--non-interactive",
            "--machine-name",
            "decoy-host",
            "--task-prefix",
            "DC",
        ],
    );

    let (worktree_a, _task_a) = seed_eligible_worktree(&workspace_a, &home, "A");
    let (worktree_b, task_b) = seed_eligible_worktree(&workspace_b, &home, "B");
    // Own all dispatched workers through assertions and unwind. HostOutput
    // drops first, settling its deliberately active passive fixture owner.
    let mut routine_runs = RoutineRuns::new(temp, &home, &[&repo_a, &repo_b]);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let host_output = host_output::HostOutput::seed(&workspace_b, &home);
    assert!(worktree_a.exists(), "workspace A fixture worktree missing");
    assert!(worktree_b.exists(), "workspace B fixture worktree missing");
    let expected_worktree_b = worktree_b
        .canonicalize()
        .expect("workspace B fixture worktree path is resolvable");

    // The seeded job's `older_than_hours` floor is one hour. Drop that floor
    // so a freshly finished fixture run is eligible without a backdated run
    // record. `scratch_older_than_hours` stays at its seeded value.
    zero_worktree_gc_age_floor(&home);
    enable_worktree_gc_routine(&workspace_b);
    // Every new workspace seeds its own enabled hourly (`35 * * * *`)
    // worktree_gc routine, and the zeroed floor above makes A's fixture
    // worktree eligible for it too. A run straddling hh:35 used to fire A's
    // own routine between the two sweeps and legitimately reap A's worktree,
    // failing the cross-workspace assertion below (ORB-23775). Only B's
    // routine may dispatch here.
    disable_worktree_gc_routine(&workspace_a);
    let routine_path = workspace_b.orbit_dir.join("routines/worktree_gc.yaml");
    let routine_definition = fs::read(&routine_path).unwrap();
    let pipeline_path = home.join(".orbit/resources/jobs/worktree_gc_pipeline.yaml");
    let pipeline_definition = fs::read(&pipeline_path).unwrap();

    // Fire the sweep from workspace A's checkout — the "non-current"
    // workspace relative to B, whose routine is the one that must dispatch.
    //
    // `--root` pins sweep's *own* discovery to the real registry (it takes
    // precedence over `ORBIT_ROOT`, so sweep still correctly finds and fires
    // workspace B's routine) — but the detached worker sweep spawns for that
    // routine receives no `--root` of its own (its parent runtime is not
    // pinned: global root != workspace B's `.orbit`), so it falls through to
    // whatever `ORBIT_ROOT` it inherited. This is exactly how the incident
    // reproduced in practice: an operator/service passes `--root` (or relies
    // on `$HOME`) for the sweep invocation itself while an unrelated,
    // ambient `ORBIT_ROOT` sits in the same process environment.
    let global_root = home.join(".orbit");
    let fire_sweep = || -> Value {
        let mut sweep = command(&repo_a, &home);
        sweep.env("ORBIT_ROOT", &decoy_root);
        let output = sweep
            .args([
                "clock",
                "tick",
                "--root",
                global_root.to_str().expect("global root is utf-8"),
                "--format",
                "json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).unwrap_or_else(|error| {
            panic!(
                "parse sweep JSON: {error}\nstdout:\n{}",
                String::from_utf8_lossy(&output)
            )
        })
    };

    // The routine has never been observed before, so this first pass only
    // records a baseline cursor (avoiding a catch-up burst of fires) rather
    // than dispatching. Move that fixture cursor just before the current
    // minute so the next sweep has a natural due slot without waiting for the
    // wall clock to cross a boundary.
    let baseline = fire_sweep();
    routine_runs.retain_sweep(&baseline);
    assert_routine_not_fired(&baseline, "worktree-gc-workspace-a");
    assert!(
        routine_report(&baseline, "worktree-gc-workspace-b").is_some(),
        "sweep never evaluated workspace B's worktree_gc routine: {baseline}"
    );

    make_routine_due(&home, "worktree-gc-workspace-b");

    let fired = fire_sweep();
    routine_runs.retain_sweep(&fired);
    assert_routine_not_fired(&fired, "worktree-gc-workspace-a");
    let report = routine_report(&fired, "worktree-gc-workspace-b").unwrap_or_else(|| {
        panic!(
            "sweep never evaluated workspace B's worktree_gc routine on the second pass: {fired}"
        )
    });
    assert!(
        matches!(
            report["action"].as_str(),
            Some("fired") | Some("retry_fired")
        ),
        "workspace B's worktree_gc routine did not dispatch on its due pass: {report}"
    );

    let gc_run_id = report["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("fired report carried no run_id: {report}"))
        .to_string();

    wait_until(Duration::from_secs(20), || {
        if worktree_b.exists() {
            return false;
        }
        run_json(
            &workspace_b.repo,
            &home,
            &["run", "show", &gc_run_id, "--json"],
        )["run"]["state"]
            == "success"
    });

    assert!(
        !worktree_b.exists(),
        "workspace B's eligible worktree was not reclaimed by its own routine dispatch \
         (ambient ORBIT_ROOT silently redirected the worker to a different workspace)"
    );
    assert!(
        worktree_a.exists(),
        "workspace A's worktree was removed by workspace B's routine dispatch — \
         cross-workspace deletion"
    );

    // Confirm the reclamation is attributed correctly, not just that the
    // directory happened to disappear: the dispatched run's own workspace
    // identity must match workspace B, and its activity output must name
    // exactly the reclaimed worktree with a real `bytes_reclaimed` total.
    let run_show = run_json(
        &workspace_b.repo,
        &home,
        &["run", "show", &gc_run_id, "--json"],
    );
    assert_eq!(run_show["run"]["state"], "success");
    assert_eq!(
        run_show["pipeline_state"]["initial_input"]["__routine_dispatch_orbit_dir"],
        workspace_b.orbit_dir.to_string_lossy().as_ref(),
    );
    let reap = &run_show["pipeline_state"]["pipeline"]["reap"];
    assert!(reap["bytes_reclaimed"].as_u64().unwrap_or(0) > 0, "{reap}");
    let reports = reap["reports"].as_array().expect("reap reports array");
    assert!(
        reports.iter().any(|report| {
            report["action"] == "removed"
                && report["task_id"] == task_b.as_str()
                && report["path"].as_str()
                    == Some(
                        expected_worktree_b
                            .to_str()
                            .expect("canonical worktree path is utf-8"),
                    )
        }),
        "reap output did not attribute the removal to workspace B's fixture worktree: {reap}"
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        host_output.assert_reports(reap, "reclaimed");
        host_output.assert_controls();
        let bytes = host_output.reclaimed_bytes(reap);
        assert!(bytes > 0);
        test_env::record_scenario_pass(&format!("host-output-routine-first {reap}"));

        // Move only the isolated scheduler fixture's completed slot into the
        // past, retaining its run receipt, to deterministically admit a second
        // slot without a wall-clock minute wait or changing the routine.
        let connection = rusqlite::Connection::open(home.join(".orbit/orbit.db")).unwrap();
        assert_eq!(
            connection
                .execute(
                    "UPDATE routine_fires SET slot = ?1 WHERE routine_name = ?2",
                    rusqlite::params![
                        (Utc::now() - ChronoDuration::minutes(2)).to_rfc3339(),
                        "worktree-gc-workspace-b"
                    ],
                )
                .unwrap(),
            1
        );
        make_routine_due(&home, "worktree-gc-workspace-b");
        let repeated = fire_sweep();
        routine_runs.retain_sweep(&repeated);
        assert_routine_not_fired(&repeated, "worktree-gc-workspace-a");
        let report = routine_report(&repeated, "worktree-gc-workspace-b").unwrap();
        assert!(
            matches!(
                report["action"].as_str(),
                Some("fired") | Some("retry_fired")
            ),
            "{repeated}"
        );
        let run_id = report["run_id"].as_str().unwrap();
        assert_ne!(run_id, gc_run_id);
        wait_until(Duration::from_secs(20), || {
            run_json(&repo_b, &home, &["run", "show", run_id, "--json"])["run"]["state"]
                == "success"
        });
        let repeated_run = run_json(&repo_b, &home, &["run", "show", run_id, "--json"]);
        assert_eq!(repeated_run["run"]["state"], "success", "{repeated_run}");
        let repeated_reap = &repeated_run["pipeline_state"]["pipeline"]["reap"];
        host_output.assert_reports(repeated_reap, "absent");
        host_output.assert_controls();
        assert_eq!(repeated_reap["bytes_reclaimed"], 0, "{repeated_reap}");
        test_env::record_scenario_pass(&format!("host-output-routine-repeat {repeated_reap}"));
        drop(host_output);
    }
    assert_eq!(fs::read(routine_path).unwrap(), routine_definition);
    assert_eq!(fs::read(pipeline_path).unwrap(), pipeline_definition);
    routine_runs
        .settle()
        .expect("all fixture GC workers exited");
}

fn register_workspace(repo: &Path, home: &Path, name: &str) -> Workspace {
    // `workspace init` has no `--json` flag; read its `orbit_dir:` summary line.
    let output = command(repo, home)
        .args(["workspace", "init", "--name", name])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8_lossy(&output);
    let orbit_dir = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("orbit_dir:"))
        .unwrap_or_else(|| panic!("workspace init reported no orbit_dir line:\n{text}"))
        .trim();
    Workspace {
        repo: repo.to_path_buf(),
        orbit_dir: PathBuf::from(orbit_dir),
    }
}

/// Seed archived task/run facts through the registered public runtime and
/// reap the real recorded owner. Only isolated mutable fixture rows call it.
pub(super) fn seed_archived_run(orbit_dir: &Path, home: &Path, label: &str) -> (String, String) {
    // This state is setup for GC, not a job-launch assertion. Use the CLI's
    // public registered-runtime composition so machine identity, task prefix
    // and workspace binding stay identical to the CLI path. In particular,
    // a bare Core runtime would leave a fresh allocator at its default prefix.
    use orbit_core::app::task::TaskAddParams;
    use orbit_core::runtime::OrbitRuntimeRoots;
    use orbit_core::test_support::fixture_engine::RunLifecycle;
    use orbit_types::workflow::JobRunState;

    let runtime = orbit_cmd::test_support::open_resolved_roots(OrbitRuntimeRoots {
        global_root: home.join(".orbit"),
        shared_root: orbit_dir.to_path_buf(),
        local_root: orbit_dir.to_path_buf(),
    })
    .and_then(orbit_core::composition::Opening::into_run)
    .expect("registered GC fixture runtime");
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: format!("GC fixture task {label}"),
            complexity: orbit_types::task::TaskComplexity::Low,
            ..Default::default()
        },
    )
    .expect("GC fixture task");
    task::archive_task_as_operator(&runtime, &task.id, false).expect("archive GC fixture task");
    let task_id = task.id.to_string();
    let now = Utc::now();
    let run = orbit_core::test_support::EngineHost::new(&runtime)
        .insert_job_run(
            "gc_fixture_pipeline",
            1,
            now,
            Some(serde_json::json!({"task_id": task_id, "crew": "sol"})),
            None,
        )
        .expect("GC fixture run");
    // A terminal record alone is insufficient: GC retains a run whose owner
    // may still be alive. Give the setup run a real, immediately owned child
    // and record its identity before releasing and reaping it.
    let mut owner_command = std::process::Command::new("/bin/sh");
    test_env::clear_inherited_authority(|name| {
        owner_command.env_remove(name);
    });
    let mut owner = ChildGuard::new(
        owner_command
            .args(["-c", "read -r release; exit 0"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("GC fixture owner"),
    );
    assert!(
        orbit_core::test_support::EngineHost::new(&runtime)
            .mark_job_run_running(&run.run_id, now, owner.id())
            .expect("start GC fixture run")
            .owns_execution()
    );
    assert!(
        orbit_core::test_support::EngineHost::new(&runtime)
            .finalize_job_run(&run.run_id, JobRunState::Success, now, Some(0))
            .expect("finish GC fixture run")
    );
    drop(owner.stdin.take());
    let mut status = None;
    test_env::wait_until("GC fixture owner to exit", || {
        status = owner.try_wait().expect("poll GC fixture owner");
        status.is_some()
    });
    assert!(status.expect("GC fixture owner exited").success());
    let run_id = run.run_id;
    drop(runtime);
    (run_id, task_id)
}

/// Create a task settled to `archived` (one of the three GC-eligible terminal
/// statuses), a job run naming it via the legacy singular `task_id` input
/// field, and a real, clean git worktree at the exact path GC resolves for
/// that run — the same shape `setup_worktree` produces for a live task.
fn seed_eligible_worktree(workspace: &Workspace, home: &Path, label: &str) -> (PathBuf, String) {
    let (run_id, task_id) = seed_archived_run(&workspace.orbit_dir, home, label);

    let worktree = workspace
        .repo
        .join(".orbit/state/worktrees")
        .join(format!("orbit-{run_id}"));
    let branch = format!("orbit/gc-fixture-{label}");
    crate::git_repo::run(
        &workspace.repo,
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            worktree.to_str().expect("worktree path is utf-8"),
            "HEAD",
        ],
    );
    fs::write(worktree.join("fixture.txt"), label).expect("write worktree fixture file");
    crate::git_repo::run(&worktree, &["add", "fixture.txt"]);
    crate::git_repo::run(&worktree, &["commit", "-m", "gc fixture content"]);

    (worktree, task_id)
}

fn zero_worktree_gc_age_floor(home: &Path) {
    let path = home.join(".orbit/resources/jobs/worktree_gc_pipeline.yaml");
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let scratch_before = exact_key_line(&content, "scratch_older_than_hours:");
    let updated = replace_seeded_older_than_hours_default(&content);
    assert_ne!(
        updated,
        content,
        "older_than_hours floor must change in {}",
        path.display()
    );
    assert!(
        sets_exact_key(&updated, "older_than_hours:", "0"),
        "expected an `older_than_hours: 0` key after rewriting the seeded job in {}",
        path.display()
    );
    assert_eq!(
        exact_key_line(&updated, "scratch_older_than_hours:"),
        scratch_before,
        "scratch_older_than_hours must stay at its seeded value in {}",
        path.display()
    );
    fs::write(&path, updated).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
}

/// Rewrites the seeded pipeline's own `older_than_hours: <integer>` default to
/// `0`, whatever integer it currently holds — independent of the exact seeded
/// value so a future default change doesn't desync this fixture. The key must
/// be the whole trimmed line, so `scratch_older_than_hours` is left alone.
/// The step config's templated passthrough
/// (`older_than_hours: "{{ input.older_than_hours }}"`) is not an integer, so
/// it never matches.
fn replace_seeded_older_than_hours_default(content: &str) -> String {
    let mut replaced_any = false;
    let mut updated: String = content
        .lines()
        .map(|line| {
            let trimmed = line.trim_start();
            let Some(value) = trimmed.strip_prefix("older_than_hours:") else {
                return line.to_string();
            };
            if value.trim().parse::<u64>().is_err() {
                return line.to_string();
            }
            replaced_any = true;
            let indent = &line[..line.len() - trimmed.len()];
            format!("{indent}older_than_hours: 0")
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        replaced_any,
        "found no numeric `older_than_hours:` default to rewrite in seeded job"
    );
    if content.ends_with('\n') {
        updated.push('\n');
    }
    updated
}

fn exact_key_line(content: &str, key: &str) -> Option<String> {
    content
        .lines()
        .find(|line| line.trim_start().starts_with(key))
        .map(str::to_string)
}

fn sets_exact_key(content: &str, key: &str, value: &str) -> bool {
    content.lines().any(|line| {
        line.trim_start()
            .strip_prefix(key)
            .is_some_and(|rest| rest.trim() == value)
    })
}

fn enable_worktree_gc_routine(workspace: &Workspace) {
    let path = workspace.orbit_dir.join("routines/worktree_gc.yaml");
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    // The seeded routine is already enabled. Only the hourly cron needs to
    // become always-due, and that replace must change the file.
    assert!(
        content.lines().any(|line| line.trim() == "enabled: true"),
        "seeded worktree_gc is already enabled: {content}"
    );
    let seeded_cron = "cron: \"35 * * * *\"";
    let always_due = "cron: \"* * * * *\"";
    assert!(
        content.contains(seeded_cron),
        "seeded worktree_gc cron must be the hourly default so the replace is observable: {content}"
    );
    let updated = content.replace(seeded_cron, always_due);
    assert_ne!(updated, content, "worktree_gc cron replace was a no-op");
    assert!(
        updated.contains(always_due) && !updated.contains(seeded_cron),
        "worktree_gc cron replace did not stick: {updated}"
    );
    fs::write(&path, updated).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
}

fn disable_worktree_gc_routine(workspace: &Workspace) {
    let path = workspace.orbit_dir.join("routines/worktree_gc.yaml");
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let updated = content.replace("enabled: true", "enabled: false");
    assert!(
        updated.contains("enabled: false"),
        "expected an `enabled:` flag to disable in {}",
        path.display()
    );
    fs::write(&path, updated).unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
}

/// A routine the fixture disabled must never dispatch, or its own run could
/// reap the worktree the cross-workspace assertion protects.
fn assert_routine_not_fired(sweep_report: &Value, routine_name: &str) {
    let report = routine_report(sweep_report, routine_name)
        .unwrap_or_else(|| panic!("sweep never evaluated routine {routine_name}: {sweep_report}"));
    assert_eq!(
        report["reason"], "disabled_in_definition",
        "routine {routine_name} must stay disabled so only workspace B's routine dispatches: {report}"
    );
}

fn routine_report<'a>(sweep_report: &'a Value, routine_name: &str) -> Option<&'a Value> {
    sweep_report["reports"]
        .as_array()?
        .iter()
        .find(|report| report["routine"].as_str() == Some(routine_name))
}

fn make_routine_due(home: &Path, routine_name: &str) {
    let database = home.join(".orbit/orbit.db");
    let connection = rusqlite::Connection::open(&database).unwrap_or_else(|error| {
        panic!(
            "open routine scheduler database {}: {error}",
            database.display()
        )
    });
    let baseline_at = (Utc::now() - ChronoDuration::minutes(1)).to_rfc3339();
    let updated = connection
        .execute(
            "UPDATE routine_cursors SET baseline_at = ?1, last_slot = NULL WHERE routine_name = ?2",
            rusqlite::params![baseline_at, routine_name],
        )
        .unwrap_or_else(|error| panic!("backdate routine cursor {routine_name}: {error}"));
    assert_eq!(
        updated, 1,
        "expected a recorded cursor for routine {routine_name}"
    );
}

fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn run_success(cwd: &Path, home: &Path, args: &[&str]) {
    command(cwd, home).args(args).assert().success();
}

fn run_json(cwd: &Path, home: &Path, args: &[&str]) -> Value {
    let output = command(cwd, home)
        .args(args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&output).unwrap_or_else(|error| {
        panic!(
            "parse JSON from `orbit {}`: {error}\nstdout:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output)
        )
    })
}

fn command(cwd: &Path, home: &Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home);
    command
}

fn direct_gc_cli_previews_refuses_dirty_and_reclaims_only_the_selected_worktree() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let repo_a = temp.path().join("a");
    let repo_b = temp.path().join("b");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo_a).unwrap();
    fs::create_dir_all(&repo_b).unwrap();
    git_repo::SeededRepo::new(&repo_a)
        .readme("# worktree gc routing test\n")
        .build();
    git_repo::SeededRepo::new(&repo_b)
        .readme("# worktree gc routing test\n")
        .build();
    run_success(
        &repo_a,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "direct-gc-fixture",
            "--task-prefix",
            "DG",
        ],
    );
    fixture_crew::configure_sol(&home.join(".orbit"));
    let a = register_workspace(&repo_a, &home, "direct-gc-a");
    let b = register_workspace(&repo_b, &home, "direct-gc-b");
    let (tree_a, task_a) = seed_eligible_worktree(&a, &home, "direct-a");
    let (tree_b, _) = seed_eligible_worktree(&b, &home, "direct-b");
    let run_id = tree_a
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("orbit-")
        .unwrap();
    let args = [
        "gc",
        "worktrees",
        "--run",
        run_id,
        "--older-than-hours",
        "0",
        "--json",
    ];
    let gc = |args: &[&str]| -> Value {
        let output = command(&repo_a, &home)
            .env("ORBIT_OPERATOR", "1")
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).unwrap()
    };
    let preview = run_json(&repo_a, &home, &args);
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["reports"].as_array().unwrap().len(), 1);
    assert_eq!(preview["reports"][0]["action"], "would_remove");
    assert_eq!(preview["reports"][0]["task_id"], task_a);
    assert!(tree_a.exists() && tree_b.exists());
    let dirty = tree_a.join("README.md");
    fs::write(&dirty, "uncommitted operator work\n").unwrap();
    let confirmed = [
        "gc",
        "worktrees",
        "--run",
        run_id,
        "--older-than-hours",
        "0",
        "--confirm",
        "--json",
    ];
    command(&repo_a, &home)
        .args(confirmed)
        .assert()
        .failure()
        .stderr(predicates::str::contains("capability_denied"));
    assert!(
        tree_a.exists() && tree_b.exists(),
        "unprivileged collection changes no checkout"
    );
    let refusal = gc(&confirmed);
    assert_eq!(
        refusal["reports"][0]["action"],
        "skipped:dirty_rescue_candidate"
    );
    assert_eq!(
        fs::read_to_string(&dirty).unwrap(),
        "uncommitted operator work\n"
    );
    assert!(tree_b.exists());
    crate::git_repo::run(&tree_a, &["restore", "README.md"]);
    let removed = gc(&confirmed);
    assert_eq!(removed["dry_run"], false);
    assert_eq!(removed["reports"][0]["action"], "removed");
    assert!(removed["bytes_reclaimed"].as_u64().unwrap() > 0);
    assert!(!tree_a.exists());
    assert!(tree_b.exists(), "another workspace's checkout must survive");
    assert_eq!(
        fs::read_to_string(tree_b.join("fixture.txt")).unwrap(),
        "direct-b"
    );
    assert!(!crate::git_repo::run(&repo_a, &["worktree", "list", "--porcelain"]).contains(run_id));
    assert!(gc(&confirmed)["reports"].as_array().unwrap().is_empty());
    assert_eq!(
        run_json(&repo_a, &home, &["task", "show", &task_a, "--json"])["status"],
        "archived"
    );
}

/// A worktree holding a directory its owner cannot enter used to fail the
/// sweep on every pass while `run show` listed nothing about it.
#[cfg(unix)]
fn failed_removals_are_named_and_the_rest_removed() {
    use crate::git_repo::SeededRepo;
    use std::os::unix::fs::PermissionsExt;

    /// Lets the tempdir delete the fixture, also when an assertion fails.
    struct Unlock(Vec<PathBuf>);
    impl Drop for Unlock {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
            }
        }
    }
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("workspace");
    fs::create_dir_all(&home).expect("create isolated home");
    fs::create_dir_all(&repo).expect("create repo");
    SeededRepo::new(&repo)
        .readme("# worktree gc failure test\n")
        .build();
    run_success(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "gc-failure-fixture",
            "--task-prefix",
            "GF",
        ],
    );
    fixture_crew::configure_sol(&home.join(".orbit"));
    let workspace = register_workspace(&repo, &home, "gc-failure");
    // Seeded first, so the sweep meets the failure before the other two.
    let (refused, _) = seed_eligible_worktree(&workspace, &home, "refused");
    let (sealed, _) = seed_eligible_worktree(&workspace, &home, "sealed");
    let (clean, _) = seed_eligible_worktree(&workspace, &home, "clean");
    let mut exclude = fs::read_to_string(repo.join(".git/info/exclude")).unwrap_or_default();
    exclude.push_str("\n.orbit/tmp/\n");
    fs::write(repo.join(".git/info/exclude"), exclude).unwrap();

    // Git refuses to remove a worktree whose administrative directory holds
    // submodule data, which no permission repair changes.
    let admin =
        PathBuf::from(crate::git_repo::run(&refused, &["rev-parse", "--absolute-git-dir"]).trim());
    fs::create_dir_all(admin.join("modules/held")).unwrap();

    let outside = temp.path().join("outside");
    fs::create_dir_all(outside.join("kept")).unwrap();
    let locked = sealed.join(".orbit/tmp/qa/home/workspaces");
    fs::create_dir_all(locked.join("ws")).unwrap();
    fs::write(locked.join("ws/state.db"), "state").unwrap();
    std::os::unix::fs::symlink(&outside, sealed.join(".orbit/tmp/escape")).unwrap();
    let _unlock = Unlock(vec![locked.clone(), outside.clone()]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();

    let refused_path = refused.canonicalize().unwrap().display().to_string();
    let stdout = |args: &[&str]| -> String {
        let output = command(&repo, &home)
            .env("ORBIT_OPERATOR", "1")
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(output).unwrap()
    };

    let preview = stdout(&["gc", "worktrees", "--older-than-hours", "0"]);
    assert!(
        preview.contains("would_remove=3 would_reclaim=0 kept=0 failed=0"),
        "{preview}"
    );
    assert!(
        preview.contains("only the selection was checked"),
        "{preview}"
    );
    assert_eq!(mode(&locked), 0o600, "a dry run changes no permissions");

    let confirmed = stdout(&["gc", "worktrees", "--older-than-hours", "0", "--confirm"]);
    let failure = confirmed
        .lines()
        .find(|line| line.contains(&format!("path={refused_path} ")))
        .unwrap_or_else(|| panic!("no line for the refused worktree:\n{confirmed}"));
    assert!(
        failure.contains("action=failed:") && failure.contains("submodules"),
        "{failure}"
    );
    assert!(
        confirmed.contains("removed=2 reclaimed=0 kept=0 failed=1"),
        "{confirmed}"
    );
    assert!(refused.exists() && !sealed.exists() && !clean.exists());
    assert_eq!(
        mode(&outside),
        0o600,
        "nothing outside the worktree changes"
    );
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        outside.join("kept").exists(),
        "the symlink was only unlinked"
    );

    // The routine's job over the same checkout.
    let fired: Value = serde_json::from_str(&stdout(&[
        "run",
        "job",
        "worktree_gc_pipeline",
        "--input",
        "older_than_hours=0",
        "--wait",
        "--json",
    ]))
    .unwrap();
    let run_id = fired["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no run_id: {fired}"));
    let shown = stdout(&["run", "show", run_id]);
    assert!(
        shown.contains("removed=0 reclaimed=0 kept=0 failed=1"),
        "{shown}"
    );
    let failure = shown
        .lines()
        .find(|line| line.starts_with("Failed worktree:"))
        .unwrap_or_else(|| panic!("run show names no failed removal:\n{shown}"));
    assert!(
        failure.contains(&refused_path) && failure.contains("submodules"),
        "{failure}"
    );
}

#[test]
fn worktree_gc_contracts() {
    if crate::isolated_test::run_in_child("worktree_gc_routing::worktree_gc_contracts") {
        return;
    }
    for (name, check) in [
        ("reclaim_dry_run_reports_pattern_bytes_doctor_warns_and_confirm_preserves_the_checkout", reclaim_dry_run_reports_pattern_bytes_doctor_warns_and_confirm_preserves_the_checkout as fn()),
        ("routine_dispatch_ignores_ambient_orbit_root_and_reaps_only_the_owning_workspaces_worktree", routine_dispatch_ignores_ambient_orbit_root_and_reaps_only_the_owning_workspaces_worktree as fn()),
        ("direct_gc_cli_previews_refuses_dirty_and_reclaims_only_the_selected_worktree", direct_gc_cli_previews_refuses_dirty_and_reclaims_only_the_selected_worktree as fn()),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "full_sweeps_count_reclaimed_host_targets_apart_from_kept",
            host_output::full_sweeps_count_reclaimed_host_targets_apart_from_kept as fn(),
        ),
        #[cfg(unix)]
        (
            "failed_removals_are_named_and_the_rest_removed",
            failed_removals_are_named_and_the_rest_removed as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}
