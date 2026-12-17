#[cfg(unix)]
use orbit_common::fs::io::create_dir_symlink;
use orbit_store::contract::{
    CompatibilityRecord, CompatibilityRefusal, StateComponent, evaluate_newer_state,
};
use orbit_store::migrate::layout::upgrade_workspace_layout;
use orbit_types::task::TaskEventRowV2;
use std::fs;

use super::*;

#[test]
fn resume_coupling_fences_previous_layout_before_task_access() {
    if !support::isolated("layout::resume_coupling_fences_previous_layout_before_task_access") {
        return;
    }
    let temp = tempfile::tempdir().expect("workspace layout");
    fs::create_dir_all(temp.path().join("state")).expect("state directory");
    fs::write(temp.path().join("state/layout.version"), "12\n").expect("old marker");
    let report = upgrade_workspace_layout(temp.path()).expect("current open");
    assert_eq!(report.from_version, 12);
    assert_eq!(report.to_version, 13);

    let events = temp.path().join("events.jsonl");
    let row = concat!(
        r#"{"decision":{"kind":"resume_coupling","owner_run_id":"batch", "#,
        r#""resumed_run_id":"retry"}}"#,
        "\n",
    );
    fs::write(&events, row).expect("resume event");
    let raw = fs::read_to_string(temp.path().join("state/layout.compat")).expect("layout record");
    let record = CompatibilityRecord::decode(&raw).expect("decode compatibility record");
    let refusal = evaluate_newer_state(
        StateComponent::WorkspaceLayout,
        report.to_version,
        12,
        Some(record),
        false,
    )
    .expect_err("old open must refuse before decoding the task");
    assert!(matches!(refusal, CompatibilityRefusal::Breaking(ref entry)
        if entry.version == 13 && entry.name == "resume-coupling-decisions"));
    assert_eq!(fs::read_to_string(events).expect("event unchanged"), row);
    let identity = orbit_store::migrate::compiled_compatibility().workspace_layout;
    assert!(identity.reader_floor >= 13 && identity.writer_floor >= 13);
}

#[test]
fn skipped_step_checkpoints_fence_layout_v8_writers() {
    if !support::isolated("layout::skipped_step_checkpoints_fence_layout_v8_writers") {
        return;
    }
    let temp = tempfile::tempdir().expect("workspace layout");
    fs::create_dir_all(temp.path().join("state")).expect("state directory");
    fs::write(temp.path().join("state/layout.version"), "8\n").expect("old layout marker");

    let report = upgrade_workspace_layout(temp.path()).expect("upgrade v8 workspace");
    assert_eq!(report.from_version, 8);
    assert!(
        report.to_version > 8,
        "ORB-21604: writers without skipped_steps must not share the new checkpoint layout"
    );
    let raw = fs::read_to_string(temp.path().join("state/layout.compat"))
        .expect("persisted compatibility record");
    let record = CompatibilityRecord::decode(&raw).expect("decode compatibility record");

    // The v8 pre-flight uses this public contract when the marker is newer
    // than its registry. It must refuse before it can rewrite a checkpoint
    // through the old PipelineState serializer, which drops skipped_steps.
    let refusal = evaluate_newer_state(
        StateComponent::WorkspaceLayout,
        report.to_version,
        8,
        Some(record),
        false,
    )
    .expect_err("a v8 writer must refuse checkpoints carrying skip markers");
    assert!(
        matches!(refusal, CompatibilityRefusal::Breaking(ref entry)
            if entry.version == 9 && entry.name == "skipped-step-checkpoints"),
        "{refusal}"
    );
    let identity = orbit_store::migrate::compiled_compatibility().workspace_layout;
    assert_eq!(identity.version, report.to_version);
    assert!(identity.writer_floor >= 9, "live v8 writers must be fenced");
    assert!(
        identity.reader_floor >= 9,
        "v8 readers misread skipped nulls"
    );

    let reopened = upgrade_workspace_layout(temp.path()).expect("new writer reopens");
    assert_eq!(reopened.to_version, report.to_version);
    assert!(reopened.applied.is_empty());
}

#[test]
fn record_provenance_fences_old_readers_and_preserves_history() {
    if !support::isolated("layout::record_provenance_fences_old_readers_and_preserves_history") {
        return;
    }
    let temp = tempfile::tempdir().expect("workspace layout");
    let history = temp.path().join("tasks/ORB-00001/events.jsonl");
    let old_event = concat!(
        r#"{"schema_version":1,"event_id":"EV-0001","at":"2026-11-01T00:00:00Z","#,
        r#""by":"claude","type":"created"}"#,
        "\n",
    );
    fs::create_dir_all(history.parent().expect("history parent")).expect("task bundle");
    fs::write(&history, old_event).expect("legacy history");
    fs::create_dir_all(temp.path().join("state")).expect("state directory");
    fs::write(temp.path().join("state/layout.version"), "11\n").expect("old layout marker");

    let report = upgrade_workspace_layout(temp.path()).expect("upgrade v11 workspace");
    let raw = fs::read_to_string(temp.path().join("state/layout.compat")).expect("layout record");
    let record = CompatibilityRecord::decode(&raw).expect("decode compatibility record");
    let refusal = evaluate_newer_state(
        StateComponent::WorkspaceLayout,
        report.to_version,
        11,
        Some(record),
        false,
    )
    .expect_err("older readers must refuse the new task record layout");
    assert!(matches!(refusal, CompatibilityRefusal::Breaking(ref entry)
        if entry.version == 12 && entry.name == "record-provenance"));
    let kept = fs::read_to_string(history).expect("history survives upgrade");
    assert_eq!(kept, old_event);
    let event: TaskEventRowV2 = serde_json::from_str(&kept).expect("read legacy history");
    assert_eq!(event.by, "claude");
    assert!(event.actor.is_none());
}

#[cfg(unix)]
#[test]
fn legacy_cleanup_does_not_follow_a_symlinked_tasks_parent() {
    if !support::isolated("layout::legacy_cleanup_does_not_follow_a_symlinked_tasks_parent") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().expect("outside tempdir");
    let target = outside.path().join("ORB-00001");
    fs::create_dir(&target).expect("create outside entry");
    create_dir_symlink(outside.path(), &temp.path().join("tasks"))
        .expect("create symlinked parent");

    fs::create_dir_all(temp.path().join("state")).unwrap();
    fs::write(temp.path().join("state/layout.version"), "2\n").unwrap();
    upgrade_workspace_layout(temp.path()).expect("cleanup symlinked parent");

    assert!(temp.path().join("tasks").is_symlink());
    assert!(target.is_dir());
}
