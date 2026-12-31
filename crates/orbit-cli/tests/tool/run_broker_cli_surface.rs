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
        orbit_common::test_env::harden_dir_chain(root.path(), "home/.orbit/state");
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

struct WalkedWriteCommand {
    tool_name: &'static str,
    typed_path: String,
    argv: Vec<String>,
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

fn dummy_cli_value(param_type: orbit_common::governance::operation::ParamType) -> &'static str {
    use orbit_common::governance::operation::ParamType;
    match param_type {
        ParamType::Enum(values) | ParamType::EnumList(values) => {
            values.first().map_or("sample", |value| value.name)
        }
        ParamType::Integer | ParamType::UnsignedInteger => "1",
        ParamType::Boolean => "true",
        ParamType::Object => "{}",
        ParamType::Array => "[]",
        ParamType::String
        | ParamType::RawString
        | ParamType::Path
        | ParamType::StringList
        | ParamType::Switch => "sample",
    }
}

fn push_param_arg(
    argv: &mut Vec<String>,
    param: &orbit_common::governance::operation::ParamSpec,
    binding: orbit_common::governance::operation::CliBinding,
) {
    use orbit_common::governance::operation::{CliArgKind, ParamType};
    match binding.kind {
        CliArgKind::Flag { long, .. } => {
            argv.push(format!("--{long}"));
            if !matches!(param.param_type, ParamType::Switch) {
                argv.push(dummy_cli_value(param.param_type).to_string());
            }
        }
        CliArgKind::Positional => {
            argv.push(dummy_cli_value(param.param_type).to_string());
        }
        CliArgKind::Actions(_) => {}
    }
}

fn collect_noun_write_commands<V: orbit_common::governance::operation::OperationVerb>(
    noun: &'static orbit_common::governance::operation::NounSpec<V>,
    out: &mut Vec<WalkedWriteCommand>,
) {
    use orbit_common::governance::operation::{CliArgKind, CliConstraint, Effect};
    for spec in noun.operations {
        if spec.effect != Effect::Write || spec.cli_path.is_empty() {
            continue;
        }
        let mut typed_parts = vec!["orbit", noun.cli_name];
        typed_parts.extend_from_slice(spec.cli_path);
        let mut argv = vec![noun.cli_name.to_string()];
        argv.extend(spec.cli_path.iter().map(|segment| (*segment).to_string()));

        // A multiplexed action spec adds one more subcommand level.
        let mut selected_action = None;
        for (_, binding) in spec.cli_params() {
            if let CliArgKind::Actions(actions) = binding.kind
                && let Some(first) = actions.first()
            {
                typed_parts.push(first.name);
                argv.push(first.name.to_string());
                selected_action = Some(first);
                break;
            }
        }

        // Satisfy any `RequiredUnlessPresent(name, _)` by treating `name` as
        // required so clap accepts the command without a usage error.
        let required_by_constraint: Vec<&str> = spec
            .cli_help
            .constraints
            .iter()
            .filter_map(|constraint| match *constraint {
                CliConstraint::RequiredUnlessPresent(name, _) => Some(name),
                CliConstraint::ConflictsWith(..) => None,
            })
            .collect();

        if spec.cli_path.len() == 2
            && let Some(group) = noun
                .cli_groups
                .iter()
                .find(|group| group.name == spec.cli_path[0])
        {
            for param in group.params {
                if let Some(binding) = param.cli
                    && ((param.required && param.default.is_none()) || binding.required)
                {
                    push_param_arg(&mut argv, param, binding);
                }
            }
        }

        for (param, binding) in spec.cli_params() {
            if matches!(binding.kind, CliArgKind::Actions(_)) {
                continue;
            }
            if (param.required && param.default.is_none())
                || binding.required
                || required_by_constraint.contains(&param.name)
            {
                push_param_arg(&mut argv, param, binding);
            }
        }

        if let Some(action) = selected_action {
            for param in action.params {
                if let Some(binding) = param.cli
                    && ((param.required && param.default.is_none()) || binding.required)
                {
                    push_param_arg(&mut argv, param, binding);
                }
            }
        }

        // `task lint` only mutates when `--restore-pruned` is passed.
        if spec.tool_name == "orbit.task.lint" {
            argv.push("--restore-pruned".to_string());
        }

        out.push(WalkedWriteCommand {
            tool_name: spec.tool_name,
            typed_path: typed_parts.join(" "),
            argv,
        });
    }
}

