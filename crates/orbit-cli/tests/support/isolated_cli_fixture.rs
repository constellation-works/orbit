//! Disposable CLI home, registry, workspace, and bounded argv evidence shared by family tests.
//!
//! The default crew is pinned to the usable fixture crew (`fixture_crew::configure_sol`), so the
//! fixture does not depend on which agent CLIs the host has.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use tempfile::{TempDir, tempdir};

pub(crate) struct Fixture {
    pub(crate) _temp: TempDir,
    pub(crate) home: PathBuf,
    pub(crate) repo: PathBuf,
    pub(crate) root: PathBuf,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self::new_with_workspace_args(&[], true)
    }

    pub(crate) fn new_with_workspace_args(workspace_args: &[&str], seed_task: bool) -> Self {
        let temp = tempdir().unwrap();
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        let root = temp.path().join("state");
        let fixture = Self {
            _temp: temp,
            home,
            repo,
            root,
        };
        fs::create_dir_all(&fixture.home).unwrap();
        fs::create_dir_all(&fixture.repo).unwrap();
        let output = crate::git_repo::command()
            .args(["init", "--quiet"])
            .current_dir(&fixture.repo)
            .output()
            .unwrap();
        assert!(output.status.success());
        fixture
            .command(&[
                "init",
                "--non-interactive",
                "--machine-name",
                "audit-qa",
                "--task-prefix",
                "AQ",
            ])
            .assert()
            .success();
        fixture
            .command(&{
                let mut args = vec!["workspace", "init", "--name", "audit-qa"];
                args.extend_from_slice(workspace_args);
                args
            })
            .assert()
            .success();
        // `orbit init` derives `workflow.default_crew` from the agent CLIs on this
        // host, and CI leaves some of those crews disabled. Pin a usable crew so a
        // worker-launching test behaves the same everywhere; a test that checks
        // host-derived crew selection builds its own home instead of this fixture.
        crate::fixture_crew::configure_sol(&fixture.root);
        if seed_task {
            fixture.json(&[
                "task",
                "add",
                "--title",
                "Audit fixture",
                "--complexity",
                "low",
                "--acceptance-criteria",
                "Persist audit evidence",
                "--json",
            ]);
        }
        fixture
    }

    pub(crate) fn command(&self, args: &[&str]) -> assert_cmd::Command {
        self.command_at_root(&self.root, args)
    }

    pub(crate) fn command_at_root(
        &self,
        root: &std::path::Path,
        args: &[&str],
    ) -> assert_cmd::Command {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join("xdg"));
        if !root.as_os_str().is_empty() {
            command.arg("--root").arg(root);
        }
        command.args(args);
        command
    }

    pub(crate) fn json(&self, args: &[&str]) -> Value {
        json_output(self.command(args), args)
    }

    /// [`Self::json`] as an explicit operator: a test is no terminal, so a
    /// person's command says who it is.
    #[allow(
        dead_code,
        reason = "used by the task test binary, but not the tool or workspace test binaries"
    )]
    pub(crate) fn json_as_operator(&self, args: &[&str]) -> Value {
        let mut command = self.command(args);
        command.env("ORBIT_OPERATOR", "1");
        json_output(command, args)
    }
}

/// Run `command` and read its output as JSON; it must succeed.
fn json_output(mut command: assert_cmd::Command, args: &[&str]) -> Value {
    let output = command.assert().success().get_output().stdout.clone();
    if std::env::var_os("ORBIT_QA_TRACE_CLI").is_some() {
        writeln!(
            std::io::stderr(),
            "QA_CLI {}",
            serde_json::json!({
                "test": std::thread::current().name(), "argv": args, "exit_code": 0,
            })
        )
        .expect("write optional CLI evidence");
    }
    serde_json::from_slice(&output).unwrap_or_else(|error| {
        panic!(
            "JSON for {args:?}: {error}; {}",
            String::from_utf8_lossy(&output)
        )
    })
}
