use orbit_common::fs::io::atomic_write_text;

use crate::repository::friction::taxonomy::{
    load_tag_taxonomy_with_descriptions, set_after_read_hook, set_after_taxonomy_file_read_hook,
};

#[test]
fn edit_between_read_and_stamp_is_not_cached_under_the_new_stamp() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();
    let tags_path = root.join("tags.yaml");

    // Seed the file with defaults plus one operator tag.
    load_tag_taxonomy_with_descriptions(&root).expect("seed");
    let seeded = std::fs::read_to_string(&tags_path).expect("read seed");
    atomic_write_text(&tags_path, &format!("{seeded}old-tag: \"Old\"\n")).expect("write old");

    // Replace the file after the loader read it but before it records a stamp.
    let hook_path = tags_path.clone();
    set_after_read_hook(move || {
        let current = std::fs::read_to_string(&hook_path).expect("read current");
        let edited = current.replace("old-tag: \"Old\"\n", "new-tag: \"Brand new vocabulary\"\n");
        atomic_write_text(&hook_path, &edited).expect("concurrent edit");
    });
    let first = load_tag_taxonomy_with_descriptions(&root).expect("racing load");
    assert!(first.contains_key("old-tag"));

    let after = load_tag_taxonomy_with_descriptions(&root).expect("later load");
    assert!(after.contains_key("new-tag"), "edit must be visible");
    assert!(
        !after.contains_key("old-tag"),
        "stale tag must not be served"
    );
}

#[test]
fn reconciliation_preserves_operator_save_after_file_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tags.yaml");
    atomic_write_text(&path, "custom: Old description\n").expect("initial taxonomy");
    let edited = "# operator formatting\ncustom: New description\nnew-tag: New category\n";
    let hook_path = path.clone();
    set_after_taxonomy_file_read_hook(move || {
        atomic_write_text(&hook_path, edited).expect("operator save");
    });

    let first = load_tag_taxonomy_with_descriptions(dir.path()).expect("racing load");
    assert!(first.len() > 1, "missing defaults are available in memory");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read saved file"),
        edited
    );
    let next = load_tag_taxonomy_with_descriptions(dir.path()).expect("later load");
    assert_eq!(
        next.get("custom").map(String::as_str),
        Some("New description")
    );
    assert!(next.contains_key("new-tag"));
    assert_eq!(
        std::fs::read_to_string(&path).expect("read saved file"),
        edited
    );
}
