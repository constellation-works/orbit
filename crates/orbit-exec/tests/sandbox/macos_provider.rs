use super::macos_audit_support::*;

#[test]
fn copilot_reallows_the_user_keychain_but_not_github_cli_credentials() {
    if super::audit_support::run_isolated(
        "macos_provider::copilot_reallows_the_user_keychain_but_not_github_cli_credentials",
    ) {
        return;
    }
    // Copilot's `/login` session lives in the macOS login keychain item
    // `github-copilot-app`, so the confined Copilot profile re-allows that
    // user directory. It must still not borrow the GitHub CLI's credential
    // store: that is a different tool's secret. [ORB-12261]
    let resolved = profile("default", &["/Users/test/repo"], &["/Users/test/repo/src"]);

    let text = compile_with_env(
        &resolved,
        "copilot",
        EnvOverrides {
            home: Some("/Users/test"),
            ..Default::default()
        },
    );

    let deny = "(deny file-read* (subpath \"/Users/test/Library/Keychains\"))";
    let allow = "(allow file-read* (subpath \"/Users/test/Library/Keychains\"))";
    let deny_pos = text.find(deny).expect("default user keychain deny");
    let allow_pos = text.find(allow).expect("copilot user keychain re-allow");
    assert!(
        deny_pos < allow_pos,
        "re-allow must follow the default deny"
    );
    assert!(text.contains("(deny file-read* (subpath \"/Users/test/.config/gh\"))"));
    assert!(!text.contains("(allow file-read* (subpath \"/Users/test/.config/gh\"))"));
}

#[test]
fn muse_reallows_the_user_keychain_but_not_the_system_keychains() {
    if super::audit_support::run_isolated(
        "macos_provider::muse_reallows_the_user_keychain_but_not_the_system_keychains",
    ) {
        return;
    }
    // `muse exec` reads part of its login from the macOS login keychain:
    // under the default user keychain deny it exits 1 with "missing meta
    // credentials" although `auth.json` is present. Read-only re-allow of
    // the user directory, as for Copilot; system keychains stay denied.
    // [ORB-16612]
    let resolved = profile("default", &["/Users/test/repo"], &["/Users/test/repo/src"]);

    let text = compile_with_env(
        &resolved,
        "muse",
        EnvOverrides {
            home: Some("/Users/test"),
            ..Default::default()
        },
    );

    let deny = "(deny file-read* (subpath \"/Users/test/Library/Keychains\"))";
    let allow = "(allow file-read* (subpath \"/Users/test/Library/Keychains\"))";
    let deny_pos = text.find(deny).expect("default user keychain deny");
    let allow_pos = text.find(allow).expect("muse user keychain re-allow");
    assert!(
        deny_pos < allow_pos,
        "re-allow must follow the default deny"
    );
    assert!(!text.contains("(allow file-write* (subpath \"/Users/test/Library/Keychains\"))"));
    for system in ["/Library/Keychains", "/System/Library/Keychains"] {
        assert!(text.contains(&format!("(deny file-read* (subpath \"{system}\"))")));
        assert!(!text.contains(&format!("(allow file-read* (subpath \"{system}\"))")));
    }
}

