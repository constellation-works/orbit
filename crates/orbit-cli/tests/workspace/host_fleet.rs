//! Shared fleet harness for the host tests: real Orbit installations, each
//! its own `$HOME`, reached through a fake `ssh` on PATH.
//!
//! The fake `ssh` runs the exact remote argv the federated client composes
//! (`orbit mcp serve --remote-caller-machine-id …`) under the routed install's
//! home with the built binary. A target missing from the routing map fails the
//! way an unresolvable host does; a routing mode can strip or alter the
//! remote's discovery envelope to stand in for an older or skewed build. Every
//! target reached is appended to `routes.calls`, and every remote command, with
//! its target, to `routes.argv`.

use orbit_common::test_env;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::{Builder, TempDir};

use crate::git_repo;

/// One isolated installation: its own `$HOME`, identity and checkouts.
pub(crate) struct Install {
    pub(crate) home: PathBuf,
    pub(crate) machine_id: String,
}

impl Install {
    /// The checkout its workspace was initialized in.
    pub(crate) fn repo(&self) -> PathBuf {
        self.home.join("repo")
    }
}

pub(crate) struct Fleet {
    pub(crate) temp: TempDir,
    pub(crate) bin: PathBuf,
    _bin_temp: TempDir,
    pub(crate) routes: PathBuf,
    pub(crate) local: Install,
    pub(crate) local_repo: PathBuf,
}

impl Fleet {
    pub(crate) fn new() -> Self {
        Self::with_temp(short_fleet_dir())
    }

    fn with_temp(temp: TempDir) -> Self {
        let bin_temp = executable_stub_dir();
        let bin = bin_temp.path().to_path_buf();
        let routes = temp.path().join("ssh-routes.json");
        fs::write(&routes, "{}").expect("write empty routes");
        install_fake_ssh(&bin, &routes);
        let local_home = temp.path().join("local-home");
        let local_repo = temp.path().join("local-repo");
        let mut fleet = Self {
            temp,
            bin,
            _bin_temp: bin_temp,
            routes,
            local: Install {
                home: local_home.clone(),
                machine_id: String::new(),
            },
            local_repo,
        };
        fleet.local = fleet.prepare_install("local-home", "local-box", "LB");
        git_repo::init(&fleet.local_repo);
        fleet.orbit_ok(
            &fleet.local_repo,
            &["workspace", "init", "--name", "local-ws"],
        );
        fleet
    }

