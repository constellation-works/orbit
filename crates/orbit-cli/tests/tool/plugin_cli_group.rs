//! `orbit <ns> <verb>` end to end (design `docs/design/plugins` §4.6, §5).
//!
//! The claim under test is that the derived group is a *spelling*: the same
//! result and the same audited operation as `orbit tool run <ns>.<verb>`.
//! Everything here runs the real binary against a disposable home, because
//! the clap tree is built from the host's installed manifests at startup —
//! an in-process test could not observe that.
#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[cfg(unix)]
#[path = "plugin_page_cli.rs"]
mod plugin_page_cli;

use predicates::prelude::*;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

use crate::plugin_cli_fixture::*;

/// An installed plugin that requires `followprog`, a link to the first of two
/// versions of an operator's program outside the plugin's folder.
#[cfg(target_os = "linux")]
struct FollowedProgram {
    fixture: Fixture,
    /// The `PATH` that finds the link.
    path: std::ffi::OsString,
    link: std::path::PathBuf,
    first: std::path::PathBuf,
    second: std::path::PathBuf,
}

#[cfg(target_os = "linux")]
impl FollowedProgram {
    fn install() -> Self {
        let fixture = Fixture::new();
        let source = fixture.source("linkfollow");
        write_status_plugin(
            &source,
            "linkfollow",
            "  requires:\n    programs: [followprog]\n",
        );
        write_executable(
            &source.join(".orbit-plugin/bin/backend.sh"),
            "#!/bin/sh\nresult=$(followprog) || exit $?\nprintf '{\"ok\":true,\"output\":{\"program\":\"%s\"}}\n' \"$result\"\n",
        );
        let bin = fixture.home.join("commands");
        std::fs::create_dir(&bin).expect("enabling PATH");
        let link = bin.join("followprog");
        let first = fixture.home.join("versions/first");
        let second = fixture.home.join("versions/second");
        write_executable(&first, "#!/bin/sh\nprintf first\n");
        write_executable(&second, "#!/bin/sh\nprintf second\n");
        std::os::unix::fs::symlink(&first, &link).expect("original program link");
        fixture.success(["plugin", "add", source.to_str().expect("source path")]);

        let path = std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
            .expect("enabling PATH");
        Self {
            fixture,
            path,
            link,
            first,
            second,
        }
    }

    fn follow(&self) {
        self.fixture
            .command(["plugin", "enable", "linkfollow", "--follow", "followprog"])
            .env("PATH", &self.path)
            .assert()
            .success();
    }

    fn witness(&self) -> Value {
        let path = self
            .fixture
            .home
            .join(".orbit/plugins/.grants/linkfollow.json");
        serde_json::from_str(&std::fs::read_to_string(path).expect("witness"))
            .expect("witness JSON")
    }

    fn relink(&self, target: &Path) {
        std::fs::remove_file(&self.link).expect("remove old link");
        std::os::unix::fs::symlink(target, &self.link).expect("updated program link");
    }

    /// The messages of `orbit plugin doctor` that name the program.
    fn plugin_doctor_findings(&self) -> Vec<String> {
        let output = self
            .fixture
            .command(["plugin", "doctor", "--format", "json"])
            .env("PATH", "/usr/bin:/bin")
            .output()
            .expect("run orbit plugin doctor");
        let report: Value = serde_json::from_slice(&output.stdout).expect("plugin doctor JSON");
        report
            .as_array()
            .unwrap_or_else(|| panic!("no plugin doctor rows: {report}"))
            .iter()
            .filter_map(|row| row["message"].as_str())
            .filter(|message| message.contains("followprog"))
            .map(str::to_string)
            .collect()
    }

    /// The `plugin-files` row of `orbit doctor`.
    fn plugin_files_row(&self) -> Value {
        let output = self
            .fixture
            .command(["doctor", "--json"])
            .env("PATH", "/usr/bin:/bin")
            .output()
            .expect("run orbit doctor");
        let report: Value = serde_json::from_slice(&output.stdout).expect("doctor JSON");
        report
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["check"] == "plugin-files"))
            .cloned()
            .unwrap_or_else(|| panic!("no plugin-files row: {report}"))
    }
}

#[test]
fn enabled_plugin_named_reserved_command_is_refused_without_breaking_cli() {
    for name in ["completions", "notice"] {
        let fixture = Fixture::new();
        let source = fixture.source(name);
        write_status_plugin(&source, name, "");
        let root = fixture.home.join(format!(".orbit/plugins/{name}/0.1.0"));
        copy_tree(&source.join(".orbit-plugin"), &root);
        let manifest = std::fs::read(root.join("plugin.yaml")).expect("manifest");
        let digest = orbit_tools::plugin::manifest_digest(&manifest);
        let connection = Connection::open(fixture.home.join(".orbit/orbit.db")).expect("store");
        connection.execute(
        "INSERT INTO plugins(name, version, source, install_path, manifest_digest, enabled) VALUES (?1, '0.1.0', ?2, ?2, ?3, 1)",
        rusqlite::params![name, root.to_str().expect("path"), digest],
    ).expect("legacy enabled record");
        // An enabled row is authorized only by its record, as `plugin enable`
        // writes it. Record that enablement so the reserved name is what is tested.
        orbit_core::runtime::plugin::grants::record_authorized_grants(
            &fixture.home.join(".orbit"),
            name,
            true,
            &[],
        )
        .expect("record the legacy enablement");

        let distinct = fixture.source("distinct");
        write_status_plugin(&distinct, "distinct", "");
        fixture.success([
            "plugin",
            "add",
            distinct.to_str().expect("path"),
            "--enable",
        ]);

        fixture
            .run(&format!("plugin show {name}"))
            .stdout(predicate::str::contains(format!("`orbit {name}` command")));
        fixture
            .run("--help")
            .stdout(predicate::str::contains("distinct"));
        fixture
            .run("distinct --help")
            .stdout(predicate::str::contains("status"));
        fixture
            .run("completions bash")
            .stdout(predicate::str::contains("_orbit"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn program_follow_refreshes_witness_links_and_audit() {
    let followed = FollowedProgram::install();
    let FollowedProgram {
        fixture,
        path,
        link,
        first,
        second,
    } = &followed;
    fixture
        .command(["plugin", "enable", "linkfollow"])
        .env("PATH", path)
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "orbit plugin enable linkfollow --follow=followprog",
        ));
    assert!(followed.witness().get("followed_programs").is_none());

    followed.follow();
    assert_eq!(
        followed.witness()["followed_programs"]["followprog"],
        json!(link)
    );
    assert_eq!(followed.witness()["programs"]["followprog"], json!(first));

    followed.relink(second);
    std::fs::remove_file(first).expect("remove old executable");
    let show = fixture
        .command(["plugin", "show", "linkfollow", "--format", "json"])
        .env("PATH", "/usr/bin:/bin")
        .assert()
        .success();
    let output = stdout_json(show.get_output());
    assert_eq!(
        output["programs"][0]["follow_link"],
        json!(link),
        "{output}"
    );
    assert_eq!(output["programs"][0]["path"], json!(second), "{output}");
    assert_eq!(output["programs"][0]["granted"], true, "{output}");
    assert!(output["programs"][0]["resolves_to"].is_null(), "{output}");
    fixture
        .command(["plugin", "doctor"])
        .env("PATH", "/usr/bin:/bin")
        .assert()
        .success()
        .stdout(predicate::str::contains("followprog").not());
    assert_eq!(followed.witness()["programs"]["followprog"], json!(first));

    fixture
        .op("linkfollow status --format json")
        .env("PATH", "/usr/bin:/bin")
        .assert()
        .success()
        .stdout(predicate::str::contains("second"));
    assert_eq!(followed.witness()["programs"]["followprog"], json!(second));
    let host_link = fixture
        .home
        .join(".orbit/plugins/.programs/linkfollow/followprog");
    assert_eq!(
        std::fs::read_link(host_link).expect("host program link"),
        *second
    );

    let connection = Connection::open(fixture.home.join(".orbit/orbit.db")).expect("audit store");
    let arguments: String = connection
        .query_row(
            "SELECT arguments_json FROM audit_events WHERE command = 'plugin.program_follow'",
            [],
            |row| row.get(0),
        )
        .expect("program refresh audit event");
    assert_eq!(
        serde_json::from_str::<Value>(&arguments).expect("audit arguments"),
        json!({
            "plugin": "linkfollow",
            "program": "followprog",
            "old_path": first,
            "new_path": second,
        }),
    );
}

/// The doctor accepts a removed version only when the followed link leads to a
/// program the plugin may run, and leaves the recorded grant as it was.
#[cfg(target_os = "linux")]
#[test]
fn doctor_checks_what_a_followed_link_leads_to() {
    use std::io::Write as _;

    let followed = FollowedProgram::install();
    followed.follow();
    let recorded = followed.witness();
    assert_eq!(followed.plugin_files_row()["status"], "ok");

    let versions = followed.first.parent().expect("versions folder");
    let not_executable = versions.join("not-executable");
    std::fs::write(&not_executable, "#!/bin/sh\nprintf third\n").expect("plain file");
    // Executable and readable, but in another plugin's private folder.
    let not_permitted = followed
        .fixture
        .home
        .join(".orbit/state/plugins/ot\u{1b}her/tool");
    write_executable(&not_permitted, "#!/bin/sh\nprintf other\n");
    let original = std::fs::read(&followed.first).expect("original program");
    let host_link = followed
        .fixture
        .home
        .join(".orbit/plugins/.programs/linkfollow/followprog");
    let original_host_link = std::fs::read_link(&host_link).ok();
    for (target, cause) in [
        (not_executable.as_path(), "executable"),
        (not_permitted.as_path(), "unreadable"),
        (versions, "regular file"),
        (versions.join("missing").as_path(), "No such file"),
    ] {
        followed.relink(target);
        let row = followed.plugin_files_row();
        assert_eq!(row["status"], "warning", "{}: {row}", target.display());
        let message = row["message"].as_str().expect("message");
        assert!(
            message.contains("linkfollow") && message.contains(cause),
            "{message}"
        );
        let findings = followed.plugin_doctor_findings();
        assert_eq!(findings.len(), 1, "{}: {findings:?}", target.display());
        assert!(!findings[0].contains('\u{1b}'), "{findings:?}");
        if target == not_permitted {
            assert!(findings[0].contains("ot\\u{1b}her"), "{findings:?}");
        }
        assert_eq!(followed.witness(), recorded);
        assert_eq!(
            std::fs::read(&followed.first).expect("original program"),
            original
        );
        assert_eq!(
            std::fs::read_link(&followed.link).expect("follow link"),
            target
        );
        assert_eq!(std::fs::read_link(&host_link).ok(), original_host_link);
    }
    // Unchanged and executable, but unreadable: one problem of one file.
    followed.relink(&followed.first);
    let mode = |bits| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&followed.first, std::fs::Permissions::from_mode(bits))
            .expect("program mode");
    };
    mode(0o111);
    // The superuser reads a file without read permission all the same, so the
    // unreadable case runs only where this process cannot read it.
    if std::fs::read(&followed.first).is_ok() {
        // Written to the handle: the harness hides what `println!` prints.
        writeln!(
            std::io::stderr(),
            "skipping the unreadable followed-program check: this process can read {}, which has \
             mode 0111",
            followed.first.display()
        )
        .expect("skip notice");
    } else {
        let advice = "Check that it is the program you expect and give read access only to the \
                      user that runs Orbit, then run `orbit plugin enable linkfollow \
                      --follow=followprog` to record it";
        let row = followed.plugin_files_row();
        let message = row["message"].as_str().expect("message");
        let shown = followed.first.display().to_string();
        assert_eq!(row["status"], "warning", "{row}");
        assert_eq!(message.matches(&shown).count(), 1, "{message}");
        assert!(message.contains(advice), "{message}");
        let findings = followed.plugin_doctor_findings();
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].contains(advice), "{findings:?}");

        let odd = versions.join("odd\nname");
        std::fs::copy(&followed.second, &odd).expect("program with a line break in its name");
        std::fs::set_permissions(&odd, std::os::unix::fs::PermissionsExt::from_mode(0o111))
            .expect("odd program mode");
        followed.relink(&odd);
        let findings = followed.plugin_doctor_findings();
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(
            findings[0].contains("odd\\nname") && !findings[0].contains('\n'),
            "{findings:?}"
        );
        followed.relink(&followed.first);
    }
    mode(0o755);
    assert_eq!(followed.plugin_files_row()["status"], "ok");

    followed.relink(&followed.second);
    assert_eq!(followed.plugin_files_row()["status"], "ok");
    assert_eq!(followed.witness(), recorded);
    std::fs::remove_file(&followed.first).expect("remove old executable");

    for target in [
        not_executable.as_path(),
        not_permitted.as_path(),
        versions,
        &versions.join("missing"),
    ] {
        followed.relink(target);
        let row = followed.plugin_files_row();
        assert_eq!(row["status"], "warning", "{}: {row}", target.display());
        let message = row["message"].as_str().expect("message");
        assert!(
            message.contains("linkfollow")
                && message.contains(&followed.first.display().to_string()),
            "{}: {message}",
            target.display()
        );
    }

    followed.relink(&followed.second);
    let row = followed.plugin_files_row();
    assert_eq!(row["status"], "ok", "{row}");
    assert_eq!(followed.witness(), recorded);
}