#[test]
fn only_the_confined_muse_lane_may_write_muse_state_roots() {
    if super::audit_support::run_isolated(
        "macos_provider::only_the_confined_muse_lane_may_write_muse_state_roots",
    ) {
        return;
    }
    // Muse Code keeps settings and its `auth.json` login under its XDG config
    // root, tracing/plugins/skills under its XDG data root, and the session
    // name authority under Application Support. [ORB-16577]
    let resolved = profile("default", &["/Users/test/repo"], &["/Users/test/repo/src"]);
    let grant = |dir: &str| format!("(allow file-write* (subpath \"{dir}\"))");
    let defaults = [
        "/Users/test/.config/muse",
        "/Users/test/.local/share/muse",
        "/Users/test/Library/Application Support/Muse",
    ];
    let home = || EnvOverrides {
        home: Some("/Users/test"),
        ..Default::default()
    };

    let text = compile_with_env(&resolved, "muse", home());
    for dir in defaults {
        assert!(text.contains(&grant(dir)), "muse must write {dir}");
    }

    for provider in ["claude", "codex", "grok", "copilot"] {
        let text = compile_with_env(&resolved, provider, home());
        for dir in defaults {
            assert!(
                !text.contains(&grant(dir)),
                "{provider} must not inherit Muse's grant {dir}"
            );
        }
    }

    let text = compile_with_env(
        &resolved,
        "muse",
        EnvOverrides {
            home: Some("/Users/test"),
            xdg_data_home: Some("/Users/test/xdg-data"),
            xdg_config_home: Some("/Users/test/xdg-config"),
            ..Default::default()
        },
    );
    assert!(text.contains(&grant("/Users/test/xdg-config/muse")));
    assert!(text.contains(&grant("/Users/test/xdg-data/muse")));
    assert!(!text.contains(&grant("/Users/test/.config/muse")));
}

/// A provider that keeps its login in the user keychain directory gets that
/// directory again after the default denies, under the real sandbox: it can be
/// looked at, listed and read, and not written. The directory is a stand-in.
#[cfg(target_os = "macos")]
#[test]
fn a_reallowed_keychain_directory_can_be_looked_at_and_read() {
    if super::audit_support::run_isolated(
        "macos_provider::a_reallowed_keychain_directory_can_be_looked_at_and_read",
    ) {
        return;
    }
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::EnvSnapshot::capture(),
        "a_reallowed_keychain_directory_can_be_looked_at_and_read",
    ) {
        return;
    }
    let fixture = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("home");
    let home = fixture.path().canonicalize().expect("physical home");
    let workspace = home.join("repo");
    for (folder, file) in [("Library/Keychains", "login"), (".ssh", "key")] {
        std::fs::create_dir_all(home.join(folder)).expect("stand-in folder");
        std::fs::write(home.join(folder).join(file), "stand-in").expect("stand-in file");
    }
    std::fs::create_dir(&workspace).expect("workspace");
    let rules = format!("{}/**", workspace.display());
    let resolved = profile("default", &[&rules], &[&rules]);
    let probes = [
        ("folder_stat", "stat $H/Library/Keychains"),
        ("folder_list", "ls $H/Library/Keychains"),
        ("file_stat", "stat $H/Library/Keychains/login"),
        ("file_read", "cat $H/Library/Keychains/login"),
        ("file_write", "echo x >> $H/Library/Keychains/login"),
        ("other_stat", "stat $H/.ssh/key"),
        ("other_read", "cat $H/.ssh/key"),
    ];
    let mut script = format!("H='{}'\n", home.display());
    for (name, probe) in probes {
        script.push_str(&format!(
            "if ( {probe} ) >/dev/null 2>&1; then echo {name}=yes; else echo {name}=no; fi\n"
        ));
    }
    for (provider, open) in [("claude", 4), ("codex", 0)] {
        let profile_text = compile_with_env(
            &resolved,
            provider,
            EnvOverrides {
                home: home.to_str(),
                ..Default::default()
            },
        );
        let child = orbit_exec::spawn_under_macos_sandbox(orbit_exec::MacosSandboxSpawnRequest {
            profile_text: &profile_text,
            program: "/bin/bash",
            args: &["-c".to_string(), script.clone()],
            env: &[("PATH".to_string(), "/usr/bin:/bin".to_string())],
            cwd: Some(&workspace),
            stdin: std::process::Stdio::null(),
            stdout: std::process::Stdio::piped(),
            stderr: std::process::Stdio::piped(),
            inherited_fds: &[],
        })
        .expect("spawn the probe");
        let (stdout, stderr) = super::macos_sandbox::wait_bounded(child);
        let expected: Vec<String> = probes
            .iter()
            .enumerate()
            .map(|(index, (name, _))| format!("{name}={}", if index < open { "yes" } else { "no" }))
            .collect();
        assert_eq!(
            stdout.lines().collect::<Vec<_>>(),
            expected,
            "{provider}: {stderr}"
        );
    }
}
