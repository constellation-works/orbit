use super::*;

/// Prints `<path>=<contents or denied>` for each argument, joined by `|`.
#[cfg(unix)]
const STORE_PROBE_BACKEND: &str = "#!/bin/sh\ncat >/dev/null\nseen=\nfor path in \"$@\"; do\n  body=$(cat \"$path\" 2>/dev/null) || body=denied\n  seen=\"$seen${seen:+|}$body\"\ndone\nprintf '{\"ok\":true,\"output\":{\"seen\":\"%s\"}}\\n' \"$seen\"\n";

#[test]
fn call_time_fs_write_refuses_protected_global_paths_but_allows_plugin_state() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path().join("global");
    let root = global_root.join("plugins/demo/1.0.0");
    let state_dir = global_root.join("state/plugins/demo");
    std::fs::create_dir_all(&root).expect("plugin root");
    std::fs::create_dir_all(&state_dir).expect("plugin state");

    let mut covering = PluginPermissions::default();
    covering.fs.write = vec!["{{plugin_root}}".into()];
    let mut covering_spec = (*spec(root.join("bin"), &root, covering, &[PluginGrant::Fs])).clone();
    covering_spec.global_root.clone_from(&global_root);
    covering_spec.state_dir.clone_from(&state_dir);
    let error = covering_spec
        .sandbox_profile(&orbit_common::Env::capture(), None)
        .unwrap_err();
    // The sandbox boundary refusing a covering write is a policy refusal —
    // it must reach a caller as `PolicyDenied`, not `InvalidInput`, so an
    // agent can tell "your call was refused by policy" from "you sent
    // malformed input" [ORB-12837].
    assert!(
        matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
        "{error:?}"
    );
    let error = error.to_string();
    assert!(
        error.contains("spec.permissions.fs.write[0]") && error.contains("plugin install root"),
        "{error}"
    );

    for declared in [
        global_root.join("bin").to_string_lossy().into_owned(),
        global_root
            .join("plugins/.grants")
            .to_string_lossy()
            .into_owned(),
        global_root
            .join("plugins/other/1.0.0")
            .to_string_lossy()
            .into_owned(),
        "{{plugin_state}}/../../../plugins/.grants".to_string(),
    ] {
        let mut permissions = PluginPermissions::default();
        permissions.fs.write = vec![declared.clone()];
        let mut protected =
            (*spec(root.join("bin"), &root, permissions, &[PluginGrant::Fs])).clone();
        protected.global_root.clone_from(&global_root);
        protected.state_dir.clone_from(&state_dir);
        let error = protected
            .sandbox_profile(&orbit_common::Env::capture(), None)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("spec.permissions.fs.write[0]")
                && error.contains("protected path beneath Orbit global root"),
            "{declared}: {error}"
        );
    }

    let mut deferred_permissions = PluginPermissions::default();
    deferred_permissions.fs.write = vec!["{{workspace}}/plugins/.grants".into()];
    let mut deferred = (*spec(
        root.join("bin"),
        &root,
        deferred_permissions,
        &[PluginGrant::Fs],
    ))
    .clone();
    deferred.global_root.clone_from(&global_root);
    deferred.state_dir.clone_from(&state_dir);
    let error = deferred
        .sandbox_profile(&orbit_common::Env::capture(), Some(&global_root))
        .expect_err("a deferred workspace path into the global root must be refused")
        .to_string();
    assert!(
        error.contains("spec.permissions.fs.write[0]")
            && error.contains("protected path beneath Orbit global root"),
        "{error}"
    );

    let mut allowed = (*spec(
        root.join("bin"),
        &root,
        fs_state_permissions(),
        &[PluginGrant::Fs],
    ))
    .clone();
    allowed.global_root = global_root;
    allowed.state_dir.clone_from(&state_dir);
    let profile = allowed
        .sandbox_profile(&orbit_common::Env::capture(), None)
        .expect("the current plugin_state tree remains writable");
    assert_eq!(profile.write, vec![state_dir]);
}

