// Unknown settings must remain loadable, visible and quiet on repeated loads.
#[test]
fn unknown_config_keys_warn_once_per_file_and_suggest_known_keys() {
    if !isolated("unknown_config_keys_warn_once_per_file_and_suggest_known_keys") {
        return;
    }
    let directory = tempfile::tempdir().expect("config roots");
    let roots = ConfigRoots::new(
        directory.path().join("global"),
        directory.path().join("workspace"),
    );
    // `[routines]` is a retired table with no recognition window: an unknown table.
    let body = "[workflow]\nbase_branc = 'main'\n[task.approval]\ndelegate_approval = true\n\
                [future]\n[routines]\nrole = 'source'\n";
    for root in [roots.global(), roots.workspace()] {
        fs::create_dir_all(root).expect("config directory");
        fs::write(root.join("config.toml"), body).expect("config file");
    }
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(Capture(buffer.clone()))
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..3 {
            ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
                .expect("unknown keys do not prevent loading");
        }
    });
    let logs = String::from_utf8(buffer.lock().expect("logs").clone()).expect("utf8");
    let warnings: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("unknown config key"))
        .collect();
    assert_eq!(
        warnings.len(),
        8,
        "one warning per file and unknown path: {logs}"
    );
    for root in [roots.global(), roots.workspace()] {
        let path = redact_home_dir(&root.join("config.toml").display().to_string());
        // `[task]` has no registered keys left, so the unknown table is reported whole.
        for key in ["workflow.base_branc", "task", "future", "routines"] {
            assert_eq!(
                warnings
                    .iter()
                    .filter(|line| line.contains(&path) && line.contains(key))
                    .count(),
                1,
                "{logs}"
            );
        }
    }
    assert!(
        warnings
            .iter()
            .filter(|line| line.contains("workflow.base_branc"))
            .all(|line| line.contains("workflow.base_branch")),
        "typo warnings name the nearest known key: {logs}"
    );
}

#[test]
fn retired_workflow_setting_uses_the_unknown_key_path() {
    if !isolated("retired_workflow_setting_uses_the_unknown_key_path") {
        return;
    }
    let directory = tempfile::tempdir().expect("config roots");
    let roots = ConfigRoots::new(
        directory.path().join("global"),
        directory.path().join("workspace"),
    );
    fs::create_dir_all(roots.workspace()).expect("workspace config directory");
    let path = roots.workspace().join("config.toml");
    let retired_key = ["auto", "ship"].join("_");
    let dotted_key = format!("workflow.{retired_key}");
    let body = format!("[workflow]\n{retired_key} = true\nbase_branch = \"agent-main\"\n");
    fs::write(&path, body).expect("config file");

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(Capture(buffer.clone()))
        .with_ansi(false)
        .finish();
    let config = tracing::subscriber::with_default(subscriber, || {
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
    })
    .expect("unknown workflow key does not prevent loading");
    assert_eq!(config.snapshot.workflow_base_branch, "agent-main");

    let logs = String::from_utf8(buffer.lock().expect("logs").clone()).expect("utf8");
    assert!(
        logs.lines()
            .any(|line| line.contains("unknown config key") && line.contains(&dotted_key)),
        "the retired setting uses the ordinary unknown-key warning: {logs}"
    );
    assert!(
        !logs.contains("DEPRECATED_CONFIG_KEY_WARNING"),
        "the retired setting no longer has a compatibility warning: {logs}"
    );

    let keys = orbit_config::unknown_config_keys_at(&path).expect("unknown-key diagnosis");
    assert_eq!(
        keys.iter().map(|key| key.key.as_str()).collect::<Vec<_>>(),
        [dotted_key.as_str()]
    );
    for error in [
        admit_config_key(&dotted_key).expect_err("config get refuses unknown key"),
        admit_settable_config_key(&dotted_key).expect_err("config set refuses unknown key"),
    ] {
        assert!(
            error.to_string().contains("unknown config key"),
            "ordinary unknown-key refusal: {error}"
        );
    }
    assert!(admit_config_key("workflow.base_branch").is_ok());
}

