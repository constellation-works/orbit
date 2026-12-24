//  Ignored optional crew properties name the config file that set them. A
//  layered load merges the two files, so attribution must come from the layer
//  that supplied the field, not from the merged document's path.

fn ignored_crew_write_config(root: &Path, body: &str) {
    std::fs::write(root.join("config.toml"), body).expect("write config");
}

fn config_file_display(root: &Path) -> String {
    redact_home_dir(&root.join("config.toml").display().to_string())
}

#[test]
fn ignored_crew_effort_names_global_file_when_only_global_sets_it() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    ignored_crew_write_config(
        global.path(),
        r#"
[workflow]
default_crew = "sol"

[crews.sol]
model = "m"
provider = "codex"
effort = "bogus"
"#,
    );
    ignored_crew_write_config(workspace.path(), "[decision_channel]\nenabled = true\n");

    let config = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("layered config with an ignored effort loads");

    assert_eq!(config.ignored_crew_properties.len(), 1);
    let ignored = config
        .ignored_crew_properties
        .first()
        .expect("invalid global effort is reported as ignored");
    assert_eq!(
        ignored.config,
        config_file_display(global.path()),
        "the global file supplied the ignored effort, so it must be named"
    );
    assert!(
        ignored.remediation().contains(&ignored.config),
        "remediation must point at the file that holds the bad value: {}",
        ignored.remediation(),
    );
}

#[test]
fn ignored_crew_effort_names_workspace_file_when_workspace_sets_it() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    ignored_crew_write_config(
        global.path(),
        r#"
[workflow]
default_crew = "sol"

[crews.sol]
model = "m"
provider = "codex"
effort = "high"
"#,
    );
    ignored_crew_write_config(
        workspace.path(),
        r#"
[crews.sol]
effort = "bogus"
"#,
    );

    let config = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("layered config with an ignored effort loads");

    assert_eq!(config.ignored_crew_properties.len(), 1);
    let ignored = config
        .ignored_crew_properties
        .first()
        .expect("invalid workspace effort is reported as ignored");
    assert_eq!(
        ignored.config,
        config_file_display(workspace.path()),
        "the workspace file supplied the ignored effort, so it must be named"
    );
}

#[test]
fn invalid_crew_model_names_global_file_and_keeps_config_loadable() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    ignored_crew_write_config(
        global.path(),
        r#"
[workflow]
default_crew = "sol"

[crews.sol]
model = "gpt-6.2-sol"
provider = "codex"

[crews.helium]
model = "gemini-helium-xhigh"
provider = "antigravity"
"#,
    );
    ignored_crew_write_config(workspace.path(), "[decision_channel]\nenabled = true\n");

    let config = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("layered config with an invalid unused antigravity model loads");

    assert_eq!(
        config.crews["helium"].assignment.model,
        "gemini-helium-xhigh"
    );
    assert_eq!(config.invalid_crew_models.len(), 1);
    let invalid = &config.invalid_crew_models[0];
    assert_eq!(invalid.config, config_file_display(global.path()));
    assert_eq!(invalid.crew, "helium");
    assert_eq!(invalid.model, "gemini-helium-xhigh");
    assert!(
        invalid.warning_message().contains("[crews.helium].model"),
        "{}",
        invalid.warning_message()
    );
    assert!(
        invalid.remediation().contains(&invalid.config),
        "{}",
        invalid.remediation()
    );
}

#[test]
fn invalid_crew_model_names_workspace_file_when_workspace_sets_it() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    ignored_crew_write_config(
        global.path(),
        r#"
[workflow]
default_crew = "sol"

[crews.sol]
model = "gpt-6.2-sol"
provider = "codex"

[crews.helium]
model = "gemini-helium-high"
provider = "antigravity"
"#,
    );
    ignored_crew_write_config(
        workspace.path(),
        r#"
[crews.helium]
model = "gemini-helium-xhigh"
"#,
    );

    let config = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("layered config with workspace invalid antigravity model loads");

    assert_eq!(config.invalid_crew_models.len(), 1);
    assert_eq!(
        config.invalid_crew_models[0].config,
        config_file_display(workspace.path())
    );
}

