//! `orbit act show` and `orbit act check` over the real command line: the
//! effective `[acts]` settings, every admitted `[[acts.allow]]` entry, the
//! entry a line would match and the words it would run, or why it matches
//! none. Strictly read-only (no `update` subcommand).

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::{Value, json};

const CWD: &str = "/srv/checkouts/orbit";

fn orbit_cmd(home: &std::path::Path, cwd: &std::path::Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home.join("xdg"));
    command
}

#[test]
fn act_check_names_the_entry_and_the_words_or_why_a_line_matches_none() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let root = temp.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        format!("[[acts.allow]]\nline = \"git tag -a v* * -m **\"\ncwd = \"{CWD}\"\n"),
    )
    .unwrap();
    let check = |line: &str, cwd: &str| -> Value {
        let stdout = orbit_cmd(&home, temp.path())
            .arg("--root")
            .arg(&root)
            .args(["act", "check", line, "--cwd", cwd, "--json"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&stdout).unwrap()
    };

    let matched = check("git tag -a v1 abc123 -m \"msg\"", CWD);
    assert_eq!(matched["matched"], true, "{matched}");
    assert_eq!(matched["entry"]["name"], "acts.allow[1]", "{matched}");
    assert_eq!(
        matched["entry"]["line"], "git tag -a v* * -m **",
        "{matched}"
    );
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
        let unmatched = check(line, cwd);
        assert_eq!(unmatched["matched"], false, "{line} in {cwd}: {unmatched}");
        assert!(unmatched["entry"].is_null(), "{unmatched}");
        assert!(
            !unmatched["reason"].as_str().unwrap_or_default().is_empty(),
            "a miss says why: {unmatched}"
        );
    }
}