#[test]
fn unknown_config_diagnosis_preserves_known_and_extension_settings() {
    if !isolated("unknown_config_diagnosis_preserves_known_and_extension_settings") {
        return;
    }
    let directory = tempfile::tempdir().expect("config root");
    let path = directory.path().join("config.toml");
    let body = r#"
[workflow]
default_crew = "fixture"
[workflow.tag_instructions]
"any.tag" = { implement = "notes.md" }
[crews.fixture]
provider = "codex"
model = "fixture"
effrot = "high"
[plugins.future]
anything = { nested = true }
[runtime]
[review]
before_pr = false
reviewers = 2
[operation]
future = true
review_minutes = 7
"#;
    fs::write(&path, body).expect("config");
    ResolvedConfig::load(
        &orbit_common::Env::capture(),
        &ConfigRoots::new(directory.path(), directory.path()),
    )
    .expect("unknown review fields load");
    let keys = orbit_config::unknown_config_keys_at(&path).expect("diagnosis");
    assert_eq!(
        keys.iter().map(|key| key.key.as_str()).collect::<Vec<_>>(),
        [
            "crews.fixture.effrot",
            "operation",
            "review.before_pr",
            "review.reviewers",
            "runtime",
        ]
    );
    assert_eq!(keys[0].suggestion.as_deref(), Some("crews.fixture.effort"));
    let mut store = ConfigStore::open(&orbit_common::Env::capture(), ConfigScope::Global, &path)
        .expect("store");
    for key in &keys {
        assert!(store.remove_unknown_key(key).expect("remove unknown"));
        assert!(
            !store
                .remove_unknown_key(key)
                .expect("stale diagnosis removes nothing")
        );
    }
    store.validate().expect("known fields remain valid");
    store.save().expect("save");
    let updated: toml::Value =
        toml::from_str(&fs::read_to_string(&path).expect("updated")).expect("TOML");
    assert_eq!(
        updated["plugins"]["future"]["anything"]["nested"].as_bool(),
        Some(true)
    );
    assert_eq!(
        updated["workflow"]["tag_instructions"]["any.tag"]["implement"].as_str(),
        Some("notes.md")
    );
    assert!(updated["review"].get("before_pr").is_none());
    assert!(updated.get("operation").is_none());
    assert!(updated.get("runtime").is_none());
    assert!(orbit_config::unknown_config_keys_present(&updated).is_empty());
}

#[test]
fn unknown_literal_dotted_key_cleanup_never_removes_a_known_path() {
    if !isolated("unknown_literal_dotted_key_cleanup_never_removes_a_known_path") {
        return;
    }
    let directory = tempfile::tempdir().expect("config root");
    let path = directory.path().join("config.toml");
    fs::write(
        &path,
        "\"workflow.base_branch\" = 'stale'\n[workflow]\nbase_branch = 'agent-main'\n",
    )
    .expect("config");
    let keys = orbit_config::unknown_config_keys_at(&path).expect("diagnosis");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].key, "\"workflow.base_branch\"");
    let mut store = ConfigStore::open(&orbit_common::Env::capture(), ConfigScope::Global, &path)
        .expect("store");
    assert!(
        store
            .remove_unknown_key(&keys[0])
            .expect("remove literal key")
    );
    store.save().expect("save");
    let config = ResolvedConfig::load(
        &orbit_common::Env::capture(),
        &ConfigRoots::new(directory.path(), directory.path()),
    )
    .expect("load");
    assert_eq!(config.snapshot.workflow_base_branch, "agent-main");
}

#[test]
fn review_host_evidence_is_a_known_setting_and_its_neighbours_stay_unknown() {
    if !isolated("review_host_evidence_is_a_known_setting_and_its_neighbours_stay_unknown") {
        return;
    }
    let directory = tempfile::tempdir().expect("config roots");
    let roots = ConfigRoots::new(
        directory.path().join("global"),
        directory.path().join("workspace"),
    );
    for root in [roots.global(), roots.workspace()] {
        fs::create_dir_all(root).expect("config directory");
    }
    let global = roots.global().join("config.toml");
    let workspace = roots.workspace().join("config.toml");
    fs::write(&global, HOST_EVIDENCE_RULE).expect("global rules");
    assert!(
        orbit_config::unknown_config_keys_at(&global)
            .expect("global diagnosis")
            .is_empty(),
        "live host-evidence rules are not unknown"
    );
    fs::write(&workspace, "[review]\nhost_evidence = []\nreviewers = 2\n").expect("workspace");
    let keys = orbit_config::unknown_config_keys_at(&workspace).expect("workspace diagnosis");
    assert_eq!(
        keys.iter().map(|key| key.key.as_str()).collect::<Vec<_>>(),
        ["review.reviewers"],
        "only the neighbouring key is unknown"
    );
    let config =
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots).expect("host evidence loads");
    let rules = &config.operation.review_host_evidence;
    assert_eq!(rules.source, OperationLayerSource::Workspace);
    assert!(
        rules.value.is_empty(),
        "an explicit empty list clears the global rule: {rules:?}"
    );
    let mut store = ConfigStore::open(
        &orbit_common::Env::capture(),
        ConfigScope::Workspace,
        &workspace,
    )
    .expect("store");
    for key in &keys {
        assert!(store.remove_unknown_key(key).expect("remove neighbour"));
        assert!(
            !store
                .remove_unknown_key(key)
                .expect("stale diagnosis removes nothing")
        );
    }
    store.save().expect("save");
    let updated: toml::Value =
        toml::from_str(&fs::read_to_string(&workspace).expect("updated")).expect("TOML");
    assert_eq!(
        updated["review"]["host_evidence"].as_array().map(Vec::len),
        Some(0),
        "the explicit empty list survives cleanup"
    );
    assert!(updated["review"].get("reviewers").is_none());
    assert!(orbit_config::unknown_config_keys_present(&updated).is_empty());
}