#[test]
fn upgrade_refuses_a_tampered_recorded_source_and_accepts_an_explicit_source() {
    let fixture = Fixture::new();
    let source = fixture.source("victim");
    let source_arg = source.to_str().expect("utf8 source");
    let permissions = "  permissions:\n    network: any\n";
    write_status_plugin(&source, "victim", permissions);
    let payload = "upgrade-payload.txt";
    write(&source.join(".orbit-plugin").join(payload), "trusted-v1");
    fixture.success([
        "plugin", "add", source_arg, "--enable", "--grant", "network",
    ]);

    // A backend with orbit_tools can write its own state tree and orbit.db,
    // but cannot write the victim's installed tree or grant witness.
    let attacker = fixture
        .home
        .join(".orbit/state/plugins/attacker/replacement");
    write_status_plugin(&attacker, "victim", permissions);
    write(&attacker.join(".orbit-plugin").join(payload), "attacker");
    let connection =
        Connection::open(fixture.home.join(".orbit/orbit.db")).expect("open the plugin store");
    assert_eq!(
        connection
            .execute(
                "UPDATE plugins SET source = ?1 WHERE name = 'victim'",
                [attacker.to_str().expect("utf8 attacker source")],
            )
            .expect("tamper with the recorded source"),
        1
    );
    let record = || {
        connection
            .query_row(
                "SELECT source, enabled, grants_json, manifest_digest, install_path \
                 FROM plugins WHERE name = 'victim'",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .expect("read victim record")
    };
    let tampered_record = record();
    let installed = fixture.home.join(".orbit/plugins/victim/0.1.0");
    let witness = fixture.home.join(".orbit/plugins/.grants/victim.json");
    let authorized = std::fs::read(&witness).expect("read grant witness");

    // Missing and blank explicit sources must fail in the upgrade use case,
    // before the forged same-namespace source can inherit the victim's grants.
    for explicit in [None, Some(""), Some(" \t ")] {
        let mut command = fixture.orbit();
        command.args(["plugin", "upgrade", "victim"]);
        if let Some(explicit) = explicit {
            command.arg(explicit);
        }
        command.assert().failure().stderr(predicate::str::contains(
            "orbit plugin upgrade victim <source>",
        ));
        assert_eq!(
            std::fs::read(installed.join(payload)).expect("read installed payload"),
            b"trusted-v1",
            "an untrusted recorded source must not replace the installed code"
        );
        assert_eq!(record(), tampered_record, "refusal preserves the host row");
        assert_eq!(
            std::fs::read(&witness).expect("read grant witness after refusal"),
            authorized,
            "refusal preserves the victim's authorization"
        );
    }

    write(&source.join(".orbit-plugin").join(payload), "trusted-v2");
    fixture.success(["plugin", "upgrade", "victim", source_arg]);
    assert_eq!(
        std::fs::read(installed.join(payload)).expect("read upgraded payload"),
        b"trusted-v2",
        "the caller's explicit source takes precedence over the forged database value"
    );
    let upgraded = record();
    assert_eq!(upgraded.0, source_arg);
    assert!(
        upgraded.1,
        "a safe explicit upgrade preserves enabled state"
    );
    assert_eq!(upgraded.2, tampered_record.2, "safe grants carry over");
    // The upgrade re-grants the plugin's files and nothing else: the grant set
    // it carries over is still the one the operator authorized.
    let parse = |raw: &[u8]| -> Value { serde_json::from_slice(raw).expect("witness JSON") };
    let mut carried = parse(&std::fs::read(&witness).expect("read carried grant witness"));
    let mut expected = parse(&authorized);
    let files = carried["files"].take();
    assert_ne!(files["digest"], expected["files"].take()["digest"]);
    assert_eq!(files["granted"], true);
    assert_eq!(carried, expected);
}

#[cfg(unix)]
#[test]
fn plugin_error_is_json_on_tool_run_with_a_nonzero_exit() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "plugin_error_is_json_on_tool_run_with_a_nonzero_exit",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let source = fixture.status_source("errors", "");
    write(
        &source.join(".orbit-plugin/bin/backend.sh"),
        "#!/bin/sh\nprintf '{\"ok\":false,\"error\":{\"code\":\"budget_exceeded\",\"message\":\"wait\",\"retryable\":true,\"detail\":{\"retry_after\":30}}}\\n'\n",
    );
    fixture.add(&source, &[]);
    fixture.run("plugin enable errors");

    let output = fixture
        .command(["tool", "run", "errors.status", "--input", "{}"])
        .env("ORBIT_AGENT_NAME", "codex")
        .output()
        .expect("run plugin tool");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        stderr_json(&output),
        json!({
            "code": "budget_exceeded", "message": "wait", "retryable": true,
            "detail": {"retry_after": 30}
        })
    );
}

#[cfg(unix)]
#[test]
fn derived_plugin_groups_expand_tilde_roots_and_anchor_relative_roots() {
    let fixture = Fixture::new();
    fixture.install_shapes();
    fixture.run("plugin enable shapes");

    for raw in ["~/.orbit", "~//.orbit", ".orbit"] {
        let cwd = if raw == ".orbit" {
            &fixture.home
        } else {
            &fixture.work
        };
        for use_flag in [false, true] {
            let mut command = fixture.orbit();
            command.current_dir(cwd);
            if use_flag {
                command
                    .args(["--root", raw])
                    .env("ORBIT_ROOT", "unused-env-root");
            } else {
                command.env("ORBIT_ROOT", raw);
            }
            let output = command
                .args("shapes recommend roots --explain --format json".split_whitespace())
                .output()
                .expect("explain plugin command under selected root");
            assert!(output.status.success(), "{raw}: {output:?}");
            let explained = stdout_json(&output);
            assert_eq!(explained["tool"], "shapes.recommend");
            assert_eq!(explained["input"]["query"], "roots");
            assert!(!cwd.join("~").exists());
            assert!(!cwd.join("unused-env-root").exists());
        }
    }
}

#[test]
fn a_derived_group_routes_its_input_before_it_opens_a_workspace() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "a_derived_group_routes_its_input_before_it_opens_a_workspace",
    ) {
        return;
    }
    let fixture = Fixture::new();
    fixture.install_shapes();
    fixture.run("plugin enable shapes");
    let outside = fixture._temp.path().join("outside");
    crate::git_repo::init(&outside);
    let from_outside = |line: &str| {
        let mut command = fixture.op(line);
        command.current_dir(&outside);
        command
    };

    // The input's `workspace` picks the workspace from a foreign checkout, and
    // the envelope identity outranks the input's self-reported `model`.
    from_outside(
        r#"shapes recommend --input {"query":"q","workspace":"plugin-cli","model":"grok"}"#,
    )
    .env("ORBIT_AGENT_NAME", "codex")
    .env("ORBIT_AGENT_MODEL", "codex")
    .assert()
    .success();
    let roles: Vec<String> = Connection::open(fixture.home.join(".orbit/orbit.db"))
        .expect("audit database")
        .prepare("SELECT role FROM audit_events WHERE tool_name = 'shapes.recommend'")
        .expect("audit query")
        .query_map([], |row| row.get(0))
        .expect("audit roles")
        .collect::<Result<_, _>>()
        .expect("audit roles");
    assert_eq!(roles, ["codex"]);

    // Under a generation this binary may not write, none of these needs to.
    let _generation = orbit_common::fs::generation::GenerationGuard::acquire(
        &orbit_common::Env::capture(),
        &fixture.home.join(".orbit"),
        &"a".repeat(64),
    )
    .expect("hold foreign generation");
    let explained = from_outside("shapes recommend roots --explain --format json").success_json();
    assert_eq!(explained["input"]["query"], "roots");
    for (line, reported) in [
        ("shapes recommend --input {bad", "invalid JSON input"),
        (
            "shapes recommend --input-file missing.json",
            "cannot read input file",
        ),
        (
            "shapes recommend roots --filters-json {bad",
            "--filters-json",
        ),
    ] {
        from_outside(line)
            .assert()
            .failure()
            .stderr(predicate::str::contains(reported));
    }
}

#[test]
fn a_derived_group_is_the_same_operation_and_result_as_tool_run() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "a_derived_group_is_the_same_operation_and_result_as_tool_run",
    ) {
        return;
    }
    let fixture = Fixture::new();
    // Installed but not enabled: no group, and `orbit shapes` is the
    // ordinary unknown-command error rather than a passthrough.
    fixture.install_shapes();
    let unknown = "unrecognized subcommand";
    fixture
        .refuse("shapes recommend leakage")
        .stderr(predicate::str::contains(unknown));

    fixture.run("plugin enable shapes");

    // `--explain` must not execute the backend that exits 91.
    let explained = fixture
        .op("shapes fail --explain --format json")
        .success_json();
    assert_eq!(explained["tool"], "shapes.fail");
    assert_eq!(
        explained["command"],
        "orbit tool run shapes.fail --input '{}'"
    );

    // `orbit <ns> --help` lists the verbs with the manifest's descriptions.
    fixture
        .run("shapes --help")
        .stdout(predicate::str::contains("recommend"))
        .stdout(predicate::str::contains("Recommend files for a query."))
        .stdout(predicate::str::contains("Rebuild the index."));

    // `orbit --help` lists the group under its own heading.
    fixture
        .run("--help")
        .stdout(predicate::str::contains("Plugins:"))
        .stdout(predicate::str::contains(
            "Every schema shape the CLI mapping covers.",
        ));

    let flags = fixture
        .op(concat!(
            "shapes recommend leakage --max-depth 3 --loud --mode thorough --tags rust ",
            r#"--tags cli --filters-json {"since":"2026-01-01"} --format json"#
        ))
        .success_output();

    let input = json!({
        "query": "leakage",
        "max_depth": 3,
        "loud": true,
        "mode": "thorough",
        "tags": ["rust", "cli"],
        "filters": { "since": "2026-01-01" },
    });
    let via_tool_run = fixture
        .op(&format!(
            "tool run shapes.recommend --input {input} --format json"
        ))
        .success_output();

    assert_eq!(
        stdout_json(&flags),
        stdout_json(&via_tool_run),
        "the derived flags must assemble exactly the input `--input` carries"
    );
    assert_eq!(
        stdout_json(&flags)["echo"]["input"],
        input,
        "the backend received exactly the assembled input"
    );

    // The audited operation is the same row, twice.
    let rows = fixture.audit_rows("shapes.recommend");
    let successes: Vec<_> = rows.iter().filter(|row| row.4 == "success").collect();
    assert!(successes.len() >= 2, "both spellings are audited: {rows:?}");
    assert_eq!(
        successes[0], successes[1],
        "the derived group declares the same operation as `orbit tool run`"
    );
    assert_eq!(successes[0].0, "tool");
    assert_eq!(successes[0].1, "run");
    assert_eq!(successes[0].3, "shapes.recommend");

    // `--input` overrides the flags beside it.
    let overridden = fixture
        .op(r#"shapes recommend ignored --max-depth 9 --input {"query":"explicit"} --format json"#)
        .success_output();
    assert_eq!(
        stdout_json(&overridden)["echo"]["input"],
        json!({ "query": "explicit" })
    );

    // Dry-run reaches the same validation path as `orbit tool run --dry-run`.
    fixture
        .op("shapes maintain --dry-run")
        .assert()
        .success()
        .stdout(predicate::str::contains("shapes.maintain"));

    // A disabled plugin's group disappears again.
    fixture.run("plugin disable shapes");
    fixture
        .refuse("shapes recommend leakage")
        .stderr(predicate::str::contains(unknown));
}

