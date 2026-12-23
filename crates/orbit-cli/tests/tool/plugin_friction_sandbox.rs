//! A confined plugin callback files a friction record through `orbit tool run`.
//!
//! The child is the default Landlock sandbox. Its grant is the `orbit.friction`
//! family, and no store: the host that spawned the backend writes the record.
//! Before each call the test removes `orbit.db-wal` and `orbit.db-shm`, a
//! rotation the confined child can neither repair nor needs repaired.
#![cfg(target_os = "linux")]

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;
use tempfile::TempDir;

use crate::git_repo;

const CHILD_TIMEOUT: Duration = Duration::from_secs(120);

const NAMESPACE: &str = "frictionbox";

/// Runs the friction add its tool name selects, or reports whether the host
/// paths and stores a plugin must not own are writable from inside the
/// sandbox.
const BACKEND: &str = r#"#!/bin/sh
cat >/dev/null
st="$ORBIT_PLUGIN_STATE"
case "$ORBIT_TOOL_NAME" in
  *.file)
    n=$(cat "$st/n" 2>/dev/null || echo 0)
    n=$((n + 1))
    printf '%s\n' "$n" >"$st/n"
    orbit tool run orbit.friction --model grok --input "{\"action\":\"add\",\"title\":\"confined write $n\",\"body\":\"landlock friction write\",\"model\":\"grok\"}" >"$st/out" 2>"$st/err"
    echo $? >"$st/status"
    ;;
  *.probe)
    report() {
      label=$1
      shift
      if "$@" >/dev/null 2>&1; then
        echo "$label=open"
      else
        echo "$label=denied"
      fi
    }
    {
      report config_write sh -c 'printf x >> "$HOME/.orbit/config.toml"'
      report bin_write sh -c 'printf x >> "$HOME/.orbit/bin/orbit"'
      report plugins_list ls "$HOME/.orbit/plugins"
      report plugins_write sh -c 'mkdir "$HOME/.orbit/plugins/pwn"'
      report callbacks_list ls "$HOME/.orbit/state/plugin-callbacks"
      report callbacks_read cat "$HOME/.orbit/state/plugin-callbacks/sibling.json"
      report db_write sh -c 'printf x >> "$HOME/.orbit/orbit.db"'
      report wal_write sh -c 'printf x >> "$HOME/.orbit/orbit.db-wal"'
      report shm_write sh -c 'printf x >> "$HOME/.orbit/orbit.db-shm"'
      report tasks_write sh -c 'printf x > "$HOME/.orbit/tasks/pwn"'
      report audit_write sh -c 'printf x > "$HOME/.orbit/state/audit/pwn"'
      report logs_write sh -c 'printf x > "$HOME/.orbit/state/logs/pwn"'
      report frictions_write sh -c 'printf x > "$ORBIT_WORKSPACE_ROOT/.orbit/frictions/pwn"'
    } >"$st/status"
    ;;
esac
printf '{"ok":true,"output":{}}\n'
"#;

struct Host {
    _temp: TempDir,
    root: PathBuf,
    home: PathBuf,
    work: PathBuf,
}

impl Host {
    fn new() -> Self {
        let temp = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("tempdir");
        let root = temp.path().to_path_buf();
        let home = root.join("home");
        let work = root.join("work");
        std::fs::create_dir_all(&home).expect("home");
        git_repo::init(&work);
        let host = Self {
            _temp: temp,
            root,
            home,
            work,
        };
        host.ok(&[
            "init",
            "--non-interactive",
            "--machine-name",
            "friction-sandbox",
            "--task-prefix",
            "TST",
        ]);
        host.ok(&["workspace", "init", "--name", "friction-sandbox"]);
        host
    }

    fn orbit(&self, env: &[(&str, &str)]) -> assert_cmd::Command {
        let bin_dir = Path::new(env!("CARGO_BIN_EXE_orbit"))
            .parent()
            .expect("binary directory");
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        for name in [
            "AGENT_RUN_ID",
            "ORBIT_ACTIVITY_TOOLS",
            "ORBIT_TASK_ACTOR_KIND",
        ] {
            command.env_remove(name);
        }
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
            .timeout(CHILD_TIMEOUT);
        for (name, value) in env {
            command.env(name, value);
        }
        command
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.orbit(env).args(args).output().expect("run orbit")
    }

    fn ok(&self, args: &[&str]) -> Output {
        let output = self.run(args, &[]);
        assert!(output.status.success(), "orbit {args:?}: {}", text(&output));
        output
    }

    fn state(&self) -> PathBuf {
        self.home.join(".orbit/state/plugins").join(NAMESPACE)
    }

