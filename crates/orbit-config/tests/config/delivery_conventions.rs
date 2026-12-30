// Delivery convention templates are refused when the configuration loads.

/// An unknown placeholder fails the load naming the key and the placeholder,
/// and a template missing what Orbit reads back from history is refused.
#[test]
fn delivery_templates_refuse_unknown_placeholders_and_missing_markers_at_load() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let load_workspace = |body: &str| {
        fs::write(workspace.path().join("config.toml"), body).expect("write workspace config");
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
            .map_err(|error| error.to_string())
    };

    let refusals = [
        (
            "[pr]\ntitle_template = \"{{ticket}}: {{title}}\"\n",
            ["pr.title_template", "{{ticket}}"],
        ),
        (
            "[commit]\nbody_template = \"{{ext.}}\"\n",
            ["commit.body_template", "{{ext.}}"],
        ),
        (
            "[commit]\nsubject_template = \"{{type}}: {{title}} {{task_id}}\"\n",
            ["commit.subject_template", "[{{task_id}}]"],
        ),
        (
            "[branch]\nname_template = \"{{prefix}}/{{task_id}}\"\n",
            ["branch.name_template", "{{hash}}"],
        ),
        (
            "[branch]\nname_template = \"{{prefix}}/{{title}}-{{task_id}}-{{hash}}\"\n",
            ["branch.name_template", "{{title}}"],
        ),
        (
            "[branch]\nname_template = \"..{{task_id}}-{{hash}}\"\n",
            ["branch.name_template", "'..'"],
        ),
        (
            "[pr]\nreviewers = [\"octo\", \"--admin\"]\n",
            ["pr.reviewers", "'--admin'"],
        ),
        (
            "[pr]\nlabels = [\"enhancement\", \"--label\"]\n",
            ["pr.labels", "'--label'"],
        ),
        (
            "[pr]\nawaiting_approval_label = \" \"\n",
            ["pr.awaiting_approval_label", "empty"],
        ),
        (
            "[pr]\nawaiting_approval_label = \" . \"\n",
            ["pr.awaiting_approval_label", "'.' or '..'"],
        ),
        (
            "[pr]\nawaiting_approval_label = \"..\"\n",
            ["pr.awaiting_approval_label", "'.' or '..'"],
        ),
        (
            "[pr]\nawaiting_approval_label = \"needs\\nyes\"\n",
            ["pr.awaiting_approval_label", "control character"],
        ),
        (
            "[pr]\nbody_template = \"../outside.md\"\n",
            ["pr.body_template", ".."],
        ),
    ];
    for (body, needles) in refusals {
        let error = load_workspace(body).expect_err(body);
        assert!(
            needles.iter().all(|needle| error.contains(needle)),
            "{body} -> {error}"
        );
    }

    let config = load_workspace(
        "[pr]\ntitle_template = \"{{ type }}: {{title}} ({{ext.jira}})\"\n\
         [commit]\nsubject_template = \"{{type}}({{ext.jira}}): {{title}} [{{task_id}}]\"\n\
         [branch]\nname_template = \"{{prefix}}/{{ext.jira}}-{{task_id}}-{{hash}}\"\n",
    )
    .expect("known placeholders load");
    let conventions = &config.pr.conventions;
    assert!(conventions.pr_title.is_some() && conventions.commit_subject.is_some());
    assert_eq!(
        conventions.branch_name.source(),
        "{{prefix}}/{{ext.jira}}-{{task_id}}-{{hash}}"
    );
}

#[test]
fn ci_handoff_steps_trim_and_keep_case_distinct_patterns() {
    let roots = Roots::new();
    fs::write(
        roots.workspace_config(),
        "[workflow.ci_infrastructure_retry]\nhandoff_steps = [\" Await * \", \"await *\", \"Await *\"]\n",
    )
    .expect("write workspace config");

    assert_eq!(roots.load().pr.ci_handoff_steps, ["Await *", "await *"]);
}

#[test]
fn ci_handoff_steps_admit_leading_hyphens_and_refuse_blank_entries() {
    let roots = Roots::new();
    fs::write(
        roots.workspace_config(),
        "[workflow.ci_infrastructure_retry]\nhandoff_steps = [\" - Await * \"]\n",
    )
    .expect("write workspace config");
    assert_eq!(roots.load().pr.ci_handoff_steps, ["- Await *"]);

    fs::write(
        roots.workspace_config(),
        "[workflow.ci_infrastructure_retry]\nhandoff_steps = [\" \"]\n",
    )
    .expect("write workspace config");
    let error = ResolvedConfig::load(&orbit_common::Env::capture(), &roots.config_roots())
        .expect_err("a blank handoff pattern is refused")
        .to_string();
    assert!(
        error.contains("workflow.ci_infrastructure_retry.handoff_steps")
            && error.contains("empty entry"),
        "{error}"
    );
}

