#[cfg(unix)]
#[test]
fn unreadable_glob_subtree_does_not_abort_profile_and_sibling_match_stays_pinned() {
    use std::os::unix::fs::PermissionsExt;

    use orbit_exec::compile_macos_sandbox_profile;
    use orbit_types::policy::ResolvedFsProfile;

    // SAFETY: geteuid only reads the current process's effective uid.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let fixture = tempfile::tempdir().expect("fixture tempdir");
    // The compiler pins resolved paths, which is what Seatbelt matches; on
    // macOS the temp root is under the `/var` -> `/private/var` symlink.
    let root = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture root");
    let workspace = root.join("workspace");
    let unreadable = workspace.join("unreadable");
    let sibling = workspace.join("sibling");
    std::fs::create_dir_all(&unreadable).expect("unreadable directory");
    std::fs::create_dir_all(&sibling).expect("sibling directory");
    std::fs::write(sibling.join(".env"), b"fixture").expect("sibling glob match");
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000))
        .expect("make directory unreadable");

    let workspace_text = workspace.display().to_string();
    let rules = ResolvedFsProfile {
        name: "unreadable-glob-fixture".to_string(),
        read: Vec::new(),
        modify: vec![workspace_text.clone(), format!("!{workspace_text}/**/.env")],
    };
    let result = compile_macos_sandbox_profile(&orbit_common::Env::capture(), &rules, "codex");

    // Restore access before asserting so TempDir can remove the fixture even
    // when compilation fails.
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o700))
        .expect("restore directory permissions");
    let profile = result.expect("unreadable subtree must not fail profile compilation");
    let sibling_pin = format!("(deny file-write* (literal \"{}\"))", sibling.display());
    assert!(
        profile.contains(&sibling_pin),
        "a readable sibling glob match must remain pinned: {sibling_pin}"
    );
}

#[cfg(unix)]
#[test]
fn os_compilers_keep_workspace_grants_at_their_policy_paths() {
    use orbit_exec::{
        LinuxBwrapCommand, compile_linux_bwrap_scoped_argv, compile_macos_scoped_sandbox_profile,
    };
    use orbit_types::policy::{ResolvedFsProfile, WorkspaceWriteScope};
    use std::fs;
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture root");
    let workspace = root.join("workspace");
    let docs = workspace.join("docs");
    let runtime = root.join("host-store");
    fs::create_dir_all(&docs).expect("workspace docs");
    fs::create_dir(&runtime).expect("host store");
    fs::write(docs.join("guide.md"), "fixture").expect("ordinary source file");
    let env = orbit_common::Env::from_vars([("HOME", root.as_os_str())]);
    let command = LinuxBwrapCommand {
        program: "/bin/true",
        args: &[],
        cwd: Some(&workspace),
        managed_worktree: false,
    };
    for rule in ["docs/guide.md", "docs/**", "docs/*.md"] {
        let mut profile = ResolvedFsProfile {
            name: "workspace docs".into(),
            read: Vec::new(),
            modify: vec![format!("{}/{rule}", workspace.display())],
        };
        let scope = WorkspaceWriteScope::new(workspace.clone(), &profile);
        profile.modify.push(runtime.display().to_string());

        let argv = compile_linux_bwrap_scoped_argv(
            &env,
            &profile,
            &command,
            Vec::new(),
            None,
            Some(&scope),
        )
        .expect("ordinary workspace and host grants compile");
        let docs_grant = if rule == "docs/**" {
            docs.clone()
        } else {
            docs.join("guide.md")
        };
        for granted in [&docs_grant, &runtime] {
            let path = granted.to_str().expect("fixture path");
            #[cfg(target_os = "linux")]
            if granted == &docs_grant {
                let bind = argv
                    .args
                    .windows(3)
                    .find(|args| args[0] == "--bind-fd" && args[2] == path)
                    .expect("workspace grant has a pinned source");
                assert_eq!(
                    fs::read_link(format!("/proc/self/fd/{}", bind[1])).unwrap(),
                    *granted
                );
                continue;
            }
            assert!(
                argv.args
                    .windows(3)
                    .any(|args| args == ["--bind", path, path])
            );
        }
        let sbpl = compile_macos_scoped_sandbox_profile(&env, &profile, "codex", Some(&scope))
            .expect("ordinary workspace and host grants compile");
        assert!(sbpl.contains(&format!(
            "(allow file-write* (subpath \"{}\"))",
            runtime.display()
        )));
    }

    for (name, target) in [("other-workspace", &runtime), ("other-directory", &docs)] {
        symlink(target, workspace.join(name)).expect("fixture directory alias");
        for suffix in ["", "/**", "/*.md"] {
            let profile = ResolvedFsProfile {
                name: "workspace docs".into(),
                read: Vec::new(),
                modify: vec![format!("{}/{name}{suffix}", workspace.display())],
            };
            let scope = WorkspaceWriteScope::new(workspace.clone(), &profile);
            assert!(matches!(
                compile_linux_bwrap_scoped_argv(
                    &env,
                    &profile,
                    &command,
                    Vec::new(),
                    None,
                    Some(&scope)
                ),
                Err(orbit_common::OrbitError::PolicyDenied(_))
            ));
            assert!(matches!(
                compile_macos_scoped_sandbox_profile(&env, &profile, "codex", Some(&scope)),
                Err(orbit_common::OrbitError::PolicyDenied(_))
            ));
        }
    }
}