fn parse_named_tool_call(stderr: &str) -> Option<(String, Option<String>)> {
    let after_prefix = stderr.split_once("call `orbit tool run ")?.1;
    let call_body = after_prefix.split_once('`')?.0;
    let (tool_name, rest) = match call_body.split_once(' ') {
        Some((tool, rest)) => (tool.to_string(), Some(rest)),
        None => (call_body.to_string(), None),
    };
    let action = rest.and_then(|rest| {
        let after_action = rest.split_once("{\"action\":\"")?.1;
        let action_name = after_action.split_once('"')?.0;
        Some(action_name.to_string())
    });
    Some((tool_name, action))
}

fn refusal_error_line(stderr: &str) -> &str {
    stderr
        .lines()
        .find(|line| line.starts_with("error: "))
        .unwrap_or(stderr)
}

#[test]
fn every_state_changing_command_with_a_tool_names_only_agent_callable_tools_and_typed_paths() {
    use orbit_common::governance::{
        agents, attention, auto_task, automation, codebase, decision, experiment, friction, notice,
        resident, search, task,
    };
    use orbit_core::app::tool::{
        Command as ToolCommand, Outcome as ToolOutcome, exec as tool_exec,
    };
    use orbit_tools::{ToolExecutionKind, ToolRegistry};
    use orbit_types::tool::{tool_family, tool_family_of_operation};
    use std::collections::{BTreeMap, BTreeSet};

    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    let broker = temp.path().join("broker.sock");
    std::fs::create_dir_all(&home).expect("create home");
    crate::git_repo::init(&work);
    let init = orbit(
        &home,
        &work,
        None,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "surface-host",
            "--task-prefix",
            "TST",
        ],
    );
    assert!(
        init.status.success(),
        "init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let runtime =
        orbit_core::test_support::runtime_from_roots(&home.join(".orbit"), &work.join(".orbit"))
            .expect("runtime");
    let core = orbit_core::test_support::fixture_core(&runtime);

    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    let mut commands = Vec::new();
    collect_noun_write_commands(&agents::AGENTS, &mut commands);
    collect_noun_write_commands(&attention::ATTENTION, &mut commands);
    collect_noun_write_commands(&auto_task::AUTO_TASK, &mut commands);
    collect_noun_write_commands(&automation::AUTOMATION, &mut commands);
    collect_noun_write_commands(&codebase::CODEBASE, &mut commands);
    collect_noun_write_commands(&decision::DECISION, &mut commands);
    collect_noun_write_commands(&experiment::EXPERIMENT, &mut commands);
    collect_noun_write_commands(&friction::FRICTION, &mut commands);
    collect_noun_write_commands(&notice::NOTICE, &mut commands);
    collect_noun_write_commands(&resident::RESIDENT, &mut commands);
    collect_noun_write_commands(&search::SEARCH, &mut commands);
    collect_noun_write_commands(&task::TASK, &mut commands);
    // Two commands over one tool, so its spec names neither.
    for state in ["enable", "disable"] {
        commands.push(WalkedWriteCommand {
            tool_name: "orbit.auto_task.toggle",
            typed_path: format!("orbit auto-task {state}"),
            argv: ["auto-task", state, "value"].map(String::from).to_vec(),
        });
    }
    // Hand-written command carrying a tool in `BesideRunBroker::Refused`.
    commands.push(WalkedWriteCommand {
        tool_name: "orbit.config.set",
        typed_path: "orbit config set".to_string(),
        argv: vec![
            "config".to_string(),
            "set".to_string(),
            "key".to_string(),
            "value".to_string(),
        ],
    });

    // Cross-check against the live builtin registry so no newly added CLI-mounted
    // mutating noun or operation can escape this walk.
    let walked_tools: BTreeSet<&str> = commands.iter().map(|entry| entry.tool_name).collect();
    for schema in registry.all_schemas() {
        let operations: Vec<String> = match tool_family(&schema.name) {
            Some(family) => family
                .actions
                .iter()
                .map(|action| action.operation.to_string())
                .collect(),
            None => vec![schema.name],
        };
        for op in operations {
            if registry.execution_kind(&op) == Some(ToolExecutionKind::Mutating)
                && registry.cli_spelling(&op).is_some()
            {
                assert!(
                    walked_tools.contains(op.as_str()),
                    "mutating CLI-mounted operation `{op}` is missing from the run-broker surface walk"
                );
            }
        }
    }

    let mut refused_stderr_by_tool: BTreeMap<&str, String> = BTreeMap::new();
    let mut active_tool_count = 0usize;
    let mut inactive_tool_count = 0usize;

    for entry in &commands {
        let arg_refs: Vec<&str> = entry.argv.iter().map(String::as_str).collect();
        let output = orbit(&home, &work, Some(&broker), &arg_refs);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let error_line = refusal_error_line(&stderr);
        assert!(
            !output.status.success(),
            "`{}` must be refused beside a run broker: {stderr}",
            entry.typed_path
        );
        let expected_prefix = format!("error: policy denied: `{}` changes state", entry.typed_path);
        assert!(
            error_line.starts_with(&expected_prefix),
            "`{}` refusal must spell the command as typed (expected `{expected_prefix}`): {stderr}",
            entry.typed_path
        );
        assert!(
            error_line.contains("inside an agent's run"),
            "`{}` must hit the run-broker refusal: {stderr}",
            entry.typed_path
        );

        let expected_active = registry.is_active(entry.tool_name)
            && !registry.is_run_bound(entry.tool_name)
            && tool_family_of_operation(entry.tool_name).is_none_or(|(family, _)| {
                registry.is_active(family.name) && !registry.is_run_bound(family.name)
            });

        match parse_named_tool_call(&stderr) {
            Some((named_tool, named_action)) => {
                active_tool_count += 1;
                assert!(
                    expected_active,
                    "`{}` named tool `{named_tool}` even though `{}` is inactive for agents: {stderr}",
                    entry.typed_path, entry.tool_name
                );
                assert!(
                    registry.is_active(&named_tool) && !registry.is_run_bound(&named_tool),
                    "`{}` named non-callable tool `{named_tool}`: {stderr}",
                    entry.typed_path
                );
                let ToolOutcome::Shown(info) =
                    tool_exec(&core, ToolCommand::Show(named_tool.clone())).unwrap_or_else(|err| {
                        panic!(
                            "`orbit tool show {named_tool}` failed for `{}`: {err}",
                            entry.typed_path
                        )
                    })
                else {
                    panic!("expected ToolOutcome::Shown for `{named_tool}`");
                };
                assert!(
                    info.active,
                    "`orbit tool show {named_tool}` reports inactive for `{}`: {stderr}",
                    entry.typed_path
                );
                if let Some((family, action)) = tool_family_of_operation(entry.tool_name) {
                    assert_eq!(
                        named_tool, family.name,
                        "`{}` must name family `{}`: {stderr}",
                        entry.typed_path, family.name
                    );
                    assert_eq!(
                        named_action.as_deref(),
                        Some(action.action),
                        "`{}` must name family action `{}`: {stderr}",
                        entry.typed_path,
                        action.action
                    );
                } else {
                    assert_eq!(
                        named_tool, entry.tool_name,
                        "`{}` must name standalone tool `{}`: {stderr}",
                        entry.typed_path, entry.tool_name
                    );
                    assert!(
                        named_action.is_none(),
                        "`{}` standalone tool must not invent a family action: {stderr}",
                        entry.typed_path
                    );
                    assert!(
                        registry.refuse_family_operation_name(&named_tool).is_ok(),
                        "`{}` named a family operation directly: {stderr}",
                        entry.typed_path
                    );
                }
            }
            None => {
                inactive_tool_count += 1;
                assert!(
                    !expected_active,
                    "`{}` omitted its tool remedy even though `{}` is active for agents: {stderr}",
                    entry.typed_path, entry.tool_name
                );
                assert!(
                    !stderr.contains("orbit tool run"),
                    "`{}` must not name any `orbit tool run` call: {stderr}",
                    entry.typed_path
                );
                assert!(
                    stderr.contains(
                        "no tool call does the same, so the operator runs it outside the run"
                    ),
                    "`{}` must use the no-tool refusal wording: {stderr}",
                    entry.typed_path
                );
                if tool_family_of_operation(entry.tool_name).is_none() {
                    let ToolOutcome::Shown(info) =
                        tool_exec(&core, ToolCommand::Show(entry.tool_name.to_string()))
                            .unwrap_or_else(|err| {
                                panic!(
                                    "`orbit tool show {}` failed for `{}`: {err}",
                                    entry.tool_name, entry.typed_path
                                )
                            })
                    else {
                        panic!("expected ToolOutcome::Shown for `{}`", entry.tool_name);
                    };
                    assert!(
                        !info.active,
                        "`orbit tool show {}` should report inactive for `{}`",
                        entry.tool_name, entry.typed_path
                    );
                }
            }
        }
        if entry.tool_name == "orbit.auto_task.toggle" {
            assert!(
                stderr.contains("no tool call does the same"),
                "`{}` must use no-tool refusal: {stderr}",
                entry.typed_path
            );
        }
        refused_stderr_by_tool.insert(entry.tool_name, stderr);
    }

    assert!(active_tool_count > 0, "expected active write tools in walk");
    assert!(
        inactive_tool_count > 0,
        "expected inactive write tools in walk"
    );

    // Pin specific examples from the contract.
    let locks_list = &refused_stderr_by_tool["orbit.task.locks"];
    assert!(
        locks_list.contains(
            "`orbit task locks list` changes state (listing releases expired reservations)"
        ),
        "task locks list must spell the nested command and explain why it writes: {locks_list}"
    );
    assert!(
        refused_stderr_by_tool["orbit.friction.resolve"].contains("no tool call does the same"),
        "friction resolve must use no-tool refusal"
    );
    assert!(
        refused_stderr_by_tool["orbit.auto_task.mint"]
            .contains("call `orbit tool run orbit.auto_task --input '{\"action\":\"mint\",…}'`"),
        "auto-task mint must name family and action: {}",
        refused_stderr_by_tool["orbit.auto_task.mint"]
    );
    assert!(
        refused_stderr_by_tool["orbit.task.requeue"].contains(
            "call `orbit tool run orbit.task.recover --input '{\"action\":\"requeue\",…}'`"
        ),
        "task requeue must name family and action: {}",
        refused_stderr_by_tool["orbit.task.requeue"]
    );

    // Non-registry nested commands are also spelled as typed, not hyphenated or
    // renamed from their audit labels.
    for (typed_path, argv) in [
        (
            "orbit task publication publish",
            &["task", "publication", "publish"][..],
        ),
        (
            "orbit workspace source-remote rebind",
            &[
                "workspace",
                "source-remote",
                "rebind",
                "--remote",
                "https://example.com/repo.git",
            ][..],
        ),
        (
            "orbit config browser-kit install",
            &["config", "browser-kit", "install"][..],
        ),
        (
            "orbit plugin secret set",
            &["plugin", "secret", "set", "demo", "token"][..],
        ),
        (
            "orbit routine breaker reset",
            &["routine", "breaker", "reset", "sweep"][..],
        ),
        ("orbit search reindex", &["search", "reindex"][..]),
        (
            "orbit audit export",
            &["audit", "export", "--output", "audit.json"][..],
        ),
    ] {
        let output = orbit(&home, &work, Some(&broker), argv);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let error_line = refusal_error_line(&stderr);
        assert!(!output.status.success(), "{typed_path}: {stderr}");
        let expected_prefix = format!("error: policy denied: `{typed_path}` changes state");
        assert!(
            error_line.starts_with(&expected_prefix),
            "expected `{expected_prefix}`, got: {stderr}"
        );
    }
}