/// The reviewable-lines exclusion is empty unless a workspace sets it, and
/// it is not the non-code class: an invalid glob is refused by name.
#[test]
fn non_reviewable_paths_default_empty_and_refuse_an_invalid_glob() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let load_workspace = |body: &str| {
        fs::write(workspace.path().join("config.toml"), body).expect("write workspace config");
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
            .map_err(|error| error.to_string())
    };

    let defaults = load_workspace("").expect("defaults load");
    assert!(
        defaults.snapshot.workflow_non_reviewable_paths.is_empty(),
        "an unset exclusion counts every non-rename line"
    );
    assert!(
        !defaults.snapshot.workflow_non_code_paths.is_empty(),
        "docs and config stay in the non-code class, not the exclusion"
    );

    let configured =
        load_workspace("[workflow]\nnon_reviewable_paths = [\"**/*.golden\", \"**/*.lock\"]\n")
            .expect("globs load");
    assert_eq!(
        configured.snapshot.workflow_non_reviewable_paths,
        vec!["**/*.golden".to_string(), "**/*.lock".to_string()]
    );
    assert!(
        !configured.snapshot.workflow_non_code_paths.is_empty(),
        "setting the exclusion does not clear the non-code class"
    );

    let refused = load_workspace("[workflow]\nnon_reviewable_paths = [\"../generated\"]\n")
        .expect_err("a parent glob is refused");
    assert!(
        refused.contains("workflow.non_reviewable_paths"),
        "{refused}"
    );
}

#[test]
fn pr_required_fields_defaults_empty_normalizes_and_refuses_invalid_entries() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let load_workspace = |body: &str| {
        fs::write(workspace.path().join("config.toml"), body).expect("write workspace config");
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
            .map_err(|error| error.to_string())
    };

    let defaults = load_workspace("").expect("defaults load");
    assert!(
        defaults.pr.conventions.required_fields.is_empty(),
        "unconfigured workspaces leave pr.required_fields empty"
    );

    let configured = load_workspace(
        "[pr]\nrequired_fields = [\" Cases\", \"Coverage\", \"cases\", \"Cost\", \"Validation\"]\n",
    )
    .expect("valid required_fields loads");
    assert_eq!(
        configured.pr.conventions.required_fields,
        vec!["Cases", "Coverage", "Cost", "Validation"]
    );

    for invalid in [
        "[pr]\nrequired_fields = [\" \"]\n",
        "[pr]\nrequired_fields = [\"-Cases\"]\n",
        "[pr]\nrequired_fields = [\"Cases:\"]\n",
        "[pr]\nrequired_fields = [\"Cases\\nCoverage\"]\n",
    ] {
        let error = load_workspace(invalid).expect_err(invalid);
        assert!(error.contains("pr.required_fields"), "{invalid} -> {error}");
    }
}