    pub(crate) fn has_forward_socket(&self) -> bool {
        let path = self
            .temp
            .path()
            .join("x".repeat("local-home/.orbit/run/fw-00000000/s".len()));
        // SAFETY: zero is a valid empty Unix address buffer.
        let capacity = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
            .sun_path
            .len();
        let resolved = self
            .temp
            .path()
            .canonicalize()
            .unwrap_or_else(|_| self.temp.path().to_path_buf());
        let available = resolved
            .join(path.file_name().unwrap_or_default())
            .as_os_str()
            .len()
            < capacity
            && std::os::unix::net::UnixListener::bind(&path).is_ok();
        if available {
            let _ = fs::remove_file(path);
        }
        if !available {
            assert!(
                std::env::var_os("CI").is_none(),
                "missing capability: fleet forward socket"
            );
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"skipped: missing capability: fleet forward socket\n",
            );
        }
        available
    }

    /// Initialize another installation with a workspace of its own.
    pub(crate) fn install(&self, dir: &str, machine_name: &str, prefix: &str) -> Install {
        let install = self.prepare_install(dir, machine_name, prefix);
        let repo = install.repo();
        git_repo::init(&repo);
        let args = ["workspace", "init", "--name", &format!("{dir}-ws")];
        let output = self
            .orbit_in(&install.home, &repo, &args)
            .output()
            .expect("spawn orbit");
        assert!(
            output.status.success(),
            "{args:?} failed for {dir}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        install
    }

    // The local fleet registers local-repo below. It needs the same real
    // identity/configuration, without an unused second workspace at home/repo.
    fn prepare_install(&self, dir: &str, machine_name: &str, prefix: &str) -> Install {
        let home = self.temp.path().join(dir);
        fs::create_dir_all(&home).expect("create install home");
        let root = home.join(".orbit");
        orbit_common::fs::io::create_private_dir_all(&root).expect("private install root");
        orbit_config::seed_default_config(&root.join("config.toml"), None).expect("install config");
        orbit_registry::ensure_machine_identity(&orbit_common::Env::capture(), &root, || {
            Ok(orbit_registry::NewMachineIdentity {
                name: machine_name.into(),
                task_prefix: prefix.into(),
            })
        })
        .expect("install machine identity");
        crate::fixture_crew::configure_sol(&home.join(".orbit"));
        let config: toml::Value = toml::from_str(
            &fs::read_to_string(home.join(".orbit/config.toml")).expect("read config"),
        )
        .expect("parse config");
        Install {
            home,
            machine_id: config["machine"]["id"]
                .as_str()
                .expect("machine.id")
                .to_string(),
        }
    }

    /// Route `target` to `install` with `mode` (`plain`, `old`, `skew`).
    pub(crate) fn route(&self, target: &str, install: &Install, mode: &str) {
        let mut routes: Value =
            serde_json::from_str(&fs::read_to_string(&self.routes).expect("read routes"))
                .expect("parse routes");
        routes[target] = json!({ "home": install.home, "mode": mode });
        fs::write(&self.routes, routes.to_string()).expect("write routes");
    }

    pub(crate) fn unroute(&self, target: &str) {
        let mut routes: Value =
            serde_json::from_str(&fs::read_to_string(&self.routes).expect("read routes"))
                .expect("parse routes");
        routes
            .as_object_mut()
            .expect("routes object")
            .remove(target);
        fs::write(&self.routes, routes.to_string()).expect("write routes");
    }

    pub(crate) fn orbit_in(&self, home: &Path, cwd: &Path, args: &[&str]) -> assert_cmd::Command {
        assert_cmd::Command::from_std(self.process(home, cwd, args))
    }

    /// The same invocation as a plain process, for a caller that keeps it
    /// running (an MCP server it talks to over stdio).
    pub(crate) fn process(&self, home: &Path, cwd: &Path, args: &[&str]) -> std::process::Command {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![self.bin.clone()];
        paths.extend(std::env::split_paths(&path));
        command
            .current_dir(cwd)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("RUST_LOG", "off")
            .env("PATH", std::env::join_paths(paths).expect("join PATH"))
            .args(args);
        command
    }

    pub(crate) fn orbit(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        self.orbit_in(&self.local.home, cwd, args)
            .output()
            .expect("spawn orbit")
    }

    pub(crate) fn orbit_ok(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        let output = self.orbit(cwd, args);
        assert!(
            output.status.success(),
            "{args:?} failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    /// Run `orbit` with its stdout on a pseudo-terminal `columns` wide, as a
    /// person at that terminal sees it. Stderr stays a pipe; a failed run
    /// panics with both streams.
    pub(crate) fn orbit_on_terminal(
        &self,
        home: &Path,
        cwd: &Path,
        args: &[&str],
        columns: u16,
    ) -> std::process::Output {
        use std::io::Read;
        use std::os::fd::FromRawFd;
        use std::process::Stdio;

        let mut master = -1;
        let mut slave = -1;
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty initializes both descriptors on success; the pointers
        // are valid. macOS declares the winsize parameter as *mut and Linux as
        // *const, and a *mut satisfies both.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(size),
            )
        };
        assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
        // SAFETY: successful openpty returned owned, distinct file descriptors.
        let mut master = unsafe { fs::File::from_raw_fd(master) };
        // SAFETY: slave is the other owned end of the same openpty pair.
        let slave = unsafe { fs::File::from_raw_fd(slave) };
        let mut command = self.process(home, cwd, args);
        // COLUMNS and NO_COLOR would override the terminal the test sets.
        command
            .env("TERM", "xterm-256color")
            .env_remove("COLUMNS")
            .env_remove("NO_COLOR")
            .env_remove("ORBIT_FORMAT")
            .stdin(Stdio::null())
            .stdout(Stdio::from(slave))
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn orbit on terminal");
        // Release the parent's copy of the terminal side with the command.
        drop(command);
        let mut stdout = Vec::new();
        if let Err(error) = master.read_to_end(&mut stdout) {
            // Linux PTY masters signal closure with EIO; other Unix systems return EOF.
            assert_eq!(error.raw_os_error(), Some(libc::EIO), "read pty: {error}");
        }
        let status = child.wait().expect("wait for orbit on terminal");
        let mut stderr = Vec::new();
        child
            .stderr
            .take()
            .expect("captured stderr")
            .read_to_end(&mut stderr)
            .expect("read orbit stderr");
        assert!(
            status.success(),
            "{args:?} on a {columns}-column terminal failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        );
        std::process::Output {
            status,
            stdout,
            stderr,
        }
    }

    pub(crate) fn json(&self, args: &[&str]) -> Value {
        let output = self.orbit_ok(&self.local.home, args);
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "{args:?} JSON: {error}: {}",
                String::from_utf8_lossy(&output.stdout)
            )
        })
    }

    /// A successful command's stdout, piped as a script would read it.
    pub(crate) fn text(&self, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.orbit_ok(&self.local.home, args).stdout).into_owned()
    }

    /// Run a command expected to fail and return its JSON error code and
    /// message.
    pub(crate) fn refused(&self, args: &[&str]) -> (String, String) {
        // `--json` goes right after the subcommand so it stays an option even
        // when the remaining arguments follow a `--`.
        let mut args = args.to_vec();
        args.insert(2, "--json");
        let output = self.orbit(&self.local.home, &args);
        assert!(!output.status.success(), "{args:?} must be refused");
        let error: Value = serde_json::from_slice(&output.stdout)
            .or_else(|_| serde_json::from_slice(&output.stderr))
            .unwrap_or_else(|_| {
                panic!(
                    "{args:?} error JSON: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
            });
        (
            error["code"].as_str().unwrap_or_default().to_string(),
            error["error"].as_str().unwrap_or_default().to_string(),
        )
    }

    pub(crate) fn hosts_file(&self) -> PathBuf {
        self.local.home.join(".orbit/hosts.toml")
    }

    pub(crate) fn hosts_bytes(&self) -> Option<Vec<u8>> {
        fs::read(self.hosts_file()).ok()
    }

    pub(crate) fn doctor_hosts_row(&self) -> Value {
        // Doctor audits stores a writable command created; it never creates them.
        self.orbit(&self.local_repo, &["task", "list"]);
        let output = self.orbit(&self.local_repo, &["doctor", "--json"]);
        let rows: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "doctor JSON: {error}: {}",
                String::from_utf8_lossy(&output.stdout)
            )
        });
        rows.as_array()
            .expect("doctor rows")
            .iter()
            .find(|row| row["check"] == "hosts" || row["check_name"] == "hosts")
            .cloned()
            .unwrap_or_else(|| panic!("doctor has a hosts row: {rows}"))
    }
}