/// A relative rule matches no absolute path, so the kernel would enforce
/// nothing for it: a relative deny would deny nothing. The compiler refuses
/// the profile instead, for a read deny and for a modify deny or allow. A
/// positive read rule emits no clause, so it is not refused.
#[cfg(unix)]
#[test]
fn macos_compiler_refuses_a_relative_rule() {
    use orbit_common::OrbitError;
    use orbit_exec::compile_macos_sandbox_profile;
    use orbit_types::policy::ResolvedFsProfile;

    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let workspace = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture root");
    let ws = workspace.display();
    let env = orbit_common::Env::from_vars([("HOME", workspace.as_os_str())]);
    let cases = [
        (
            vec![format!("{ws}/**"), "!secrets/**".to_string()],
            vec![format!("{ws}/**")],
        ),
        (
            vec![format!("{ws}/**")],
            vec![format!("{ws}/**"), "!.env".to_string()],
        ),
        (vec![format!("{ws}/**")], vec!["src/**".to_string()]),
    ];
    for (read, modify) in cases {
        let relative = read
            .iter()
            .chain(&modify)
            .map(|rule| rule.trim_start_matches('!'))
            .find(|rule| !rule.starts_with('/'))
            .expect("case holds a relative rule")
            .to_string();
        let profile = ResolvedFsProfile {
            name: "relative".to_string(),
            read,
            modify,
        };
        match compile_macos_sandbox_profile(&env, &profile, "codex") {
            Err(OrbitError::InvalidInput(message)) => assert!(
                message.contains(&format!("`{relative}`")),
                "the refusal must name the rule: {message}"
            ),
            other => panic!("relative rule `{relative}` must refuse the profile: {other:?}"),
        }
    }
    let anchored = ResolvedFsProfile {
        name: "anchored".to_string(),
        read: vec![format!("{ws}/**"), format!("!{ws}/secrets/**")],
        modify: vec![format!("{ws}/**"), format!("!{ws}/.env")],
    };
    compile_macos_sandbox_profile(&env, &anchored, "codex").expect("absolute rules compile");
}

