//  Crew admission, seed compatibility, layering and environment projection
//  through public config APIs. Cases that own the environment run in children.

fn default_crew_write_config(root: &Path, body: &str) {
    std::fs::create_dir_all(root).expect("config directory");
    std::fs::write(root.join("config.toml"), body).expect("config document");
}

fn assert_selected(
    roots: &ConfigRoots,
    expected: &str,
    source: ConfigValueSourceKind,
    source_path: Option<&Path>,
) {
    let resolved =
        ResolvedConfig::load(&orbit_common::Env::capture(), roots).expect("runtime admission");
    assert_eq!(resolved.default_crew.as_deref(), Some(expected));
    assert_eq!(
        resolved.snapshot.workflow_default_crew,
        resolved.default_crew
    );
    let effective =
        load_effective_config(&orbit_common::Env::capture(), roots).expect("effective admission");
    let row = effective
        .values()
        .iter()
        .find(|row| row.key == KEY)
        .expect("default-crew provenance");
    assert_eq!(row.value, serde_json::json!(expected));
    assert_eq!(effective.value_for(KEY), Some(row.value.clone()));
    assert_eq!(row.source.kind(), source);
    assert_eq!(row.source.path(), source_path);
    assert_eq!(
        row.built_in,
        ConfigSnapshot::default()
            .value_for(KEY)
            .expect("shipped crew")
    );
    if source == ConfigValueSourceKind::Environment {
        let fallback = row.fallback.as_ref().expect("built-in fallback");
        assert_eq!(fallback.layer, ConfigValueSourceKind::BuiltIn);
        assert_eq!(fallback.value, row.built_in);
    } else if source == ConfigValueSourceKind::BuiltIn {
        assert!(row.fallback.is_none());
    }
}

fn assert_invalid_provider(error: OrbitError) {
    let OrbitError::InvalidInput(message) = error else {
        panic!("expected provider admission refusal, got {error}");
    };
    assert!(
        message.contains("CONSTELLATION_DEFAULT_PROVIDER has invalid value"),
        "wrong admission cause: {message}"
    );
}

#[test]
fn default_crew_admission_and_provenance_do_not_depend_on_file_presence() {
    const CHILD: &str = "ORBIT_CONFIG_DEFAULT_CREW_CHILD";
    const TEST: &str = "default_crew_admission_and_provenance_do_not_depend_on_file_presence";
    if std::env::var_os(CHILD).is_none() {
        for provider in [
            None,
            Some("claude"),
            Some("codex"),
            Some("antigravity"),
            Some("muse"),
            Some(""),
            Some(" \t "),
            Some(INVALID_PROVIDER),
        ] {
            let output = tempfile::tempdir().expect("child output directory");
            let mut command = Command::new(std::env::current_exe().expect("test binary"));
            command
                .args(["--exact", TEST, "--nocapture"])
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", output.path())
                .env("USERPROFILE", output.path())
                .env("TMPDIR", output.path())
                .env("TEMP", output.path())
                .env("TMP", output.path());
            if let Some(provider) = provider {
                command.env(PROVIDER_ENV, provider);
            }
            let result = run_child_test(&mut command, TEST, output.path());
            assert_child_test_passed(TEST, result.status, &result.stdout, &result.stderr);
        }
        return;
    }

    let provider = std::env::var(PROVIDER_ENV).ok();
    let shipped = ConfigSnapshot::default();
    assert_eq!(
        shipped.workflow_default_crew.as_deref(),
        Some("opus"),
        "ORB-15556: the built-in snapshot must stay independent of the host environment"
    );
    let (expected, source) = match provider.as_deref() {
        Some("claude") => ("opus", ConfigValueSourceKind::Environment),
        // ORB-15556: the documented codex mapping was bypassed for absent files.
        Some("codex") => ("sol", ConfigValueSourceKind::Environment),
        // ORB-18120: the removed antigravity and muse crew names map to their
        // replacement built-in crews.
        Some("antigravity") => ("neon", ConfigValueSourceKind::Environment),
        Some("muse") => ("muse-ember", ConfigValueSourceKind::Environment),
        _ => (
            shipped
                .workflow_default_crew
                .as_deref()
                .expect("shipped crew"),
            ConfigValueSourceKind::BuiltIn,
        ),
    };

    for (global, workspace) in [
        (None, None),
        (Some(""), None),
        (None, Some("")),
        (Some(""), Some("")),
        (None, Some("[plugin_enablement]\ngraph = false\n")),
    ] {
        let directory = tempfile::tempdir().expect("fixture directory");
        let roots = ConfigRoots::new(
            directory.path().join("global"),
            directory.path().join("workspace"),
        );
        if let Some(body) = global {
            default_crew_write_config(roots.global(), body);
        }
        if let Some(body) = workspace {
            default_crew_write_config(roots.workspace(), body);
        }
        if provider.as_deref() == Some(INVALID_PROVIDER) {
            assert_invalid_provider(
                ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
                    .expect_err("invalid provider"),
            );
            assert_invalid_provider(
                load_effective_config(&orbit_common::Env::capture(), &roots)
                    .expect_err("invalid provider"),
            );
        } else {
            assert_selected(&roots, expected, source, None);
            if workspace.is_some_and(|body| !body.is_empty()) {
                assert_eq!(
                    ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
                        .expect("plugin-only file")
                        .plugin_enablement
                        .get("graph"),
                    Some(&false)
                );
            }
        }

        // Either file wins over valid or invalid environment input, and the
        // effective value names the file that actually supplied it.
        default_crew_write_config(roots.global(), "[workflow]\ndefault_crew = 'opus'\n");
        let global_path = roots.global().join("config.toml");
        assert_selected(
            &roots,
            "opus",
            ConfigValueSourceKind::Global,
            Some(&global_path),
        );
        default_crew_write_config(roots.workspace(), "[workflow]\ndefault_crew = 'luna'\n");
        let workspace_path = roots.workspace().join("config.toml");
        assert_selected(
            &roots,
            "luna",
            ConfigValueSourceKind::Workspace,
            Some(&workspace_path),
        );
    }
}