/// A fake `ssh -T -- <target> <remote argv>` that runs the remote argv with
/// the built binary under the routed install's `$HOME`.
fn install_fake_ssh(bin: &Path, routes: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, shlex, subprocess, sys
args = sys.argv[1:]
split = args.index('--')
target, command = args[split + 1], args[split + 2]
with open({calls}, 'a') as calls:
    calls.write(target + '\n')
with open({argv}, 'a') as log:
    log.write(target + '\t' + command + '\n')
host = json.load(open({routes})).get(target)
if host is None:
    sys.stderr.write('ssh: Could not resolve hostname %s\n' % target)
    sys.exit(255)
if host['mode'] == 'no-response':
    import time
    time.sleep(5)
    sys.exit(255)
argv = shlex.split(command)
env = dict(os.environ, HOME=host['home'], USERPROFILE=host['home'])
for name in {dropped}:
    env.pop(name, None)
# A login shell reads leading assignments into the command's environment.
while '=' in argv[0]:
    name, value = argv.pop(0).split('=', 1)
    env[name] = value
assert argv.pop(0) == 'orbit'
binary = {binary}
if host['mode'] == 'plain':
    os.chdir(host['home'])
    os.execve(binary, [binary] + argv, env)
child = subprocess.Popen([binary] + argv, cwd=host['home'], env=env, stdout=subprocess.PIPE)
for line in child.stdout:
    try:
        message = json.loads(line)
    except ValueError:
        message = None
    content = message.get('result', {{}}).get('structuredContent') if isinstance(message, dict) else None
    if isinstance(content, dict) and 'machine_id' in content and 'workspaces' in content:
        if host['mode'] == 'old':
            for key in ('machine_name', 'task_prefix', 'binary_version', 'protocol_fingerprint'):
                content.pop(key, None)
        elif host['mode'] == 'skew':
            content['binary_version'] = '0.0.1-skewed'
        line = (json.dumps(message) + '\n').encode()
    sys.stdout.buffer.write(line)
    sys.stdout.buffer.flush()
sys.exit(child.wait())
"#,
        routes = json!(routes),
        calls = json!(routes.with_extension("calls")),
        argv = json!(routes.with_extension("argv")),
        dropped = json!(test_env::INHERITED_AUTHORITY_ENV),
        binary = json!(env!("CARGO_BIN_EXE_orbit")),
    );
    fs::write(bin.join("ssh"), script).expect("write fake ssh");
    fs::set_permissions(bin.join("ssh"), fs::Permissions::from_mode(0o755))
        .expect("make fake ssh executable");
}

