//  Config path/value admission and write conflict behavior through ConfigStore.
//  Two writers of one `config.toml` never erase each other's successful edit
//  [ORB-15555]: a store opened before another writer saved refuses to save,
//  and writers that run open-to-save under the write lock serialize, each
//  validating and persisting the version that includes the other's edit.

fn open(path: &Path) -> ConfigStore {
    ConfigStore::open(&orbit_common::EnvSnapshot::capture(), ConfigScope::Workspace, path)
        .expect("open workspace store")
}

fn set_key(store: &mut ConfigStore, global_root: &Path, key: &str, value: &str) {
    store.set_value(key, value).expect("set");
    store
        .validate_workspace_for_set(key, global_root)
        .expect("validate");
}

fn set_toggle(store: &mut ConfigStore, global_root: &Path, plugin: &str, enabled: bool) {
    store
        .set_document_value(&plugin_enablement_key(plugin), &enabled.to_string())
        .expect("set toggle");
    store
        .validate_workspace_with_global(global_root)
        .expect("validate toggle");
}

#[test]
fn script_ceiling_keys_are_admitted_in_the_global_config_and_bounded() {
    let roots = Roots::new();
    let global_path = roots.global.path().join("config.toml");
    let env = orbit_common::EnvSnapshot::capture();
    for (key, value, refused) in [
        ("machine.script_timeout_max_seconds", "7200", "4294967296"),
        ("machine.script_scratch_max_bytes", "2147483648", "0"),
    ] {
        let mut store = ConfigStore::open(&env, ConfigScope::Global, &global_path)
            .expect("open global config");
        store.set_value(key, value).expect("set the ceiling");
        store.validate().expect("admit the ceiling");

        store.set_value(key, refused).expect("stage the value");
        let error = store
            .validate()
            .expect_err("a ceiling outside its range must be refused")
            .to_string();
        assert!(error.contains(key), "{error}");
    }
}

#[test]
fn global_only_workspace_key_refusal_points_to_global_config_and_leaves_workspace_unchanged() {
    let roots = Roots::new();
    let workspace_path = roots.workspace_config();
    let global_path = roots.global.path().join("config.toml");
    let before = std::fs::read(&workspace_path).expect("read initial workspace config");
    let mut store = ConfigStore::open_for_workspace_set(
        &orbit_common::EnvSnapshot::capture(),
        &workspace_path,
        &global_path,
        WorkspaceInitMode::RequireExisting,
    )
    .expect("open existing workspace config");

    let refusal = store
        .set_value("machine.worker_cpu_quota", "16")
        .expect_err("a global-only key must be refused in the workspace config")
        .to_string();
    let global_path_text = redact_home_dir(&global_path.display().to_string());
    let workspace_path_text = redact_home_dir(&workspace_path.display().to_string());
    assert!(
        refusal.contains(&global_path_text),
        "the refusal must identify the config file selected by --global: {refusal}"
    );
    assert!(
        !refusal.contains(&workspace_path_text),
        "the refusal must not identify the workspace file as the machine config: {refusal}"
    );
    assert_eq!(
        std::fs::read(&workspace_path).expect("read workspace config after refusal"),
        before,
        "refusing a global-only key leaves workspace config bytes unchanged"
    );

    let acts_refusal = store
        .set_value("acts.host_workspace", "\"ws_host\"")
        .expect_err("acts.host_workspace must be refused in the workspace config")
        .to_string();
    assert!(
        acts_refusal.contains("--global") && acts_refusal.contains(&global_path_text),
        "acts.host_workspace workspace write refusal must point to --global: {acts_refusal}"
    );
    assert_eq!(
        std::fs::read(&workspace_path).expect("read workspace config after acts refusal"),
        before
    );

    // Global `[acts]` loads cleanly, while `[acts]` in a workspace config file is refused.
    std::fs::write(&global_path, "[acts]\nhost_workspace = \"ws_host\"\n")
        .expect("write global acts");
    let config_roots = ConfigRoots::new(roots.global.path(), roots.workspace.path());
    let loaded = ResolvedConfig::load(&orbit_common::EnvSnapshot::capture(), &config_roots)
        .expect("global [acts] loads");
    assert_eq!(
        loaded.snapshot.acts_host_workspace.as_deref(),
        Some("ws_host")
    );

    // `acts.env_pass` is the names a `free_form` act may ask for: sorted,
    // global only, and never an `ORBIT_*` name.
    assert!(loaded.snapshot.acts_env_pass.is_empty());
    std::fs::write(
        &global_path,
        "[acts]\nenv_pass = [\"GH_TOKEN\", \"CARGO_HOME\", \"GH_TOKEN\"]\n",
    )
    .expect("write global acts.env_pass");
    let loaded = ResolvedConfig::load(&orbit_common::EnvSnapshot::capture(), &config_roots)
        .expect("global acts.env_pass loads");
    assert_eq!(loaded.snapshot.acts_env_pass, ["CARGO_HOME", "GH_TOKEN"]);
    for (value, why) in [
        ("[\"ORBIT_OPERATOR\"]", "never passed an ORBIT_* variable"),
        ("[\"NOT A NAME\"]", "invalid variable name"),
    ] {
        std::fs::write(&global_path, format!("[acts]\nenv_pass = {value}\n"))
            .expect("write a refused acts.env_pass");
        let refusal = ResolvedConfig::load(&orbit_common::EnvSnapshot::capture(), &config_roots)
            .expect_err("acts.env_pass must refuse the name")
            .to_string();
        assert!(refusal.contains(why), "{value}: {refusal}");
    }
    std::fs::write(&global_path, "[acts]\nhost_workspace = \"ws_host\"\n")
        .expect("restore global acts");
    let env_pass_refusal = store
        .set_value("acts.env_pass", "[\"GH_TOKEN\"]")
        .expect_err("acts.env_pass must be refused in the workspace config")
        .to_string();
    assert!(
        env_pass_refusal.contains("--global"),
        "acts.env_pass workspace write refusal must point to --global: {env_pass_refusal}"
    );

    std::fs::write(&workspace_path, "[acts]\nhost_workspace = \"ws_other\"\n")
        .expect("write workspace acts");
    let load_refusal = ResolvedConfig::load(&orbit_common::EnvSnapshot::capture(), &config_roots)
        .expect_err("workspace [acts] section must fail load")
        .to_string();
    assert!(
        load_refusal.contains("[acts]") && load_refusal.contains("global"),
        "workspace [acts] load refusal must name [acts] and global config: {load_refusal}"
    );
}

