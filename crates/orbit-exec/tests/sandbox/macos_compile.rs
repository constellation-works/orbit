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
        skip_rustdoc_env_pages: false,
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
    if orbit_exec::defer_in_worker_sandbox(
        "macos_compile::os_compilers_keep_workspace_grants_at_their_policy_paths",
    ) {
        return;
    }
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
            skip_rustdoc_env_pages: false,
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
                skip_rustdoc_env_pages: false,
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
            skip_rustdoc_env_pages: false,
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
        skip_rustdoc_env_pages: false,
    };
    compile_macos_sandbox_profile(&env, &anchored, "codex").expect("absolute rules compile");
}

#[cfg(unix)]
#[test]
fn linux_cache_mount_requires_an_allowed_directory() {
    if orbit_exec::defer_in_worker_sandbox(
        "macos_compile::linux_cache_mount_requires_an_allowed_directory",
    ) {
        return;
    }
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
        skip_rustdoc_env_pages: false,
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
        skip_rustdoc_env_pages: false,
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
        skip_rustdoc_env_pages: false,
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

/// The compiled clauses that name `modify` and `read`, in order, without the
/// host-specific baseline around them.
#[cfg(unix)]
fn rule_clauses(modify: Vec<String>, read: Vec<String>) -> Vec<String> {
    use orbit_exec::render_macos_profile_with_scratch_root;
    use orbit_types::policy::ResolvedFsProfile;

    let compile = |modify, read| {
        let profile = ResolvedFsProfile {
            name: "rules".into(),
            read,
            modify,
            skip_rustdoc_env_pages: false,
        };
        render_macos_profile_with_scratch_root(&profile, "/unlikely-orbit-scratch")
            .expect("compile")
    };
    let baseline = compile(vec![], vec![]);
    let mut baseline = baseline.lines().peekable();
    compile(modify, read)
        .lines()
        .filter(|line| baseline.next_if(|expected| expected == line).is_none())
        .map(str::to_string)
        .collect()
}

/// A trailing `/**` covers the path before it, with a wildcard in the rule or
/// not, as the policy's own glob matcher reads it.
#[cfg(unix)]
#[test]
fn a_trailing_subtree_covers_the_path_before_it() {
    let cases = [
        ("/ws-1/x/**", r#"(subpath "/ws-1/x")"#),
        (
            "/ws-1/**/.x/**",
            r#"(regex "^/[Ww][Ss]-1/([^/]+/)*\\.[Xx](/.*)?$")"#,
        ),
        (
            "/ws-1/*/x/**",
            r#"(regex "^/[Ww][Ss]-1/[^/]*/[Xx](/.*)?$")"#,
        ),
        ("/ws-1/x*/**", r#"(regex "^/[Ww][Ss]-1/[Xx][^/]*(/.*)?$")"#),
        ("/ws-1/x*/**/", r#"(regex "^/[Ww][Ss]-1/[Xx][^/]*(/.*)?$")"#),
        ("/ws-1/x*/", r#"(regex "^/[Ww][Ss]-1/[Xx][^/]*$")"#),
        ("/ws-1/**/x", r#"(regex "^/[Ww][Ss]-1/([^/]+/)*[Xx]$")"#),
    ];
    for (rule, filter) in cases {
        assert_eq!(
            rule_clauses(vec![rule.to_string(), format!("!{rule}")], vec![]),
            [
                format!("(allow file-write* {filter})"),
                format!("(deny file-write* {filter})"),
            ],
            "{rule}"
        );
        assert_eq!(
            rule_clauses(vec![], vec![format!("!{rule}")]),
            [
                format!("(deny file-read* {filter})"),
                format!("(deny file-write-unlink {filter})"),
            ],
            "{rule}"
        );
    }
}

/// A compiled filter and the policy's own glob matcher read a `**/` the same
/// way, whether it is a whole component or follows other text in one.
#[cfg(unix)]
#[test]
fn a_filter_reads_a_double_star_as_the_policy_does() {
    use orbit_types::policy::match_glob;

    let paths = [
        "a", "b", "ab", "a/b", "ax/b", "xa/b", "a/x/b", "ax/y/b", "ax/y/z/b", "axb", "a/xb",
        "a/b/c", "ax/b/c/d", "d/ab", "d/a/b", "d/ax/b", "d/a/x/b", "d/e/a/b",
    ];
    for rule in [
        "**/b", "a/**/b", "a**/b", "a?**/b", "a***/b", "a**/**/b", "a**/b/**", "d/a**/b",
        "**/a**/b",
    ] {
        let clauses = rule_clauses(vec![], vec![format!("!/ws-1/{rule}")]);
        let pattern = clauses[0]
            .strip_prefix("(deny file-read* (regex \"")
            .and_then(|clause| clause.strip_suffix("\"))"))
            .expect("a regex filter")
            .replace(r"\\", r"\");
        let filter = regex::Regex::new(&pattern).expect("filter regex");
        for path in paths {
            assert_eq!(
                filter.is_match(&format!("/ws-1/{path}")),
                match_glob(rule, path).expect("policy glob"),
                "{rule} on {path}: {pattern}"
            );
        }
    }
}

/// A read rule only: a write rule here would have the compiler search the whole
/// volume for matches to pin.
#[cfg(unix)]
#[test]
fn a_prefix_that_resolves_to_the_root_is_joined_with_one_slash() {
    assert_eq!(
        rule_clauses(vec![], vec!["!/usr/../*.x".to_string()]),
        [
            r#"(deny file-read* (regex "^/[^/]*\\.[Xx]$"))"#,
            r#"(deny file-write-unlink (regex "^/[^/]*\\.[Xx]$"))"#,
        ]
    );
}

/// The pins and the emitted regex agree on a name that holds a newline.
#[cfg(unix)]
#[test]
fn what_holds_a_match_with_a_newline_in_its_name_is_pinned() {
    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture.path().canonicalize().expect("physical fixture");
    std::fs::create_dir(root.join("a")).expect("holder");
    std::fs::write(root.join("a/key\n1"), b"fixture").expect("glob match");
    let clauses = rule_clauses(
        vec![
            format!("{}/**", root.display()),
            format!("!{}/**/key**", root.display()),
        ],
        vec![],
    );
    let pin = format!(
        "(deny file-write* (literal \"{}\"))",
        root.join("a").display()
    );
    assert!(clauses.contains(&pin), "{clauses:?}");
}

/// The pins follow the case folding of the volume and of the policy matcher for
/// letters outside ASCII too.
#[cfg(unix)]
#[test]
fn what_holds_a_match_in_another_case_is_pinned() {
    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture.path().canonicalize().expect("physical fixture");
    for name in ["a/caf\u{e9}", "b/caf\u{c9}", "c/CAF\u{c9}"] {
        let path = root.join(name);
        std::fs::create_dir(path.parent().expect("holder")).expect("holder");
        std::fs::write(path, b"fixture").expect("glob match");
    }
    std::fs::create_dir(root.join("d")).expect("holder");
    std::fs::write(root.join("d/cafe"), b"fixture").expect("another name");
    let clauses = rule_clauses(
        vec![
            format!("{}/**", root.display()),
            format!("!{}/**/caf\u{e9}", root.display()),
        ],
        vec![],
    );
    let pinned = |holder: &str| {
        clauses.contains(&format!(
            "(deny file-write* (literal \"{}\"))",
            root.join(holder).display()
        ))
    };
    assert!(pinned("a") && pinned("b") && pinned("c"), "{clauses:?}");
    assert!(!pinned("d"), "{clauses:?}");
}

/// Only a rule's own text holds wildcards. A `*` or a `?` in the directory its
/// prefix resolves to is part of that directory's name.
#[cfg(unix)]
#[test]
fn a_wildcard_character_in_a_resolved_directory_name_is_itself() {
    use std::os::unix::fs::symlink;

    for name in ["a*", "a?", "**"] {
        let fixture = tempfile::tempdir().expect("fixture tempdir");
        let root = fixture.path().canonicalize().expect("physical fixture");
        let target = root.join(name);
        std::fs::create_dir(&target).expect("target directory");
        std::fs::create_dir(root.join("ab")).expect("sibling directory");
        std::fs::write(target.join("one.key"), b"fixture").expect("glob match");
        symlink(&target, root.join("link")).expect("link");
        let link = root.join("link").display().to_string();
        let subpath = format!("(subpath \"{}\")", target.display());

        assert_eq!(
            rule_clauses(
                vec![link.clone(), format!("{link}/**")],
                vec![format!("!{link}/**")]
            ),
            [
                format!("(allow file-write* {subpath})"),
                format!("(allow file-write* {subpath})"),
                format!("(deny file-read* {subpath})"),
                format!("(deny file-write-unlink {subpath})"),
            ],
            "{name}"
        );

        let clauses = rule_clauses(
            vec![format!("{}/**", root.display()), format!("!{link}/*.key")],
            vec![],
        );
        let literal = name
            .replace('a', "[Aa]")
            .replace('*', r"\\*")
            .replace('?', r"\\?");
        assert!(
            clauses[1].ends_with(&format!(r#"/{literal}/[^/]*\\.[Kk][Ee][Yy]$"))"#)),
            "{clauses:?}"
        );
        assert_eq!(
            clauses[2..],
            [
                format!("(deny file-write* (literal \"{}\"))", root.display()),
                format!("(deny file-write* (literal \"{}\"))", target.display()),
            ],
            "{name}"
        );
    }
}

/// A glob deny at or above a scratch root pins what holds its matches there, as
/// it does beneath a `modify` rule.
#[cfg(unix)]
#[test]
fn what_holds_a_glob_match_beneath_a_scratch_root_is_pinned() {
    use orbit_exec::render_macos_profile_with_scratch_root;
    use orbit_types::policy::ResolvedFsProfile;

    let fixture = tempfile::tempdir().expect("scratch fixture");
    let root = fixture.path().canonicalize().expect("physical fixture");
    let scratch = root.join("scratch");
    std::fs::create_dir_all(scratch.join("a/b")).expect("holder");
    std::fs::create_dir_all(scratch.join("c")).expect("holder of another name");
    std::fs::write(scratch.join("a/b/one.key"), b"fixture").expect("glob match");
    for rule_root in [&scratch, &root] {
        let profile = ResolvedFsProfile {
            name: "scratch".into(),
            read: vec![format!("!{}/**/*.key", rule_root.display())],
            modify: vec![],
            skip_rustdoc_env_pages: false,
        };
        let text =
            render_macos_profile_with_scratch_root(&profile, scratch.to_str().expect("UTF-8"))
                .expect("compile");
        let pinned: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("(deny file-write* (literal "))
            .collect();
        assert_eq!(
            pinned,
            [
                format!("(deny file-write* (literal \"{}/a\"))", scratch.display()),
                format!("(deny file-write* (literal \"{}/a/b\"))", scratch.display()),
            ],
            "{}",
            rule_root.display()
        );
    }
}

/// The default credential denies hold the directories above every kind of entry
/// they name, wherever the home, XDG, Cargo and app folders are set, and no
/// later clause grants a write.
#[cfg(unix)]
#[test]
fn the_default_credential_denies_pin_the_directories_above_them() {
    use orbit_exec::compile_macos_sandbox_profile;
    use orbit_types::policy::ResolvedFsProfile;

    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture.path().canonicalize().expect("physical fixture");
    let at = |relative: &str| root.join(relative);
    for dir in [
        "home/.orbit/run",
        "home/.config",
        "xdg/BraveSoftware",
        "cargo",
        "app/state",
        "keys",
    ] {
        std::fs::create_dir_all(at(dir)).expect("fixture dir");
    }
    let env = orbit_common::Env::from_vars([
        ("HOME", at("home")),
        ("XDG_CONFIG_HOME", at("xdg")),
        ("CARGO_HOME", at("cargo")),
    ])
    .with_github(
        Some(orbit_common::env::GithubApp {
            client_id: "client".into(),
            installation_id: 1,
            private_key: at("keys/app.pem"),
            global_dir: at("app"),
        }),
        None,
    );
    let profile = ResolvedFsProfile {
        name: "credentials".into(),
        read: vec![],
        modify: vec![format!("{}/**", root.display())],
        skip_rustdoc_env_pages: false,
    };
    let text = compile_macos_sandbox_profile(&env, &profile, "claude").expect("compile");
    let lines: Vec<&str> = text.lines().collect();
    let pin = |path: &std::path::Path| {
        let clause = format!("(deny file-write* (literal \"{}\"))", path.display());
        lines.iter().position(|line| *line == clause)
    };
    let last_write_grant = lines
        .iter()
        .rposition(|line| line.starts_with("(allow") && line.contains("file-write"))
        .expect("write grants");
    for held in [
        "home",
        "home/.orbit",
        "home/.config",
        "xdg",
        "xdg/BraveSoftware",
        "cargo",
        "app",
        "app/state",
        "keys",
    ] {
        assert!(
            pin(&at(held)).is_some_and(|index| index > last_write_grant),
            "{held}: {text}"
        );
    }
    for open in ["home/.orbit/run", "home/.cargo", "cargo/registry"] {
        assert_eq!(pin(&at(open)), None, "{open}: {text}");
    }
    for system in [
        "/",
        "/Library",
        "/System",
        "/System/Library",
        "/private/tmp",
    ] {
        assert_eq!(pin(std::path::Path::new(system)), None, "{text}");
    }
}

/// A mask holds the directories above the path it hides, and is still the last
/// word on that path.
#[cfg(unix)]
#[test]
fn a_mask_pins_the_directories_above_it() {
    use orbit_exec::{append_macos_file_mask, append_macos_subpath_mask};

    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture.path().canonicalize().expect("physical fixture");
    let holder = root.join("a*/b");
    std::fs::create_dir_all(holder.join("tree")).expect("masked tree");
    let pin =
        |path: &std::path::Path| format!("(deny file-write* (literal \"{}\"))", path.display());

    let mut tree = String::new();
    append_macos_subpath_mask(&mut tree, &[holder.join("tree")]);
    let mut file = String::new();
    append_macos_file_mask(&mut file, &[holder.join("absent.env")]);
    for text in [&tree, &file] {
        let lines: Vec<&str> = text.lines().collect();
        for path in [&root, &root.join("a*"), &holder] {
            assert!(lines.contains(&pin(path).as_str()), "{text}");
        }
        for path in ["/", "/tmp", "/private/tmp", "/private/var/folders"] {
            assert!(
                !lines.contains(&pin(std::path::Path::new(path)).as_str()),
                "{text}"
            );
        }
    }
    assert!(!tree.contains(&pin(&holder.join("tree"))), "{tree}");
    assert!(
        tree.ends_with(&format!(
            "(deny file-read* file-write* (subpath \"{0}/tree\"))\n\
             (deny network-outbound (remote unix-socket (subpath \"{0}/tree\")))\n",
            holder.display()
        )),
        "{tree}"
    );
    assert!(
        file.ends_with(&format!(
            "(deny file-read* file-write* (literal \"{}/absent.env\"))\n",
            holder.display()
        )),
        "{file}"
    );
}
