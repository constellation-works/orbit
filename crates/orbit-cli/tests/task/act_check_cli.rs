//! `orbit act check` over the real command line: the `[[acts.allow]]` entry
//! a line would match and the words it would run, or why it matches none.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::{Value, json};

const CWD: &str = "/srv/checkouts/orbit";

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
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let stdout = command
            .current_dir(temp.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", home.join("xdg"))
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
