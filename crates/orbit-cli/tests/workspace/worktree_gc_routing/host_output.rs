//! Host-output controls driven by the existing public CLI and GC routine.

use orbit_core::runtime::OrbitRuntimeRoots;
use orbit_core::runtime::Run;
use orbit_core::test_support::fixture_engine;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_types::workflow::JobRunState;

use super::*;
use crate::git_repo::SeededRepo;

pub(super) struct HostOutput {
    eligible: PathBuf,
    estimated_bytes: u64,
    retained_source: PathBuf,
    source_head: String,
    primary_head: String,
    controls: Vec<(PathBuf, &'static str)>,
    runtime: Run,
    active_run: String,
    owner: crate::child_guard::ChildGuard,
    _lease: fixture_engine::review_gate::ScratchHostTargetLease,
}

impl HostOutput {
    pub(super) fn seed(workspace: &Workspace, home: &Path) -> Self {
        configure_build_output(workspace, home);
        // Retain undeclared output of kept sources, while removed sources
        // remain eligible. Only this disposable workspace is configured.
        run_success(
            &workspace.repo,
            home,
            &[
                "config",
                "set",
                "worktree.reclaim",
                "[]",
                "--seed-from-global",
            ],
        );
        let runtime = open_runtime(workspace, home);
        let build = |checkout: &Path| build_host_output(&runtime, checkout);
        let detach = |checkout: &Path| detach(workspace, checkout);
        let (source, _) = seed_eligible_worktree(workspace, home, "host-orphan");
        let eligible = build(&source);
        detach(&source);
        assert!(!source.exists());

        // A separate attributed fixture exercises explicit public confirmation
        // before the routine gets its own untouched eligible output.
        let (confirm_source, _) = seed_eligible_worktree(workspace, home, "host-confirm");
        let confirm = build(&confirm_source);
        let confirm_run = confirm_source
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("orbit-")
            .unwrap();
        detach(&confirm_source);
        let preview = run_json(
            &workspace.repo,
            home,
            &[
                "gc",
                "worktrees",
                "--run",
                confirm_run,
                "--reclaim",
                "--json",
            ],
        );
        let measured = preview["bytes_reclaimed"].as_u64().unwrap();
        assert!(measured >= 19, "{preview}");
        assert!(confirm.join("debug/output").exists());
        let output = command(&workspace.repo, home)
            .env("ORBIT_OPERATOR", "1")
            .args([
                "gc",
                "worktrees",
                "--run",
                confirm_run,
                "--reclaim",
                "--confirm",
                "--json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let applied: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(applied["bytes_reclaimed"], measured, "{applied}");
        assert!(!confirm.exists());
        test_env::record_scenario_pass(&format!(
            "host-output-confirm source={} measured_bytes={measured}",
            confirm_source.display()
        ));

        // Both runs have real passive owners. The retained source has no task
        // lineage, so the whole-worktree collector must keep it as evidence.
        let (retained_run, retained_owner) = start_run(&runtime);
        let retained_source = attach_run(&runtime, workspace, &retained_run);
        let retained = build(&retained_source);
        finish_run(&runtime, &retained_run, retained_owner);
        fs::create_dir_all(retained_source.join(".orbit/tmp")).unwrap();
        fs::write(
            retained_source.join(".orbit/tmp/evidence.json"),
            "retained evidence",
        )
        .unwrap();
        let (active_run, owner) = start_run(&runtime);
        let active_source = attach_run(&runtime, workspace, &active_run);
        let active = build(&active_source);

        let unknown_source = workspace.repo.join(".orbit/state/worktrees/unknown-output");
        crate::git_repo::run(
            &workspace.repo,
            &[
                "worktree",
                "add",
                "--detach",
                unknown_source.to_str().unwrap(),
                "HEAD",
            ],
        );
        let unknown = build(&unknown_source);
        detach(&unknown_source);
        let leased_source = workspace
            .repo
            .join(".orbit/state/recovery-checkouts/leased-output");
        crate::git_repo::run(
            &workspace.repo,
            &[
                "worktree",
                "add",
                "--detach",
                leased_source.to_str().unwrap(),
                "HEAD",
            ],
        );
        let lease = fixture_engine::review_gate::lease_scratch_host_target(
            &orbit_common::EnvSnapshot::capture(),
            &leased_source,
            fixture_engine::review_gate::ScratchHostTarget::Recovery,
        )
        .unwrap();
        let leased = build(&leased_source);
        detach(&leased_source);
        let source_head = crate::git_repo::run(&retained_source, &["rev-parse", "HEAD"]);
        let primary_head = crate::git_repo::run(&workspace.repo, &["rev-parse", "HEAD"]);
        let mut fixture = Self {
            eligible,
            estimated_bytes: 0,
            retained_source,
            source_head,
            primary_head,
            controls: vec![
                (active, "skipped:run_not_terminal"),
                (retained, "skipped:source_retained"),
                (unknown, "skipped:unattributed_host_target"),
                (leased, "skipped:host_target_in_use"),
            ],
            runtime,
            active_run,
            owner,
            _lease: lease,
        };
        let before = run_json(
            &workspace.repo,
            home,
            &["gc", "worktrees", "--reclaim", "--json"],
        );
        fixture.estimated_bytes = fixture.reclaimed_bytes(&before);
        fixture.assert_reports(&before, "would_reclaim");
        fixture.assert_controls();
        test_env::record_scenario_pass(&format!("host-output-before {before}"));
        fixture
    }

    pub(super) fn assert_reports(&self, result: &Value, eligible_action: &str) {
        let reports = result["reports"].as_array().unwrap();
        let eligible = reports
            .iter()
            .find(|report| report["path"] == self.eligible.to_string_lossy().as_ref());
        if eligible_action == "absent" {
            assert!(eligible.is_none(), "{result}");
        } else {
            let report =
                eligible.unwrap_or_else(|| panic!("missing attributable host output: {result}"));
            assert_eq!(report["action"], eligible_action, "{report}");
            assert_eq!(report["bytes_reclaimed"], self.estimated_bytes, "{report}");
            assert!(self.estimated_bytes >= 19, "{report}");
        }
        for (path, action) in &self.controls {
            let report = reports
                .iter()
                .find(|report| report["path"] == path.to_string_lossy().as_ref())
                .unwrap_or_else(|| panic!("missing control {}: {result}", path.display()));
            assert_eq!(report["action"], *action, "{report}");
            assert_eq!(report["bytes_reclaimed"], 0, "{report}");
        }
    }

    pub(super) fn assert_controls(&self) {
        for (path, _) in &self.controls {
            assert_eq!(
                fs::read_to_string(path.join("debug/output")).unwrap(),
                "fixture host output"
            );
        }
        let active_run =
            orbit_core::app::run::show_job_run(&self.runtime, &self.active_run).unwrap();
        assert_eq!(active_run.state, JobRunState::Running);
        assert_eq!(
            fs::read_to_string(self.retained_source.join(".orbit/tmp/evidence.json")).unwrap(),
            "retained evidence"
        );
        assert!(self.retained_source.join(".git").is_file());
        assert_eq!(
            crate::git_repo::run(&self.retained_source, &["rev-parse", "HEAD"]),
            self.source_head
        );
        assert_eq!(
            crate::git_repo::run(&self.retained_source, &["rev-parse", "refs/heads/main"]),
            self.primary_head
        );
    }

    pub(super) fn reclaimed_bytes(&self, result: &Value) -> u64 {
        result["reports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|report| report["path"] == self.eligible.to_string_lossy().as_ref())
            .unwrap()["bytes_reclaimed"]
            .as_u64()
            .unwrap()
    }
}

impl Drop for HostOutput {
    fn drop(&mut self) {
        // Settle the passive active control before the routine-worker guard
        // inventories all fixture runs. ChildGuard also reaps on an unwind.
        let _ = orbit_core::test_support::EngineHost::new(&self.runtime).finalize_job_run(
            &self.active_run,
            JobRunState::Success,
            Utc::now(),
            Some(0),
        );
        drop(self.owner.stdin.take());
        let _ = self.owner.wait();
    }
}

/// A full sweep deletes an orphaned host validation target, so its summary
/// must not count that directory as kept, and `run show` must agree.
pub(super) fn full_sweeps_count_reclaimed_host_targets_apart_from_kept() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();
    SeededRepo::new(&repo)
        .readme("# worktree gc summary test\n")
        .build();
    run_success(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "gc-summary-fixture",
            "--task-prefix",
            "GS",
        ],
    );
    fixture_crew::configure_sol(&home.join(".orbit"));
    let workspace = register_workspace(&repo, &home, "gc-summary");
    configure_build_output(&workspace, &home);
    let runtime = open_runtime(&workspace, &home);
    // One checkout to remove and one orphaned target to reclaim.
    let seed = |round: &str| {
        let (source, _) = seed_eligible_worktree(&workspace, &home, &format!("orphan-{round}"));
        let target = build_host_output(&runtime, &source);
        detach(&workspace, &source);
        let (checkout, _) = seed_eligible_worktree(&workspace, &home, &format!("clean-{round}"));
        (checkout, target)
    };
    fs::create_dir_all(repo.join(".orbit/state/worktrees/unrecognized")).unwrap();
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

    let (checkout, target) = seed("direct");
    let args = ["gc", "worktrees", "--older-than-hours", "0"];
    let preview = run_json(&repo, &home, &[args.as_slice(), &["--json"]].concat());
    assert_eq!(
        summary_counts(&preview),
        [1, 1, 1, 0].map(Some),
        "{preview}"
    );
    let preview = stdout(&args);
    assert!(
        preview.contains("would_remove=1 would_reclaim=1 kept=1 failed=0"),
        "{preview}"
    );
    let confirmed = stdout(&[args.as_slice(), &["--confirm"]].concat());
    assert!(
        confirmed.contains("removed=1 reclaimed=1 kept=1 failed=0"),
        "{confirmed}"
    );
    assert!(!checkout.exists() && !target.exists());

    // The routine's job over the same workspace.
    let (checkout, target) = seed("scheduled");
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
    assert!(!checkout.exists() && !target.exists());
    let run = run_json(&repo, &home, &["run", "show", run_id, "--json"]);
    let reap = &run["pipeline_state"]["pipeline"]["reap"];
    assert_eq!(summary_counts(reap), [1, 1, 1, 0].map(Some), "{reap}");
    let shown = stdout(&["run", "show", run_id]);
    assert!(
        shown.contains("reports=3 removed=1 reclaimed=1 kept=1 failed=0"),
        "{shown}"
    );
}

fn configure_build_output(workspace: &Workspace, home: &Path) {
    run_success(
        &workspace.repo,
        home,
        &[
            "config",
            "set",
            "workflow.validation_env.build_output_env",
            "['BUILD_OUTPUT_DIR']",
            "--seed-from-global",
        ],
    );
}

fn open_runtime(workspace: &Workspace, home: &Path) -> Run {
    orbit_cmd::test_support::open_resolved_roots(OrbitRuntimeRoots {
        global_root: home.join(".orbit"),
        shared_root: workspace.orbit_dir.clone(),
        local_root: workspace.orbit_dir.clone(),
    })
    .and_then(orbit_core::composition::Opening::into_run)
    .unwrap()
}

/// Run a validation command in `checkout` that writes host build output, and
/// return the target directory it used.
fn build_host_output(runtime: &Run, checkout: &Path) -> PathBuf {
    let result = fixture_engine::review_gate::run_required_validation(
        &orbit_core::test_support::EngineHost::new(runtime),
        checkout,
        "mkdir -p \"$BUILD_OUTPUT_DIR/debug\" && printf 'fixture host output' > \"$BUILD_OUTPUT_DIR/debug/output\"",
    )
    .unwrap();
    assert!(result.passed, "{}", result.output);
    PathBuf::from(
        result.environment["build_output"]["directory"]
            .as_str()
            .unwrap(),
    )
}

fn detach(workspace: &Workspace, checkout: &Path) {
    crate::git_repo::run(
        &workspace.repo,
        &["worktree", "remove", "--force", checkout.to_str().unwrap()],
    );
}

fn attach_run(runtime: &Run, workspace: &Workspace, run_id: &str) -> PathBuf {
    let run = orbit_core::app::run::show_job_run(runtime, run_id).unwrap();
    let source = fixture_engine::run_worktree_paths(
        &orbit_common::EnvSnapshot::capture(),
        &workspace.repo,
        &run,
    )
    .unwrap()
    .remove(0);
    crate::git_repo::run(
        &workspace.repo,
        &[
            "worktree",
            "add",
            "--detach",
            source.to_str().unwrap(),
            "HEAD",
        ],
    );
    source
}

fn start_run(runtime: &Run) -> (String, crate::child_guard::ChildGuard) {
    let run = orbit_core::test_support::EngineHost::new(runtime)
        .insert_job_run("gc_fixture_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    let mut child = std::process::Command::new("/bin/sh");
    test_env::clear_inherited_authority(|name| {
        child.env_remove(name);
    });
    let owner = crate::child_guard::ChildGuard::new(
        child
            .args(["-c", "read -r release; exit 0"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(
        orbit_core::test_support::EngineHost::new(runtime)
            .mark_job_run_running(&run.run_id, Utc::now(), owner.id())
            .unwrap()
            .owns_execution()
    );
    (run.run_id, owner)
}

fn finish_run(runtime: &Run, run_id: &str, mut owner: crate::child_guard::ChildGuard) {
    assert!(
        orbit_core::test_support::EngineHost::new(runtime)
            .finalize_job_run(run_id, JobRunState::Success, Utc::now(), Some(0))
            .unwrap()
    );
    drop(owner.stdin.take());
    assert!(owner.wait().unwrap().success());
}
