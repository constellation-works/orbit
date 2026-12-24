// `workflow.task_types`: the ordered task-type list admits and
// rejects through the same registry row a config load uses.

/// The admitted type list one load of `body` gives, or its error.
fn load_types(body: &str) -> Result<Vec<TaskTypeDefinition>, String> {
    load_config(body).map(|config| config.snapshot.task_types().to_vec())
}

#[test]
fn task_types_default_to_empty_and_admit_an_ordered_list() {
    assert_eq!(load_types("").expect("empty loads"), Vec::new());
    let types = load_types(
        "[[workflow.task_types]]\n\
         name = \"review\"\n\
         tags = [\"no-diff-expected\"]\n\
         [[workflow.task_types]]\n\
         name = \"ui\"\n\
         tags = [\"ui\"]\n\
         paths = [\"web/**\"]\n",
    )
    .expect("valid list loads");
    assert_eq!(types.len(), 2);
    assert_eq!(types[0].name, "review");
    assert_eq!(types[1].paths, ["web/**"]);
}

#[test]
fn task_types_reject_duplicate_reserved_and_matchless_entries() {
    let duplicate = load_types(
        "[[workflow.task_types]]\nname = \"review\"\ntags = [\"a\"]\n\
         [[workflow.task_types]]\nname = \"review\"\ntags = [\"b\"]\n",
    )
    .expect_err("duplicate names are refused");
    assert!(duplicate.contains("review"), "{duplicate}");
    let reserved = load_types("[[workflow.task_types]]\nname = \"other\"\ntags = [\"a\"]\n")
        .expect_err("other is refused");
    assert!(reserved.contains("other"), "{reserved}");
    let matchless = load_types("[[workflow.task_types]]\nname = \"empty\"\n")
        .expect_err("an entry with neither tags nor paths is refused");
    assert!(matchless.contains("empty"), "{matchless}");
}

#[test]
fn classification_takes_the_first_match_and_falls_back_to_other() {
    let types = vec![
        TaskTypeDefinition {
            name: "review".into(),
            tags: vec!["no-diff-expected".into()],
            paths: Vec::new(),
        },
        TaskTypeDefinition {
            name: "ui".into(),
            tags: vec!["ui".into()],
            paths: vec!["web/**".into()],
        },
    ];
    // Tag match beats a later path match; first entry wins.
    assert_eq!(
        classify_task_type(
            &types,
            &["no-diff-expected".into()],
            &["file:web/app.rs".into()],
        ),
        "review"
    );
    assert_eq!(
        classify_task_type(&types, &[], &["file:web/app.rs".into()]),
        "ui"
    );
    assert_eq!(classify_task_type(&types, &[], &["dir:web".into()]), "ui");
    // A canonical symbol selector matches by its backing file.
    assert_eq!(
        classify_task_type(&types, &[], &["symbol:web/src/lib.rs#App:struct".into()],),
        "ui"
    );
    // A symbol selector without `#<name>:<kind>` names no path.
    assert_eq!(
        classify_task_type(&types, &[], &["symbol:web::App".into()]),
        "other"
    );
    // Anchor-less selectors (module:, command:) never match a path glob.
    let wildcard_types = vec![TaskTypeDefinition {
        name: "wildcard".into(),
        tags: Vec::new(),
        paths: vec!["*".into()],
    }];
    assert_eq!(
        classify_task_type(&wildcard_types, &[], &["module:orbit_core".into()]),
        "other"
    );
    assert_eq!(
        classify_task_type(&wildcard_types, &[], &["command:task".into()]),
        "other"
    );
    assert_eq!(classify_task_type(&[], &["ui".into()], &[]), "other");
}

// `workflow.crew_performance_types` is no longer translated: a file that still
// spells it loads with the unknown-setting warning, and `workflow.task_types`
// keeps its default until the file states the list under its own name.
#[test]
fn task_types_retired_crew_performance_spelling_is_an_unknown_setting() {
    if !isolated("task_types_retired_crew_performance_spelling_is_an_unknown_setting") {
        return;
    }
    let directory = tempfile::tempdir().expect("config roots");
    let roots = ConfigRoots::new(
        directory.path().join("global"),
        directory.path().join("workspace"),
    );
    fs::create_dir_all(roots.workspace()).expect("workspace config directory");
    let path = roots.workspace().join("config.toml");
    let retired = "workflow.crew_performance_types";
    fs::write(
        &path,
        "[[workflow.crew_performance_types]]\nname = \"review\"\ntags = [\"no-diff-expected\"]\n",
    )
    .expect("retired config");

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(Capture(buffer.clone()))
        .with_ansi(false)
        .finish();
    let config = tracing::subscriber::with_default(subscriber, || {
        ResolvedConfig::load(&orbit_common::EnvSnapshot::capture(), &roots)
    })
    .expect("an unknown setting does not prevent loading");
    assert!(
        config.snapshot.task_types().is_empty(),
        "the retired spelling is not translated, so task types keep their default"
    );
    let logs = String::from_utf8(buffer.lock().expect("logs").clone()).expect("utf8");
    assert!(
        logs.lines()
            .any(|line| line.contains("unknown config key") && line.contains(retired)),
        "the retired spelling warns as an unknown setting: {logs}"
    );
    assert!(
        !logs.contains("config key is deprecated"),
        "the retired spelling is no longer a deprecated key: {logs}"
    );
    let keys = orbit_config::unknown_config_keys_at(&path).expect("unknown-key diagnosis");
    assert_eq!(
        keys.iter().map(|key| key.key.as_str()).collect::<Vec<_>>(),
        [retired]
    );
    for error in [
        admit_config_key(retired).expect_err("config get refuses the retired spelling"),
        admit_settable_config_key(retired).expect_err("config set refuses the retired spelling"),
    ] {
        assert!(
            error.to_string().contains("unknown config key"),
            "ordinary unknown-key refusal: {error}"
        );
    }

    fs::write(
        &path,
        "[[workflow.task_types]]\nname = \"review\"\ntags = [\"no-diff-expected\"]\n",
    )
    .expect("accepted config");
    let config = ResolvedConfig::load(&orbit_common::EnvSnapshot::capture(), &roots)
        .expect("the accepted spelling loads");
    let names: Vec<&str> = config
        .snapshot
        .task_types()
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(names, ["review"]);
}
