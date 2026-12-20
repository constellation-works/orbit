//! The JSONL append admission, reached through the bundle store's append
//! boundary. The public task mutations refuse a symlinked bundle directory
//! earlier, at the bundle-lock envelope read, so only a call that skips those
//! outer checks can show the pre-lock path check in `append_jsonl_rows`.

use orbit_types::task::{TASK_ARTIFACT_SCHEMA_VERSION, TASK_COMMENTS_FILE_NAME, TaskCommentRowV2};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

use super::test_support::bundle_store;

fn listing(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| {
            let entry = entry.expect("dir entry");
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, fs::read(entry.path()).unwrap_or_default())
        })
        .collect()
}

#[cfg(unix)]
#[test]
fn append_under_symlinked_bundle_dir_leaves_target_directory_untouched() {
    let temp = TempDir::new().expect("tempdir");
    let store = bundle_store(&temp);
    let bundle_dir = store.bundle_path("ORB-00000").expect("bundle path");
    let outside_dir = temp.path().join("outside-append-dir");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    fs::write(outside_dir.join("task.yaml"), b"sentinel\n").expect("seed outside dir");
    fs::create_dir_all(bundle_dir.parent().expect("bundle parent")).expect("create parent");
    std::os::unix::fs::symlink(&outside_dir, &bundle_dir).expect("symlink bundle dir");
    let before = listing(&outside_dir);

    let error = store
        .append_comments(
            "ORB-00000",
            &[TaskCommentRowV2 {
                actor: None,
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                comment_id: "comment-1".into(),
                at: chrono::Utc::now(),
                by: "test".into(),
                body: "should be refused".into(),
                operation_id: None,
            }],
        )
        .expect_err("append under a symlinked bundle directory must be refused");

    assert!(
        error.to_string().contains("must not be a symlink"),
        "the refusal must come from the bundle path check, got: {error}"
    );
    assert_eq!(
        listing(&outside_dir),
        before,
        "refused append must not create a lock or comments file beside the symlink target"
    );
    assert!(
        !outside_dir.join(TASK_COMMENTS_FILE_NAME).exists(),
        "no comments file may appear in the symlink target"
    );
}

#[test]
fn unknown_decision_kind_survives_bundle_read_update_and_rewrite() {
    use orbit_types::task::{TASK_EVENTS_FILE_NAME, TaskEventRowV2};

    let temp = TempDir::new().expect("tempdir");
    let store = bundle_store(&temp);
    let bundle_dir = store.bundle_path("ORB-00001").expect("bundle path");
    let original = super::test_support::sample_bundle("ORB-00001");
    crate::driver::file::task_bundle::bundle_io::write_bundle_at(&bundle_dir, &original)
        .expect("write initial bundle");

    let raw_decision_str = r#"{"kind":"future_widget_recorded","zeta":"last","alpha":1,"ratio":2.5,"whole_float":3.0,"nested":{"b":[1,{"k":"v"},null],"a":"first"}}"#;
    let raw_event_line = format!(
        r#"{{"schema_version":1,"event_id":"EV-0002","at":"2026-05-11T12:01:00Z","by":"system","type":"future_event","decision":{raw_decision_str}}}"#
    );
    let events_path = bundle_dir.join(TASK_EVENTS_FILE_NAME);
    let mut events_bytes = fs::read_to_string(&events_path).expect("read events.jsonl");
    events_bytes.push_str(&raw_event_line);
    events_bytes.push('\n');
    fs::write(&events_path, events_bytes).expect("append unknown decision event");

    // Full bundle read, lightweight read, and history-only read all succeed.
    let mut loaded = crate::driver::file::task_bundle::bundle_io::read_bundle_at(&bundle_dir)
        .expect("read_bundle_at must succeed with unknown decision kind");
    let lightweight =
        crate::driver::file::task_bundle::bundle_io::read_bundle_lightweight_at(&bundle_dir)
            .expect("read_bundle_lightweight_at must succeed");
    assert_eq!(lightweight.events.len(), 2);
    let history_only = crate::driver::file::task_bundle::bundle_io::read_events_at(&bundle_dir)
        .expect("read_events_at must succeed")
        .expect("no pending write");
    assert_eq!(history_only.len(), 2);

    // Update the bundle, add a new event, and rewrite the whole bundle.
    loaded.envelope.title = "Updated title after unknown decision".to_string();
    loaded.events.push(TaskEventRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        event_id: "EV-0003".to_string(),
        at: chrono::Utc::now(),
        by: "system".to_string(),
        event_type: "updated".to_string(),
        note: Some("rewritten by older reader".to_string()),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    });
    crate::driver::file::task_bundle::bundle_io::replace_bundle_at(
        &bundle_dir,
        &loaded,
        &bundle_dir,
    )
    .expect("rewrite bundle preserving unknown decision");

    // Re-read and verify both the envelope update and the verbatim unknown decision.
    let reread = crate::driver::file::task_bundle::bundle_io::read_bundle_at(&bundle_dir)
        .expect("re-read rewritten bundle");
    assert_eq!(
        reread.envelope.title,
        "Updated title after unknown decision"
    );
    assert_eq!(reread.events.len(), 3);
    assert_eq!(
        serde_json::to_string(reread.events[1].decision.as_ref().expect("decision kept"))
            .expect("serialize preserved decision"),
        raw_decision_str
    );

    let persisted_lines: Vec<String> = fs::read_to_string(&events_path)
        .expect("read rewritten events.jsonl")
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(persisted_lines.len(), 3);
    let parsed_line: serde_json::Value =
        serde_json::from_str(&persisted_lines[1]).expect("parse line 2");
    assert_eq!(
        serde_json::to_string(&parsed_line["decision"]).expect("decision json"),
        raw_decision_str
    );
}
