// `workflow.approval_hold_tags`: which proposals wait for a person.

/// Unset holds both security tags; a list is normalized and replaces the default, the
/// workspace's replaces the global one, and a blank tag fails the load.
#[test]
fn approval_hold_tags_default_to_both_security_tags_and_layer_as_a_whole_list() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let load = |global_list: &str, workspace_list: &str| {
        for (dir, list) in [(&global, global_list), (&workspace, workspace_list)] {
            let body = if list.is_empty() {
                String::new()
            } else {
                format!("[workflow]\napproval_hold_tags = {list}\n")
            };
            fs::write(dir.path().join("config.toml"), body).expect("write config");
        }
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
            .map(|config| config.snapshot.workflow_approval_hold_tags)
            .map_err(|error| error.to_string())
    };

    assert_eq!(
        load("", "").expect("load config"),
        ["security", "security-review"]
    );
    assert_eq!(load("[\" Billing \"]", "").expect("load config"), ["billing"]);
    assert_eq!(load("[\"billing\"]", "[\"legal\"]").expect("load config"), ["legal"]);
    assert!(load("[\"billing\"]", "[]").expect("load config").is_empty());
    let error = load("[\"  \"]", "").expect_err("a blank tag is refused");
    assert!(error.contains("workflow.approval_hold_tags"), "{error}");
}

/// Pull requests leave out the text of a task the list holds, unless
/// `pr.publish_held_task_text` says otherwise.
#[test]
fn held_task_text_is_withheld_from_pull_requests_by_default() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let withholds = |body: &str| {
        fs::write(workspace.path().join("config.toml"), body).expect("write config");
        let conventions = ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
            .expect("load config")
            .pr
            .conventions;
        ["security", "billing"].map(|tag| conventions.withholds_task_text(&[tag.to_string()]))
    };
    assert_eq!(withholds(""), [true, false]);
    let listed = "[workflow]\napproval_hold_tags = [\"billing\"]\n";
    assert_eq!(withholds(listed), [false, true]);
    let published = "[pr]\npublish_held_task_text = true\n";
    assert_eq!(withholds(published), [false, false]);
}