/// A declared write root whose tail does not exist yet is judged where its
/// existing ancestors physically live, so an alias a backend planted inside
/// its own writable state cannot present the plugin's protected install
/// namespace as plugin state. The refusal lands on `sandbox_profile`, which
/// is what both platforms compile their write rules from, and it lands
/// before anything is created or any rule is bound [ORB-12799].
#[cfg(unix)]
#[test]
fn a_call_time_write_tail_below_a_state_symlink_is_refused_before_creation() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path().join("global");
    let install_root = global_root.join("plugins/demo");
    let root = install_root.join("1.0.0");
    let state_dir = global_root.join("state/plugins/demo");
    std::fs::create_dir_all(&root).expect("plugin root");
    std::fs::create_dir_all(&state_dir).expect("plugin state");
    symlink(&install_root, state_dir.join("alias")).expect("state alias");

    let mut permissions = PluginPermissions::default();
    permissions.fs.write = vec!["{{plugin_state}}/alias/9.0.0".into()];
    let mut aliased = (*spec(root.join("bin"), &root, permissions, &[PluginGrant::Fs])).clone();
    aliased.global_root.clone_from(&global_root);
    aliased.state_dir.clone_from(&state_dir);

    let error = aliased
        .sandbox_profile(&orbit_common::Env::capture(), None)
        .expect_err("an alias into the install namespace must be refused")
        .to_string();
    assert!(
        error.contains("spec.permissions.fs.write[0]")
            && error.contains("protected path beneath Orbit global root"),
        "{error}"
    );
    assert!(
        !install_root.join("9.0.0").exists(),
        "no version tree is materialised inside the protected install namespace"
    );

    // An absent directory inside the real state tree still compiles.
    let mut allowed_permissions = PluginPermissions::default();
    allowed_permissions.fs.write = vec!["{{plugin_state}}/cache/runs".into()];
    let mut allowed = (*spec(
        root.join("bin"),
        &root,
        allowed_permissions,
        &[PluginGrant::Fs],
    ))
    .clone();
    allowed.global_root.clone_from(&global_root);
    allowed.state_dir.clone_from(&state_dir);
    let profile = allowed
        .sandbox_profile(&orbit_common::Env::capture(), None)
        .expect("an absent directory inside plugin state stays writable");
    assert_eq!(profile.write, vec![state_dir.join("cache/runs")]);
}

#[test]
fn env_pass_cannot_forward_a_privilege_bearing_orbit_name_even_if_requested() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("plugin");
    let permissions = PluginPermissions {
        env_pass: vec!["ORBIT_OPERATOR".into(), "DATABASE_URL".into()],
        ..PluginPermissions::default()
    };
    let granted = spec(
        root.join("bin"),
        &root,
        permissions,
        &[PluginGrant::EnvPass],
    );

    // Set in the real process env for the duration of this test (the
    // process-locked, race-free way this crate does that — see
    // `orbit_common::test_env`), simulating an operator session
    // (`ORBIT_OPERATOR=1`) whose plugin call requests it by name via
    // `env_pass`. The whole point of ORB-12768 is that it must not survive
    // that request even though it is genuinely present in the parent.
    let _env_guard = orbit_common::test_env::scoped([
        ("ORBIT_OPERATOR", Some("1")),
        (
            "DATABASE_URL",
            Some("postgres://svc:hunter2@db.internal/prod"),
        ),
    ]);
    let ctx = context(temp.path());

    let env = granted
        .child_environment(&ctx, "/tmp", None)
        .expect("child environment");

    assert!(
        !env.iter().any(|(key, _)| key == "ORBIT_OPERATOR"),
        "a privilege-bearing ORBIT_* name must never reach a plugin child, requested or not: {env:?}"
    );
    assert_eq!(
        env.iter()
            .find(|(key, _)| key == "DATABASE_URL")
            .map(|(_, value)| value.as_str()),
        Some("postgres://svc:hunter2@db.internal/prod"),
        "an ordinary requested name is still forwarded"
    );
}