/// An explicit `--root` proven apart from the run's roots must not force
/// `observe_only()` on stored-run reads, so `orbit --root <isolated> run show`
/// reconciles stale runs as it would outside the run, while reading the run's
/// own root beside `ORBIT_PLUGIN_BROKER` stays observational.
#[test]
fn isolated_root_run_read_reconciles_while_shared_root_observes_only() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    let scratch_work = temp.path().join("scratch-work");
    let scratch = temp.path().join("scratch");
    let broker = temp.path().join("broker.sock");
    std::fs::create_dir_all(&home).expect("create home");
    crate::git_repo::seal_lookup_boundary(&work);
    crate::git_repo::seal_lookup_boundary(&scratch_work);

    let read_ws_id = |root: &Path, name: &str| {
        let registry_path = orbit_registry::workspace_registry::registry_path_for(root);
        let registry = orbit_registry::workspace_registry::load_registry_from(&registry_path)
            .expect("load workspace registry");
        registry
            .workspaces
            .iter()
            .find(|ws| ws.name == name)
            .unwrap_or_else(|| {
                panic!(
                    "workspace `{name}` not found in {}",
                    registry_path.display()
                )
            })
            .id
            .clone()
    };

    // Initialize both the run's own root (in `work`) and an isolated root (in `scratch_work`).
    for (checkout, root_args, name, prefix) in [
        (&work, vec![], "run-host", "RH"),
        (
            &scratch_work,
            vec!["--root", scratch.to_str().expect("utf-8 path")],
            "scratch-host",
            "SC",
        ),
    ] {
        let mut init = root_args.clone();
        init.extend([
            "init",
            "--non-interactive",
            "--machine-name",
            name,
            "--task-prefix",
            prefix,
        ]);
        let out = orbit(&home, checkout, None, &init);
        assert!(
            out.status.success(),
            "init {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut ws = root_args;
        ws.extend(["workspace", "init", "--name", name]);
        let out = orbit(&home, checkout, None, &ws);
        assert!(
            out.status.success(),
            "workspace init {name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let run_ws_id = read_ws_id(&home.join(".orbit"), "run-host");
    let scratch_ws_id = read_ws_id(&scratch, "scratch-host");

    // Obtain a guaranteed-dead PID by spawning and reaping a trivial process.
    let mut dead_child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn child for dead pid");
    let dead_pid = i32::try_from(dead_child.id()).expect("pid fits i32");
    let _ = dead_child.wait().expect("reap child");

    let seed_running_run = |db_path: &Path, workspace_id: &str, run_id: &str| {
        let db = rusqlite::Connection::open(db_path).expect("open orbit.db");
        let at = "2026-01-01T00:00:00+00:00";
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, \
             input_json, scheduled_at, started_at, finished_at, created_at, pid) \
             VALUES (?1, ?2, 'workspace_auto_pipeline', 1, 'running', '{}', ?3, ?3, NULL, ?3, ?4)",
            rusqlite::params![run_id, workspace_id, at, dead_pid],
        )
        .expect("insert dead-pid running run");
    };
    let read_state = |db_path: &Path, run_id: &str| -> String {
        rusqlite::Connection::open(db_path)
            .expect("open orbit.db")
            .query_row(
                "SELECT state FROM job_runs WHERE run_id = ?1",
                [run_id],
                |row| row.get(0),
            )
            .expect("read run state")
    };

    let scratch_db = scratch.join("orbit.db");
    let run_db = home.join(".orbit/orbit.db");
    seed_running_run(&scratch_db, &scratch_ws_id, "jrun-isolated-stale");
    seed_running_run(&run_db, &run_ws_id, "jrun-shared-stale");

    // Isolated root: broker is stripped, so `run show` reconciles the dead run.
    let isolated = orbit(
        &home,
        &work,
        Some(&broker),
        &[
            "--root",
            scratch.to_str().expect("utf-8 path"),
            "--workspace",
            "scratch-host",
            "run",
            "show",
            "jrun-isolated-stale",
        ],
    );
    assert!(
        isolated.status.success(),
        "isolated run show failed: {}",
        String::from_utf8_lossy(&isolated.stderr)
    );
    assert_ne!(
        read_state(&scratch_db, "jrun-isolated-stale"),
        "running",
        "isolated root run show must reconcile stale runs even beside ORBIT_PLUGIN_BROKER"
    );

    // Run's own root: broker stays active, so `run show` remains observe-only.
    let shared = orbit(
        &home,
        &work,
        Some(&broker),
        &[
            "--workspace",
            "run-host",
            "run",
            "show",
            "jrun-shared-stale",
        ],
    );
    assert!(
        shared.status.success(),
        "shared run show failed: {}",
        String::from_utf8_lossy(&shared.stderr)
    );
    assert_eq!(
        read_state(&run_db, "jrun-shared-stale"),
        "running",
        "shared root run show must stay observe-only beside ORBIT_PLUGIN_BROKER"
    );
}
