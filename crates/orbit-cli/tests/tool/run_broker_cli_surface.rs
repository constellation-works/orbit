//! Inside an agent's run, where the run's broker address is set, a plain
//! command that changes state is refused before it opens anything; the same
//! command against an explicit root apart from the run's runs.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
#[cfg(unix)]
use orbit_core::runtime::plugin::broker::PluginBroker;
use std::path::{Path, PathBuf};

/// A host root and checkout whose stores were created outside any run, under
/// `/tmp` so a run broker's socket path fits.
#[cfg(unix)]
struct RunHost {
    root: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
}

#[cfg(unix)]
impl RunHost {
    fn prepare() -> Self {
        let root = tempfile::Builder::new()
            .prefix("obr")
            .tempdir_in("/tmp")
            .expect("tempdir");
        let home = root.path().join("home");
        let work = root.path().join("work");
        std::fs::create_dir_all(&home).expect("create home");
        crate::git_repo::init(&work);
        for args in [
            &[
                "init",
                "--non-interactive",
                "--machine-name",
                "run-host",
                "--task-prefix",
                "TST",
            ][..],
            &["task", "list"][..],
        ] {
            let prepared = orbit(&home, &work, None, args);
            assert!(
                prepared.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&prepared.stderr)
            );
        }
        Self { root, home, work }
    }

    /// The broker of a run on this host whose task may call only
    /// `orbit.friction.add`, and the socket it listens on.
    fn start_broker(&self, name: &str) -> (PluginBroker, PathBuf) {
        let host = orbit_core::test_support::runtime_from_roots(
            &self.home.join(".orbit"),
            &self.work.join(".orbit"),
        )
        .expect("host runtime");
        let task = orbit_core::app::task::add_task(
            &host,
            orbit_core::app::task::TaskAddParams {
                title: format!("[broker]: {name}"),
                ..Default::default()
            },
        )
        .expect("add task")
        .id
        .to_string();
        let broker = orbit_core::test_support::start_test_agent_run_broker(
            &host,
            &format!("jrun-{name}"),
            &task,
            &["orbit.friction.add"],
            &self.work.canonicalize().expect("work"),
        )
        .expect("start broker");
        let socket = orbit_core::test_support::broker_socket(&broker);
        (broker, socket)
    }

    fn audit_db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.home.join(".orbit/orbit.db")).expect("open audit db")
    }

    /// The command and status of each invocation this host was told of.
    fn reports(&self) -> Vec<(String, String)> {
        self.audit_db()
            .prepare("SELECT command, status FROM caller_reports")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("reports")
    }

    /// How many audit rows record a `command` that did not succeed.
    fn audit_rows(&self, command: &str) -> i64 {
        self.audit_db()
            .query_row(
                "SELECT COUNT(*) FROM audit_events WHERE command = ?1 AND status != 'success'",
                [command],
                |row| row.get(0),
            )
            .expect("count")
    }
}

fn orbit(home: &Path, cwd: &Path, broker: Option<&Path>, args: &[&str]) -> std::process::Output {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .env_remove("ORBIT_PLUGIN_BROKER")
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .args(args);
    if let Some(broker) = broker {
        command.env("ORBIT_PLUGIN_BROKER", broker);
    }
    command.output().expect("run orbit")
}

#[test]
fn a_state_changing_plain_command_beside_a_run_broker_is_refused_unless_its_root_is_apart() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    let scratch = temp.path().join("scratch");
    let broker = temp.path().join("broker.sock");
    std::fs::create_dir_all(&home).expect("create home");
    // Lookup without `--root` must stop at this checkout. Otherwise it climbs
    // past `temp`, and when TMPDIR sits under an enclosing checkout's `.orbit`
    // (as in CI), that store becomes a run root holding `scratch` as soon as
    // anything initializes it.
    crate::git_repo::seal_lookup_boundary(&work);
    let add = [
        "friction",
        "add",
        "--title",
        "beside a broker",
        "--body",
        "recorded",
        "--model",
        "claude",
    ];

    let refused = orbit(&home, &work, Some(&broker), &add);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "refused: {stderr}");
    assert!(
        stderr.contains("orbit tool run orbit.friction"),
        "the refusal names the tool call: {stderr}"
    );
    assert!(
        !home.join(".orbit").exists(),
        "nothing was opened or created before the refusal"
    );

    // An export only reads the stores, but it writes a file.
    let export = work.join("audit.json");
    let export_path = export.to_str().expect("utf-8 path");
    let refused = orbit(
        &home,
        &work,
        Some(&broker),
        &["audit", "export", "--output", export_path],
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "refused: {stderr}");
    assert!(stderr.contains("inside an agent's run"), "{stderr}");
    assert!(!export.exists(), "a refused export writes nothing");

    let init = orbit(
        &home,
        &work,
        None,
        &[
            "--root",
            scratch.to_str().expect("utf-8 path"),
            "init",
            "--non-interactive",
            "--machine-name",
            "scratch-host",
            "--task-prefix",
            "TST",
        ],
    );
    assert!(
        init.status.success(),
        "init scratch root: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let workspace = orbit(
        &home,
        &work,
        None,
        &[
            "--root",
            scratch.to_str().expect("utf-8 path"),
            "workspace",
            "init",
            "--name",
            "scratch",
        ],
    );
    assert!(
        workspace.status.success(),
        "init scratch workspace: {}",
        String::from_utf8_lossy(&workspace.stderr)
    );
    let mut isolated = vec!["--root", scratch.to_str().expect("utf-8 path")];
    isolated.extend(add);
    let ran = orbit(&home, &work, Some(&broker), &isolated);
    assert!(
        ran.status.success(),
        "an isolated root runs: {}",
        String::from_utf8_lossy(&ran.stderr)
    );

    let run_root = work.join(".orbit").canonicalize().expect("run root");
    let inside = run_root.join("scratch");
    let mut shared = vec!["--root", inside.to_str().expect("utf-8 path")];
    shared.extend(add);
    let refused = orbit(&home, &work, Some(&broker), &shared);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "refused: {stderr}");
    assert!(
        stderr.contains(&format!(
            "--root names {}, which shares a directory with the run's root {}",
            inside.display(),
            run_root.display()
        )),
        "the refusal names both roots: {stderr}"
    );
    assert!(!inside.exists(), "a refused root is not created");
}