/// Assert that a profile built on `launch`'s path (`direct` or `brokered`)
/// grants the whole `global_root` yet denies `store` on the read boundary,
/// with nothing inside it granted back. The macOS read boundary is compiled
/// the way the macOS spawn does, so the store's deny is emitted and no later
/// rule re-allows it. `what` names the store in the messages.
#[cfg(unix)]
fn assert_store_carved_out(
    launch: &str,
    profile: &orbit_tools::plugin::PluginSandboxProfile,
    global_root: &std::path::Path,
    store: &std::path::Path,
    what: &str,
) {
    assert!(
        profile.read.iter().any(|root| root == global_root),
        "{launch}: orbit_tools is granted the global root, the reproduced exposure: {:?}",
        profile.read
    );
    assert!(
        profile.read_denies.iter().any(|denied| denied == store),
        "{launch}: {what} is a denied tree: {:?}",
        profile.read_denies
    );
    assert!(
        !profile
            .readable_denied_files()
            .iter()
            .chain(&profile.readable_denied_trees())
            .any(|path| path.starts_with(store)),
        "{launch}: nothing inside {what} is granted back"
    );

    let env = orbit_common::Env::capture();
    let rules = profile.macos_fs_rules();
    let mut sbpl =
        orbit_exec::compile_macos_sandbox_profile(&env, &rules, "plugin").expect("compile SBPL");
    orbit_exec::append_macos_read_boundary(
        &mut sbpl,
        &env,
        &rules,
        &profile.read_denies,
        &profile.readable_denied_trees(),
        &profile.readable_denied_files(),
    )
    .expect("append SBPL read boundary");
    let store_rule = format!("\"{}", store.display());
    let deny = format!("(deny file-read* (subpath \"{}\"))", store.display());
    let deny_at = sbpl
        .lines()
        .position(|line| line == deny)
        .unwrap_or_else(|| panic!("{launch}: SBPL denies {what}:\n{sbpl}"));
    assert!(
        !sbpl
            .lines()
            .skip(deny_at + 1)
            .any(|line| line.starts_with("(allow") && line.contains(&store_rule)),
        "{launch}: no later SBPL rule re-allows {what}:\n{sbpl}"
    );
}

