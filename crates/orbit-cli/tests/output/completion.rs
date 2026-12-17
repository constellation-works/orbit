use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use std::path::Path;
use std::process::Output;
use tempfile::tempdir;

#[test]
fn supported_shells_print_scripts_and_unknown_shell_is_a_usage_error() {
    let temp = tempdir().expect("temporary home");

    for shell in ["bash", "zsh", "fish"] {
        let output = if shell == "zsh" {
            run_orbit(temp.path(), &["--json", "completions", shell])
        } else {
            run_orbit(temp.path(), &["completions", shell])
        };
        assert!(output.status.success(), "{shell}: {output:?}");
        let script = String::from_utf8_lossy(&output.stdout);
        assert!(!script.trim().is_empty(), "{shell} script is empty");
        assert!(script.contains("orbit"), "{shell} script omits orbit");
        if shell == "zsh" {
            assert!(
                !script.trim_start().starts_with('"'),
                "global JSON output wrapped the script: {script}"
            );
        }
    }

    let output = run_orbit(temp.path(), &["completions", "powershell"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("powershell"), "{error}");
    assert!(output.stdout.is_empty(), "unexpected stdout: {output:?}");
}

fn run_orbit(home: &Path, args: &[&str]) -> Output {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .args(args)
        .output()
        .expect("run orbit")
}