#[cfg(unix)]
#[test]
fn linux_cache_mount_requires_an_allowed_directory() {
    use orbit_exec::{LINUX_STABLE_BUILD_MOUNT, compile_linux_bwrap_argv};
    use orbit_types::policy::ResolvedFsProfile;
    use std::fs;

    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture root");
    let workspace = root.join("workspace");
    fs::create_dir(&workspace).expect("workspace directory");
    let cache = workspace.join("target");
    let env = orbit_common::Env::from_vars([("HOME", root.as_os_str())]);
    let mut profile = ResolvedFsProfile {
        name: "managed workspace".into(),
        read: Vec::new(),
        modify: vec![format!("{}/**", workspace.display())],
    };
    let compile = |profile: &ResolvedFsProfile| {
        compile_linux_bwrap_argv(&env, profile, "/bin/true", &[], Some(&workspace), true)
            .expect("compile managed workspace")
    };
    profile.modify.push(format!("!{}/**", cache.display()));
    let denied = compile(&profile);
    assert!(
        !cache.exists(),
        "the compiler must honor the deny before creation"
    );
    assert!(
        !denied
            .args
            .iter()
            .any(|arg| arg == LINUX_STABLE_BUILD_MOUNT)
    );
    profile.modify.pop();

    fs::write(&cache, "fixture").expect("existing non-directory entry");
    let skipped = compile(&profile);
    assert!(
        !skipped
            .args
            .iter()
            .any(|arg| arg == LINUX_STABLE_BUILD_MOUNT)
    );
    assert_eq!(
        fs::read_to_string(&cache).expect("fixture unchanged"),
        "fixture"
    );
    fs::remove_file(&cache).expect("remove fixture file");

    let allowed = compile(&profile);
    assert!(cache.is_dir());
    assert!(
        allowed
            .args
            .windows(3)
            .any(|args| { args[0] == "--bind-fd" && args[2] == LINUX_STABLE_BUILD_MOUNT })
    );
}

#[test]
fn loopback_replays_multiline_socket_mask() {
    use orbit_exec::{MacosNetworkAccess, append_macos_network_access, append_macos_subpath_mask};
    let path = std::path::PathBuf::from("/unlikely-orbit-mask/first\nsecond");
    let mut profile = String::new();
    append_macos_subpath_mask(&mut profile, &[path]);
    let deny = profile[profile.find("(deny network-outbound").expect("socket deny")..]
        .trim_end()
        .to_string();
    append_macos_network_access(&mut profile, MacosNetworkAccess::Loopback);
    assert!(profile.ends_with(&format!("{deny}\n")), "{profile}");
}

#[test]
fn provider_paths_escape_regex_wildcards() {
    use orbit_exec::compile_macos_sandbox_profile;
    use orbit_types::policy::ResolvedFsProfile;
    let env = orbit_common::Env::from_vars([("HOME", "/unlikely-orbit-a*b?c")]);
    let profile = ResolvedFsProfile {
        name: "wildcards".into(),
        read: vec![],
        modify: vec![],
    };
    let text = compile_macos_sandbox_profile(&env, &profile, "claude").expect("compile");
    assert!(text.contains(r"a\\*b\\?c"), "{text}");
}

#[cfg(unix)]
#[test]
fn scratch_alias_pins_physical_ancestors() {
    use orbit_exec::render_macos_profile_with_scratch_root;
    use orbit_types::policy::ResolvedFsProfile;
    use std::os::unix::fs::symlink;

    // The host grants both /tmp and /private/tmp. Supply only a private
    // alias so the resolved spelling cannot independently grant the parent.
    let fixture = tempfile::tempdir().expect("scratch fixture");
    let root = fixture.path().canonicalize().expect("physical fixture");
    let scratch = root.join("scratch");
    let parent = scratch.join("parent");
    let alias = root.join("alias");
    std::fs::create_dir_all(&parent).expect("scratch parent");
    symlink(&scratch, &alias).expect("scratch alias");
    let profile = ResolvedFsProfile {
        name: "scratch".into(),
        read: vec![],
        modify: vec![format!("!{}/secret", parent.display())],
    };
    let text = render_macos_profile_with_scratch_root(&profile, alias.to_str().expect("UTF-8"))
        .expect("compile");
    let pinned = |path: &std::path::Path| {
        text.lines()
            .any(|line| line == format!("(deny file-write* (literal \"{}\"))", path.display()))
    };
    assert!(
        pinned(&parent),
        "pin the ancestor beneath the scratch alias"
    );
    assert!(
        !pinned(&scratch),
        "the grant excludes the scratch root itself"
    );
}