/// The decision-channel store mirrors every channel's token key, in
/// `channels.json` and in the staged file a registration renames over it. An
/// unrelated plugin holding `orbit_tools` is granted the whole global root,
/// so the store must be carved out of that grant as the plugin secret store
/// is, on the direct and the brokered launch path alike, and on both
/// platforms' read boundaries [ORB-19338].
#[cfg(unix)]
#[test]
fn an_orbit_tools_plugin_cannot_read_the_decision_channel_key_store() {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    use orbit_tools::plugin::{
        BrokeredCaller, DECISION_CHANNEL_STORE_DIR, PLUGIN_SECRET_STORE_DIR,
    };
    use orbit_types::policy::ResolvedFsProfile;

    use super::support::stub_backend;

    let temp = tempfile::tempdir().expect("tempdir");
    // Physical, so a macOS `/var` alias cannot split a rule from its path.
    let base = temp.path().canonicalize().expect("canonical tempdir");
    let global_root = base.join("relocated/orbit-global");
    let store = global_root.join(DECISION_CHANNEL_STORE_DIR);
    let canaries = [
        (store.join("channels.json"), "CHANNEL-STORE-CANARY"),
        (
            store.join(".channels.json.0123abcd.tmp"),
            "STAGED-STORE-CANARY",
        ),
        (
            global_root
                .join(PLUGIN_SECRET_STORE_DIR)
                .join("decision-mail.json"),
            "PLUGIN-SECRET-CANARY",
        ),
    ];
    for (path, canary) in &canaries {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.parent().expect("parent"))
            .expect("private store dir");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .and_then(|mut file| file.write_all(canary.as_bytes()))
            .expect("synthetic key-bearing file");
    }
    let plugin_root = global_root.join("plugins/demo/1.0.0");
    let worktree = base.join("checkout");
    std::fs::create_dir_all(&plugin_root).expect("plugin root");
    std::fs::create_dir_all(&worktree).expect("worktree");
    let mut unrelated = (*spec(
        stub_backend(&plugin_root, STORE_PROBE_BACKEND),
        &plugin_root,
        PluginPermissions::default(),
        &[PluginGrant::OrbitTools],
    ))
    .clone();
    unrelated.global_root.clone_from(&global_root);
    unrelated.state_dir = global_root.join("state/plugins/demo");
    unrelated.args = canaries
        .iter()
        .map(|(path, _)| path.to_string_lossy().into_owned())
        .collect();
    let caller = BrokeredCaller {
        worktree: worktree.clone(),
        fs_profile: ResolvedFsProfile {
            name: "implementer".to_string(),
            read: vec!["**".to_string()],
            modify: Vec::new(),
        },
        proc_allowed_programs: Vec::new(),
        proc_disallowed_programs: None,
    };

    for (launch, profile) in [
        (
            "direct",
            unrelated.sandbox_profile(&orbit_common::Env::capture(), None),
        ),
        (
            "brokered",
            unrelated.brokered_sandbox_profile(&orbit_common::Env::capture(), &caller),
        ),
    ] {
        let profile = profile.unwrap_or_else(|error| panic!("{launch} profile: {error}"));
        assert_store_carved_out(
            launch,
            &profile,
            &global_root,
            &store,
            "the decision-channel store",
        );
    }

    #[cfg(target_os = "linux")]
    {
        use orbit_tools::Tool;

        use super::support::tool;

        let probe = orbit_exec::probe_landlock();
        if !probe.available {
            // Reported as the orbit-exec Landlock suite does, never as a pass
            // of the native boundary.
            #[allow(clippy::print_stdout)]
            {
                println!("skipping the native Landlock run: {}", probe.detail);
            }
            return;
        }
        let backend = tool(std::sync::Arc::new(unrelated), None);
        let direct = context(&worktree);
        let brokered = orbit_tools::ToolContext {
            brokered_caller: Some(caller),
            ..direct.clone()
        };
        for (launch, ctx) in [("direct", direct), ("brokered", brokered)] {
            let output = backend
                .execute(&ctx, serde_json::json!({}))
                .unwrap_or_else(|error| panic!("{launch} confined probe: {error}"));
            assert_eq!(
                output["seen"], "denied|denied|denied",
                "{launch}: the confined child reads neither the channel store, its staged \
                 write, nor the plugin secret control"
            );
        }
    }
}

