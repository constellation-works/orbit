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

#[test]
fn scripts_offer_output_flags_at_root_and_builtin_subcommand() {
    let temp = tempdir().expect("temporary home");
    for shell in ["bash", "zsh", "fish"] {
        let output = run_orbit(temp.path(), &["completions", shell]);
        assert!(output.status.success(), "{shell}: {output:?}");
        let script = String::from_utf8(output.stdout).expect("UTF-8 script");
        for flag in ["json", "format", "header"] {
            match shell {
                "bash" => {
                    for command in ["orbit", "orbit__subcmd__completions"] {
                        let marker = format!("{command})\n            opts=\"");
                        let options = script.split_once(&marker).expect("bash command").1;
                        let options = options.split_once('"').expect("bash options").0;
                        assert!(
                            options
                                .split_whitespace()
                                .any(|opt| opt == format!("--{flag}")),
                            "{shell} {command} missing --{flag}"
                        );
                    }
                }
                "zsh" => {
                    let root = script.split_once("    case $state in").expect("zsh root").0;
                    let sub = script
                        .split_once("(completions)\n")
                        .expect("zsh subcommand")
                        .1;
                    let sub = sub.split_once(";;").expect("zsh subcommand end").0;
                    for (command, options) in [("root", root), ("completions", sub)] {
                        assert!(
                            options.contains(&format!("'--{flag}")),
                            "{shell} {command} missing --{flag}"
                        );
                    }
                }
                "fish" => {
                    for condition in [
                        "__fish_orbit_needs_command",
                        "__fish_orbit_using_subcommand completions",
                    ] {
                        let prefix = format!("complete -c orbit -n \"{condition}\" -l {flag}");
                        assert!(
                            script.lines().any(|line| line.starts_with(&prefix)),
                            "{shell} {condition} missing --{flag}"
                        );
                    }
                }
                _ => unreachable!(),
            }
        }
    }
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
