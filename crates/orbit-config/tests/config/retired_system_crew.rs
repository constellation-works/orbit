//  The retired system lane through the public loader: `workflow.system_crew`
//  is an ordinary unknown key, so load warns and ignores it, and it defines or
//  aliases no `system` crew. System work routes through the complexity pools;
//  a `[crews.system]` table is an ordinary crew.

/// Load `body` as the workspace config, returning it with the warnings the
/// load logged.
fn load_workspace(body: &str) -> (ResolvedConfig, String) {
    let directory = tempfile::tempdir().expect("tempdir");
    let roots = ConfigRoots::new(
        directory.path().join("global"),
        directory.path().join("workspace"),
    );
    retired_system_crew_write_config(roots.workspace(), body);
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(Capture(buffer.clone()))
        .with_ansi(false)
        .finish();
    let config = tracing::subscriber::with_default(subscriber, || {
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
    })
    .expect("config loads");
    let logs = String::from_utf8(buffer.lock().expect("capture").clone()).expect("utf-8 logs");
    (config, logs)
}

fn retired_system_crew_write_config(root: &Path, body: &str) {
    std::fs::create_dir_all(root).expect("config directory");
    std::fs::write(root.join("config.toml"), body).expect("config document");
}

fn warned_unknown(logs: &str) -> bool {
    logs.lines()
        .any(|line| line.contains(RETIRED_SYSTEM_CREW_KEY) && line.contains("unknown config key"))
}

#[test]
fn system_crew_key_loads_as_unknown_and_aliases_nothing() {
    let (config, logs) = load_workspace(LEGACY);

    assert!(
        warned_unknown(&logs),
        "the purged key warns as unknown: {logs}"
    );
    // Neither the configured crew nor the legacy `qa` table is mirrored onto
    // a synthesized `system` entry any more, so the name is the retired lane.
    assert!(!config.crews.contains_key(RETIRED_SYSTEM_CREW));
    assert!(names_retired_system_crew("system", &config.crews));
    assert!(!names_retired_system_crew("haiku", &config.crews));

    admit_settable_config_key(RETIRED_SYSTEM_CREW_KEY).expect_err("unknown key is not settable");
}

#[test]
fn built_in_registry_has_no_system_crew_and_a_configured_one_is_ordinary() {
    let (built_in, logs) = load_workspace("[workflow]\n");
    assert!(!built_in.crews.contains_key(RETIRED_SYSTEM_CREW));
    assert!(!warned_unknown(&logs), "no warning without the key: {logs}");

    let (configured, _) = load_workspace(
        "[workflow]\ndefault_crew = \"system\"\n\n[crews.system]\nprovider = \"codex\"\nmodel = \"fixture-model\"\n",
    );
    assert!(configured.crews.contains_key(RETIRED_SYSTEM_CREW));
    assert!(
        !names_retired_system_crew("system", &configured.crews),
        "a [crews.system] table is an ordinary crew, not the retired lane"
    );
}
