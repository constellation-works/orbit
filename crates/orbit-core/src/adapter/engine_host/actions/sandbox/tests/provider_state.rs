#[cfg(target_os = "linux")]
mod provider_state_root_validation {
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use crate::adapter::engine_host::actions::sandbox::provider_state::validated_linux_provider_state_root;

    #[test]
    fn rejects_root_and_home_wide_targets() {
        let home = tempfile::tempdir().expect("home");

        assert!(validated_linux_provider_state_root(Path::new("/"), Some(home.path())).is_err());
        assert!(validated_linux_provider_state_root(home.path(), Some(home.path())).is_err());
        assert!(
            validated_linux_provider_state_root(
                home.path().parent().expect("home parent"),
                Some(home.path()),
            )
            .is_err()
        );
    }

    /// Following symlinks must not let one widen the grant: containment is
    /// re-checked against the resolved destination. [ORB-11984]
    #[test]
    fn rejects_a_symlinked_root_that_resolves_into_the_home_directory() {
        let parent = tempfile::tempdir().expect("parent");
        let home = parent.path().join("home");
        std::fs::create_dir_all(&home).expect("create home");
        let escaping_root = home.join("provider");
        symlink(&home, &escaping_root).expect("create escaping root symlink");

        let error = validated_linux_provider_state_root(&escaping_root, Some(&home))
            .expect_err("reject a symlink resolving onto home");

        assert!(
            error.to_string().contains("broader than the user's home"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn rejects_relative_and_traversal_paths() {
        assert!(validated_linux_provider_state_root(Path::new("provider/state"), None).is_err());
        assert!(validated_linux_provider_state_root(Path::new("/tmp/../provider"), None).is_err());
    }

    #[test]
    fn honors_grok_home_and_treats_empty_overrides_as_unset() {
        use std::ffi::OsStr;

        use orbit_common::Env;
        use orbit_types::policy::ResolvedFsProfile;

        use crate::adapter::engine_host::actions::sandbox::provider_state;

        let empty_profile = || ResolvedFsProfile {
            name: "test".to_string(),
            read: Vec::new(),
            modify: Vec::new(),
            skip_rustdoc_env_pages: false,
        };
        let home_dir = tempfile::tempdir().expect("home");
        let home = home_dir.path().canonicalize().expect("canonical home");
        let custom_grok_dir = tempfile::tempdir().expect("grok home");
        let custom_grok = custom_grok_dir
            .path()
            .canonicalize()
            .expect("canonical grok home");

        let env = Env::from_vars([
            ("HOME", home.as_os_str()),
            ("GROK_HOME", custom_grok.as_os_str()),
            ("CODEX_HOME", OsStr::new("")),
            ("CLAUDE_CONFIG_DIR", OsStr::new("")),
            ("COPILOT_HOME", OsStr::new("")),
            ("XDG_CACHE_HOME", OsStr::new("")),
        ]);
        let mut resolved = empty_profile();
        provider_state::append_linux_provider_state_roots(&env, "copilot", &mut resolved)
            .expect("resolve copilot state roots");

        let expected = |path: std::path::PathBuf| path.display().to_string();
        assert!(resolved.modify.contains(&expected(custom_grok.clone())));
        assert!(!resolved.modify.contains(&expected(home.join(".grok"))));
        assert!(resolved.modify.contains(&expected(home.join(".codex"))));
        assert!(resolved.modify.contains(&expected(home.join(".claude"))));
        assert!(resolved.modify.contains(&expected(home.join(".gemini"))));
        assert!(resolved.modify.contains(&expected(home.join(".copilot"))));
        assert!(
            resolved
                .modify
                .contains(&expected(home.join(".cache").join("copilot")))
        );

        let empty_grok_env = Env::from_vars([
            ("HOME", home.as_os_str()),
            ("GROK_HOME", OsStr::new("")),
            ("XDG_CONFIG_HOME", OsStr::new("")),
            ("XDG_DATA_HOME", OsStr::new("")),
        ]);
        let mut muse_resolved = empty_profile();
        provider_state::append_linux_provider_state_roots(
            &empty_grok_env,
            "muse",
            &mut muse_resolved,
        )
        .expect("resolve muse state roots");
        assert!(muse_resolved.modify.contains(&expected(home.join(".grok"))));
        assert!(
            muse_resolved
                .modify
                .contains(&expected(home.join(".config").join("muse")))
        );
        assert!(
            muse_resolved
                .modify
                .contains(&expected(home.join(".local").join("share").join("muse")))
        );
    }
}