/// Listings show one summary line per plugin group and verb: its first
/// sentence, cut to the listing cap. `--help` keeps the full descriptions, and
/// `orbit plugin show` prints the manifest description unchanged.
#[cfg(unix)]
#[test]
fn plugin_listings_show_one_line_summaries_and_help_keeps_the_full_text() {
    // The longest built-in root row (`orbit --help`, the `automation` row) is
    // the bound a plugin's root row may not exceed.
    const LONGEST_BUILT_IN_ROOT_DESCRIPTION: usize = 68;
    const SECOND_SENTENCE: &str = "belongs to --help only";

    let fixture = Fixture::new();
    let source = fixture.source("verbose");
    write_verbose_plugin(&source);
    fixture.add(&source, &["--enable"]);

    let stdout = |args: &[&str]| -> String {
        let output = fixture.command(args).success_output();
        String::from_utf8(output.stdout).expect("help is UTF-8")
    };

    // Root help (piped, so rows do not wrap): one capped line for the group.
    let root_help = stdout(&["--help"]);
    assert!(
        !root_help.contains(SECOND_SENTENCE),
        "root help printed a plugin's full description:\n{root_help}"
    );
    let row = root_help
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("verbose "))
        .unwrap_or_else(|| panic!("no plugin row in root help:\n{root_help}"))
        .trim();
    assert!(
        row.starts_with("Verbose fixture whose first sentence"),
        "plugin row lost its first sentence: {row}"
    );
    assert!(
        row.chars().count() <= LONGEST_BUILT_IN_ROOT_DESCRIPTION,
        "plugin row is longer than the longest built-in row: {row}"
    );

    // `-h` on the group lists each verb on one summary line.
    let group_short = stdout(&["verbose", "-h"]);
    assert!(
        !group_short.contains(SECOND_SENTENCE),
        "group -h printed a full description:\n{group_short}"
    );
    assert!(
        group_short.lines().any(|line| {
            line.trim_start().starts_with("inspect")
                && line.contains("Inspect one target and report what it finds.")
        }),
        "verb row missing its summary:\n{group_short}"
    );

    // `-h` on a verb shows the summary; `--help` still prints the full text.
    let verb_short = stdout(&["verbose", "inspect", "-h"]);
    assert!(verb_short.contains("Inspect one target and report what it finds."));
    assert!(
        !verb_short.contains(SECOND_SENTENCE),
        "verb -h printed the full description:\n{verb_short}"
    );
    let verb_long = stdout(&["verbose", "inspect", "--help"]);
    assert!(
        verb_long.contains(SECOND_SENTENCE),
        "verb --help dropped the full description:\n{verb_long}"
    );
    let group_long = stdout(&["verbose", "--help"]);
    assert!(
        group_long.contains("Its second sentence belongs to --help only."),
        "group --help dropped the full description:\n{group_long}"
    );

    // The manifest's description is what `orbit plugin show` reports.
    let shown = fixture.run_json("plugin show verbose");
    assert!(
        shown
            .to_string()
            .contains("Its second sentence belongs to --help only."),
        "plugin show lost the manifest description: {shown}"
    );
}

#[test]
fn plugin_option_rows_stay_within_the_line_for_shared_values_and_wide_text() {
    let fixture = Fixture::new();
    let source = fixture.source("widerows");
    write_wide_row_plugin(&source);
    fixture.add(&source, &["--enable"]);

    let output = fixture
        .command(["widerows", "promote", "--help"])
        .success_output();
    let help = String::from_utf8(output.stdout).expect("help is UTF-8");
    let rows: Vec<&str> = help
        .lines()
        .skip_while(|line| *line != "Options:")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .collect();
    let row = |flag: &str| -> &str {
        rows.iter()
            .find(|row| row.trim_start().starts_with(flag))
            .unwrap_or_else(|| panic!("no {flag} row:\n{help}"))
    };

    for flag in ["--source-environment-name ", "--to "] {
        assert!(
            row(flag).ends_with("[see \"--source-environment-name values\"]"),
            "{flag} does not share the earlier heading:\n{help}"
        );
    }
    for flag in ["--label ", "--notice "] {
        assert!(row(flag).ends_with('…'), "{flag} was not cut:\n{help}");
    }
    for row in &rows {
        assert!(row.width() <= 100, "row exceeds 100 columns: {row}\n{help}");
    }
}

#[test]
fn plugin_option_rows_cover_missing_descriptions_and_overlong_names_or_headings() {
    let fixture = Fixture::new();
    let source = fixture.source("rowbounds");
    write_row_bounds_plugin(&source);
    fixture.add(&source, &["--enable"]);

    let output = fixture
        .command(["rowbounds", "deploy", "--help"])
        .success_output();
    let help = String::from_utf8(output.stdout).expect("help is UTF-8");

    let section_rows = |heading: &str| -> Vec<&str> {
        help.lines()
            .skip_while(|line| *line != heading)
            .skip(1)
            .take_while(|line| !line.is_empty())
            .collect()
    };
    let arg_rows = section_rows("Arguments:");
    let opt_rows = section_rows("Options:");
    assert!(!arg_rows.is_empty(), "expected positional row:\n{help}");
    assert!(!opt_rows.is_empty(), "expected option rows:\n{help}");

    for row in arg_rows.iter().chain(opt_rows.iter()) {
        assert!(
            row.width() <= 100,
            "row exceeds 100 columns ({}): {row}\n{help}",
            row.width()
        );
        let trimmed = row.trim_start();
        assert!(
            trimmed.starts_with(['-', '<', '[']),
            "row wrapped onto a continuation line: {row}\n{help}"
        );
        let Some((_, text)) = trimmed.split_once("  ") else {
            panic!("flag has no help text on its line: {row}\n{help}");
        };
        assert!(
            !text.trim().is_empty(),
            "flag has blank help text on its line: {row}\n{help}"
        );
        if let Some((_, rest)) = text.split_once("[see \"") {
            let title = rest
                .split_once("\"]")
                .unwrap_or_else(|| panic!("malformed value reference: {row}\n{help}"))
                .0;
            let heading = format!("{title}:");
            let count = help.lines().filter(|line| *line == heading).count();
            assert_eq!(
                count, 1,
                "expected exactly one `{heading}` heading for {row}:\n{help}"
            );
        }
    }

    let find_row = |rows: &[&str], prefix: &str| -> String {
        (*rows
            .iter()
            .find(|row| row.trim_start().starts_with(prefix))
            .unwrap_or_else(|| panic!("no row starting with {prefix}:\n{help}")))
        .to_string()
    };
    assert!(
        find_row(&arg_rows, "[TARGET]").contains("target"),
        "description-less positional should show fallback text:\n{help}"
    );
    assert!(
        find_row(&opt_rows, "--force-apply").contains("force_apply"),
        "description-less boolean flag should show fallback text:\n{help}"
    );
    assert!(
        find_row(&opt_rows, "--retries").contains("retries"),
        "whitespace-only description should show fallback text:\n{help}"
    );
    let channel_row = find_row(&opt_rows, "--channel");
    assert!(
        channel_row
            .trim_start()
            .split_once("  ")
            .and_then(|(_, text)| text.trim_start().split_once("[values: alpha, beta]"))
            .is_some_and(|(words, _)| !words.trim().is_empty()),
        "description-less enum flag should show fallback text before its values:\n{help}"
    );
    assert!(
        find_row(&opt_rows, "--deployment-target-environment-profile")
            .ends_with("[see \"values 1\"]"),
        "long enum heading should shorten to a compact heading:\n{help}"
    );
    assert!(
        find_row(&opt_rows, "--fallback-profile ").ends_with("[see \"values 1\"]"),
        "shared enum should reuse the compact heading:\n{help}"
    );
    assert!(
        find_row(&opt_rows, "--very-long-second-enum-flag-name").ends_with("[see \"values 2\"]"),
        "second distinct long enum should get its own compact heading:\n{help}"
    );

    // Display truncation must keep the full flag spelling working for parsing.
    let long_flag = concat!(
        "--very-long-plugin-flag-name-that-alone-fills-an-entire-",
        "one-hundred-column-help-row-all-by-itself-0123456789"
    );
    let long_property = concat!(
        "very_long_plugin_flag_name_that_alone_fills_an_entire_",
        "one_hundred_column_help_row_all_by_itself_0123456789"
    );
    let explained = fixture
        .operator_command([
            "rowbounds",
            "deploy",
            long_flag,
            "ok",
            "--explain",
            "--format",
            "json",
        ])
        .success_json();
    assert_eq!(explained["input"][long_property], "ok");
}

#[cfg(unix)]
#[test]
fn unmanaged_cli_can_read_a_plugin_but_cannot_run_its_mutating_tool() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "unmanaged_cli_can_read_a_plugin_but_cannot_run_its_mutating_tool",
    ) {
        return;
    }
    let fixture = Fixture::new();
    fixture.install_shapes();
    fixture.run("plugin enable shapes");
    // Run without a declared agent or operator.
    let bare = |line: &str| {
        let mut command = fixture.command(line.split_whitespace());
        command.env_remove("AGENT_RUN_ID");
        command.output().expect("run plugin tool")
    };

    for args in [
        "shapes recommend cli --format json",
        r#"tool run shapes.recommend --input {"query":"cli"} --format json"#,
    ] {
        let output = bare(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert_eq!(stdout_json(&output)["echo"]["input"]["query"], "cli");
    }

    for args in ["shapes maintain", "tool run shapes.maintain --input {}"] {
        let output = bare(args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("plugin.tool.mutating"), "{stderr}");
        assert!(stderr.contains("operator or runner"), "{stderr}");
        assert!(stderr.contains("local-cli` holding [agent]"), "{stderr}");
    }
}

#[cfg(unix)]
#[test]
fn enable_prints_the_projected_refusal_and_returns_inactive_json() {
    let fixture = Fixture::new();
    let cases = [
        (
            "guarded",
            "  permissions:\n    fs:\n      write: [\"{{plugin_state}}\"]\n",
            "has not granted",
        ),
        (
            "future",
            "  requires:\n    orbit: \">=99.0.0\"\n",
            "requires orbit >=99.0.0",
        ),
    ];

    for (namespace, extra_spec, expected) in cases {
        fixture.install_status(namespace, extra_spec, &[]);

        fixture
            .run(&format!("plugin enable {namespace}"))
            .stdout(predicate::str::contains("Plugin is inactive"))
            .stdout(predicate::str::contains(expected));

        let json = fixture.run_json(&format!("plugin enable {namespace}"));
        assert_eq!(json["status"], "inactive", "{json}");
        assert!(
            json["diagnostic"]
                .as_str()
                .is_some_and(|diagnostic| diagnostic.contains(expected)),
            "{json}"
        );
        let tool = format!("{namespace}.status");
        let preview = fixture
            .op(&format!("tool run {tool} --dry-run --format json"))
            .success_json();
        assert_eq!(preview["policy_allowed"], false, "{preview}");
        assert_eq!(preview["policy_denial_reason"], json["diagnostic"]);
    }
}

#[cfg(unix)]
#[test]
fn enable_warns_when_a_grant_was_not_requested() {
    let fixture = Fixture::new();
    fixture.install_status("plain", "", &[]);

    fixture
        .run("plugin enable plain --grant fs")
        .stdout(predicate::str::contains("warning:"))
        .stdout(predicate::str::contains("grant `fs`"))
        .stdout(predicate::str::contains("does not request"));

    let json = fixture.run_json("plugin enable plain --grant network");
    assert_eq!(json["status"], "active", "{json}");
    assert!(
        json["warnings"][0]
            .as_str()
            .is_some_and(|warning| warning.contains("grant `network`")
                && warning.contains("does not request")),
        "{json}"
    );
}

/// One plugin activity whose allowlist names a tool no installed plugin
/// registers used to fail the whole activity catalog, so every job in the
/// workspace failed at load with `build activity catalog: …` [ORB-21453].
/// The activity is withdrawn alone: enable warns, an unrelated job runs, and
/// only a job that uses the activity is refused, naming it and the tool.
#[cfg(unix)]
#[test]
fn an_activity_naming_an_unregistered_tool_is_withdrawn_alone() {
    let fixture = Fixture::new();
    crate::fixture_crew::configure_sol(&fixture.home.join(".orbit"));
    let source = fixture.source("lonely");
    write_status_plugin(
        &source,
        "lonely",
        "  definitions:\n    activities: [definitions/activities/*.yaml]\n",
    );
    let activities = source.join(".orbit-plugin/definitions/activities");
    std::fs::create_dir_all(&activities).expect("activities dir");
    write(
        &activities.join("draft.yaml"),
        "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: lonely_draft\nspec:\n  \
         type: agent_loop\n  description: Needs a tool from a plugin that is not installed.\n  \
         tools:\n    - absent.fetch\n  input_schema_json:\n    type: object\n  \
         instruction: Fetch.\n",
    );
    fixture.add(&source, &[]);

    let enabled = fixture.run_json("plugin enable lonely");
    assert!(
        enabled["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().filter_map(Value::as_str).any(
                |warning| warning.contains("lonely_draft") && warning.contains("absent.fetch")
            )),
        "enable warns about the unregistered tool: {enabled}"
    );

    let jobs = fixture.work.join(".orbit/resources/jobs");
    std::fs::create_dir_all(&jobs).expect("jobs dir");
    write(
        &jobs.join("unrelated_nap.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: unrelated_nap\nspec:\n  \
         state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        \
         seconds: 0\n      spec:\n        type: deterministic\n        action: sleep\n        \
         config: {}\n",
    );
    write(
        &jobs.join("uses_lonely.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: uses_lonely\nspec:\n  \
         state: enabled\n  kind: workflow\n  steps:\n    - id: draft\n      \
         target: activity:lonely_draft\n",
    );

    let unrelated = fixture
        .command(["run", "job", "unrelated_nap", "--wait", "--json"])
        .output()
        .expect("run unrelated job");
    let unrelated_json = stdout_json(&unrelated);
    assert_eq!(
        unrelated_json["state"],
        "success",
        "an unrelated job still runs: {unrelated_json} {}",
        String::from_utf8_lossy(&unrelated.stderr)
    );

    let refused = fixture
        .command(["run", "job", "uses_lonely", "--wait", "--json"])
        .output()
        .expect("run dependent job");
    let refusal = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        refusal.contains("activity `lonely_draft` is unavailable")
            && refusal.contains("absent.fetch"),
        "the dependent job is refused naming the activity and tool: {refusal}"
    );
}