/// A fleet root whose `local-home/.orbit/run/fw-<8 hex>/s` forward socket
/// fits inside `sockaddr_un.sun_path`.
///
/// The root is spelled on its physical path, which is how Orbit reports it.
/// Uses the process temp dir when it fits, otherwise `/dev/shm` or
/// `/var/tmp` when available. If no short root exists, ordinary fixtures
/// still use the process temp directory.
fn short_fleet_dir() -> TempDir {
    let parents = [
        std::env::temp_dir(),
        PathBuf::from("/dev/shm"),
        PathBuf::from("/var/tmp"),
    ];
    short_fleet_dir_in(&parents, &std::env::temp_dir())
}

fn short_fleet_dir_in(parents: &[PathBuf], fallback: &Path) -> TempDir {
    // SAFETY: an all-zero sockaddr_un is a valid empty Unix address buffer.
    let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let capacity = address.sun_path.len();
    const LONGEST_RELATIVE: &str = "local-home/.orbit/run/fw-00000000/s";
    for parent in parents {
        let Ok(canonical) = fs::canonicalize(parent) else {
            continue;
        };
        let estimate = canonical.as_os_str().len().max(parent.as_os_str().len())
            + 1
            + 8
            + 1
            + LONGEST_RELATIVE.len();
        if estimate >= capacity {
            continue;
        }
        let Ok(temp) = Builder::new()
            .prefix("ohf")
            .rand_bytes(5)
            .tempdir_in(&canonical)
        else {
            continue;
        };
        let spelled = temp.path().join(LONGEST_RELATIVE);
        let resolved = temp
            .path()
            .canonicalize()
            .unwrap_or_else(|_| temp.path().to_path_buf())
            .join(LONGEST_RELATIVE);
        if spelled.as_os_str().len() < capacity && resolved.as_os_str().len() < capacity {
            let probe = temp.path().join("socket-probe");
            if let Ok(listener) = std::os::unix::net::UnixListener::bind(&probe) {
                drop(listener);
                if fs::remove_file(&probe).is_ok() {
                    return temp;
                }
            }
        }
    }
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        concat!(
            "missing capability: no usable short fleet socket directory; ",
            "using ordinary fixture directory\n"
        )
        .as_bytes(),
    );
    Builder::new()
        .tempdir_in(fallback)
        .expect("create ordinary fleet fixture directory")
}

