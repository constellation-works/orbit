// Migrated from file/skill_store.rs per ORB-00231

use orbit_common::OrbitError;
use orbit_store::FileStore;
use orbit_store::skill_store::SkillDirs;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

#[test]
fn load_rejects_traversal_and_absolute_skill_ids_without_leaving_catalog() {
    if !crate::support::isolated(
        "skills::load_rejects_traversal_and_absolute_skill_ids_without_leaving_catalog",
    ) {
        return;
    }
    let parent = tempdir().expect("sandbox tempdir");
    let catalog_root = parent.path().join("catalog");
    fs::create_dir(&catalog_root).expect("create catalog root");
    write_skill(parent.path(), "escape", "escaped purpose");

    let catalog = FileStore::new(SkillDirs::single(catalog_root));

    let traversal = catalog
        .read()
        .skill()
        .get("../escape")
        .expect_err("relative traversal must fail");
    assert!(
        matches!(traversal, OrbitError::InvalidInput(_)),
        "expected InvalidInput for ../escape, got {traversal:?}"
    );

    let absolute = catalog
        .read()
        .skill()
        .get("/etc")
        .expect_err("absolute skill id must fail");
    assert!(
        matches!(absolute, OrbitError::InvalidInput(_)),
        "expected InvalidInput for /etc, got {absolute:?}"
    );

    let decoy = FileStore::new(SkillDirs::single(parent.path().to_path_buf()));
    assert_eq!(
        decoy
            .read()
            .skill()
            .get("escape")
            .expect("decoy skill must be loadable from its own root")
            .sections
            .purpose,
        "escaped purpose",
        "InvalidInput is not a missing-file miss: the sibling decoy is a valid skill"
    );
}

#[test]
fn versionless_schema_uri_keeps_draft_7_tuple_items_in_stored_skill_meta() {
    if !crate::support::isolated(
        "skills::versionless_schema_uri_keeps_draft_7_tuple_items_in_stored_skill_meta",
    ) {
        return;
    }
    let root = tempdir().expect("catalog root");
    let tuple = |uri: &str| {
        serde_json::json!({
            "$schema": uri,
            "type": "array",
            "items": [{"type": "integer"}, {"type": "string"}],
        })
    };
    let catalog = FileStore::new(SkillDirs::single(root.path().to_path_buf()));
    let load = |id: &str, meta: &serde_json::Value| {
        write_skill(root.path(), id, "purpose");
        fs::write(root.path().join(id).join("meta.json"), meta.to_string()).expect("write meta");
        catalog.read().skill().get(id)
    };

    for (index, uri) in [
        "http://json-schema.org/schema#",
        "http://json-schema.org/schema",
        "https://json-schema.org/schema#",
        "https://json-schema.org/schema",
    ]
    .into_iter()
    .enumerate()
    {
        let skill = load(&format!("versionless-{index}"), &tuple(uri));
        assert!(skill.is_ok(), "{uri} keeps Draft 7 tuples: {skill:?}");
    }
    // Draft 2020-12 replaced the array form of `items`, so a named 2020-12
    // URI must still select it and refuse the tuple.
    let named = load(
        "named-2020-12",
        &tuple("https://json-schema.org/draft/2020-12/schema"),
    );
    assert!(
        matches!(named, Err(OrbitError::SkillValidation(_))),
        "{named:?}"
    );
}

fn write_skill(root: &Path, id: &str, purpose: &str) {
    let dir = root.join(id);
    fs::create_dir_all(&dir).expect("create skill dir");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {id}\ndescription: test skill\n---\n\n# Purpose\n\n{purpose}\n"),
    )
    .expect("write skill");
}