/// A command that succeeds beside a run's broker that takes its report and
/// never answers still exits successfully, with one warning. Its row's
/// second writer waits only briefly once the first found no answer, so the
/// whole command ends well before two full report waits.
#[cfg(unix)]
#[test]
fn a_successful_command_whose_report_gets_no_answer_exits_cleanly_with_one_warning() {
    let run = RunHost::prepare();
    let (home, work) = (&run.home, &run.work);
    // Connections queue on the listener and are never answered.
    let broker = run.root.path().join("broker.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&broker).expect("bind broker");

    let started = std::time::Instant::now();
    let listed = orbit(home, work, Some(&broker), &["plugin", "list"]);
    let elapsed = started.elapsed();

    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(listed.status.success(), "{stderr}");
    assert_eq!(
        stderr.matches("warning: audit report").count(),
        1,
        "one warning: {stderr}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(16),
        "ended after {elapsed:?}"
    );
}

/// Inspecting a mutating tool the host runs invokes nothing, so the host
/// takes each inspection's report, which names the tool as its target.
#[cfg(unix)]
#[test]
fn inspecting_a_mutating_tool_beside_a_run_broker_leaves_one_report_without_a_warning() {
    let run = RunHost::prepare();
    let (_broker, socket) = run.start_broker("inspected-tool");

    for subcommand in ["show", "doctor"] {
        let inspected = orbit(
            &run.home,
            &run.work,
            Some(&socket),
            &["tool", subcommand, "orbit.task.add"],
        );
        let stderr = String::from_utf8_lossy(&inspected.stderr);
        assert!(inspected.status.success(), "{subcommand}: {stderr}");
        assert!(!stderr.contains("warning:"), "{subcommand}: {stderr}");
    }

    let reports: Vec<(String, String, Option<String>, String)> = run
        .audit_db()
        .prepare("SELECT subcommand, status, tool_name, target_id FROM caller_reports ORDER BY id")
        .expect("prepare")
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("reports");
    let expected = |subcommand: &str| {
        (
            subcommand.to_string(),
            "success".to_string(),
            None,
            "orbit.task.add".to_string(),
        )
    };
    assert_eq!(reports, [expected("show"), expected("doctor")]);
}

/// A plain command refused beside a run's broker is reported to the run's
/// host once, as the refusal, and leaves no audit row of its own.
#[cfg(unix)]
#[test]
fn a_refused_command_beside_a_run_broker_leaves_one_report_of_the_refusal() {
    let run = RunHost::prepare();
    let (home, work) = (&run.home, &run.work);
    let (_broker, socket) = run.start_broker("refused-command");

    let refused = orbit(
        home,
        work,
        Some(&socket),
        &[
            "friction",
            "add",
            "--title",
            "beside a broker",
            "--body",
            "recorded",
            "--model",
            "claude",
        ],
    );

    assert!(
        !refused.status.success(),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    let reports = run.reports();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].0, "friction");
    assert_ne!(reports[0].1, "success");
    assert_eq!(
        run.audit_rows("friction"),
        0,
        "the refusal is a report, not an audit row"
    );
}