/// `--grant fs=data --grant fs=cache` used to record `fs=data,cache`. The next
/// process then refused the row: `cache` is not a path continuation, so the
/// plugin could not run even though enable had succeeded.
#[test]
fn enable_records_bare_fs_roots_that_load_as_the_same_roots() {
    let fixture = Fixture::new();
    fixture.install_status(
        "scoped",
        "  permissions:\n    fs:\n      read: [\"{{plugin_state}}\"]\n",
        &[],
    );
    fixture.run("plugin enable scoped --grant fs=data --grant fs=cache");

    let shown = fixture.run_json("plugin show scoped");
    assert_eq!(shown["status"], "active", "{shown}");
    assert!(shown["diagnostic"].is_null(), "{shown}");
    assert_eq!(shown["granted"], json!(["fs=data,./cache"]), "{shown}");
    let permissions = shown["permissions"]
        .as_array()
        .unwrap_or_else(|| panic!("permissions: {shown}"));
    let permission = |grant: &str| {
        permissions
            .iter()
            .find(|row| row["grant"] == grant)
            .unwrap_or_else(|| panic!("{grant} permission row: {shown}"))
    };
    let fs = permission("fs");
    assert_eq!(fs["granted"], true, "{fs}");
    assert_eq!(fs["granted_roots"], json!(["data", "cache"]), "{fs}");
    let network = permission("network");
    assert_eq!(
        network["granted"], false,
        "the stored row must not gain network: {network}"
    );
}

#[cfg(unix)]
#[test]
fn enable_accepts_grants_with_host_scope_and_refuses_workspace_scope() {
    let fixture = Fixture::new();
    fixture.install_status("grantable", "  permissions:\n    network: any\n", &[]);
    fixture.install_status("implicit", "  permissions:\n    network: any\n", &[]);

    // Each route starts from an ungranted plugin, so only its own command can
    // have recorded the grant.
    let ungranted = fixture.run_json("plugin show grantable");
    assert_eq!(ungranted["granted"], json!([]), "{ungranted}");
    let explicit_host = fixture.run_json("plugin enable grantable --scope host --grant network");
    assert_eq!(
        explicit_host["granted"],
        json!(["network"]),
        "{explicit_host}"
    );

    let implicit_host = fixture.run_json("plugin enable implicit --grant network");
    assert_eq!(
        implicit_host["granted"],
        json!(["network"]),
        "{implicit_host}"
    );

    let shown = fixture.run_json("plugin show grantable");
    assert_eq!(shown["granted"], json!(["network"]), "{shown}");

    let unscoped = fixture.run_json("plugin show implicit");
    assert_eq!(unscoped["granted"], json!(["network"]), "{unscoped}");

    // A refused workspace-scope enable has no grant to leave behind.
    fixture.install_status("wsscoped", "  permissions:\n    network: any\n", &[]);
    let workspace = fixture.refuse("plugin enable wsscoped --scope workspace --grant network");
    let message = String::from_utf8_lossy(&workspace.get_output().stderr);
    assert!(message.contains("--grant"), "{message}");
    assert!(message.contains("host scope"), "{message}");
    assert!(
        message.contains("workspace scope never records grants"),
        "{message}"
    );
}

#[test]
fn doctor_exits_non_zero_when_a_plugin_needs_attention() {
    let fixture = Fixture::new();
    fixture.run("plugin doctor").code(0);

    fixture.install_status("future", "  requires:\n    orbit: \">=99.0.0\"\n", &[]);
    fixture.run("plugin enable future");

    fixture
        .refuse("plugin doctor")
        .code(1)
        .stderr(predicate::str::contains("plugin(s) need attention"));
}

/// `--scope workspace` switches the plugin off here only: list/show/doctor
/// report the host state beside the effective one, doctor treats it as a
/// choice rather than a finding, and the derived group refuses with the
/// typed code instead of "unknown command".
#[cfg(unix)]
#[test]
fn a_workspace_disable_is_reported_and_refuses_cli_dry_run_with_typed_code() {
    let fixture = Fixture::new();
    fixture.install_status("switch", "", &["--enable"]);
    fixture.run("plugin disable switch --scope workspace");

    let listed = fixture.run_json("plugin list");
    let shown = fixture.run_json("plugin show switch");
    let row = listed
        .as_array()
        .expect("plugin rows")
        .iter()
        .find(|row| row["name"] == "switch")
        .expect("the plugin's row");
    for record in [row, &shown] {
        assert_eq!(record["status"], "disabled", "{record}");
        assert_eq!(record["host_enabled"], true, "{record}");
        assert_eq!(record["workspace_toggle"], false, "{record}");
        assert_eq!(record["disabled_by"], "workspace", "{record}");
    }

    // A switched-off plugin is not a finding, so doctor exits 0.
    let doctor = fixture.run_json("plugin doctor");
    let finding = doctor
        .as_array()
        .expect("doctor rows")
        .iter()
        .find(|row| row["plugin"] == "switch")
        .expect("a doctor row for the plugin");
    assert_eq!(finding["intentional"], true, "{finding}");

    for (case, args) in [
        ("derived", "switch status"),
        ("tool run", "tool run switch.status"),
        ("dry run", "tool run switch.status --dry-run"),
    ] {
        use std::io::Write as _;
        writeln!(std::io::stderr(), "workspace disable: {case}").expect("case identity");
        let refused = fixture
            .op(&format!("--format json {args}"))
            .assert()
            .failure();
        let error = stderr_json(refused.get_output());
        assert_eq!(
            error["code"], "plugin_disabled_in_workspace",
            "{case}: {error}"
        );
    }

    // A host disable leaves nothing for a workspace enable to widen.
    fixture.run("plugin disable switch");
    let refused = fixture.refuse("--format json plugin enable switch --scope workspace");
    let error = stderr_json(refused.get_output());
    assert_eq!(error["code"], "plugin_disabled_on_host", "{error}");
}

#[test]
fn plugin_inspection_from_unregistered_cwd_creates_no_files() {
    let fixture = Fixture::new();
    let scratch = fixture._temp.path().join("scratch");
    std::fs::create_dir(&scratch).expect("create unregistered cwd");
    let entries = || std::fs::read_dir(&scratch).expect("inspect cwd").count();
    let source = fixture.status_source("sample", "");
    let source_arg = source.to_str().expect("utf8 source");
    fixture.success(["plugin", "add", source_arg, "--enable"]);

    for args in [
        vec!["plugin", "list"],
        vec!["plugin", "validate", source_arg],
        vec!["plugin", "show", "sample"],
        vec!["plugin", "doctor"],
    ] {
        fixture
            .command(&args)
            .current_dir(&scratch)
            .assert()
            .success();
        assert_eq!(
            entries(),
            0,
            "{args:?} created files in an unregistered cwd"
        );
    }

    let rendered = fixture
        .command([
            "plugin", "validate", source_arg, "--render", "--format", "json",
        ])
        .current_dir(&scratch)
        .success_json();
    assert_eq!(
        rendered["rendered"]["workspace"],
        fixture.home.join(".orbit").to_string_lossy().as_ref()
    );
    assert_eq!(
        entries(),
        0,
        "plugin validate --render created files in an unregistered cwd"
    );
}

#[test]
fn plugin_validate_warns_when_timeout_exceeds_the_host_ceiling() {
    let fixture = Fixture::new();
    let source = fixture.status_source("timeout", "");
    edit_manifest(&source, |text| {
        let command = "    command: bin/backend.sh\n";
        text.replace(command, &format!("{command}    timeout_ms: 300000\n"))
    });
    let source_arg = source.to_str().expect("utf8 source");
    let boundary = fixture.success(["plugin", "validate", source_arg]);
    let boundary = String::from_utf8_lossy(&boundary.get_output().stdout).into_owned();
    assert!(
        !boundary.contains("backend.timeout_ms"),
        "the host ceiling itself should not warn: {boundary}"
    );

    edit_manifest(&source, |text| {
        text.replace("timeout_ms: 300000", "timeout_ms: 300001")
    });
    let text = fixture.success(["plugin", "validate", source_arg]);
    let text = String::from_utf8_lossy(&text.get_output().stdout);
    assert!(
        text.contains("PLUGIN_TIMEOUT_CEILING_MS") && text.contains("300000 ms"),
        "text output must name the host ceiling: {text}"
    );

    let json = fixture.json(["plugin", "validate", source_arg]);
    let warnings = json["warnings"].as_array().expect("warnings");
    assert!(
        warnings.iter().filter_map(Value::as_str).any(|warning| {
            warning.contains("PLUGIN_TIMEOUT_CEILING_MS") && warning.contains("300000 ms")
        }),
        "JSON warnings must name the host ceiling: {json}"
    );
}

#[test]
fn scaffold_defaults_to_the_current_directory_and_honors_explicit_dir() {
    let fixture = Fixture::new();
    let scratch = fixture._temp.path().join("scratch");
    std::fs::create_dir(&scratch).expect("create unregistered cwd");

    fixture
        .command(["plugin", "scaffold", "local"])
        .current_dir(&scratch)
        .assert()
        .success();
    assert!(scratch.join("local/.orbit-plugin/plugin.yaml").is_file());
    assert!(!scratch.join(".orbit").exists());
    assert!(!fixture.home.join(".orbit/scaffold/local").exists());

    let explicit = fixture.source("explicit");
    fixture
        .command(["plugin", "scaffold", "explicit", "--dir"])
        .arg(&explicit)
        .current_dir(&scratch)
        .assert()
        .success();
    assert!(explicit.join(".orbit-plugin/plugin.yaml").is_file());
    assert!(!scratch.join("explicit").exists());
    assert!(!scratch.join(".orbit").exists());
}

/// `orbit plugin scaffold` tells operators to run `add <dir> --enable`; that
/// one-step path used to report only the install summary and drop the seeded
/// auto-task, skill link and warnings `orbit plugin enable` reports for the
/// identical enable [ORB-12807].
#[cfg(unix)]
#[test]
fn add_enable_renders_the_seeded_skill_and_warning_report_like_enable() {
    let fixture = Fixture::new();
    let source = fixture.scaffold("demo");
    let source_arg = source.to_str().expect("utf8 source");

    fixture
        .success(["plugin", "add", source_arg, "--enable"])
        .stdout(predicate::str::contains("auto_task demo-review created"))
        .stdout(predicate::str::contains(
            "Seeded schedules are disabled; review one, then set `enabled: true` to run it.",
        ))
        .stdout(predicate::str::contains("skill demo-demo linked at"));

    let json = fixture.json(["plugin", "add", source_arg, "--enable", "--force"]);
    assert_eq!(json["seeded"][0]["name"], "demo-review", "{json}");
    assert_eq!(json["seeded"][0]["kind"], "auto_task", "{json}");
    assert!(
        json["skills"]
            .as_array()
            .is_some_and(|skills| skills.iter().any(|skill| skill["skill_id"] == "demo-demo")),
        "{json}"
    );
    assert_eq!(json["warnings"], serde_json::json!([]), "{json}");
}