#[test]
fn commit_role_emails_cover_unset_partial_all_four_shared_layering_and_invalid_values() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let env = orbit_common::Env::capture();
    let load_workspace = |body: &str| {
        fs::write(workspace.path().join("config.toml"), body).expect("write workspace config");
        ResolvedConfig::load(&env, &roots)
    };

    // Unset: every role stays None and effective settings show built-in unset.
    let unset = load_workspace("").expect("unset config loads");
    assert_eq!(
        unset.pr.conventions.commit_emails,
        orbit_types::workflow::CommitEmails::default()
    );
    let effective_unset = load_effective_config(&env, &roots).expect("effective unset");
    let source_kind = |values: &[orbit_config::EffectiveConfigValue], key: &str| {
        values
            .iter()
            .find(|entry| entry.key == key)
            .map(|entry| entry.source.kind())
    };
    for key in [
        "commit.implementer_email",
        "commit.reviewer_email",
        "commit.recovery_email",
        "commit.committer_email",
    ] {
        assert_eq!(
            effective_unset.value_for(key),
            Some(serde_json::Value::Null)
        );
        assert_eq!(
            source_kind(effective_unset.values(), key),
            Some(ConfigValueSourceKind::BuiltIn),
            "{key}"
        );
    }

    // Partial: plus-addressed GitHub noreply for implementer and custom committer;
    // reviewer and recovery retain None (built-in defaults).
    let partial = load_workspace(
        "[commit]\n\
         implementer_email = \"270255973+orbit-agent-01@users.noreply.github.com\"\n\
         committer_email = \"orbit-bot@example.com\"\n",
    )
    .expect("partial config loads");
    assert_eq!(
        partial.pr.conventions.commit_emails.implementer.as_deref(),
        Some("270255973+orbit-agent-01@users.noreply.github.com")
    );
    assert_eq!(partial.pr.conventions.commit_emails.reviewer, None);
    assert_eq!(partial.pr.conventions.commit_emails.recovery, None);
    assert_eq!(
        partial.pr.conventions.commit_emails.committer.as_deref(),
        Some("orbit-bot@example.com")
    );
    let effective_partial = load_effective_config(&env, &roots).expect("effective partial");
    assert_eq!(
        source_kind(effective_partial.values(), "commit.implementer_email"),
        Some(ConfigValueSourceKind::Workspace)
    );
    assert_eq!(
        source_kind(effective_partial.values(), "commit.reviewer_email"),
        Some(ConfigValueSourceKind::BuiltIn)
    );

    // All four configured + workspace overrides global layer cleanly.
    fs::write(
        global.path().join("config.toml"),
        "[commit]\nimplementer_email = \"global-impl@example.com\"\n\
         reviewer_email = \"global-rev@example.com\"\n",
    )
    .expect("write global config");
    let all_four = load_workspace(
        "[commit]\n\
         implementer_email = \"impl@example.com\"\n\
         reviewer_email = \"rev@example.com\"\n\
         recovery_email = \"rec@example.com\"\n\
         committer_email = \"committer@example.com\"\n",
    )
    .expect("all four load");
    assert_eq!(
        all_four.pr.conventions.commit_emails,
        orbit_types::workflow::CommitEmails {
            implementer: Some("impl@example.com".to_string()),
            reviewer: Some("rev@example.com".to_string()),
            recovery: Some("rec@example.com".to_string()),
            committer: Some("committer@example.com".to_string()),
        }
    );

    // Shared email across all four roles is allowed.
    let shared = load_workspace(
        "[commit]\n\
         implementer_email = \"shared-bot@example.com\"\n\
         reviewer_email = \"shared-bot@example.com\"\n\
         recovery_email = \"shared-bot@example.com\"\n\
         committer_email = \"shared-bot@example.com\"\n",
    )
    .expect("shared email loads");
    assert_eq!(
        shared.pr.conventions.commit_emails,
        orbit_types::workflow::CommitEmails {
            implementer: Some("shared-bot@example.com".to_string()),
            reviewer: Some("shared-bot@example.com".to_string()),
            recovery: Some("shared-bot@example.com".to_string()),
            committer: Some("shared-bot@example.com".to_string()),
        }
    );

    // Invalid values fail both load and staged ConfigStore writes before persistence.
    let _ = fs::remove_file(global.path().join("config.toml"));
    for (field, key, raw) in [
        ("implementer_email", "commit.implementer_email", ""),
        ("implementer_email", "commit.implementer_email", "   "),
        (
            "reviewer_email",
            "commit.reviewer_email",
            "Orbit Reviewer <rev@example.com>",
        ),
        (
            "recovery_email",
            "commit.recovery_email",
            "<rec@example.com>",
        ),
        (
            "committer_email",
            "commit.committer_email",
            "a@example.com, b@example.com",
        ),
        (
            "implementer_email",
            "commit.implementer_email",
            "bot@example.com\\nCo-authored-by: evil <x@y.com>",
        ),
        (
            "reviewer_email",
            "commit.reviewer_email",
            "bot@example.com\\r",
        ),
        ("recovery_email", "commit.recovery_email", "bot@localhost"),
        ("committer_email", "commit.committer_email", "not-an-email"),
    ] {
        let body = format!("[commit]\n{field} = \"{raw}\"\n");
        let error = load_workspace(&body)
            .expect_err(&format!("must reject {body}"))
            .to_string();
        assert!(error.contains(key), "{body} -> {error}");
    }

    // Staged ConfigStore validation rejects control characters and display names too.
    fs::write(workspace.path().join("config.toml"), "").expect("reset workspace config");
    let mut store = ConfigStore::open(
        &env,
        ConfigScope::Workspace,
        workspace.path().join("config.toml"),
    )
    .expect("load workspace store");
    store
        .set_value("commit.implementer_email", "Orbit <bot@example.com>")
        .expect("stage value in memory");
    let error = store
        .validate_workspace_for_set("commit.implementer_email", global.path())
        .expect_err("staged invalid email must fail validation")
        .to_string();
    assert!(error.contains("commit.implementer_email"), "{error}");
}