/// A command beside a run's broker whose runtime does not open is reported
/// to the run's host once: this process cannot write the row itself, and the
/// host's audit trail must not miss it.
#[cfg(unix)]
#[test]
fn a_command_beside_a_run_broker_that_does_not_open_leaves_one_report_of_the_failure() {
    let run = RunHost::prepare();
    let (broker, socket) = run.start_broker("unopened-command");
    // Valid when the broker opened, refused by every open after it.
    std::fs::write(run.home.join(".orbit/config.toml"), "crews = 7\n").expect("break config");

    let failed = orbit(&run.home, &run.work, Some(&socket), &["task", "list"]);

    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{stderr}");
    assert!(!stderr.contains("warning: audit report"), "{stderr}");
    let reports = run.reports();
    assert_eq!(reports.len(), 1, "{reports:?}: {stderr}");
    assert_eq!(reports[0].0, "task");
    assert_ne!(reports[0].1, "success");
    assert_eq!(run.audit_rows("task"), 0, "a report, not an audit row");

    // With no host to hear it, the caller is told the row is missing.
    drop(broker);
    let unheard = orbit(&run.home, &run.work, Some(&socket), &["task", "list"]);
    let stderr = String::from_utf8_lossy(&unheard.stderr);
    assert_eq!(
        stderr.matches("warning: audit report").count(),
        1,
        "{stderr}"
    );
    assert_eq!(run.reports().len(), 1);
}

/// Parses `stderr` as exactly one JSON object, so a warning line before it
/// fails the parse.
#[cfg(unix)]
fn one_json_object(stderr: &[u8]) -> serde_json::Value {
    let text = String::from_utf8_lossy(stderr);
    serde_json::from_str(text.trim())
        .unwrap_or_else(|error| panic!("stderr is not one JSON object ({error}): {text}"))
}

/// Asserts a failed machine-mode run left stdout empty and stderr as one JSON
/// error object whose `audit_warning` names the undelivered report.
#[cfg(unix)]
fn assert_one_json_error_with_report_warning(output: &std::process::Output, format: &str) {
    assert!(
        !output.status.success(),
        "{format}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "{format}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let error = one_json_object(&output.stderr);
    assert!(error["error"].is_string(), "{format}: {error}");
    let warning = error["audit_warning"].as_str().unwrap_or_default();
    assert!(
        warning.starts_with("warning: audit report"),
        "{format}: {error}"
    );
}

/// A command beside a run's broker whose runtime does not open, and whose
/// report no host can take, leaves stderr as one JSON object in each machine
/// mode. Table mode keeps the warning line and the error line.
#[cfg(unix)]
#[test]
fn an_unopened_command_beside_a_run_broker_reports_its_failure_as_one_json_object() {
    let run = RunHost::prepare();
    let (broker, socket) = run.start_broker("unopened-machine-mode");
    // Valid when the broker opened, refused by every open after it.
    std::fs::write(run.home.join(".orbit/config.toml"), "crews = 7\n").expect("break config");

    // While the host hears the report, the error object carries no warning.
    let heard = orbit(
        &run.home,
        &run.work,
        Some(&socket),
        &["task", "list", "--format", "json"],
    );
    assert!(!heard.status.success());
    assert!(one_json_object(&heard.stderr)["audit_warning"].is_null());
    assert_eq!(run.reports().len(), 1, "the host heard the first report");

    drop(broker);
    for format in ["json", "ndjson"] {
        let failed = orbit(
            &run.home,
            &run.work,
            Some(&socket),
            &["task", "list", "--format", format],
        );
        assert_one_json_error_with_report_warning(&failed, format);
    }

    let plain = orbit(&run.home, &run.work, Some(&socket), &["task", "list"]);
    let stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(stderr.contains("warning: audit report"), "{stderr}");
    assert!(stderr.contains("error: "), "{stderr}");
}

/// A plain command refused beside a run's broker that no host can take the
/// report of leaves stderr as one JSON object in each machine mode. Table mode
/// keeps the warning line and the refusal line.
#[cfg(unix)]
#[test]
fn a_refused_command_beside_a_run_broker_reports_its_refusal_as_one_json_object() {
    let run = RunHost::prepare();
    let (broker, socket) = run.start_broker("refused-machine-mode");
    drop(broker);

    for format in ["json", "ndjson"] {
        let refused = orbit(
            &run.home,
            &run.work,
            Some(&socket),
            &[
                "friction",
                "add",
                "--title",
                "beside a broker",
                "--body",
                "recorded",
                "--model",
                "claude",
                "--format",
                format,
            ],
        );
        assert_one_json_error_with_report_warning(&refused, format);
    }

    let plain = orbit(
        &run.home,
        &run.work,
        Some(&socket),
        &[
            "friction",
            "add",
            "--title",
            "beside a broker",
            "--body",
            "recorded",
            "--model",
            "claude",
        ],
    );
    let stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(stderr.contains("warning: audit report"), "{stderr}");
    assert!(stderr.contains("error: "), "{stderr}");
}