/// The GitHub run-log cache holds every completed run log the broker fetched,
/// one `0600` file per job, staged under a temporary name until it is renamed
/// into place. An agent reads one only through the bounded, redacted
/// `github.run.logs` response, so the agent sandbox masks the tree. A plugin
/// granted `orbit_tools` holds the whole global root, so the cache must be
/// carved out of that grant as the decision-channel store is, on the direct
/// and the brokered launch path alike, and on both platforms' read boundaries
/// [ORB-25955].
#[cfg(unix)]
#[test]
fn an_orbit_tools_plugin_cannot_read_the_github_run_log_cache() {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    use orbit_tools::GITHUB_RUN_LOG_CACHE_DIR;
    use orbit_tools::plugin::BrokeredCaller;
    use orbit_types::policy::ResolvedFsProfile;

    use super::support::stub_backend;

    let temp = tempfile::tempdir().expect("tempdir");
    // Physical, so a macOS `/var` alias cannot split a rule from its path.
    let base = temp.path().canonicalize().expect("canonical tempdir");
    let global_root = base.join("relocated/orbit-global");
    let cache = global_root.join(GITHUB_RUN_LOG_CACHE_DIR);
    let canaries = [
        (cache.join("0123abcd.log"), "RUN-LOG-CANARY"),
        (cache.join(".0123abcd.log.tmp"), "STAGED-RUN-LOG-CANARY"),
    ];
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&cache)
        .expect("private run-log cache dir");
    for (path, canary) in &canaries {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .and_then(|mut file| file.write_all(canary.as_bytes()))
            .expect("synthetic cached run log");
    }
    let plugin_root = global_root.join("plugins/demo/1.0.0");
    let worktree = base.join("checkout");
    std::fs::create_dir_all(&plugin_root).expect("plugin root");
    std::fs::create_dir_all(&worktree).expect("worktree");
    let mut unrelated = (*spec(
        stub_backend(&plugin_root, STORE_PROBE_BACKEND),
        &plugin_root,
        PluginPermissions::default(),
        &[PluginGrant::OrbitTools],
    ))
    .clone();
    unrelated.global_root.clone_from(&global_root);
    unrelated.state_dir = global_root.join("state/plugins/demo");
    unrelated.args = canaries
        .iter()
        .map(|(path, _)| path.to_string_lossy().into_owned())
        .collect();
    let caller = BrokeredCaller {
        worktree: worktree.clone(),
        fs_profile: ResolvedFsProfile {
            name: "implementer".to_string(),
            read: vec!["**".to_string()],
            modify: Vec::new(),
        },
        proc_allowed_programs: Vec::new(),
        proc_disallowed_programs: None,
    };

    for (launch, profile) in [
        (
            "direct",
            unrelated.sandbox_profile(&orbit_common::Env::capture(), None),
        ),
        (
            "brokered",
            unrelated.brokered_sandbox_profile(&orbit_common::Env::capture(), &caller),
        ),
    ] {
        let profile = profile.unwrap_or_else(|error| panic!("{launch} profile: {error}"));
        assert_store_carved_out(
            launch,
            &profile,
            &global_root,
            &cache,
            "the GitHub run-log cache",
        );
    }

    #[cfg(target_os = "linux")]
    {
        use orbit_tools::Tool;

        use super::support::tool;

        let probe = orbit_exec::probe_landlock();
        if !probe.available {
            // Reported as the orbit-exec Landlock suite does, never as a pass
            // of the native boundary.
            #[allow(clippy::print_stdout)]
            {
                println!("skipping the native Landlock run: {}", probe.detail);
            }
            return;
        }
        let backend = tool(std::sync::Arc::new(unrelated), None);
        let direct = context(&worktree);
        let brokered = orbit_tools::ToolContext {
            brokered_caller: Some(caller),
            ..direct.clone()
        };
        for (launch, ctx) in [("direct", direct), ("brokered", brokered)] {
            let output = backend
                .execute(&ctx, serde_json::json!({}))
                .unwrap_or_else(|error| panic!("{launch} confined probe: {error}"));
            assert_eq!(
                output["seen"], "denied|denied",
                "{launch}: the confined child reads neither a cached run log nor its staged \
                 write"
            );
        }
    }
}

/// The `{{workspace}}` value is text: a workspace root that is not valid UTF-8
/// is refused, and an ordinary root renders as written.
#[cfg(target_os = "linux")]
#[test]
fn a_workspace_root_must_be_valid_utf8_to_render_roots() {
    use std::os::unix::ffi::OsStrExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let plugin = root.join("plugin");
    let ordinary = root.join("ordinary");
    let unnamed = root.join(std::ffi::OsStr::from_bytes(b"unnamed-\xff"));
    for dir in [&plugin, &ordinary, &unnamed] {
        std::fs::create_dir(dir).expect("fixture dir");
    }
    let mut permissions = PluginPermissions::default();
    permissions.fs.read = vec!["{{workspace}}".to_string()];
    permissions.fs.write = vec!["{{workspace}}/out".to_string()];
    let spec = spec(
        plugin.join("backend"),
        &plugin,
        permissions,
        &[PluginGrant::Fs],
    );
    let env = orbit_common::Env::capture();

    for error in [
        spec.sandbox_profile(&env, Some(&unnamed))
            .map(|_| ())
            .expect_err("no profile"),
        spec.rendered_manifest_write_files(Some(&unnamed))
            .map(|_| ())
            .expect_err("no rendered files"),
    ] {
        assert!(
            matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
            "{error:?}"
        );
    }

    let profile = spec
        .sandbox_profile(&env, Some(&ordinary))
        .expect("profile for an ordinary root");
    assert!(profile.read.contains(&ordinary), "{:?}", profile.read);
    assert_eq!(profile.write, [ordinary.join("out")]);
}