#[test]
fn default_crew_refuses_a_lone_claude_crew_without_a_fallback() {
    let directory = tempfile::tempdir().expect("fixture directory");
    let roots = ConfigRoots::new(
        directory.path().join("global"),
        directory.path().join("workspace"),
    );
    default_crew_write_config(
        roots.global(),
        "[crews.claude]\nprovider = \"claude\"\nmodel = \"claude-opus-5-5\"\n",
    );
    // No provider variable: the refusal must not depend on the runner's environment.
    let env = orbit_common::Env::from_vars(Vec::<(String, String)>::new());
    let error =
        ResolvedConfig::load(&env, &roots).expect_err("a lone claude crew must not be selected");
    let OrbitError::InvalidInput(message) = error else {
        panic!("expected default-crew refusal, got {error}");
    };
    assert!(
        message.contains(
            "[workflow].default_crew must be set when defining [crews.*]; choose one of: \"claude\""
        ),
        "wrong refusal: {message}"
    );
}

#[test]
fn workspace_review_seeding_names_muse_ember_and_legacy_crews_still_load() {
    let env = orbit_common::Env::from_vars(Vec::<(String, String)>::new());
    for (families, expected_timing, expected_pool, expected_comment_fragment) in [
        (
            vec!["muse"],
            "before_landing",
            vec!["muse-ember"],
            "luna, haiku, muse-ember and hydrogen",
        ),
        (
            vec!["antigravity"],
            "before_landing",
            vec!["hydrogen"],
            "luna, haiku, muse-ember and hydrogen",
        ),
        (
            vec![],
            "off",
            Vec::new(),
            "luna, haiku, muse-ember or hydrogen",
        ),
    ] {
        let global = tempfile::tempdir().expect("global tempdir");
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let seed = orbit_config::ConfigSeed::from_families(families);
        orbit_config::seed_default_config(&global.path().join("config.toml"), Some(&seed))
            .expect("seed global config");
        let roots = ConfigRoots::new(global.path(), workspace.path());
        orbit_config::seed_workspace_review(&env, &roots, orbit_types::workflow::ShipMode::Pr)
            .expect("seed workspace review");
        let body =
            std::fs::read_to_string(workspace.path().join("config.toml")).expect("read workspace");
        assert!(
            !body.contains("muse-spark"),
            "seeded workspace config must not mention muse-spark:\n{body}"
        );
        assert!(
            body.contains(expected_comment_fragment),
            "expected `{expected_comment_fragment}` in:\n{body}"
        );
        let table: toml::Table = body.parse().expect("valid workspace TOML");
        assert_eq!(table["review"]["timing"].as_str(), Some(expected_timing));
        let pool: Vec<&str> = table["workflow"]["purpose_crews"]["pre_landing_review"]
            .as_array()
            .expect("pre_landing_review pool")
            .iter()
            .map(|entry| entry.as_str().expect("crew name"))
            .collect();
        assert_eq!(pool, expected_pool);
    }

    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    default_crew_write_config(
        global.path(),
        "[workflow]\ndefault_crew = \"muse-spark\"\nlow_complexity_crews = [\"muse-spark\"]\nmedium_complexity_crews = [\"hydrogen\"]\n",
    );
    let loaded = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        .expect("existing config naming muse-spark and hydrogen still loads");
    assert_eq!(loaded.default_crew.as_deref(), Some("muse-spark"));
    assert_eq!(
        loaded.crews["muse-spark"].assignment.model,
        "muse-spark-1.3"
    );
    assert_eq!(
        loaded.crews["hydrogen"].assignment.model,
        "gemini-4-hydrogen-high"
    );
    assert_eq!(
        loaded.crews["muse-ember"].assignment.model,
        "muse-ember-1.1"
    );
    assert_eq!(
        loaded.crews["helium"].assignment.model,
        "gemini-helium-high"
    );
}