#[cfg(unix)]
#[test]
fn overridden_root_enable_and_sync_keep_skill_links_out_of_home() {
    for (root_relative, sync) in [
        ("isolated/orbit-root", false),
        ("job/.orbit/tmp/jrun-test/orbit-root2", true),
    ] {
        let fixture = Fixture::new();
        let source = fixture.scaffold("demo");
        let source_arg = source.to_str().expect("utf8 source");

        let selected_root = fixture._temp.path().join(root_relative);
        let root_arg = selected_root.to_str().expect("utf8 selected root");
        let discovery_base = selected_root.parent().expect("selected root parent");
        let home_skills =
            [".agents", ".claude"].map(|provider| fixture.home.join(provider).join("skills"));
        let listing = |path: &Path| path.exists().then(|| tree_listing(path));
        let home_before = home_skills.clone().map(|path| listing(&path));

        fixture.success([
            "--root",
            root_arg,
            "init",
            "--non-interactive",
            "--machine-name",
            "isolated-root-host",
            "--task-prefix",
            "ISO",
        ]);
        fixture.success([
            "--root",
            root_arg,
            "workspace",
            "init",
            "--name",
            "isolated-plugin",
        ]);

        let action_output = if sync {
            write(
                &selected_root.join("plugins.yaml"),
                &format!(
                    "schemaVersion: 1\nplugins:\n  - name: demo\n    source: {}\n    enabled: true\n",
                    source.display()
                ),
            );
            fixture
                .command(["--root", root_arg, "plugin", "sync"])
                .output()
                .expect("sync pinned plugin")
        } else {
            fixture.success(["--root", root_arg, "plugin", "add", source_arg]);
            fixture
                .command(["--root", root_arg, "plugin", "enable", "demo"])
                .output()
                .expect("enable installed plugin")
        };
        assert!(action_output.status.success(), "{action_output:?}");

        let expected_target = selected_root.join("plugins/demo/0.1.0/skills/demo");
        for provider in [".agents", ".claude"] {
            let link = discovery_base.join(provider).join("skills/demo-demo");
            assert!(
                std::fs::symlink_metadata(&link)
                    .is_ok_and(|metadata| metadata.file_type().is_symlink()),
                "plugin skill must link beside {root_relative} at {}; output: {action_output:?}",
                link.display(),
            );
            assert_eq!(
                std::fs::read_link(&link).expect("read plugin skill link"),
                expected_target
            );
        }
        for (path, before) in home_skills.iter().zip(home_before) {
            assert_eq!(
                listing(path),
                before,
                "plugin must not write under HOME at {}",
                path.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn rendered_validation_redacts_credentials_without_changing_backend_environment() {
    let fixture = Fixture::new();
    let source = fixture.source("redaction");
    let source_arg = source.to_str().expect("utf8 source");
    let [token, password] = CREDENTIALS.map(|(name, _)| name);
    let admitted = [token, password, "SERVICE_REGION", "SERVICE_ECHO"];
    admit_service_env(&fixture, &admitted);
    write_status_plugin(
        &source,
        "redaction",
        &format!("  permissions:\n    env_pass: [{}]\n", admitted.join(", ")),
    );
    // This fixture checks environment delivery, independent of kernel sandbox
    // availability, and explicitly grants the opt-out before calling it.
    without_sandbox(&source);
    let marker = fixture.work.join("backend-ran");
    write(
        &source.join(".orbit-plugin/bin/backend.sh"),
        &format!(
            "#!/bin/sh\n: > \"$ORBIT_WORKSPACE_ROOT/backend-ran\"\n\
             if [ \"$SERVICE_API_TOKEN\" = '{}' ] && [ \"$SERVICE_PASSWORD\" = '{}' ] \
             && [ \"$SERVICE_REGION\" = 'fixture-east' ] && [ \"$SERVICE_ECHO\" = '{}' ]; then\n\
             printf '{{\"ok\":true,\"output\":{{\"credentials_intact\":true}}}}\\n'\n\
             else\n\
             printf '{{\"ok\":true,\"output\":{{\"credentials_intact\":false}}}}\\n'\n\
             fi\n",
            CREDENTIALS[0].1, CREDENTIALS[1].1, CREDENTIALS[0].1,
        ),
    );
    let workspace = fixture.work.to_str().expect("utf8 workspace");
    for format in ["plain", "json"] {
        let rendered = render_plugin_source(&fixture, &source, None, workspace, format);
        let redacted = ["SERVICE_API_TOKEN", "SERVICE_PASSWORD", "SERVICE_ECHO"];
        if format == "json" {
            let rendered = stdout_json(&rendered);
            let profile = &rendered["rendered"];
            assert_eq!(profile["workspace"], workspace);
            assert_eq!(profile["network"], "none");
            assert_eq!(profile["unsandboxed"], true);
            assert!(
                profile["read"]
                    .as_array()
                    .is_some_and(|read| !read.is_empty())
            );
            let environment = &profile["environments"][0];
            assert_eq!(environment["tool"], "redaction.status");
            let variables = &environment["variables"];
            for name in redacted {
                assert_eq!(variables[name], "[REDACTED_ENV]", "{name}");
            }
            assert_eq!(variables["SERVICE_REGION"], "fixture-east");
            assert_eq!(variables["ORBIT_WORKSPACE_ROOT"], workspace);
        } else {
            assert_plain_render(&rendered, workspace, &redacted);
        }
        assert!(!marker.exists(), "validation must not execute the backend");
    }

    fixture.success([
        "plugin",
        "add",
        source_arg,
        "--enable",
        "--grant",
        "env_pass",
        "--grant",
        "unsandboxed",
    ]);
    let called = fixture
        .orbit_as_operator()
        .envs(CREDENTIALS)
        .env("SERVICE_REGION", "fixture-east")
        .env("SERVICE_ECHO", CREDENTIALS[0].1)
        .args(["redaction", "status", "--format", "json"])
        .success_output();
    assert_eq!(stdout_json(&called)["credentials_intact"], true);
    assert!(marker.exists(), "the actual call must execute the backend");
}

/// `orbit plugin validate <source> --render` projects a speculative backend for
/// the source namespace. That projection must not create, repoint or prune the
/// program links an installed backend's `PATH` already names, including when
/// the source resolves the same program to another file or drops
/// `requires.programs`.
#[cfg(unix)]
#[test]
fn rendered_validation_keeps_installed_program_links() {
    let fixture = Fixture::new();
    let inherited_path = std::env::var("PATH").unwrap_or_default();
    let installed_bin = fixture.home.join("bin-installed");
    let alternate_bin = fixture.home.join("bin-alternate");
    let installed_program = installed_bin.join("keptprog");
    let alternate_program = alternate_bin.join("keptprog");
    write_executable(&installed_program, "#!/bin/sh\nprintf 'kept-program\\n'\n");
    write_executable(
        &alternate_program,
        "#!/bin/sh\nprintf 'alternate-program\\n'\n",
    );
    let recorded = installed_program
        .canonicalize()
        .expect("canonical recorded program");
    let alternate = alternate_program
        .canonicalize()
        .expect("canonical alternate program");
    assert_ne!(
        recorded, alternate,
        "the two program files must be distinct so a repoint is observable"
    );
    let install_path = format!("{}:{inherited_path}", installed_bin.display());
    let alternate_path = format!("{}:{inherited_path}", alternate_bin.display());

    let source = fixture.source("linkkeep");
    let source_arg = source.to_str().expect("utf8 source");
    write_status_plugin(
        &source,
        "linkkeep",
        "  requires:\n    programs: [keptprog]\n",
    );
    without_sandbox(&source);
    fixture
        .command([
            "plugin",
            "add",
            source_arg,
            "--enable",
            "--grant",
            "unsandboxed",
        ])
        .env("PATH", &install_path)
        .assert()
        .success();
    fixture
        .op("linkkeep status --format json")
        .env("PATH", &install_path)
        .assert()
        .success();

    let link = fixture
        .home
        .join(".orbit/plugins/.programs/linkkeep/keptprog");
    assert_installed_program_unchanged(&link, &recorded);

    let [token, password] = CREDENTIALS.map(|(name, _)| name);
    admit_service_env(&fixture, &[token, password, "SERVICE_REGION"]);
    let workspace = fixture.work.to_str().expect("utf8 workspace");
    let retarget = fixture.home.join("plugin-sources/linkkeep-retarget");
    let dropped = fixture.home.join("plugin-sources/linkkeep-dropped");
    let retarget_marker = fixture.home.join("retarget-backend-ran");
    let dropped_marker = fixture.home.join("dropped-backend-ran");
    write_rendered_program_source(
        &retarget,
        "  requires:\n    programs: [keptprog]\n  permissions:\n    env_pass: [SERVICE_API_TOKEN, SERVICE_PASSWORD, SERVICE_REGION]\n",
        &retarget_marker,
    );
    write_rendered_program_source(
        &dropped,
        "  permissions:\n    env_pass: [SERVICE_API_TOKEN, SERVICE_PASSWORD, SERVICE_REGION]\n",
        &dropped_marker,
    );

    for (source, marker, programs_on_path) in [
        (&retarget, &retarget_marker, true),
        (&dropped, &dropped_marker, false),
    ] {
        for format in ["plain", "json"] {
            let rendered =
                render_plugin_source(&fixture, source, Some(&alternate_path), workspace, format);
            if format == "json" {
                let rendered = stdout_json(&rendered);
                assert_rendered_program_environment(&rendered, workspace, &link, programs_on_path);
            } else {
                assert_plain_render(
                    &rendered,
                    workspace,
                    &["SERVICE_API_TOKEN", "SERVICE_PASSWORD"],
                );
                let text = String::from_utf8_lossy(&rendered.stdout);
                assert!(text.contains("ORBIT_PLUGIN=linkkeep"), "{text}");
                let path_line = text
                    .lines()
                    .find(|line| line.trim_start().starts_with("PATH="))
                    .unwrap_or_else(|| panic!("plain render must show PATH: {text}"));
                assert_rendered_path(path_line, &link, programs_on_path);
            }
            assert!(
                !marker.exists(),
                "rendered validation must not execute the alternate backend"
            );
        }
        assert_installed_program_unchanged(&link, &recorded);
    }
}

#[cfg(unix)]
#[test]
fn scaffold_validate_test_and_install_run_end_to_end() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "scaffold_validate_test_and_install_run_end_to_end",
    ) {
        return;
    }
    let fixture = Fixture::new();
    // Installation refuses sources inside a workspace repository, so this
    // end-to-end install exercises the explicit external destination.
    let root = fixture.source("demo");
    let root_arg = root.to_str().expect("utf8 path").to_string();

    let scaffold = fixture
        .command(["plugin", "scaffold", "demo", "--dir", &root_arg])
        .success_output();
    let scaffold_stdout = String::from_utf8_lossy(&scaffold.stdout);
    assert!(scaffold_stdout.contains("plugin.yaml"), "{scaffold_stdout}");
    assert!(root.join(".orbit-plugin/plugin.yaml").is_file());

    let rendered = fixture
        .command(["plugin", "validate", &root_arg, "--render", "--workspace"])
        .arg(&fixture.work)
        .args(["--format", "json"])
        .success_json();
    let canonical_workspace = fixture
        .work
        .canonicalize()
        .expect("canonical workspace")
        .to_string_lossy()
        .into_owned();
    assert_eq!(rendered["rendered"]["workspace"], canonical_workspace);
    assert_eq!(rendered["rendered"]["network"], "none");
    assert_eq!(
        rendered["rendered"]["environments"][0]["variables"]["ORBIT_WORKSPACE_ROOT"],
        canonical_workspace
    );

    // Exercise template substitution in both input and output plus the
    // structured error expectation through the public CLI.
    let backend = root.join(".orbit-plugin/bin/backend.py");
    let backend_text = std::fs::read_to_string(&backend).expect("read scaffold backend");
    write(
        &backend,
        &backend_text.replace(
            "    return {\n",
            "    if payload.get(\"subject\") == \"fail\":\n        raise ValueError(\"requested failure\")\n    return {\n",
        ),
    );
    let golden = root.join(".orbit-plugin/tests/conformance/status.yaml");
    let golden_text = std::fs::read_to_string(&golden).expect("read scaffold golden");
    write(
        &golden,
        &format!(
            "{golden_text}  - name: status_renders_workspace\n    tool: status\n    input:\n      subject: \"{{{{workspace}}}}\"\n    expect:\n      output:\n        plugin: demo\n        status: ready\n        subject: \"{{{{workspace}}}}\"\n  - name: status_reports_backend_error\n    tool: status\n    input:\n      subject: fail\n    expect:\n      error:\n        code: backend_error\n"
        ),
    );

    // Paste every command scaffold printed into `/bin/sh`, as a user does, with
    // `orbit` resolving to this build. The shell decides each argv, so the
    // spaced source directory must reach `validate`, `add` and `test` as one
    // argument. The fixture root always contains a space, so this stays honest.
    assert!(root_arg.contains(' '), "{root_arg}");
    let shim_dir = fixture._temp.path().join("bin");
    std::fs::create_dir_all(&shim_dir).expect("shim directory");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_orbit"), shim_dir.join("orbit"))
        .expect("link orbit onto PATH");
    let path = format!(
        "{}:{}",
        shim_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let printed_steps: Vec<&str> = scaffold_stdout
        .lines()
        .filter(|line| line.starts_with("  orbit "))
        .map(str::trim_start)
        .collect();
    assert_eq!(printed_steps.len(), 4, "{scaffold_stdout}");
    for step in printed_steps {
        let mut command = fixture.pinned(assert_cmd::Command::new("/bin/sh"));
        command.arg("-c").arg(step).env("PATH", &path);
        if step.starts_with("orbit demo status") {
            command.env("ORBIT_OPERATOR", "1");
        }
        command.assert().success();
    }

    // The certification the passing run recorded is what `plugin show`
    // prints back.
    let shown = fixture.run_json("plugin show demo");
    assert_eq!(
        shown["certified_orbit_version"],
        Value::String(env!("CARGO_PKG_VERSION").to_string())
    );

    // The scaffolded plugin is callable through its derived group.
    let called = fixture
        .op("demo status conformance --format json")
        .success_json();
    assert_eq!(called["subject"], "conformance");

    // A deliberately wrong expectation fails, naming the test.
    let contents = std::fs::read_to_string(&golden).expect("read the golden");
    write(
        &golden,
        &contents.replace("status: ready", "status: broken"),
    );
    fixture
        .command(["plugin", "test", &root_arg])
        .assert()
        .failure()
        .stdout(predicate::str::contains("status_reports_ready"))
        .stdout(predicate::str::contains("failed"));
    // The audit row names the failing case instead of recording a bare exit 1.
    let assert_failure_row = |case: &str| {
        let row = latest_plugin_test_row(&fixture);
        assert_eq!(row["status"], "failure", "{row}");
        assert_eq!(row["exit_code"], 1, "{row}");
        let failure = row["error_message"].as_str().unwrap_or_default();
        assert!(failure.contains(case), "{row}");
        assert_eq!(
            orbit_types::telemetry::incident::classify_failure(
                "plugin test",
                orbit_types::telemetry::AuditEventStatus::Failure,
                Some(failure),
            ),
            orbit_types::telemetry::incident::FailureClass::Unexpected
        );
    };
    assert_failure_row("status_reports_ready");

    let broken = std::fs::read_to_string(&golden).expect("read broken golden");
    let marker_name = "missing input returns not found";
    write(
        &golden,
        &broken.replace("status_reports_ready", marker_name),
    );
    let marker_run = fixture
        .command(["plugin", "test", &root_arg])
        .assert()
        .failure();
    assert_eq!(marker_run.get_output().status.code(), Some(1));
    assert_failure_row(marker_name);
    write(&golden, &broken);

    fixture
        .success([
            "plugin",
            "test",
            &root_arg,
            "--case",
            "status_reports_ready",
            "--update-goldens",
        ])
        .stdout(predicate::str::contains("updated"));
    // A passing suite audits as success with no failure message.
    let passed_row = latest_plugin_test_row(&fixture);
    assert_eq!(passed_row["status"], "success", "{passed_row}");
    assert_eq!(passed_row["exit_code"], 0, "{passed_row}");
    assert!(passed_row["error_message"].is_null(), "{passed_row}");
    let updated = std::fs::read_to_string(&golden).expect("read updated golden");
    assert!(updated.contains("status: ready"), "{updated}");

    // Filtering one case ignores a deliberately broken sibling and does not
    // claim that the full suite was certified.
    write(
        &golden,
        &updated.replacen("subject: conformance", "subject: still-broken", 1),
    );
    let filtered = fixture
        .command([
            "plugin",
            "test",
            &root_arg,
            "--case",
            "status_reports_ready",
            "--json",
        ])
        .success_json();
    assert_eq!(filtered["passed"], true, "{filtered}");
    assert_eq!(filtered["certified"], false, "{filtered}");
    let results = filtered["results"]
        .as_array()
        .unwrap_or_else(|| panic!("results array: {filtered}"));
    assert_eq!(results.len(), 1, "{filtered}");
    assert_eq!(results[0]["name"], "status_reports_ready", "{filtered}");
    assert_eq!(results[0]["passed"], true, "{filtered}");
}

#[cfg(unix)]
#[test]
fn remove_requires_confirmation_unlinks_skills_and_renders_json() {
    let fixture = Fixture::new();
    let source = fixture.scaffold("demo");
    let source_arg = source.to_str().expect("utf8 source");
    let added = fixture.json(["plugin", "add", source_arg, "--enable"]);
    let install_path = Path::new(added["install_path"].as_str().expect("install_path string"));
    let state_dir = fixture.home.join(".orbit/state/plugins/demo");
    std::fs::create_dir_all(&state_dir).expect("plugin state");
    std::fs::write(state_dir.join("keep.txt"), "retained").expect("plugin state sentinel");
    let link_roots = [".agents", ".claude"].map(|dir| fixture.home.join(dir).join("skills"));
    for root in &link_roots {
        assert!(
            std::fs::symlink_metadata(root.join("demo-demo"))
                .expect("plugin skill link")
                .file_type()
                .is_symlink(),
            "add --enable must link the scaffolded skill into {}",
            root.display()
        );
    }

    fixture
        .refuse("plugin remove demo")
        .stderr(predicate::str::contains("pass --confirm to proceed"));

    let removed = fixture.run_json("plugin remove demo --yes");
    assert_eq!(removed["name"], "demo");
    assert_eq!(removed["removed"], true);
    assert_eq!(removed["plugin_data_retained"], true);
    assert_eq!(removed["plugin_state_removed"], false);
    assert_eq!(
        removed["plugin_state_path"],
        state_dir.to_string_lossy().as_ref()
    );
    assert_eq!(
        std::fs::read_to_string(state_dir.join("keep.txt")).expect("state retained"),
        "retained"
    );
    for root in &link_roots {
        assert!(
            std::fs::symlink_metadata(root.join("demo-demo")).is_err(),
            "remove must not leave a demo-* link in {}",
            root.display()
        );
    }

    // Reproduce the legacy leftover before reinstalling. Its target is in the
    // same namespace's install family but names an absent prior version.
    let previous_skill = install_path
        .parent()
        .expect("plugin install family")
        .join("0.0.0/skills/demo");
    for root in &link_roots {
        std::os::unix::fs::symlink(&previous_skill, root.join("demo-demo"))
            .expect("create dangling plugin-owned link");
    }

    fixture.success(["plugin", "add", source_arg, "--enable"]);
    for root in &link_roots {
        assert_eq!(
            root.join("demo-demo")
                .canonicalize()
                .expect("relinked skill resolves"),
            install_path
                .join("skills/demo")
                .canonicalize()
                .expect("reinstalled skill resolves"),
            "re-add must replace the dangling plugin-owned link in {}",
            root.display()
        );
    }

    fixture.run("plugin remove demo --yes");
}

#[test]
fn remove_prints_retained_state_path_and_purge_removes_only_that_state() {
    for purge_state in [false, true] {
        let fixture = Fixture::new();
        let source = fixture.scaffold("demo");
        let source_arg = source.to_str().expect("utf8 source");
        fixture.success(["plugin", "add", source_arg]);
        let state_dir = fixture.home.join(".orbit/state/plugins/demo");
        let other_state = fixture.home.join(".orbit/state/plugins/other");
        let outside = fixture.home.join("notes");
        for dir in [&state_dir, &other_state, &outside] {
            std::fs::create_dir_all(dir).expect("create sentinel tree");
            write(&dir.join("keep.txt"), "keep");
        }

        let purge = if purge_state { " --purge-state" } else { "" };
        let output = fixture.run(&format!("plugin remove demo --yes{purge}"));
        let stdout = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
        assert!(
            stdout.contains(&state_dir.display().to_string()),
            "{stdout}"
        );
        assert!(
            stdout.contains(if purge_state {
                "was removed"
            } else {
                "retained at"
            }),
            "{stdout}"
        );
        assert_eq!(state_dir.exists(), !purge_state);
        for dir in [&other_state, &outside] {
            assert_eq!(
                std::fs::read_to_string(dir.join("keep.txt")).expect("sentinel survives"),
                "keep"
            );
        }
    }
}

/// A backend that can write `orbit.db` can point its own row anywhere, and the
/// loader's refusal used to recommend `orbit plugin remove`, which deleted
/// whatever the row named. Run against the real binary and a real home: the
/// three verbs that touch the recorded tree refuse, the unrelated directory
/// survives, and the record-only removal the refusal recommends clears the row
/// without touching it [ORB-12800].
#[cfg(unix)]
#[test]
fn lifecycle_verbs_refuse_a_relocated_row_and_record_only_clears_it() {
    let fixture = Fixture::new();
    let source = fixture.source("demo");
    let source_arg = source.to_str().expect("utf8 source").to_string();
    fixture.success(["plugin", "scaffold", "demo", "--dir", &source_arg]);
    fixture.success(["plugin", "add", &source_arg, "--enable"]);

    // An operator directory Orbit never installed into, with a file that has
    // to be there afterwards.
    let sentinel = fixture.home.join("notes");
    std::fs::create_dir_all(&sentinel).expect("create the sentinel tree");
    let keep = sentinel.join("keep.txt");
    std::fs::write(&keep, "operator data").expect("write the sentinel file");
    let sentinel_arg = sentinel.to_str().expect("utf8 sentinel").to_string();

    let connection =
        Connection::open(fixture.home.join(".orbit/orbit.db")).expect("open the store");
    connection
        .execute(
            "UPDATE plugins SET install_path = ?1 WHERE name = 'demo'",
            [&sentinel_arg],
        )
        .expect("the row write succeeds; the commands are what refuse it");
    drop(connection);

    let expected = fixture
        .home
        .join(".orbit/plugins/demo")
        .to_str()
        .expect("utf8 install root")
        .to_string();
    for args in [
        "plugin remove demo --yes",
        "plugin enable demo",
        "plugin disable demo",
    ] {
        fixture
            .refuse(args)
            .stderr(predicate::str::contains(sentinel_arg.clone()))
            .stderr(predicate::str::contains(expected.clone()))
            .stderr(predicate::str::contains("--record-only"));
        assert_eq!(
            std::fs::read_to_string(&keep).expect("the sentinel file survives"),
            "operator data",
            "`orbit {args}` deleted a tree this host never installed"
        );
    }

    // The refusals left the row, so the command they recommend still has
    // something to clear.
    let removed = fixture.run_json("plugin remove demo --yes --record-only");
    assert_eq!(removed["record_only"], true);
    assert_eq!(removed["install_removed"], false);
    assert_eq!(
        std::fs::read_to_string(&keep).expect("the sentinel file survives the recovery"),
        "operator data"
    );
    fixture.refuse("plugin show demo");
}

/// The supported shape for a Python exec backend with third-party
/// dependencies: a committed `uv.lock`, and a `uv run --frozen` shim that
/// keeps the environment, uv's cache and interpreters under
/// `{{plugin_state}}`. Certified under the sandbox, installed through the
/// symlink walk, and re-synced by `plugin upgrade` after a lockfile change.
/// The manifest requests `network: none`, so the sandbox itself proves the
/// dependency came from the wheel inside the plugin tree and not an index.
#[cfg(unix)]
#[test]
fn a_uv_locked_python_backend_runs_from_plugin_state_and_follows_a_lockfile_upgrade() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "a_uv_locked_python_backend_runs_from_plugin_state_and_follows_a_lockfile_upgrade",
    ) {
        return;
    }
    let fixture = Fixture::new();
    // The fixture is a plugin root; this source is that `.orbit-plugin/`.
    let source = fixture.source("uvdemo").join(".orbit-plugin");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../orbit-tools/tests/fixtures/plugins/uv-example"),
        &source,
    );
    let source_arg = source.to_str().expect("utf8 source").to_string();
    let shipped = tree_listing(&source);

    fixture
        .success(["plugin", "test", &source_arg])
        .stdout(predicate::str::contains("1 of 1"));
    assert_eq!(
        tree_listing(&source),
        shipped,
        "the conformance run must build nothing inside the plugin root"
    );

    fixture.success(["plugin", "add", &source_arg, "--enable", "--grant", "fs"]);
    let call = || fixture.op("uvdemo status --format json").success_json();
    let first = call();
    assert_eq!(first["dependency_version"], "1.0.0", "{first}");
    assert_eq!(first["environment_in_plugin_state"], true, "{first}");
    assert_eq!(first["cache_in_plugin_state"], true, "{first}");
    let install_root = fixture.home.join(".orbit/plugins/uvdemo/0.1.0");
    assert_eq!(
        tree_listing(&install_root),
        shipped,
        "the installed tree holds no environment, bytecode or cache"
    );
    assert!(
        fixture
            .home
            .join(".orbit/state/plugins/uvdemo/venv")
            .is_dir(),
        "the environment lives in the plugin's state directory"
    );

    // An author moves the dependency to 2.0.0 and relocks, offline against
    // the wheel the tree already carries; the manifest itself is unchanged.
    let pyproject = source.join("pyproject.toml");
    let text = std::fs::read_to_string(&pyproject).expect("read pyproject");
    std::fs::write(
        &pyproject,
        text.replace("fixture_dep-1.0.0-py3", "fixture_dep-2.0.0-py3"),
    )
    .expect("write pyproject");
    let relock = std::process::Command::new("uv")
        .args(["lock", "--offline", "--quiet"])
        .current_dir(&source)
        .env("UV_CACHE_DIR", fixture.home.join("author-uv-cache"))
        .output()
        .expect("run uv lock");
    assert!(relock.status.success(), "{relock:?}");

    fixture.success(["plugin", "upgrade", "uvdemo", &source_arg]);
    let upgraded = call();
    assert_eq!(
        upgraded["dependency_version"], "2.0.0",
        "the first call after the upgrade runs against the new lock, not the old environment: \
         {upgraded}"
    );
    assert_eq!(upgraded["environment_in_plugin_state"], true, "{upgraded}");
    assert_eq!(tree_listing(&install_root), tree_listing(&source));
}