/// `spec` gets no rules for `workspace`: both renderers refuse, naming the
/// folder that text rules can't hold.
#[cfg(unix)]
fn assert_no_rules(spec: &PluginBackendSpec, workspace: &Path, expected: [&str; 2]) {
    let env = orbit_common::Env::capture();
    for error in [
        spec.sandbox_profile(&env, Some(workspace))
            .map(|_| ())
            .expect_err("no profile"),
        spec.rendered_manifest_write_files(Some(workspace))
            .map(|_| ())
            .expect_err("no rendered files"),
    ] {
        assert!(
            matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
            "{error:?}"
        );
        for part in expected {
            assert!(error.to_string().contains(part), "{error}");
        }
    }
}

/// Rules read `*` and `?` as wildcards: a workspace root, plugin root or plugin
/// state folder whose own path holds one is refused, and ordinary folders
/// render as written.
#[cfg(unix)]
#[test]
fn folders_named_with_rule_wildcards_are_refused() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let plugin = root.join("plugin");
    let workspace = root.join("workspace");
    for dir in [&plugin, &workspace] {
        std::fs::create_dir(dir).expect("fixture dir");
    }
    let mut permissions = PluginPermissions::default();
    permissions.fs.read = vec!["{{workspace}}".to_string()];
    permissions.fs.write = vec!["{{workspace}}/out".to_string()];
    let ordinary = spec(
        plugin.join("backend"),
        &plugin,
        permissions,
        &[PluginGrant::Fs],
    );

    for (name, link) in [("star*", "to-star"), ("ask?", "to-ask")] {
        let named = root.join(name);
        std::fs::create_dir(&named).expect("fixture dir");
        let link = root.join(link);
        std::os::unix::fs::symlink(&named, &link).expect("link");
        for folder in [&named, &link] {
            assert_no_rules(&ordinary, folder, ["workspace root", "read as wildcards"]);

            let mut in_root = (*ordinary).clone();
            in_root.plugin_root.clone_from(folder);
            let mut in_state = (*ordinary).clone();
            in_state.state_dir = folder.join("state");
            for (spec, what) in [(in_root, "plugin root"), (in_state, "plugin state folder")] {
                assert_no_rules(&spec, &workspace, [what, "read as wildcards"]);
                orbit_tools::plugin::refuse_covering_fs_write_roots(&spec, None)
                    .expect_err("the plugin is not loaded");
            }
        }
        assert!(!named.join("state").exists(), "no folder is made");
    }

    let profile = ordinary
        .sandbox_profile(&orbit_common::Env::capture(), Some(&workspace))
        .expect("profile for ordinary folders");
    assert!(profile.read.contains(&workspace), "{:?}", profile.read);
    assert_eq!(profile.write, [workspace.join("out")]);
}

/// `spec` is refused for a write folder that holds a wildcard.
#[cfg(unix)]
fn assert_write_folder_refused(spec: &PluginBackendSpec, case: &str) {
    let error = spec
        .sandbox_profile(&orbit_common::Env::capture(), None)
        .map(|_| ())
        .expect_err(case);
    assert!(
        matches!(error, orbit_common::OrbitError::PolicyDenied(_))
            && error.to_string().contains("spec.permissions.fs.write[0]")
            && error.to_string().contains("one exact folder"),
        "{case}: {error}"
    );
}