#[test]
fn a_store_opened_before_another_save_refuses_to_replace_it() {
    let roots = Roots::new();
    let path = roots.workspace_config();
    let global = roots.global.path();

    let mut first = open(&path);
    let mut second = open(&path);
    set_key(&mut first, global, "decision_channel.enabled", "true");
    set_key(&mut second, global, "workflow.base_branch", "agent-main");

    first.save().expect("first save lands");
    let before = std::fs::read_to_string(&path).expect("read after first save");
    let refused = second
        .save()
        .expect_err("a save over content written after this store opened must be refused");
    assert!(
        matches!(refused, OrbitError::Store(_)),
        "a stale save is a store conflict, not a validation or I/O failure: {refused:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("read after refusal"),
        before,
        "the refused save leaves the first writer's file untouched"
    );

    let config = roots.load();
    assert!(
        config.snapshot.decision_channel_enabled,
        "first edit survives"
    );
    assert_eq!(config.workflow_base_branch, "main");

    // Reapplied to the current file, the second edit keeps the first.
    let mut reopened = open(&path);
    set_key(&mut reopened, global, "workflow.base_branch", "agent-main");
    reopened.save().expect("reapplied save lands");
    let config = roots.load();
    assert!(
        config.snapshot.decision_channel_enabled,
        "first edit still holds"
    );
    assert_eq!(config.workflow_base_branch, "agent-main");
}

#[test]
fn a_store_saves_again_after_its_own_save() {
    let roots = Roots::new();
    let path = roots.workspace_config();
    let global = roots.global.path();

    let mut store = open(&path);
    set_key(&mut store, global, "decision_channel.enabled", "true");
    store.save().expect("first save");
    set_key(&mut store, global, "workflow.base_branch", "agent-main");
    store
        .save()
        .expect("its own earlier save is not someone else's edit");

    let config = roots.load();
    assert!(config.snapshot.decision_channel_enabled);
    assert_eq!(config.workflow_base_branch, "agent-main");
}