#[test]
fn config_store_validate_for_set_refuses_invalid_antigravity_model_and_provider_switch() {
    let temp = tempfile::tempdir().expect("config tempdir");
    let path = temp.path().join("config.toml");
    std::fs::write(
        &path,
        r#"
[workflow]
default_crew = "sol"

[crews.sol]
model = "gpt-6.2-sol"
provider = "codex"

[crews.helium]
model = "gemini-helium-xhigh"
provider = "antigravity"
"#,
    )
    .expect("write config");

    let store =
        ConfigStore::open(&orbit_common::EnvSnapshot::capture(), ConfigScope::Global, &path)
            .expect("open");
    let model_err = store
        .validate_for_set("crews.helium.model")
        .expect_err("setting invalid antigravity model must fail")
        .to_string();
    assert!(
        model_err.contains("gemini-helium-xhigh") && model_err.contains("Antigravity"),
        "{model_err}"
    );
    let provider_err = store
        .validate_for_set("crews.helium.provider")
        .expect_err("switching legacy gemini model to antigravity must fail")
        .to_string();
    assert!(
        provider_err.contains("gemini-helium-xhigh") && provider_err.contains("Antigravity"),
        "{provider_err}"
    );
    store
        .validate_for_set("crews.sol.model")
        .expect("unrelated valid crew edit remains allowed");
}

#[test]
fn config_store_validate_global_for_set_refuses_cross_layer_invalid_antigravity_models() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let global_path = global.path().join("config.toml");
    let original = r#"
[workflow]
default_crew = "sol"

[crews.sol]
model = "gpt-6.2-sol"
provider = "codex"

[crews.helium]
model = "gpt-6.2-sol"
provider = "codex"
"#;
    ignored_crew_write_config(global.path(), original);

    ignored_crew_write_config(
        workspace.path(),
        "[crews.helium]\nprovider = \"antigravity\"\n",
    );
    let mut store = ConfigStore::open(
        &orbit_common::EnvSnapshot::capture(),
        ConfigScope::Global,
        global_path.clone(),
    )
    .expect("open global store");
    let key = "crews.helium.model";
    store
        .set_value(key, "gemini-helium-xhigh")
        .expect("stage invalid layered model");
    store
        .validate_for_set(key)
        .expect("global document alone accepts a codex model");
    let error = store
        .validate_global_for_set(key, workspace.path())
        .expect_err("global model edit must be refused under workspace antigravity provider")
        .to_string();
    assert!(
        error.contains("gemini-helium-xhigh") && error.contains("Antigravity"),
        "{error}"
    );

    store
        .set_value("crews.sol.model", "gpt-6.3-sol")
        .expect("stage unrelated valid crew edit");
    store
        .validate_global_for_set("crews.sol.model", workspace.path())
        .expect("unrelated valid crew edit remains allowed");

    ignored_crew_write_config(
        workspace.path(),
        "[crews.helium]\nmodel = \"gemini-helium-xhigh\"\n",
    );
    let mut store = ConfigStore::open(
        &orbit_common::EnvSnapshot::capture(),
        ConfigScope::Global,
        global_path,
    )
    .expect("reopen global store");
    let key = "crews.helium.provider";
    store
        .set_value(key, "antigravity")
        .expect("stage provider switch");
    store
        .validate_for_set(key)
        .expect("global model is valid for antigravity by itself");
    let error = store
        .validate_global_for_set(key, workspace.path())
        .expect_err("global provider switch must be refused against workspace model")
        .to_string();
    assert!(
        error.contains("gemini-helium-xhigh") && error.contains("Antigravity"),
        "{error}"
    );
}

#[test]
fn resolved_audit_db_path_succeeds_when_config_is_invalid() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    ignored_crew_write_config(
        global.path(),
        "[workflow]\ndefault_crew = \"does_not_exist\"\n",
    );

    let roots = ConfigRoots::new(global.path(), workspace.path());
    assert!(
        ResolvedConfig::load(&orbit_common::EnvSnapshot::capture(), &roots).is_err(),
        "precondition: config fails admission"
    );
    let audit_db = orbit_config::resolved_audit_db_path(
        &orbit_common::EnvSnapshot::capture(),
        &roots,
    )
    .expect("audit db path must not depend on config validation");
    assert_eq!(audit_db, global.path().join("orbit.db"));
}
