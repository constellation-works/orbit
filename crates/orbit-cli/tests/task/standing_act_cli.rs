//! `orbit decision act` and `orbit decision council` over the real command
//! line: what each verb prints and stores, who may run it, the old names that
//! still work, and that no tool carries any of it.

use orbit_common::test_env;
use serde_json::{Value, json};
use std::path::Path;

use crate::isolated_cli_fixture::Fixture;

const CWD: &str = "/srv/checkouts/orbit";

/// The operator's shell says who it is, since a test is no terminal.
const OPERATOR: &[(&str, &str)] = &[("ORBIT_OPERATOR", "1")];

/// The host's `PATH` with a stand-in `codex` in front. `doctor` exits non-zero
/// while a crew's provider CLI is missing, and a CI runner has no `codex`, so
/// the stand-in keeps a repair's exit status about the config under test.
#[cfg(unix)]
fn path_with_provider_cli(fixture: &Fixture) -> String {
    use std::os::unix::fs::PermissionsExt;
    let bin = fixture.home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    std::fs::write(&codex, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    test_env::prime_executable(&mut std::process::Command::new(&codex));
    format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

#[cfg(not(unix))]
fn path_with_provider_cli(_fixture: &Fixture) -> String {
    std::env::var("PATH").unwrap_or_default()
}

/// The operator's `orbit decision act` change, as JSON.
fn act(fixture: &Fixture, args: &[&str]) -> Value {
    let mut all = vec!["decision", "act"];
    all.extend_from_slice(args);
    all.push("--json");
    fixture.json_as_operator(&all)
}

/// What a refused command prints to stderr.
fn refused(fixture: &Fixture, args: &[&str], env: &[(&str, &str)]) -> String {
    let mut command = fixture.command(args);
    command.envs(env.iter().copied());
    let output = command.assert().failure().get_output().clone();
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn standing_acts_are_added_changed_switched_and_removed() {
    let fixture = Fixture::new_with_workspace_args(&[], false);
    let listed = act(&fixture, &["list"]);
    assert_eq!(listed, json!({"acts": [], "legacy": []}));

    // The safe defaults: on, residents only, no approval of its own.
    let added = act(&fixture, &["add", "git tag -a v* * -m **", "--cwd", CWD]);
    let id = added["act"]["id"].to_string();
    for (field, value) in [
        ("enabled", json!(true)),
        ("line", json!("git tag -a v* * -m **")),
        ("cwd", json!(CWD)),
        ("branch", Value::Null),
        ("resident_only", json!(true)),
        ("require_approval", json!(false)),
        ("timeout_seconds", Value::Null),
    ] {
        assert_eq!(added["act"][field], value, "{field}: {added}");
    }

    let updated = act(
        &fixture,
        &[
            "update",
            &id,
            "--branch",
            "agent-main",
            "--resident-only",
            "false",
            "--require-approval",
            "true",
            "--timeout-seconds",
            "90",
        ],
    );
    assert_eq!(updated["act"]["line"], "git tag -a v* * -m **");
    assert_eq!(updated["act"]["branch"], "agent-main");
    assert_eq!(updated["act"]["resident_only"], false);
    assert_eq!(updated["act"]["require_approval"], true);
    assert_eq!(updated["act"]["timeout_seconds"], 90);
    let cleared = act(&fixture, &["update", &id, "--no-branch", "--no-timeout"]);
    assert!(cleared["act"]["branch"].is_null(), "{cleared}");
    assert!(cleared["act"]["timeout_seconds"].is_null(), "{cleared}");
    refused(&fixture, &["decision", "act", "update", &id], OPERATOR);

    let check = |line: &str| act(&fixture, &["check", line, "--cwd", CWD]);
    let matched = check("git tag -a v1 abc123 -m \"msg\"");
    assert_eq!(matched["matched"], true, "{matched}");
    assert_eq!(matched["entry"]["name"], format!("standing act {id}"));
    assert_eq!(
        matched["words"],
        json!(["git", "tag", "-a", "v1", "abc123", "-m", "msg"]),
        "{matched}"
    );
    for (line, cwd) in [
        ("git tag -d v0.53.0", CWD),
        ("git tag -a v1 abc123 -m \"msg\" && true", CWD),
        ("git tag -a v1 abc123 -m \"msg\"", "/srv/checkouts/other"),
    ] {
        let unmatched = act(&fixture, &["check", line, "--cwd", cwd]);
        assert_eq!(unmatched["matched"], false, "{line} in {cwd}: {unmatched}");
        assert!(
            !unmatched["reason"].as_str().unwrap_or_default().is_empty(),
            "a miss says why: {unmatched}"
        );
    }

    // Off keeps the act and matches nothing.
    assert_eq!(act(&fixture, &["off", &id])["act"]["enabled"], false);
    assert_eq!(check("git tag -a v1 abc -m m")["matched"], false);
    assert_eq!(act(&fixture, &["on", &id])["act"]["enabled"], true);
    assert_eq!(check("git tag -a v1 abc -m m")["matched"], true);

    act(&fixture, &["remove", &id]);
    assert_eq!(act(&fixture, &["list"])["acts"], json!([]));
    let gone = refused(&fixture, &["decision", "act", "on", &id], OPERATOR);
    assert!(gone.contains("no standing act has id"), "{gone}");
}

/// No agent changes what may run unattended: the operator flag does not help
/// inside an agent's envelope, and nothing is written.
#[test]
fn an_agent_changes_neither_standing_acts_nor_the_council_switch() {
    let fixture = Fixture::new_with_workspace_args(&[], false);
    configure_council(&fixture);
    let id = act(&fixture, &["add", "make install", "--cwd", CWD])["act"]["id"].to_string();
    let before = act(&fixture, &["list"]);
    let mutations: [&[&str]; 7] = [
        &["act", "add", "make other", "--cwd", CWD],
        &["act", "update", &id, "--line", "make *"],
        &["act", "off", &id],
        &["act", "on", &id],
        &["act", "remove", &id],
        &["council", "on"],
        &["council", "off"],
    ];
    for mutation in mutations {
        for env in [
            &[("ORBIT_AGENT_NAME", "codex")][..],
            &[
                ("ORBIT_AGENT_NAME", "codex"),
                ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
                ("ORBIT_OPERATOR", "1"),
            ],
        ] {
            let mut args = vec!["decision"];
            args.extend_from_slice(mutation);
            refused(&fixture, &args, env);
        }
    }
    assert_eq!(act(&fixture, &["list"]), before);
    assert_eq!(council(&fixture, "show")["on"], false);
}

/// The verbs belong to this command line alone: `orbit tool list` names none
/// of them and the decision tool has no action for them.
#[test]
fn no_tool_carries_a_standing_act_or_the_council_switch() {
    let fixture = Fixture::new_with_workspace_args(&[], false);
    let tools = fixture
        .json_as_operator(&["tool", "list", "--json"])
        .to_string();
    assert!(tools.contains("orbit.decision"), "{tools}");
    for action in [
        "act_list",
        "act_add",
        "act_update",
        "act_on",
        "act_off",
        "act_remove",
        "act_check",
        "council_show",
        "council_report",
        "council_on",
        "council_off",
    ] {
        assert!(!tools.contains(&format!("decision.{action}")), "{action}");
        let input = json!({"action": action}).to_string();
        refused(
            &fixture,
            &["tool", "run", "orbit.decision", "--input", &input],
            OPERATOR,
        );
        refused(
            &fixture,
            &[
                "tool",
                "run",
                &format!("orbit.decision.{action}"),
                "--input",
                "{}",
            ],
            OPERATOR,
        );
    }
}

/// `council show`, as JSON.
fn council(fixture: &Fixture, verb: &str) -> Value {
    fixture.json_as_operator(&["decision", "council", verb, "--json"])
}

fn configure_council(fixture: &Fixture) {
    fixture
        .command(&[
            "config",
            "set",
            "--global",
            "decision.council.crews",
            "[\"sol\"]",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
}

/// The routine is the switch: `on` needs crews, and `show` reads the routine.
#[test]
fn the_council_switch_is_the_routine_and_needs_crews() {
    let fixture = Fixture::new_with_workspace_args(&[], false);
    let off = council(&fixture, "show");
    assert_eq!(off["on"], false, "{off}");
    assert_eq!(off["sandbox"], true, "{off}");
    assert_eq!(off["routines"][0]["enabled"], false, "{off}");
    assert_eq!(
        Path::new(off["config_path"].as_str().unwrap()),
        fixture.root.canonicalize().unwrap().join("config.toml"),
        "{off}"
    );
    let no_crews = refused(&fixture, &["decision", "council", "on"], OPERATOR);
    assert!(no_crews.contains("decision.council.crews"), "{no_crews}");

    configure_council(&fixture);
    let on = council(&fixture, "on");
    assert_eq!(on["changed"], true, "{on}");
    let shown = council(&fixture, "show");
    assert_eq!(shown["on"], true, "{shown}");
    assert_eq!(shown["crews"], json!(["sol"]), "{shown}");
    assert_eq!(shown["routines"][0]["enabled"], true, "{shown}");
    let routine = shown["routines"][0]["name"].as_str().unwrap();
    assert_eq!(council(&fixture, "on")["changed"], false);

    // The same field `orbit routine disable` writes.
    fixture
        .command(&["routine", "disable", routine])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    assert_eq!(council(&fixture, "show")["on"], false);
    council(&fixture, "on");
    assert_eq!(council(&fixture, "off")["changed"], true);
    assert_eq!(council(&fixture, "show")["on"], false);

    let report = council(&fixture, "report");
    assert_eq!(report["council_approvals"], 0, "{report}");
    assert_eq!(report["operator_reversals"], 0, "{report}");
}

/// For one release the old names and the old list still work, each with a
/// warning on stderr that names its replacement.
#[test]
fn the_old_names_and_the_old_list_still_work_with_a_warning() {
    let fixture = Fixture::new_with_workspace_args(&[], false);
    let config = fixture.root.join("config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[[acts.allow]]\nline = \"make install\"\ncwd = \"{CWD}\"\n"
    ));
    std::fs::write(&config, text).unwrap();

    for (args, replacement) in [
        (
            &["act", "check", "make install", "--cwd", CWD, "--json"][..],
            "orbit decision act",
        ),
        (
            &["decision", "council-report", "--json"],
            "orbit decision council report",
        ),
    ] {
        let output = fixture
            .command(args)
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .success()
            .get_output()
            .clone();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(replacement), "{args:?}: {stderr}");
        assert!(
            stderr.contains("acts.allow") && stderr.contains("orbit decision act add"),
            "the old list is reported: {stderr}"
        );
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        if args[0] == "act" {
            assert_eq!(answer["entry"]["name"], "acts.allow[1]", "{answer}");
        } else {
            assert_eq!(answer["council_approvals"], 0, "{answer}");
        }
    }

    // Read-only: nothing adds to it, and the first standing act retires it.
    assert_eq!(
        act(&fixture, &["list"])["legacy"][0]["line"],
        "make install"
    );
    let added = act(&fixture, &["add", "make docs", "--cwd", CWD]);
    assert_eq!(added["legacy_retired"], 1, "{added}");
    assert_eq!(act(&fixture, &["list"])["legacy"], json!([]));
    let retired = act(&fixture, &["check", "make install", "--cwd", CWD]);
    assert_eq!(retired["matched"], false, "{retired}");
}

/// The doctor repair moves the old table once the operator has retired its
/// list, and leaves nothing it would report again.
#[test]
fn the_config_repair_moves_the_old_table_but_never_a_live_list() {
    let fixture = Fixture::new_with_workspace_args(&[], false);
    let config = fixture.root.join("config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[acts]\nenv_pass = [\"GH_TOKEN\"]\nmachine_approval = \"on\"\nfree_form = \"quorum\"\n\
         council = [\"sol\"]\n\n\
         [acts.council_ceiling]\nwrite_roots = [\"/srv/out\"]\nnetwork = \"any\"\n\n\
         [[acts.allow]]\nline = \"make install\"\ncwd = \"{CWD}\"\n"
    ));
    std::fs::write(&config, &text).unwrap();
    let repair = ["doctor", "--fix-retired-config-keys"];
    let path = path_with_provider_cli(&fixture);

    let live = refused(&fixture, &repair, OPERATOR);
    assert!(live.contains("orbit decision act add"), "{live}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);

    act(&fixture, &["add", "make install", "--cwd", CWD]);
    fixture
        .command(&repair)
        .env("ORBIT_OPERATOR", "1")
        .env("PATH", &path)
        .assert()
        .success();
    let written = std::fs::read_to_string(&config).unwrap();
    let repaired: toml::Value = toml::from_str(&written).unwrap();
    assert_eq!(
        serde_json::to_value(&repaired["decision"]).unwrap(),
        json!({
            "env_pass": ["GH_TOKEN"],
            "council": {"crews": ["sol"], "write_roots": ["/srv/out"]},
        })
    );

    // A second repair finds nothing. The crews are on the host, and the
    // council is still off.
    fixture
        .command(&repair)
        .env("ORBIT_OPERATOR", "1")
        .env("PATH", &path)
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&config).unwrap(), written);
    let output = fixture
        .command(&["decision", "council", "show", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("acts"), "nothing old is left: {stderr}");
    let shown: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(shown["crews"], json!(["sol"]), "{shown}");
    assert_eq!(shown["on"], false, "{shown}");
}