/// Keep executable stubs off a potentially noexec socket mount.
///
/// The probe launch retries Linux `ETXTBSY`
/// (`std::io::ErrorKind::ExecutableFileBusy`): a sibling test thread that
/// `fork()`s while `probe` is still open for writing makes `execve`
/// transiently fail, which must not misclassify an otherwise executable
/// `TMPDIR`.
fn executable_stub_dir() -> TempDir {
    use std::os::unix::fs::PermissionsExt;
    let mut failures = Vec::new();
    for parent in [std::env::temp_dir(), PathBuf::from("/var/tmp")] {
        let dir = match Builder::new().prefix("orbit-stub-").tempdir_in(&parent) {
            Ok(dir) => dir,
            Err(error) => {
                failures.push(format!("{}: create stub dir: {error}", parent.display()));
                continue;
            }
        };
        let probe = dir.path().join("probe");
        if let Err(error) = fs::write(&probe, "#!/bin/sh\nexit 0\n") {
            failures.push(format!("{}: write probe: {error}", probe.display()));
            continue;
        }
        if let Err(error) = fs::set_permissions(&probe, fs::Permissions::from_mode(0o700)) {
            failures.push(format!("{}: chmod probe: {error}", probe.display()));
            continue;
        }
        // The stub was just written; absorb the bounded parallel-fork
        // `ETXTBSY` transient described in `orbit_common::test_process`.
        #[cfg(target_os = "linux")]
        let status = orbit_common::test_process::retry_executable_busy(|| {
            std::process::Command::new(&probe).status()
        });
        #[cfg(not(target_os = "linux"))]
        let status = std::process::Command::new(&probe).status();
        match status {
            Ok(status) if status.success() => return dir,
            Ok(status) => {
                failures.push(format!("{}: probe exited with {status}", probe.display()));
            }
            Err(error) => {
                failures.push(format!("{}: probe exec: {error}", probe.display()));
            }
        }
    }
    panic!(
        "missing capability: executable directory for fixture stubs ({})",
        failures.join("; ")
    );
}

pub(crate) fn host_row<'a>(list: &'a Value, name: &str) -> &'a Value {
    list["hosts"]
        .as_array()
        .expect("hosts array")
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("{name} listed: {list}"))
}

#[test]
fn restricted_short_roots_preserve_fleet_cli_and_executable_ssh() {
    let outer = tempfile::tempdir().expect("test temp");
    let long = outer.path().join("x".repeat(100));
    fs::create_dir(&long).expect("long temp");
    let missing = outer.path().join("missing");
    let short = short_fleet_dir_in(
        &[long.clone(), missing.clone(), PathBuf::from("/tmp")],
        &long,
    );
    if short.path().parent() == fs::canonicalize("/tmp").ok().as_deref() {
        let short_fleet = Fleet::with_temp(short);
        assert!(!short_fleet.bin.starts_with(short_fleet.temp.path()));
        assert!(short_fleet.has_forward_socket());
        short_fleet.orbit_ok(&short_fleet.local_repo, &["host", "list", "--json"]);
    } else {
        assert!(
            std::env::var_os("CI").is_none(),
            "missing capability: short fleet socket test root"
        );
        let _ = std::io::Write::write_all(
            &mut std::io::stderr(),
            b"skipped: missing capability: short fleet socket test root\n",
        );
    }
    let root = short_fleet_dir_in(&[long.clone(), missing], &long);
    assert!(root.path().starts_with(&long));
    let fleet = Fleet::with_temp(root);
    assert!(!fleet.bin.starts_with(fleet.temp.path()));
    let remote = fleet.install("remote", "remote", "RE");
    fleet.route("remote", &remote, "plain");
    let output = fleet.orbit_ok(&fleet.local_repo, &["host", "list", "--json"]);
    assert!(output.status.success());
    let ssh = std::process::Command::new(fleet.bin.join("ssh"))
        .args(["-T", "--", "remote", "orbit --version"])
        .output()
        .expect("execute fake ssh outside socket root");
    assert!(
        ssh.status.success(),
        "{}",
        String::from_utf8_lossy(&ssh.stderr)
    );
}