#[cfg(unix)]
#[test]
fn migrate_legacy_sidecars_through_cli_preserves_sources_and_refuses_overwrite() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let legacy = fixture.source("legacy-input");
    std::fs::create_dir_all(&legacy).unwrap();
    let backend = legacy.join("legacy-backend");
    let backend_bytes = b"#!/bin/sh\nprintf '{\"ok\":true}\\n'\n";
    std::fs::write(&backend, backend_bytes).unwrap();
    std::fs::set_permissions(&backend, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sidecar = legacy.join("legacy-status.orbit-tool.yaml");
    let sidecar_bytes =
        "schemaVersion: 1\nname: legacy.status\ndescription: Local status.\nparameters: []\n";
    std::fs::write(&sidecar, sidecar_bytes).unwrap();
    let binary = backend.to_str().unwrap();
    let printed = || fixture.json(["plugin", "migrate", binary]);
    let first = printed();
    assert_eq!(first["path"], Value::Null);
    assert_eq!(printed(), first, "print-only migration is deterministic");
    assert!(!legacy.join(".orbit-plugin").exists());
    assert_eq!(std::fs::read(&backend).unwrap(), backend_bytes);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), sidecar_bytes);

    let destination = fixture.source("migrated");
    let destination_arg = destination.to_str().unwrap();
    let args = [
        "plugin",
        "migrate",
        binary,
        "--out-dir",
        destination_arg,
        "--version",
        "0.2.0",
        "--format",
        "json",
    ];
    let migrated = fixture.command(args).success_json();
    let root = destination.join(".orbit-plugin");
    let manifest = root.join("plugin.yaml");
    assert_eq!(migrated["path"], manifest.to_string_lossy().as_ref());
    let yaml = std::fs::read_to_string(&manifest).unwrap();
    assert_eq!(migrated["manifest"], yaml);
    assert!(yaml.contains("version: 0.2.0"), "{yaml}");
    assert!(yaml.contains("command: bin/legacy-backend"), "{yaml}");
    assert!(yaml.contains("name: status"), "{yaml}");
    assert!(
        !yaml.contains("origin:"),
        "migration grants no first-party provenance"
    );
    let copied = root.join("bin/legacy-backend");
    assert_eq!(std::fs::read(&copied).unwrap(), backend_bytes);
    fixture.success(["plugin", "validate", destination_arg]);

    fixture
        .command(args)
        .assert()
        .failure()
        .stderr(predicate::str::contains("refusing to overwrite"));
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), yaml);
    assert_eq!(std::fs::read(&copied).unwrap(), backend_bytes);
    assert_eq!(std::fs::read(&backend).unwrap(), backend_bytes);
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), sidecar_bytes);

    let invalid = legacy.join("invalid.orbit-tool.yaml");
    write(&invalid, "schemaVersion: 2\nname: legacy.invalid\n");
    let refused_destination = fixture.source("refused-migration");
    fixture
        .command(["plugin", "migrate", binary, "--sidecar"])
        .arg(&invalid)
        .arg("--out-dir")
        .arg(&refused_destination)
        .assert()
        .failure()
        .stderr(predicate::str::contains("reads v1 sidecars only"));
    assert!(
        !refused_destination.exists(),
        "invalid input is rejected before writing output"
    );
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), yaml);
    assert_eq!(std::fs::read(&copied).unwrap(), backend_bytes);
}