/// A write folder must name one exact folder on every platform: an entry whose
/// path holds `*` or `?`, as written, from settings, from the operator's grant
/// or behind a link, is refused, and nothing is created for it.
#[cfg(unix)]
#[test]
fn a_write_folder_named_with_a_wildcard_is_refused() {
    use std::os::unix::fs::symlink;

    use orbit_tools::plugin::{PluginConfigSection, refuse_covering_fs_write_roots};
    use orbit_types::plugin::parse_grants;

    use super::support::scoped_spec;

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let plugin = root.join("plugin");
    let data = root.join("data");
    for dir in [&plugin, &data, &data.join("star*"), &data.join("ask?")] {
        std::fs::create_dir(dir).expect("fixture dir");
    }
    symlink(data.join("star*"), data.join("to-star")).expect("link");
    symlink(data.join("ask?"), data.join("to-ask")).expect("link");
    let request = |entry: String, grants: &str| {
        let mut permissions = PluginPermissions::default();
        permissions.fs.write = vec![entry];
        let grants = parse_grants(&[grants.to_string()]).expect("grant the request");
        (*scoped_spec(plugin.join("backend"), &plugin, permissions, grants)).clone()
    };

    for name in [
        "star*",
        "ask?",
        "sta*",
        "star*/below",
        "to-star",
        "to-ask",
        "to-star/new",
    ] {
        let folder = data.join(name).display().to_string();
        let written = request(folder.clone(), "fs");
        let mut configured = request("{{config.out}}".to_string(), "fs");
        configured.config = PluginConfigSection::new(serde_json::json!({ "out": folder }));
        for (from, spec) in [("manifest", written), ("settings", configured)] {
            assert_write_folder_refused(&spec, &format!("{from}: {name}"));
            refuse_covering_fs_write_roots(&spec, None).expect_err("the plugin is not loaded");
        }
        // The request is ordinary; the narrower granted folder is what opens.
        let granted = request(data.display().to_string(), &format!("fs={folder}"));
        assert_write_folder_refused(&granted, &format!("grant: {name}"));
    }
    for made in ["star*/below", "star*/new"] {
        assert!(!data.join(made).exists(), "{made} is not created");
    }

    let ordinary = request(data.display().to_string(), "fs");
    refuse_covering_fs_write_roots(&ordinary, None).expect("an ordinary folder loads");
    let profile = ordinary
        .sandbox_profile(&orbit_common::Env::capture(), None)
        .expect("profile for an ordinary folder");
    assert_eq!(profile.write, std::slice::from_ref(&data));
    assert_eq!(
        profile.macos_fs_rules().modify,
        [format!("{}/**", data.display())]
    );
}

/// The write folder is checked again when the backend starts: a link that came
/// to lead to a folder named with a wildcard after the profile was built is
/// refused.
#[cfg(unix)]
#[test]
fn a_write_link_changed_after_the_profile_is_refused_at_launch() {
    use std::os::unix::fs::symlink;

    use orbit_exec::{EnvironmentMode, ExecRequest, StdinMode, run_process};

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let plugin = root.join("plugin");
    let link = root.join("link");
    for dir in [&plugin, &root.join("plain"), &root.join("star*")] {
        std::fs::create_dir(dir).expect("fixture dir");
    }
    symlink(root.join("plain"), &link).expect("link");
    let mut permissions = PluginPermissions::default();
    permissions.fs.write = vec![link.display().to_string()];
    let profile = spec(
        plugin.join("backend"),
        &plugin,
        permissions,
        &[PluginGrant::Fs],
    )
    .sandbox_profile(&orbit_common::Env::capture(), None)
    .expect("the link leads to an ordinary folder");

    std::fs::remove_file(&link).expect("remove link");
    symlink(root.join("star*"), &link).expect("link");
    let request = ExecRequest {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "exit 0".to_string()],
        current_dir: None,
        timeout_ms: Some(5_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(Vec::new()),
        debug: false,
    };
    let error = run_process(&orbit_common::Env::capture(), &request, &profile)
        .map(|_| ())
        .expect_err("not started");
    assert!(error.to_string().contains("one exact folder"), "{error}");
}