#[test]
fn plugin_toggle_and_config_writers_refuse_each_others_stale_saves() {
    let roots = Roots::new();
    let path = roots.workspace_config();
    let global = roots.global.path();

    // A config edit opened before a toggle write is refused...
    let mut config_writer = open(&path);
    let mut toggle_writer = open(&path);
    set_key(
        &mut config_writer,
        global,
        "decision_channel.enabled",
        "true",
    );
    set_toggle(&mut toggle_writer, global, "alpha", false);
    toggle_writer.save().expect("toggle save lands");
    config_writer
        .save()
        .expect_err("a config save must not erase the toggle written after it opened");
    assert_eq!(roots.toggles().get("alpha"), Some(&false));

    // ...and a toggle edit opened before a config write is refused too.
    let mut config_writer = open(&path);
    let mut toggle_writer = open(&path);
    set_key(
        &mut config_writer,
        global,
        "workflow.base_branch",
        "agent-main",
    );
    set_toggle(&mut toggle_writer, global, "beta", false);
    config_writer.save().expect("config save lands");
    toggle_writer
        .save()
        .expect_err("a toggle save must not erase the config edit written after it opened");

    let config = roots.load();
    assert_eq!(config.workflow_base_branch, "agent-main");
    assert!(
        !config.snapshot.decision_channel_enabled,
        "the refused edit never landed"
    );
    assert_eq!(roots.toggles().get("alpha"), Some(&false));
    assert_eq!(roots.toggles().get("beta"), None);
}

#[test]
fn writers_under_the_write_lock_serialize_and_keep_both_edits() {
    let roots = Roots::new();
    let path = roots.workspace_config();
    let global = roots.global.path().to_path_buf();

    // The first writer holds the lock from open to save. The second starts
    // only once the first has opened and edited, so without the lock it would
    // read the same pre-edit version and its save would erase the first edit.
    let (started_tx, started_rx) = mpsc::channel();
    let second = ConfigStore::with_write_lock(&path, || {
        let mut store = open(&path);
        set_key(&mut store, &global, "decision_channel.enabled", "true");

        let second = std::thread::spawn({
            let path = path.clone();
            let global = global.clone();
            move || {
                started_tx.send(()).expect("signal start");
                ConfigStore::with_write_lock(&path, || {
                    let mut store = open(&path);
                    set_toggle(&mut store, &global, "alpha", false);
                    set_key(&mut store, &global, "workflow.base_branch", "agent-main");
                    store.save()
                })
            }
        });
        started_rx.recv().expect("second writer started");
        store.save()?;
        Ok(second)
    })
    .expect("first writer saves");

    second
        .join()
        .expect("second writer thread")
        .expect("second writer reads the first's save and lands");

    let config = roots.load();
    assert!(
        config.snapshot.decision_channel_enabled,
        "first edit survives"
    );
    assert_eq!(config.workflow_base_branch, "agent-main");
    assert_eq!(roots.toggles().get("alpha"), Some(&false));
}

#[test]
fn review_timing_writes_remain_readable_by_previous_readers() {
    let roots = Roots::new();
    let path = roots.workspace_config();
    for (alias, canonical) in [
        ("off", "off"),
        ("none", "off"),
        ("after_landing", "off"),
        ("after-landing", "off"),
        ("before_pr", "before_pr"),
        ("before-pr", "before_pr"),
        ("before_landing", "before_landing"),
        ("before-landing", "before_landing"),
    ] {
        // Cover deliberate CLI/subsystem writes and an unrelated doctor's
        // edit to a file already carrying an alias.
        for existing in [false, true] {
            let original = format!("[review]\n# operator note\ntiming = {alias:?} # keep this\n");
            std::fs::write(&path, if existing { &original } else { "" })
                .expect("review timing write round trip");
            let mut store = open(&path);
            if !existing {
                store
                    .set_value("review.timing", &format!("{alias:?}"))
                    .expect("review timing write round trip");
            }
            store
                .set_document_value("review.minutes", "45")
                .expect("review timing write round trip");
            store
                .validate_workspace_with_global(roots.global.path())
                .expect("review timing write round trip");
            store.save().expect("review timing write round trip");
            let text = std::fs::read_to_string(&path).expect("review timing write round trip");
            let document: toml::Value =
                toml::from_str(&text).expect("review timing write round trip");
            assert_eq!(
                document["review"]["timing"].as_str(),
                Some(canonical),
                "{alias}"
            );
            if existing {
                assert!(text.contains("# operator note") && text.contains("# keep this"));
            }
            assert_eq!(roots.load().snapshot.review_timing.as_str(), canonical);
            let saved = std::fs::read(&path).expect("review timing write round trip");
            store.save().expect("review timing write round trip");
            assert_eq!(
                std::fs::read(&path).expect("review timing write round trip"),
                saved,
                "idempotent save"
            );
        }
    }
}

