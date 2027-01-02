//! A transport outage before `worktree_setup` holds the run while all tasks
//! remain in backlog. For an already-in-progress task, the run fails through
//! ordinary failure handling instead of leaving it in an unresumable hold.
#![cfg(unix)]

use chrono::Utc;
use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_tools::ToolContext;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::JobRunState;
use orbit_types::workflow::{DeliveryRefusal, PipelineState};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::dispatch_admission::{PressureProbe, isolated};

const JOB: &str = "origin_fetch_fixture";

const ORIGIN_UNAVAILABLE_CODE: &str = "delivery_origin_unavailable";

/// Best-effort release when a failed assertion unwinds before the explicit
/// release. A non-blocking open does nothing once no upload-pack is reading.
struct ReleaseOnUnwind(PathBuf);

impl Drop for ReleaseOnUnwind {
    fn drop(&mut self) {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.0);
    }
}

#[test]
fn worktree_setup_origin_outage_holds_backlog_and_fails_in_progress() {
    if !isolated(
        "origin_fetch_hold::worktree_setup_origin_outage_holds_backlog_and_fails_in_progress",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    prepare_repository(&repo, root.path());

    let mode = root.path().join("upload-pack-mode");
    std::fs::write(&mode, "offline").unwrap();
    let upload_pack = root.path().join("upload-pack");
    let origin = root.path().join("origin.git");
    write_upload_pack(&upload_pack, &mode, &origin);
    git(
        &repo,
        &[
            "config",
            "remote.origin.uploadpack",
            upload_pack.to_str().unwrap(),
        ],
    );

    let jobs = global.join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    write_setup_job(&jobs.join(format!("{JOB}.yaml")));
    let runtime = Arc::new(orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap(),
        PressureProbe::calm(),
    ));

    let admitted: Vec<_> = (0..3)
        .map(|index| {
            let task = add_backlog_task(&runtime, index);
            let run = submit_setup_run(&runtime, &task, &format!("outage-{index}"), "agent-main");
            (task, run)
        })
        .collect();

    thread::scope(|scope| {
        let workers: Vec<_> = admitted
            .iter()
            .map(|(_, run_id)| {
                let runtime = Arc::clone(&runtime);
                let run_id = run_id.clone();
                scope.spawn(move || {
                    let _ = orbit_core::app::run::execute_pipeline_run_worker(&runtime, &run_id);
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
    });

    for (task_id, run_id) in &admitted {
        assert_origin_hold(&runtime, task_id, run_id);
    }

    let held_history = orbit_core::app::run::list_job_runs(
        &runtime,
        JobRunListParams {
            state: Some(JobRunState::Held),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        admitted
            .iter()
            .all(|(_, run_id)| held_history.iter().any(|row| row.run_id == *run_id))
    );

    let child = json!({"status": "held", "run_id": admitted[0].1});
    let parent = orbit_core::test_support::EngineHost::new(&runtime)
        .run_deterministic(
            "pipeline_success_guard",
            &json!({}),
            &json!({"result": child}),
            ToolContext::default(),
        )
        .expect("a held child passes its parent's success guard");
    assert_eq!(parent["succeeded"], true, "{parent}");

    std::fs::write(&mode, "available").unwrap();
    let retry = submit_setup_run(&runtime, &admitted[0].0, "recovered", "agent-main");
    let _ = orbit_core::app::run::execute_pipeline_run_worker(&runtime, &retry);
    assert_eq!(
        orbit_core::app::run::show_job_run(&runtime, &retry)
            .unwrap()
            .state,
        JobRunState::Success
    );
    assert_eq!(
        task::get_task(runtime.stored(), &admitted[0].0)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );

    std::fs::write(&mode, "offline").unwrap();
    let in_progress_run =
        submit_setup_run(&runtime, &admitted[0].0, "in-progress-outage", "agent-main");
    let _ = orbit_core::app::run::execute_pipeline_run_worker(&runtime, &in_progress_run);
    let in_progress_outage =
        orbit_core::app::run::show_job_run(&runtime, &in_progress_run).unwrap();
    assert_eq!(
        in_progress_outage.state,
        JobRunState::Failed,
        "{:?}",
        in_progress_outage.steps
    );
    assert_ne!(
        in_progress_outage.steps[0].error_code.as_deref(),
        Some(ORIGIN_UNAVAILABLE_CODE)
    );
    assert_eq!(
        task::get_task(runtime.stored(), &admitted[0].0)
            .unwrap()
            .status,
        TaskStatus::Blocked
    );

    std::fs::write(&mode, "auth").unwrap();
    let auth_task = add_backlog_task(&runtime, 3);
    let auth_run = submit_setup_run(&runtime, &auth_task, "auth-refused", "agent-main");
    let _ = orbit_core::app::run::execute_pipeline_run_worker(&runtime, &auth_run);
    let auth = orbit_core::app::run::show_job_run(&runtime, &auth_run).unwrap();
    assert_eq!(auth.state, JobRunState::Failed, "{:?}", auth.steps);
    assert_ne!(
        auth.steps[0].error_code.as_deref(),
        Some(ORIGIN_UNAVAILABLE_CODE)
    );
    assert_eq!(
        task::get_task(runtime.stored(), &auth_task).unwrap().status,
        TaskStatus::Backlog
    );

    std::fs::write(&mode, "available").unwrap();
    git(&origin, &["update-ref", "-d", "refs/heads/agent-main"]);
    let missing_task = add_backlog_task(&runtime, 4);
    let missing_run = submit_setup_run(&runtime, &missing_task, "missing-base", "agent-main");
    let _ = orbit_core::app::run::execute_pipeline_run_worker(&runtime, &missing_run);
    let missing = orbit_core::app::run::show_job_run(&runtime, &missing_run).unwrap();
    assert_eq!(missing.state, JobRunState::Failed, "{:?}", missing.steps);
    assert_ne!(
        missing.steps[0].error_code.as_deref(),
        Some(ORIGIN_UNAVAILABLE_CODE)
    );
    assert_eq!(
        task::get_task(runtime.stored(), &missing_task)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );

    // The lock-wait row stays on this path. Short test-support limits replace
    // the production lock wait. The holder's first upload-pack blocks, with
    // the fetch lock held, until the test releases it; the waiter starts only
    // once the lock is contended, so its lock wait always expires first. Its
    // origin probe reaches a later upload-pack, which fails at once and
    // confirms the outage. Only then is the holder released to fail its own
    // fetch the same way.
    std::fs::write(&mode, "hang").unwrap();
    let hang: Vec<_> = [5_usize, 6]
        .into_iter()
        .map(|index| {
            let task = add_backlog_task(&runtime, index);
            let run = submit_setup_run(&runtime, &task, &format!("hang-{index}"), "agent-main");
            (task, run)
        })
        .collect();
    let (holder_task, holder_run) = hang[0].clone();
    let (waiter_task, waiter_run) = hang[1].clone();
    thread::scope(|scope| {
        let release = upload_pack_release(&mode);
        let _unwind = ReleaseOnUnwind(release.clone());
        let holder_runtime = Arc::clone(&runtime);
        let holder_id = holder_run.clone();
        let holder = scope.spawn(move || run_with_short_fetch_limits(&holder_runtime, &holder_id));
        let give_up = Instant::now() + Duration::from_secs(30);
        while !fetch_lock_is_contended(&repo) {
            assert!(
                Instant::now() < give_up,
                "the fetch lock was never contended"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let waiter_runtime = Arc::clone(&runtime);
        let waiter_id = waiter_run.clone();
        let waiter = scope.spawn(move || run_with_short_fetch_limits(&waiter_runtime, &waiter_id));
        waiter.join().unwrap();
        assert!(
            fetch_lock_is_contended(&repo),
            "the holder kept the fetch lock while the waiter ran"
        );
        release_upload_pack(&release);
        holder.join().unwrap();
    });
    let waiter = assert_origin_hold(&runtime, &waiter_task, &waiter_run);
    assert!(
        waiter.steps[0]
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("acquiring git fetch lock")),
        "the lock waiter times out and the origin probe confirms the outage: {:?}",
        waiter.steps[0]
    );
    let holder = assert_origin_hold(&runtime, &holder_task, &holder_run);
    assert!(
        !holder.steps[0]
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("acquiring git fetch lock")),
        "the holder failed its own fetch: {:?}",
        holder.steps[0]
    );

    assert_eq!(
        DeliveryRefusal::from_error_code(ORIGIN_UNAVAILABLE_CODE),
        Some(DeliveryRefusal::OriginUnavailable)
    );
    assert_eq!(
        DeliveryRefusal::OriginUnavailable.error_code(),
        ORIGIN_UNAVAILABLE_CODE
    );
}

pub(super) fn prepare_repository(repo: &Path, root: &Path) {
    git(repo, &["init", "-q"]);
    git(repo, &["checkout", "-q", "-b", "agent-main"]);
    git(repo, &["config", "user.name", "Orbit Test"]);
    git(
        repo,
        &["config", "user.email", "orbit-test@example.invalid"],
    );
    std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(repo, &["add", ".gitignore", "base.txt"]);
    git(repo, &["commit", "-q", "-m", "base"]);
    let origin = root.join("origin.git");
    git(root, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(repo, &["push", "-q", "-u", "origin", "agent-main"]);
}

/// In `hang` mode the first invocation claims the hang and blocks reading
/// the release FIFO until the test opens and closes its write end; every
/// invocation then fails the transport.
pub(super) fn write_upload_pack(script: &Path, mode: &Path, origin: &Path) {
    std::fs::write(
        script,
        format!(
            "#!/bin/sh\ncase \"$(cat '{mode}')\" in\nhang) if mkdir '{claim}' 2>/dev/null; then read -r _ < '{release}' || true; fi; echo 'fatal: unable to access origin: Could not resolve host' >&2; exit 1 ;;\noffline) echo 'fatal: unable to access origin: Could not resolve host' >&2; exit 1 ;;\nauth) echo 'Permission denied (publickey). Connection closed' >&2; exit 1 ;;\n*) exec git-upload-pack '{origin}' ;;\nesac\n",
            mode = mode.display(),
            claim = mode.with_file_name("upload-pack-hang-claimed").display(),
            release = upload_pack_release(mode).display(),
            origin = origin.display()
        ),
    )
    .unwrap();
    let fifo = std::process::Command::new("mkfifo")
        .arg(upload_pack_release(mode))
        .status()
        .unwrap();
    assert!(fifo.success(), "mkfifo failed: {fifo}");
    let mut permissions = std::fs::metadata(script).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(script, permissions).unwrap();
}

/// The FIFO the upload-pack that `hang` mode claimed blocks on.
fn upload_pack_release(mode: &Path) -> PathBuf {
    mode.with_file_name("upload-pack-release")
}

/// Release the blocked upload-pack: opening the FIFO's write end waits for
/// its reader, and closing it ends that read.
fn release_upload_pack(fifo: &Path) {
    drop(std::fs::OpenOptions::new().write(true).open(fifo).unwrap());
}

fn write_setup_job(path: &Path) {
    std::fs::write(
        path,
        json!({
            "schemaVersion": 2,
            "kind": "Job",
            "metadata": {"name": JOB},
            "spec": {
                "state": "enabled",
                "max_active_runs": 0,
                "steps": [{
                    "id": "worktree",
                    "spec": {
                        "type": "deterministic",
                        "action": "worktree_setup",
                        "config": {}
                    },
                    "default_input": {
                        "task_ids": "{{ input.task_ids }}",
                        "run_id": "{{ input.run_id }}",
                        "base": "{{ input.base }}",
                        "base_sync": "{{ input.base_sync }}"
                    }
                }]
            }
        })
        .to_string(),
    )
    .unwrap();
}

fn add_backlog_task(runtime: &Run, index: usize) -> String {
    orbit_core::app::task::add_task(
        runtime,
        TaskAddParams {
            title: format!("Origin outage fixture {index}"),
            description: "A task admitted through worktree setup.".into(),
            plan: "1. Set up the task worktree.".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

fn submit_setup_run(runtime: &Run, task_id: &str, run_id: &str, base: &str) -> String {
    let input = json!({
        "task_ids": [task_id],
        "run_id": run_id,
        "base": base,
        "base_sync": "remote"
    });
    let run = orbit_core::test_support::EngineHost::new(runtime)
        .insert_job_run(JOB, 1, Utc::now(), Some(input.clone()), None)
        .unwrap();
    orbit_core::app::run::write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, input),
    )
    .unwrap();
    run.run_id
}

fn assert_origin_hold(runtime: &Run, task_id: &str, run_id: &str) -> orbit_types::workflow::JobRun {
    let run = orbit_core::app::run::show_job_run(runtime, run_id).unwrap();
    assert_eq!(run.state, JobRunState::Held, "{run_id}: {:?}", run.steps);
    assert_eq!(
        run.steps[0].error_code.as_deref(),
        Some(ORIGIN_UNAVAILABLE_CODE),
        "{run_id}: {:?}",
        run.steps[0]
    );
    assert_eq!(
        task::get_task(runtime.stored(), task_id).unwrap().status,
        TaskStatus::Backlog
    );
    run
}

/// A short lock wait, so the waiter gives up promptly while the holder is
/// blocked. The hold limit is only a ceiling for a broken run: the blocked
/// upload-pack, not a clock, decides which run waits. Production defaults
/// stay in place wherever this is not installed.
fn run_with_short_fetch_limits(runtime: &Run, run_id: &str) {
    const HOLD_LIMIT: Duration = Duration::from_secs(20);
    const LOCK_WAIT: Duration = Duration::from_millis(200);
    orbit_engine::test_support::with_worktree_setup_fetch_limits(HOLD_LIMIT, LOCK_WAIT, || {
        let _ = orbit_core::app::run::execute_pipeline_run_worker(runtime, run_id);
    });
}

fn fetch_lock_is_contended(repo: &Path) -> bool {
    let common =
        orbit_common::fs::git::git_common_dir(&orbit_common::Env::capture(), repo).unwrap();
    let lock_path = orbit_common::fs::git::git_fetch_lock_target(&common)
        .with_file_name(".orbit-git-fetch.lock");
    orbit_common::fs::io::try_acquire_exclusive_file_lock(&lock_path, "fixture contention probe")
        .unwrap()
        .is_none()
}

/// Setup Git through the bounded support helper, which also drops inherited
/// `GIT_CONFIG` and `GIT_CONFIG_*` overrides, so a fixture write such as
/// `git config` lands in the disposable repository, never in a caller's file.
pub(super) fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = crate::git_test_support::run(directory, arguments).unwrap();
    assert!(
        output.success,
        "git {arguments:?} failed: {}",
        output.stderr
    );
    output.stdout.trim().to_string()
}