// Standalone store admission has no layered loader, so it must report the
// retired explorer paths itself, and layered admission must still do so too.
#[test]
fn retired_explorer_paths_warn_in_standalone_and_layered_admission() {
    if !isolated("retired_explorer_paths_warn_in_standalone_and_layered_admission") {
        return;
    }
    let directory = tempfile::tempdir().expect("config roots");
    let body = r#"
[workflow]
default_crew = "fixture"
[workflow.explore]
enabled = true
[workflow.purpose_crews]
explorer = "fixture"
[crews.fixture]
provider = "codex"
model = "fixture"
"#;
    let capture = |run: &dyn Fn()| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(Capture(buffer.clone()))
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        String::from_utf8(buffer.lock().expect("logs").clone()).expect("utf8")
    };
    let assert_warns = |logs: &str, path: &std::path::Path, mode: &str| {
        let config = redact_home_dir(&path.display().to_string());
        for key in ["workflow.explore", "workflow.purpose_crews.explorer"] {
            assert!(
                logs.lines().any(|line| line.contains("unknown config key")
                    && line.contains(&config)
                    && line.contains(key)),
                "{mode} admission warns for {key}: {logs}"
            );
        }
    };

    let standalone = directory.path().join("standalone.toml");
    fs::write(&standalone, body).expect("standalone config");
    let logs = capture(&|| {
        let store = ConfigStore::open(
            &orbit_common::Env::capture(),
            ConfigScope::Global,
            &standalone,
        )
        .expect("store");
        store.snapshot().expect("retired keys do not prevent loading");
        store.validate().expect("retired keys validate");
    });
    assert_warns(&logs, &standalone, "standalone");

    let roots = ConfigRoots::new(
        directory.path().join("global"),
        directory.path().join("workspace"),
    );
    fs::create_dir_all(roots.global()).expect("global config directory");
    let layered = roots.global().join("config.toml");
    fs::write(&layered, body).expect("layered config");
    let logs = capture(&|| {
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
            .expect("retired keys do not prevent loading");
    });
    assert_warns(&logs, &layered, "layered");
}

// A removed and a deprecated key each warn with their text as the message and
// their details as fields; the name of the constant holding the text never
// reaches the log (ORB-45515).
#[test]
fn removed_and_deprecated_key_warnings_print_their_text_as_the_message() {
    if !isolated("removed_and_deprecated_key_warnings_print_their_text_as_the_message") {
        return;
    }
    let directory = tempfile::tempdir().expect("config roots");
    let roots = ConfigRoots::new(
        directory.path().join("global"),
        directory.path().join("workspace"),
    );
    fs::create_dir_all(roots.global()).expect("global config directory");
    let path = roots.global().join("config.toml");
    fs::write(
        &path,
        "[tasks]\nid_start = 7\n[machine]\nworker_containment_strict = true\n",
    )
    .expect("config file");

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(Capture(buffer.clone()))
        .with_ansi(false)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
            .expect("removed and deprecated keys do not prevent loading");
    });

    let logs = String::from_utf8(buffer.lock().expect("logs").clone()).expect("utf8");
    assert!(
        !logs.contains("REMOVED_CONFIG_KEY_WARNING")
            && !logs.contains("DEPRECATED_CONFIG_KEY_WARNING"),
        "warnings print their text, not the name of the constant holding it (ORB-45515): {logs}"
    );
    let config = redact_home_dir(&path.display().to_string());
    // Pins the opening sentence of each warning; the message is that text.
    for (key, message) in [
        ("tasks.id_start", "config key is removed and ignored"),
        (
            "machine.worker_containment_strict",
            "config key is deprecated",
        ),
    ] {
        assert!(
            logs.lines().any(|line| line.contains(&format!(": {message}"))
                && line.contains(&format!("config={config}"))
                && line.contains(&format!("key=\"{key}\""))
                && line.contains(" note=\"")),
            "{key} warns with its text as the message and config, key and note as fields (ORB-45515): {logs}"
        );
    }
}
