//! Admission must reconcile a replacement publication using the startup Git transport.
#![cfg(unix)]

use orbit_core::app::task;
use orbit_core::runtime::task_pr_forge::{ForgePullRequest, TaskPrForge};
use orbit_engine::{Dispatch, RunLifecycle};
use orbit_types::task::ContextWideningStep;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use super::{Fixture, git};

struct OpenPublication;

impl TaskPrForge for OpenPublication {
    fn open_pull_requests(
        &self,
        _: &Path,
    ) -> Result<Vec<ForgePullRequest>, orbit_common::OrbitError> {
        Ok(Vec::new()) // The recorded publication is read separately.
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, orbit_common::OrbitError> {
        unreachable!()
    }

    fn close_pull_request(
        &self,
        _: &Path,
        _: u64,
        _: &str,
    ) -> Result<(), orbit_common::OrbitError> {
        unreachable!()
    }
}

#[test]
fn recovery_ls_remote_probe_runs_with_the_repository_git_environment() {
    if !crate::dispatch_admission::isolated(
        "task_delivery::source_repair::admission_recovery_context::recovery_ls_remote_probe_runs_with_the_repository_git_environment",
    ) {
        return;
    }

    let mut f = Fixture::drained();
    f.runtime =
        orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(OpenPublication));
    // Publish a replacement that retains one recovery-added path but drops another.
    std::fs::write(f.repo.join("candidate.txt"), "replacement\n").unwrap();
    std::fs::write(f.repo.join("stale.txt"), "base file\n").unwrap();
    git(&f.repo, &["add", "candidate.txt"]);
    git(&f.repo, &["commit", "-qm", "replacement"]);
    git(&f.repo, &["push", "-q", "origin", &f.branch]);
    let head = git(&f.repo, &["rev-parse", "HEAD"]);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(head);
    std::fs::write(&f.answer, serde_json::to_vec(&answer).unwrap()).unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .widen_task_context_files(
            &f.task,
            &f.source.run_id,
            ContextWideningStep::Recovery,
            "step_failure_recovery",
            &["candidate.txt".into(), "stale.txt".into()],
        )
        .unwrap();

    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .unwrap();
    let script = f._root.path().join("bin/git");
    let seen = f._root.path().join("probe-seen");
    std::fs::write(&script, format!(
        "#!/bin/sh\nif [ \"$1\" = ls-remote ] && [ \"$2\" = --exit-code ] && [ \"$3\" = origin ]; then\n  printf '%s\\n' \"$GIT_SSH_COMMAND\" > '{}'\n  [ \"$GIT_SSH_COMMAND\" = fixture-transport ] || exit 1\nfi\nexec '{}' \"$@\"\n",
        seen.display(), real_git.display()
    )).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = orbit_common::EnvSnapshot::from_vars(
        f.runtime
            .base()
            .env()
            .vars()
            .filter(|(name, _)| *name != "GIT_SSH_COMMAND")
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .chain([(
                std::ffi::OsString::from("GIT_SSH_COMMAND"),
                std::ffi::OsString::from("fixture-transport"),
            )]),
    );
    f.runtime = f.runtime.map_host(|host| host.with_test_env(env));
    assert!(
        f.runtime
            .base()
            .environment()
            .execution()
            .delivery_environment()
            .var("GIT_SSH_COMMAND")
            .is_none()
    );

    orbit_core::test_support::EngineHost::new(&f.runtime)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            orbit_tools::ToolContext::default(),
        )
        .unwrap();
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        task.context_files,
        ["file:source.txt", "file:candidate.txt"]
    );
    assert_eq!(
        std::fs::read_to_string(seen).unwrap().trim(),
        "fixture-transport"
    );
}