/// A launch that is refused for a folder name leaves nothing behind: no program
/// link folder and no callback record.
#[cfg(unix)]
#[test]
fn a_refused_launch_makes_no_program_links_or_callback_record() {
    use std::os::unix::fs::PermissionsExt;

    use orbit_tools::Tool;
    use orbit_tools::plugin::BrokeredCaller;
    use orbit_types::policy::ResolvedFsProfile;

    use super::support::{stub_backend, tool};

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let plugin = root.join("plugin");
    let workspace = root.join("workspace");
    let named = root.join("star*");
    let tools = root.join("tools");
    for dir in [&plugin, &workspace, &named, &tools] {
        std::fs::create_dir(dir).expect("fixture dir");
    }
    let program = tools.join("hello");
    std::fs::write(&program, "#!/bin/sh\n").expect("program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut demo = (*spec(
        stub_backend(&plugin, "#!/bin/sh\n"),
        &plugin,
        PluginPermissions::default(),
        &[],
    ))
    .clone();
    demo.programs = vec!["hello".to_string()];
    demo.program_paths = [("hello".to_string(), program)].into();
    let global_root = demo.global_root.clone();
    let backend = tool(std::sync::Arc::new(demo), None);

    let ordinary = orbit_tools::ToolContext {
        workspace_root: Some(workspace.clone()),
        ..context(&workspace)
    };
    let direct = orbit_tools::ToolContext {
        workspace_root: Some(named.clone()),
        ..ordinary.clone()
    };
    let brokered = orbit_tools::ToolContext {
        brokered_caller: Some(BrokeredCaller {
            worktree: named.clone(),
            fs_profile: ResolvedFsProfile {
                name: "implementer".to_string(),
                read: vec!["**".to_string()],
                modify: Vec::new(),
            },
            proc_allowed_programs: vec!["hello".to_string()],
            proc_disallowed_programs: None,
        }),
        ..ordinary
    };
    for (launch, ctx) in [("direct", direct), ("brokered", brokered)] {
        let error = backend
            .execute(&ctx, serde_json::json!({}))
            .expect_err("no launch");
        assert!(
            error.to_string().contains("read as wildcards"),
            "{launch}: {error}"
        );
        for made in ["plugins/.programs", "state/plugin-callbacks"] {
            assert!(!global_root.join(made).exists(), "{launch}: {made}");
        }
    }
}

/// A plugin root or state folder that text cannot name exactly is refused
/// before any rule or folder is made from it.
#[cfg(target_os = "linux")]
#[test]
fn a_plugin_folder_must_be_valid_utf8_to_render_roots() {
    use std::os::unix::ffi::OsStrExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    let plugin = root.join("plugin");
    let unnamed = root.join(std::ffi::OsStr::from_bytes(b"unnamed-\xff"));
    for dir in [&plugin, &unnamed] {
        std::fs::create_dir(dir).expect("fixture dir");
    }
    let link = root.join("linked");
    std::os::unix::fs::symlink(&unnamed, &link).expect("link");
    let mut permissions = PluginPermissions::default();
    permissions.fs.write = vec!["{{plugin_state}}".to_string()];
    let ordinary = spec(
        plugin.join("backend"),
        &plugin,
        permissions,
        &[PluginGrant::Fs],
    );

    for folder in [&unnamed, &link] {
        let mut in_root = (*ordinary).clone();
        in_root.plugin_root.clone_from(folder);
        let mut in_state = (*ordinary).clone();
        in_state.state_dir = folder.join("state");
        for (spec, what) in [(in_root, "plugin root"), (in_state, "plugin state folder")] {
            assert_no_rules(&spec, &plugin, [what, "not valid UTF-8"]);
        }
    }
    assert!(!unnamed.join("state").exists(), "no folder is made");
}