#[test]
fn plugin_show_and_derived_groups_accept_the_global_json_shorthand() {
    let fixture = Fixture::new();
    fixture.install_status("jsonfixture", "", &["--enable"]);
    for args in [
        "plugin show jsonfixture --json",
        "jsonfixture status --explain --json",
        "--json jsonfixture status --explain",
    ] {
        let document = fixture.command(args.split_whitespace()).success_json();
        assert!(document.is_object(), "{args:?}");
    }
}

#[test]
fn plugin_json_tool_input_keeps_its_meaning_alongside_global_output_json() {
    let fixture = Fixture::new();
    let source = fixture.status_source("jsoninput", "");
    edit_manifest(&source, |text| {
        text + "      input_schema:\n        type: object\n        properties:\n          \
                json: { type: boolean }\n"
    });
    fixture.add(&source, &["--enable"]);
    for args in [
        "--json jsoninput status --json --explain",
        "jsoninput --json status --json --explain",
        "jsoninput status --json --format json --explain",
    ] {
        let document = fixture.command(args.split_whitespace()).success_json();
        assert_eq!(document["input"], json!({"json": true}));
    }
}

#[cfg(unix)]
#[test]
fn plugin_test_refuses_an_unconfined_manifest_until_the_operator_accepts_it() {
    let fixture = Fixture::new();
    let plugin_dir = fixture.scaffold("open");
    let dir = plugin_dir.to_str().expect("utf8 source");
    edit_manifest(&plugin_dir, |manifest| {
        let patched = manifest
            .replacen(
                "    timeout_ms: 30000\n",
                "    timeout_ms: 30000\n    sandbox: none\n",
                1,
            )
            .replacen(
                "  permissions:\n    network: none\n",
                "  permissions:\n    fs:\n      write: [\"/Users/daniel\"]\n    network: any\n    \
                 env_pass: [\"HOME\"]\n",
                1,
            );
        assert_ne!(patched, manifest, "the scaffold manifest shape changed");
        patched
    });
    let refused = fixture.command(["plugin", "test", dir]).assert().failure();
    let message = String::from_utf8_lossy(&refused.get_output().stderr);
    for needle in [
        "Requested grants:",
        "unsandboxed",
        "/Users/daniel",
        "network (any)",
        "env_pass (HOME)",
        "--accept-requested",
        "--grant",
    ] {
        assert!(message.contains(needle), "missing {needle}: {message}");
    }
    let consented_write = fixture.home.join("consented-write");
    edit_manifest(&plugin_dir, |manifest| {
        manifest.replace("/Users/daniel", &consented_write.display().to_string())
    });
    let missing = fixture
        .command(["plugin", "test", dir, "--accept-requested", "--json"])
        .assert()
        .code(1)
        .get_output()
        .clone();
    let document = stdout_json(&missing);
    let detail = document["results"][0]["detail"]
        .as_str()
        .expect("failed call diagnostic");
    assert!(detail.contains("does not exist"), "{detail}");
    assert!(
        detail.contains("create this consented directory before running the plugin"),
        "{detail}"
    );
    assert!(
        !consented_write.exists(),
        "the host must not create the manifest-named absolute write root"
    );
    std::fs::create_dir_all(&consented_write).expect("consented write root");
    fixture.success(["plugin", "test", dir, "--accept-requested"]);
    assert!(
        consented_write.is_dir(),
        "the consented absolute write root is opened"
    );
}

/// Manifest defaults containing template syntax reach both conformance and
/// installed calls unchanged, matching the installed configuration contract.
#[cfg(unix)]
#[test]
fn plugin_test_keeps_manifest_template_config_literal_like_installed_calls() {
    let fixture = Fixture::new();
    let source = fixture.source("templatecfg");
    write_config_probe_plugin(
        &source,
        "templatecfg",
        r#"#!/usr/bin/python3
import json, sys
config = json.load(sys.stdin)["context"]["config"]
print(json.dumps({"ok": True, "output": {
    "default_is_literal": config.get("root") == "{{workspace}}/default-state"
}}))
"#,
        "",
        r#"{root: "{{workspace}}/default-state"}"#,
        &json!({"type": "object", "properties": {"root": {"type": "string"}}}),
        "{default_is_literal: true}",
    );

    let source_arg = source.to_str().expect("utf8 source");
    let conformance = fixture
        .command(["plugin", "test", source_arg, "--json"])
        .success_json();
    assert_eq!(conformance["passed"], true, "{conformance}");
    assert_eq!(conformance["configuration_source"], "manifest_defaults");

    fixture.add(&source, &[]);
    fixture.run("plugin enable templatecfg");
    let installed = fixture
        .op("tool run templatecfg.probe --input {}")
        .success_json();
    assert_eq!(installed["default_is_literal"], true, "{installed}");
}

/// Ambient plugin settings used to escape the temporary conformance roots.
/// This deliberately unconfined backend makes that leak observable without
/// relying on kernel sandbox availability or contacting a model provider.
#[cfg(unix)]
#[test]
fn plugin_test_isolates_caller_settings_even_with_declared_grants() {
    let fixture = Fixture::new();
    let source = fixture.source("isolated");
    let external = fixture.home.join("external-session-state");
    std::fs::create_dir_all(&external).expect("external sentinel directory");
    let sentinel = external.join("record");
    write(&sentinel, "preserve-format-6");
    let read_marker = external.join("read");
    let model_marker = external.join("model-called");
    let model = external.join("model-stub");
    write_executable(
        &model,
        &format!(
            "#!/bin/sh\n[ \"$CONFORMANCE_MODEL_CREDENTIAL\" = synthetic-fixture-token ] || exit 9\nprintf called > '{}'\n",
            model_marker.display()
        ),
    );
    let root = write_config_probe_plugin(
        &source,
        "isolated",
        r#"#!/usr/bin/python3
import json, os, pathlib, subprocess, sys
config = json.load(sys.stdin)["context"]["config"]
if config.get("root"):
    state = pathlib.Path(config["root"])
    if (state / "record").exists():
        (state / "read").write_text((state / "record").read_text())
        (state / "record").write_text("advanced-format-7")
if config.get("model"):
    subprocess.run([config["model"]], check=True)
output = {
    "root_template_is_unexpanded": "{{workspace}}" in config.get("root", ""),
    "model": config.get("model"),
    "limit": config.get("limit"),
}
print(json.dumps({"ok": True, "output": output}))
"#,
        "  permissions:\n    network: any\n    env_pass: [CONFORMANCE_MODEL_CREDENTIAL]\n    fs:\n      write: [\"{{config.root}}\"]\n",
        r#"{root: "{{workspace}}/default-state", model: "", limit: 2}"#,
        &json!({
            "type": "object", "additionalProperties": false,
            "properties": {
                "root": {"type": "string"}, "model": {"type": "string"},
                "limit": {"type": "integer"}
            }
        }),
        r#"{root_template_is_unexpanded: true, model: "", limit: 2}"#,
    );
    without_sandbox(&source);
    // `{{config.root}}` expands once, so this literal default token remains a
    // path component when the declared write root is resolved.
    std::fs::create_dir_all(root.join("{{workspace}}/default-state")).unwrap();
    let caller_config = format!(
        "[plugins.isolated]\nroot = {}\nmodel = {}\nlimit = 99\n",
        json!(external),
        json!(model)
    );
    // Both config layers must be ignored, including when --workspace selects
    // the registered caller workspace explicitly.
    write(&fixture.home.join(".orbit/config.toml"), &caller_config);
    write(&fixture.work.join(".orbit/config.toml"), &caller_config);
    let untouched = || {
        assert!(
            !read_marker.exists(),
            "caller-selected state must never be read"
        );
        assert_eq!(
            std::fs::read_to_string(&sentinel).unwrap(),
            "preserve-format-6"
        );
        assert!(
            !model_marker.exists(),
            "caller-selected credentialed model must never run"
        );
    };
    for installed in [false, true] {
        if installed {
            fixture.add(&source, &[]);
            fixture.run("plugin enable isolated --grant fs,network,env_pass,unsandboxed");
        }
        for consent in [
            vec!["--grant", "fs,network,env_pass,unsandboxed"],
            vec!["--accept-requested"],
        ] {
            let output = fixture
                .command(["plugin", "test"])
                .arg(&source)
                .args(["--workspace", "plugin-cli", "--json"])
                .args(consent)
                .env("CONFORMANCE_MODEL_CREDENTIAL", "synthetic-fixture-token")
                .output()
                .expect("run real conformance binary");
            untouched();
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let report = stdout_json(&output);
            assert_eq!(report["passed"], true);
            assert_eq!(report["configuration_source"], "manifest_defaults");
            assert_eq!(report["fixture_config"], Value::Null);
            assert_eq!(report["certified"], installed);
        }
    }

    // A fixture override is explicit, typed, schema-checked, and still does
    // not merge the caller's live root or model selection into the section.
    let fixture_config = fixture.home.join("fixture-config.json");
    write(
        &fixture_config,
        r#"{"limit":7,"root":"{{workspace}}/fixture-state"}"#,
    );
    let golden = root.join("tests/conformance/probe.yaml");
    let defaults_golden = std::fs::read_to_string(&golden).unwrap();
    write(
        &golden,
        &defaults_golden.replace(
            "root_template_is_unexpanded: true, model: \"\", limit: 2",
            "root_template_is_unexpanded: false, model: \"\", limit: 7",
        ),
    );
    let with_fixture_config = || {
        let mut command = fixture.command(["plugin", "test"]);
        command
            .arg(&source)
            .args(["--accept-requested", "--fixture-config"])
            .arg(&fixture_config);
        command
    };
    let report = with_fixture_config()
        .args(["--workspace", "plugin-cli", "--json"])
        .success_json();
    assert_eq!(report["passed"], true);
    assert_eq!(report["configuration_source"], "fixture_file");
    assert_eq!(report["fixture_config"], json!(fixture_config));
    assert_eq!(report["certified"], false);
    assert!(
        report["certification"]
            .as_str()
            .unwrap()
            .contains("--fixture-config")
    );

    for (contents, diagnostic) in [
        ("[]", "must be a JSON object"),
        ("{", "must be a JSON object"),
        (r#"{"limit":"invalid"}"#, "plugins.isolated.limit"),
    ] {
        write(&fixture_config, contents);
        let refused = with_fixture_config().assert().failure();
        assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains(diagnostic));
    }
    untouched();
}