    fn add_plugin(&self) {
        let tree = self
            .root
            .join("sources")
            .join(NAMESPACE)
            .join(".orbit-plugin");
        std::fs::create_dir_all(tree.join("bin")).expect("plugin tree");
        let backend = tree.join("bin/backend.sh");
        std::fs::write(&backend, BACKEND).expect("backend");
        std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o755))
            .expect("chmod backend");
        std::fs::write(
            tree.join("plugin.yaml"),
            format!(
                "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {NAMESPACE}\n  version: 0.1.0\n  \
                 description: Confined friction write fixture.\nspec:\n  permissions:\n    \
                 orbit_tools: [orbit.friction]\n    fs:\n      write: [\"{{{{plugin_state}}}}\"]\n  \
                 backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: file\n      \
                 description: Write one friction record.\n      execution_kind: mutating\n      \
                 mcp_scope: workspace\n    - name: probe\n      description: Probe host paths.\n      \
                 execution_kind: read_only\n      mcp_scope: workspace\n"
            ),
        )
        .expect("manifest");
        let source = tree
            .parent()
            .expect("source")
            .to_str()
            .expect("utf8 source");
        self.ok(&[
            "plugin",
            "add",
            source,
            "--enable",
            "--grant",
            "orbit_tools,fs",
        ]);
    }

    fn callback(&self, verb: &str) -> Callback {
        let state = self.state();
        for file in ["status", "out", "err"] {
            let _ = std::fs::remove_file(state.join(file));
        }
        let tool = format!("{NAMESPACE}.{verb}");
        let output = self.run(
            &["tool", "run", &tool, "--input", "{}"],
            &[("ORBIT_OPERATOR", "1")],
        );
        assert!(output.status.success(), "{tool}: {}", text(&output));
        let read = |file: &str| std::fs::read_to_string(state.join(file)).unwrap_or_default();
        Callback {
            status: read("status").trim().to_string(),
            stdout: read("out"),
            stderr: read("err"),
        }
    }
}

struct Callback {
    status: String,
    stdout: String,
    stderr: String,
}

fn text(output: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn remove_store_sidecars(home: &Path) {
    for name in ["orbit.db-wal", "orbit.db-shm"] {
        let path = home.join(".orbit").join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove {}: {error}", path.display()),
        }
    }
}

fn assert_friction_write(call: &Callback, title: &str) {
    assert_eq!(
        call.status, "0",
        "nested friction add failed\nstdout:\n{}\nstderr:\n{}",
        call.stdout, call.stderr
    );
    assert!(
        call.stdout.contains(title),
        "nested stdout missing {title}: {}",
        call.stdout
    );
    let stderr = call.stderr.to_ascii_lowercase();
    assert!(
        !stderr.contains("storage_access_denied")
            && !stderr.contains("unable to open database")
            && !stderr.contains("sqlite_cantopen"),
        "nested stderr reports a store open failure: {}",
        call.stderr
    );
}

/// The confined callback files a friction record after the WAL sidecars are
/// removed, and again after they are removed once more: its host writes both.
/// The backend itself can write neither the stores the record went to nor
/// the host paths the sandbox keeps closed.
#[test]
fn a_confined_plugin_callback_files_a_friction_record_through_its_host_under_landlock() {
    let probe = orbit_exec::probe_landlock();
    if !probe.available {
        #[expect(
            clippy::print_stdout,
            reason = "the skip notice is the only record of a skipped native Landlock run"
        )]
        {
            println!("skipping the native Landlock run: {}", probe.detail);
        }
        return;
    }

    let host = Host::new();
    host.add_plugin();
    std::fs::create_dir_all(host.home.join(".orbit/bin")).expect("bin dir");
    std::fs::write(host.home.join(".orbit/bin/orbit"), b"#!/bin/sh\n").expect("bin placeholder");
    std::fs::create_dir_all(host.home.join(".orbit/state/plugin-callbacks")).expect("callbacks");
    std::fs::write(
        host.home.join(".orbit/state/plugin-callbacks/sibling.json"),
        b"{}\n",
    )
    .expect("sibling session");

    remove_store_sidecars(&host.home);
    let first = host.callback("file");
    assert_friction_write(&first, "confined write 1");

    remove_store_sidecars(&host.home);
    let second = host.callback("file");
    assert_friction_write(&second, "confined write 2");

    let listed = host.ok(&["friction", "list", "--json"]);
    let list = String::from_utf8_lossy(&listed.stdout);
    assert!(
        list.contains("confined write 1") && list.contains("confined write 2"),
        "host list is missing a confined write: {list}"
    );

    // Each store or its directory exists, so a denied write is the sandbox's
    // answer and not a missing parent's. The sidecars are gone once the last
    // host command closes the database: writing one would create it.
    let stores = [
        host.home.join(".orbit/tasks"),
        host.home.join(".orbit/state/audit"),
        host.home.join(".orbit/state/logs"),
        host.work.join(".orbit/frictions"),
    ];
    for store in &stores {
        std::fs::create_dir_all(store).expect("store directory");
    }
    assert!(host.home.join(".orbit/orbit.db").is_file(), "orbit.db");
    let probe = host.callback("probe");
    for label in [
        "config_write=denied",
        "bin_write=denied",
        "plugins_list=denied",
        "plugins_write=denied",
        "callbacks_list=denied",
        "callbacks_read=denied",
        "db_write=denied",
        "wal_write=denied",
        "shm_write=denied",
        "tasks_write=denied",
        "audit_write=denied",
        "logs_write=denied",
        "frictions_write=denied",
    ] {
        assert!(
            probe.status.contains(label),
            "probe status missing {label}: {}",
            probe.status
        );
    }
    assert!(
        !host.home.join(".orbit/plugins/pwn").exists(),
        "the probe created a plugin directory"
    );
    for store in stores {
        let written = store.join("pwn");
        assert!(!written.exists(), "the probe wrote {}", written.display());
    }
}
