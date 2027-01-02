// `workflow.approval_hold_tags`: which proposals wait for a person.

/// Load the hold list from a global and a workspace `config.toml` list. An
/// empty list writes no `approval_hold_tags` line, so that layer keeps its default.
fn load_hold_tags(global_list: &str, workspace_list: &str) -> Result<Vec<String>, String> {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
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
}

/// Unset holds both security tags and `breaking-change`; a list is normalized
/// and replaces the default, the workspace's replaces the global one, and a
/// blank tag fails the load.
#[test]
fn approval_hold_tags_default_to_security_and_breaking_change_and_layer_as_a_whole_list() {
    assert_eq!(
        load_hold_tags("", "").expect("load config"),
        ["security", "security-review", "breaking-change"]
    );
    assert_eq!(
        load_hold_tags("[\" Billing \"]", "").expect("load config"),
        ["billing"]
    );
    assert_eq!(
        load_hold_tags("[\"billing\"]", "[\"legal\"]").expect("load config"),
        ["legal"]
    );
    assert!(
        load_hold_tags("[\"billing\"]", "[]")
            .expect("load config")
            .is_empty()
    );
    let error = load_hold_tags("[\"  \"]", "").expect_err("a blank tag is refused");
    assert!(error.contains("workflow.approval_hold_tags"), "{error}");
}

/// A hold tag takes the persisted task-tag form: a leading hyphen is a valid
/// tag, and case and surrounding whitespace do not change which tag it is.
#[test]
fn approval_hold_tags_take_the_persisted_task_tag_form() {
    assert_eq!(
        load_hold_tags("[\"-legal\"]", "").expect("load config"),
        ["-legal"]
    );
    assert_eq!(
        load_hold_tags("[\" Équipe \", \"-LEGAL\", \"-legal\"]", "").expect("load config"),
        ["équipe", "-legal"]
    );
    assert_eq!(
        load_hold_tags("", "[\"-legal\"]").expect("load config"),
        ["-legal"]
    );
}

/// Pull requests leave out the text of a task the list holds, and a file that
/// still sets the removed `pr.publish_held_task_text` cannot publish it.
#[test]
fn held_task_text_is_always_withheld_from_pull_requests() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let withholds = |body: &str| {
        fs::write(workspace.path().join("config.toml"), body).expect("write config");
        let conventions = ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
            .expect("load config")
            .pr
            .conventions;
        ["security", "security-review", "breaking-change", "billing"]
            .map(|tag| conventions.withholds_task_text(&[tag.to_string()]))
    };
    assert_eq!(withholds(""), [true, true, true, false]);
    let listed = "[workflow]\napproval_hold_tags = [\"billing\"]\n";
    assert_eq!(withholds(listed), [false, false, false, true]);
    let published = "[pr]\npublish_held_task_text = true\n";
    assert_eq!(withholds(published), [true, true, true, false]);
}