#[test]
fn act_show_prints_effective_settings_and_allow_entries_and_is_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let root = temp.path().join("state");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("config.toml"), "").unwrap();

    // Empty/default policy renders all [acts] keys and an empty allowlist.
    let default_stdout = orbit_cmd(&home, temp.path())
        .arg("--root")
        .arg(&root)
        .args(["act", "show", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let default_doc: Value = serde_json::from_slice(&default_stdout).unwrap();
    assert_eq!(default_doc["machine_approval"], "off", "{default_doc}");
    assert_eq!(default_doc["orbit"], "single", "{default_doc}");
    assert_eq!(default_doc["script"], "single", "{default_doc}");
    assert_eq!(default_doc["free_form"], "all", "{default_doc}");
    assert_eq!(default_doc["council"], json!([]), "{default_doc}");
    assert_eq!(default_doc["council_runs"], "sandbox", "{default_doc}");
    assert_eq!(
        default_doc["council_ceiling"],
        json!({ "write_roots": [], "network": "none", "env_pass": [] }),
        "{default_doc}"
    );
    assert_eq!(default_doc["host_workspace"], Value::Null, "{default_doc}");
    assert_eq!(default_doc["env_pass"], json!([]), "{default_doc}");
    assert_eq!(default_doc["allow"], json!([]), "{default_doc}");

    let default_human = String::from_utf8(
        orbit_cmd(&home, temp.path())
            .arg("--root")
            .arg(&root)
            .args(["act", "show"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(default_human.contains("[acts]"), "{default_human}");
    assert!(default_human.contains("[[acts.allow]]"), "{default_human}");
    assert!(default_human.contains("(none)"), "{default_human}");

    // Populated policy prints every [acts] setting and all 7 fields per entry.
    let config = format!(
        r#"
[workflow]
default_crew = "alpha"

[crews.alpha]
provider = "anthropic"
model = "claude-sonnet-4"

[crews.beta]
provider = "openai"
model = "gpt-5"

[acts]
host_workspace = "ws_host"
env_pass = ["CARGO_HOME", "RUSTUP_HOME"]
machine_approval = "shadow"
orbit = "single"
script = "quorum"
free_form = "all"
council = ["alpha", "beta"]
council_runs = "sandbox"

[acts.council_ceiling]
write_roots = ["/srv/checkouts/orbit"]
network = "https"
env_pass = ["CARGO_HOME"]

[[acts.allow]]
line = "git tag -a v* * -m **"
cwd = "{CWD}"
branch = "main"
by = "any"
approval = "quorum"
timeout_seconds = 120

[[acts.allow]]
line = "make install"
cwd = "{CWD}"
"#
    );
    std::fs::write(root.join("config.toml"), &config).unwrap();

    let populated_stdout = orbit_cmd(&home, temp.path())
        .arg("--root")
        .arg(&root)
        .args(["act", "show", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doc: Value = serde_json::from_slice(&populated_stdout).unwrap();
    assert_eq!(doc["host_workspace"], "ws_host", "{doc}");
    assert_eq!(
        doc["env_pass"],
        json!(["CARGO_HOME", "RUSTUP_HOME"]),
        "{doc}"
    );
    assert_eq!(doc["machine_approval"], "shadow", "{doc}");
    assert_eq!(doc["orbit"], "single", "{doc}");
    assert_eq!(doc["script"], "quorum", "{doc}");
    assert_eq!(doc["free_form"], "all", "{doc}");
    assert_eq!(doc["council"], json!(["alpha", "beta"]), "{doc}");
    assert_eq!(doc["council_runs"], "sandbox", "{doc}");
    assert_eq!(
        doc["council_ceiling"],
        json!({
            "write_roots": ["/srv/checkouts/orbit"],
            "network": "https",
            "env_pass": ["CARGO_HOME"],
        }),
        "{doc}"
    );
    assert_eq!(
        doc["allow"],
        json!([
            {
                "name": "acts.allow[1]",
                "line": "git tag -a v* * -m **",
                "cwd": CWD,
                "branch": "main",
                "by": "any",
                "approval": "quorum",
                "timeout_seconds": 120,
            },
            {
                "name": "acts.allow[2]",
                "line": "make install",
                "cwd": CWD,
                "branch": null,
                "by": "resident",
                "approval": "none",
                "timeout_seconds": null,
            }
        ]),
        "{doc}"
    );

    let human = String::from_utf8(
        orbit_cmd(&home, temp.path())
            .arg("--root")
            .arg(&root)
            .args(["act", "show"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    for needle in [
        "[acts]",
        "ws_host",
        "CARGO_HOME, RUSTUP_HOME",
        "shadow",
        "quorum",
        "alpha, beta",
        "/srv/checkouts/orbit",
        "https",
        "[[acts.allow]]",
        "acts.allow[1]: git tag -a v* * -m **",
        "branch    main (clean)",
        "by        any",
        "approval  quorum",
        "timeout   120s",
        "acts.allow[2]: make install",
    ] {
        assert!(human.contains(needle), "missing `{needle}` in:\n{human}");
    }

    // Strictly read-only: no `orbit act update` subcommand exists.
    orbit_cmd(&home, temp.path())
        .arg("--root")
        .arg(&root)
        .args(["act", "update"])
        .assert()
        .failure();
    let help = String::from_utf8(
        orbit_cmd(&home, temp.path())
            .args(["act", "--help"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(help.contains("show"), "{help}");
    assert!(help.contains("check"), "{help}");
    assert!(!help.contains("update"), "{help}");

    // Empty and unknown --host are refused.
    orbit_cmd(&home, temp.path())
        .args(["act", "show", "--host", ""])
        .assert()
        .failure();
    orbit_cmd(&home, temp.path())
        .args([
            "init",
            "--machine-name",
            "local-box",
            "--task-prefix",
            "LOC",
            "--non-interactive",
        ])
        .assert()
        .success();
    let existing = std::fs::read_to_string(home.join(".orbit/config.toml")).unwrap_or_default();
    let mut merged: toml_edit::DocumentMut = existing.parse().unwrap();
    let overlay: toml_edit::DocumentMut = config.parse().unwrap();
    for (key, item) in overlay.iter() {
        merged.insert(key, item.clone());
    }
    std::fs::write(home.join(".orbit/config.toml"), merged.to_string()).unwrap();
    let local_host_stdout = orbit_cmd(&home, temp.path())
        .args(["act", "show", "--host", "local-box", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let local_host_doc: Value = serde_json::from_slice(&local_host_stdout).unwrap();
    assert_eq!(
        local_host_doc["machine_name"], "local-box",
        "{local_host_doc}"
    );
    assert!(
        local_host_doc["machine_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "{local_host_doc}"
    );
    assert_eq!(local_host_doc["allow"], doc["allow"], "{local_host_doc}");
    assert_eq!(
        local_host_doc["machine_approval"], doc["machine_approval"],
        "{local_host_doc}"
    );
    let local_host_human = String::from_utf8(
        orbit_cmd(&home, temp.path())
            .args(["act", "show", "--host", "local-box"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        local_host_human.contains("Host: local-box ("),
        "{local_host_human}"
    );

    let unknown_host_stderr = String::from_utf8(
        orbit_cmd(&home, temp.path())
            .args(["act", "show", "--host", "no-such-host", "--json"])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone(),
    )
    .unwrap();
    let unknown_out = if unknown_host_stderr.is_empty() {
        "failed".to_string()
    } else {
        unknown_host_stderr
    };
    assert!(
        unknown_out.contains("no-such-host") || unknown_out.contains("unknown_host"),
        "{unknown_out}"
    );
}