#[test]
fn quoted_dotted_crew_keys_and_table_removal_preserve_same_prefix_crews() {
    let roots = Roots::new();
    let workspace_path = roots.workspace_config();
    std::fs::write(
        &workspace_path,
        concat!(
            "[workflow]\ndefault_crew = \"gpt-5.3.beta\"\n\n",
            "[crews.\"gpt-5\"]\nprovider = \"codex\"\nmodel = \"gpt-5\"\n\n",
            "[crews.\"gpt-5.3\"]\nprovider = \"codex\"\nmodel = \"gpt-5.3\"\n\n",
            "[crews.\"gpt-5.3.beta\"]\nprovider = \"claude\"\nmodel = \"gpt-5.3.beta\"\n",
        ),
    )
    .expect("write dotted crews");

    admit_config_key("crews.gpt-5.3.model").expect("admit dotted crew field");
    admit_config_key("crews.gpt-5.3.effort").expect("admit dotted crew optional field");
    admit_config_key("crews.gpt-5.3.effrot").expect_err("reject invalid dotted crew field");
    admit_config_key("crews.sol").expect_err("reject missing field");
    admit_config_key("crews..model").expect_err("reject empty crew name");
    admit_config_key("crews.gpt-5.3.").expect_err("reject trailing dot missing field");

    let mut store = open(&workspace_path);
    assert!(store.is_key_set("crews.gpt-5.3.model"));
    assert!(!store.is_key_set("crews.gpt-5.3.effort"));
    assert_eq!(
        store
            .effective_value("crews.gpt-5.3.model")
            .expect("read scoped model"),
        serde_json::json!("gpt-5.3")
    );

    store
        .set_value("crews.gpt-5.3.model", "\"gpt-5.3-codex\"")
        .expect("set dotted crew model");
    store
        .set_value("crews.gpt-5.3.effort", "\"high\"")
        .expect("set dotted crew effort");
    store
        .validate_workspace_with_global(roots.global.path())
        .expect("validate dotted crew writes");
    store.save().expect("save dotted crew writes");

    let effective =
        orbit_config::load_effective_config(
            &orbit_common::EnvSnapshot::capture(),
            &roots.config_roots(),
        )
        .expect("load effective config");
    assert_eq!(
        effective.value_for("crews.gpt-5.3.model"),
        Some(serde_json::json!("gpt-5.3-codex"))
    );
    assert_eq!(
        effective.value_for("crews.gpt-5.3.effort"),
        Some(serde_json::json!("high"))
    );
    assert_eq!(
        effective.value_for("crews.gpt-5.3.beta.model"),
        Some(serde_json::json!("gpt-5.3.beta"))
    );
    assert_eq!(
        effective.value_for("crews.gpt-5.3.beta.effort"),
        Some(serde_json::Value::Null)
    );
    assert_eq!(
        effective.value_for("crews.gpt-5.model"),
        Some(serde_json::json!("gpt-5"))
    );

    let mut store = open(&workspace_path);
    assert!(
        store
            .unset_value("crews.gpt-5.3.effort")
            .expect("unset dotted crew effort")
    );
    assert!(!store.is_key_set("crews.gpt-5.3.effort"));
    assert!(store.remove_crew_table("gpt-5.3").expect("remove gpt-5.3"));
    store
        .validate_workspace_with_global(roots.global.path())
        .expect("validate after removal");
    store.save().expect("save after removal");

    let after =
        orbit_config::load_effective_config(
            &orbit_common::EnvSnapshot::capture(),
            &roots.config_roots(),
        )
        .expect("reload effective config after removal");
    assert_eq!(after.value_for("crews.gpt-5.3.model"), None);
    assert_eq!(
        after.value_for("crews.gpt-5.3.effort"),
        None,
        "an absent dotted crew must not match a longer crew with the same prefix"
    );
    assert_eq!(
        after.value_for("crews.gpt-5.3.beta.model"),
        Some(serde_json::json!("gpt-5.3.beta"))
    );
    assert_eq!(
        after.value_for("crews.gpt-5.model"),
        Some(serde_json::json!("gpt-5"))
    );
}