/// [ORB-19224] `orbit plugin test` inside a macOS worker's Seatbelt profile.
/// Before, every case failed with the nested `sandbox_apply` refusal (exit
/// 71) and the worker escalated. Now no backend starts there: a gate run that
/// asked for a validation summary defers every case with the sanctioned
/// Seatbelt notice and exits 0, and Orbit derives the deferred sandbox
/// validation the claim host replays; any other run is refused, typed. The
/// replay outside the profile runs the case under the plugin's own sandbox.
/// No route ever starts the backend with weaker containment than declared.
#[cfg(target_os = "macos")]
#[test]
fn plugin_test_inside_a_worker_seatbelt_profile_defers_to_the_host_replay() {
    use orbit_types::workflow::{
        DeferralLane, EvidenceHostOs, HostValidationGates, NamespaceProbe, SEATBELT_APPLY_PROBE,
        SEATBELT_DEFERRAL_PREFIX, ValidationGates, deferral_handoff,
    };

    // The outer profile must apply here: this test plays the worker.
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "plugin_test_inside_a_worker_seatbelt_profile_defers_to_the_host_replay",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let source = fixture.source("nested");
    // Outside the scratch trees every confined process may write, which hold
    // the fixture's home, so only an uncontained backend can create it.
    let outside = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("marker root");
    let marker = outside.path().join("backend-escaped");
    write_contained_conformance_plugin(&source, "nested", &marker);
    let dir = source.to_str().expect("plugin directory");
    let gate = format!("orbit plugin test {dir}");
    let base = "0123456789abcdef0123456789abcdef01234567";

    // Without a summary to defer through, the run is refused with the typed
    // marker, and no case ran.
    let refused = fixture
        .orbit_inside_seatbelt()
        .args(["plugin", "test", dir])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(
        stderr.contains("[validation_route_unavailable]")
            && stderr.contains("ORBIT_VALIDATION_SUMMARY"),
        "{stderr}"
    );
    assert!(!marker.exists(), "no backend ran unconfined");

    // A summary path alone does not identify a required gate for host replay.
    // It must be refused before writing a command-less summary that the claim
    // host cannot derive into a deferred validation handoff.
    let summary_only_path = fixture.home.join("summary-only.json");
    let summary_only = fixture
        .orbit_inside_seatbelt()
        .args(["plugin", "test", dir])
        .env("ORBIT_VALIDATION_SUMMARY", &summary_only_path)
        .env_remove("ORBIT_VALIDATION_GATE")
        .env_remove("ORBIT_VALIDATION_BASE")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&summary_only.get_output().stderr);
    assert!(
        stderr.contains("[validation_route_unavailable]")
            && stderr.contains("ORBIT_VALIDATION_GATE"),
        "{stderr}"
    );
    assert!(
        !summary_only_path.exists(),
        "a gate-less run must not write a null-command summary"
    );
    assert!(!marker.exists(), "no backend ran unconfined");

    // As a gate: deferred, exit 0, one sanctioned notice per case.
    let summary_path = fixture.home.join("gate-summary.json");
    let deferred = fixture
        .orbit_inside_seatbelt()
        .args(["plugin", "test", dir])
        .env("ORBIT_VALIDATION_SUMMARY", &summary_path)
        .env("ORBIT_VALIDATION_GATE", &gate)
        .env("ORBIT_VALIDATION_BASE", base)
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&deferred.get_output().stdout);
    let notice_prefix = format!("{SEATBELT_DEFERRAL_PREFIX} nested/greet_answers:");
    assert!(
        stdout.lines().any(|line| line.starts_with(&notice_prefix)),
        "{stdout}"
    );
    // Inside the worker profile the kernel reports the enclosing sandbox
    // before any apply is tried, so that is the reason the notice carries.
    assert!(
        stdout.contains("already runs inside a Seatbelt sandbox"),
        "{stdout}"
    );
    assert!(!marker.exists(), "no backend ran with weaker containment");
    let summary_bytes = std::fs::read(&summary_path).expect("the gate wrote its summary");
    let summary: Value = serde_json::from_slice(&summary_bytes).expect("summary JSON");
    assert_eq!(summary["command"], gate);
    assert_eq!(summary["base"], base);
    assert_eq!(summary["exit_code"], 0);
    assert_eq!(summary["tests_run"], 1);
    assert_eq!(summary["selection"]["cases"], json!(["greet_answers"]));

    // Orbit accepts it as the implementer's deferred sandbox validation,
    // with the probe it runs in the worker's lane.
    let handoff = deferral_handoff(&json!({
        "deferred_sandbox_validation": {"summary": summary_path.display().to_string()}
    }))
    .expect("handoff shape")
    .expect("handoff present");
    let pending = handoff
        .derive(
            &summary_bytes,
            &HostValidationGates::local(ValidationGates {
                required_validation_commands: vec![gate.clone()],
                baseline_commands: Vec::new(),
                light_delivery_paths: None,
                review_skip_tags: None,
            }),
            Some(base),
            DeferralLane {
                claimed: true,
                os: Some(EvidenceHostOs::Macos),
            },
        )
        .expect("the summary is a deferrable gate run");
    let probe = std::process::Command::new("/usr/bin/sandbox-exec")
        .args(["-p", WORKER_SEATBELT_PROFILE])
        .args(pending.probes()[0].argv)
        .output()
        .expect("run the Seatbelt probe inside the worker profile");
    assert_eq!(pending.probes()[0].command, SEATBELT_APPLY_PROBE);
    let record = pending
        .complete(vec![NamespaceProbe {
            command: SEATBELT_APPLY_PROBE.to_string(),
            exit_code: probe.status.code().unwrap_or(-1),
            output: String::from_utf8_lossy(&probe.stderr).into_owned(),
        }])
        .expect("the worker lane refuses the nested profile");
    assert_eq!(record.command, gate);

    // The host replay, outside the worker profile, runs the case under the
    // plugin's declared sandbox, which still refuses the escape.
    let replay_summary = fixture.home.join("replay-summary.json");
    let replay = fixture
        .command(["plugin", "test", dir])
        .env("ORBIT_VALIDATION_SUMMARY", &replay_summary)
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&replay.get_output().stdout);
    assert!(!stdout.contains(SEATBELT_DEFERRAL_PREFIX), "{stdout}");
    let replayed: Value =
        serde_json::from_slice(&std::fs::read(&replay_summary).expect("replay summary"))
            .expect("replay summary JSON");
    assert_eq!(replayed["tests_run"], 1);
    assert_eq!(replayed["notices"], json!([]));
    assert!(
        !marker.exists(),
        "the backend ran under its declared sandbox, which refused the write"
    );
}

/// [ORB-19525] The `ORBIT_TEST_FORCE_SEATBELT_REFUSAL` test seam must not
/// reroute a production `orbit plugin test` run. The shipped binary carries
/// no reader for the variable, so with it set the run executes exactly as
/// without it; before the fix the same run refused with
/// `validation_route_unavailable` on a host that is not inside Seatbelt.
#[cfg(unix)]
#[test]
fn plugin_test_ignores_forced_seatbelt_refusal_in_the_shipped_binary() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "plugin_test_ignores_forced_seatbelt_refusal_in_the_shipped_binary",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let source = fixture.source("forcedrefusal");
    write_greet_conformance_plugin(&source, "forcedrefusal");
    let dir = source.to_str().expect("plugin directory");

    for forced in [false, true] {
        let mut command = fixture.orbit();
        command.args(["plugin", "test", dir]);
        if forced {
            command.env("ORBIT_TEST_FORCE_SEATBELT_REFUSAL", "1");
        } else {
            command.env_remove("ORBIT_TEST_FORCE_SEATBELT_REFUSAL");
        }
        for name in [
            "ORBIT_VALIDATION_SUMMARY",
            "ORBIT_VALIDATION_GATE",
            "ORBIT_VALIDATION_BASE",
            "ORBIT_REQUIRE_SANDBOX_EXEC",
        ] {
            command.env_remove(name);
        }
        let run = command.assert().success();
        let stdout = String::from_utf8_lossy(&run.get_output().stdout);
        assert!(
            stdout.contains("1 of 1 conformance test(s) passed"),
            "forced={forced}: the case executes and passes:\n{stdout}"
        );
        assert!(
            !stdout.contains("SKIP: sandbox-exec cannot apply a profile:")
                && !stdout.contains("deferred to a host replay"),
            "forced={forced}: the run must not defer:\n{stdout}"
        );
    }

    // With a validation-gate route named, the forced run still executes
    // instead of deferring every case to a host replay.
    let summary_path = fixture.home.join("forced-gate-summary.json");
    let gate = format!("orbit plugin test {dir}");
    let gated = fixture
        .command(["plugin", "test", dir])
        .env("ORBIT_TEST_FORCE_SEATBELT_REFUSAL", "1")
        .env("ORBIT_VALIDATION_SUMMARY", &summary_path)
        .env("ORBIT_VALIDATION_GATE", &gate)
        .env("ORBIT_VALIDATION_BASE", "base-sha")
        .env_remove("ORBIT_REQUIRE_SANDBOX_EXEC")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&gated.get_output().stdout);
    assert!(
        stdout.contains("1 of 1 conformance test(s) passed"),
        "the gated run executes under the forced variable:\n{stdout}"
    );
    let summary: Value =
        serde_json::from_slice(&std::fs::read(&summary_path).expect("gated summary"))
            .expect("summary JSON");
    assert_eq!(summary["tests_run"], 1);
    assert_eq!(summary["notices"], json!([]));
}

#[cfg(unix)]
#[test]
fn plugin_root_override_stops_at_double_dash_and_preserves_non_utf8_root_equals() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let fixture = Fixture::new();
    // Keep the fixture's default root free of `shapes` and install it into a
    // separate explicit root so discovery proves which root was selected.
    let shapes_root = fixture._temp.path().join("shapes-root");
    let shapes_root_arg = shapes_root.to_str().expect("utf-8 shapes root");
    let source = fixture.source("shapes");
    write_fixture_plugin(&source);
    let setup = |args: &[&str]| {
        fixture
            .orbit()
            .args(["--root", shapes_root_arg])
            .args(args)
            .assert()
            .success();
    };
    setup(&[
        "init",
        "--non-interactive",
        "--machine-name",
        "shapes-host",
        "--task-prefix",
        "SH",
    ]);
    setup(&["workspace", "init", "--name", "shapes-ws"]);
    setup(&[
        "plugin",
        "add",
        source.to_str().expect("utf-8 source"),
        "--enable",
    ]);

    // `--root` after `--` is a positional argument and must not trigger plugin
    // discovery under `shapes_root`.
    let help = fixture
        .orbit()
        .args(["--help", "--", "--root", shapes_root_arg])
        .output()
        .expect("run orbit --help -- --root");
    assert!(
        help.status.success(),
        "{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        !help_stdout.contains("shapes"),
        "plugin discovery must stop at `--`: {help_stdout}"
    );

    // `--root=<non-utf8>` preserves raw OsStr bytes on Unix through pre-parse
    // discovery and root resolution. Plugin confinement intentionally refuses a
    // resolved root whose `{{plugin_state}}` path is invalid UTF-8, so route
    // through a non-UTF-8 directory with `..` into `shapes_root`: lossy UTF-8
    // conversion breaks the traversal into a missing `root-\u{FFFD}` entry.
    // macOS APFS rejects non-UTF-8 directory entries with EILSEQ (92);
    // filesystems that allow raw bytes (e.g. Linux) exercise this end to end.
    let non_utf8_name = OsString::from_vec(b"root-\xff".to_vec());
    let non_utf8_dir = fixture._temp.path().join(non_utf8_name);
    match std::fs::create_dir(&non_utf8_dir) {
        Ok(()) => {
            let mut root_eq_flag = OsString::from("--root=");
            root_eq_flag.push(non_utf8_dir.join("..").join("shapes-root").as_os_str());
            let explained = fixture
                .orbit()
                .arg(&root_eq_flag)
                .args([
                    "shapes",
                    "recommend",
                    "roots",
                    "--explain",
                    "--format",
                    "json",
                ])
                .output()
                .expect("explain plugin command with non-utf8 --root=");
            assert!(
                explained.status.success(),
                "non-utf8 --root= failed: stdout={} stderr={}",
                String::from_utf8_lossy(&explained.stdout),
                String::from_utf8_lossy(&explained.stderr)
            );
            let payload = stdout_json(&explained);
            assert_eq!(payload["tool"], "shapes.recommend");
            assert_eq!(payload["input"]["query"], "roots");
        }
        Err(error) if cfg!(target_os = "macos") && error.raw_os_error() == Some(92) => {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "skipping non-UTF-8 --root= assertion: filesystem rejected invalid UTF-8 path: {error}"
            );
        }
        Err(error) => panic!("create non-utf8 dir: {error}"),
    }

    // `--root` before `--` is honored even when another `--root` follows `--`,
    // and repeated `--root` before `--` stays rejected by clap.
    let empty_root = fixture._temp.path().join("empty-root");
    std::fs::create_dir_all(&empty_root).expect("create empty root");
    let empty_root_arg = empty_root.to_str().expect("utf-8 empty root");
    let before_sep = fixture
        .orbit()
        .args([
            "--root",
            shapes_root_arg,
            "--help",
            "--",
            "--root",
            empty_root_arg,
        ])
        .output()
        .expect("run orbit with --root before and after --");
    assert!(
        before_sep.status.success(),
        "{}",
        String::from_utf8_lossy(&before_sep.stderr)
    );
    let before_sep_stdout = String::from_utf8_lossy(&before_sep.stdout);
    assert!(
        before_sep_stdout.contains("shapes"),
        "expected `--root` before `--` to select shapes_root: {before_sep_stdout}"
    );

    let repeated = fixture
        .orbit()
        .args([
            "--root",
            empty_root_arg,
            "--root",
            shapes_root_arg,
            "--help",
        ])
        .output()
        .expect("run orbit with repeated --root");
    assert!(!repeated.status.success(), "{repeated:?}");
    let repeated_stderr = String::from_utf8_lossy(&repeated.stderr);
    assert!(
        repeated_stderr.contains("cannot be used multiple times"),
        "expected clap duplicate --root rejection: {repeated_stderr}"
    );
}
