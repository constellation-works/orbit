use chrono::Utc;
use orbit_store::contract::TaskDocumentUpdateParams;
use orbit_types::task::{TASK_ARTIFACT_SCHEMA_VERSION, TaskCommentRowV2};
use std::fs;
use tempfile::tempdir;

use super::*;

/// A pending-write journal built by hand for the task's current envelope, so a
/// test can corrupt exactly one field of a record the store would have left.
struct Journal {
    dir: std::path::PathBuf,
    events_len: u64,
    comments_len: u64,
    documents: Vec<(String, String)>,
}

impl Journal {
    fn of(id: &str) -> Self {
        use orbit_types::task::{
            TASK_ACCEPTANCE_FILE_NAME, TASK_COMMENTS_FILE_NAME, TASK_DESCRIPTION_FILE_NAME,
            TASK_EVENTS_FILE_NAME, TASK_EXECUTION_SUMMARY_FILE_NAME, TASK_PLAN_FILE_NAME,
        };
        let dir = bundle_path(id);
        let len = |name: &str| fs::metadata(dir.join(name)).map_or(0, |meta| meta.len());
        let documents = [
            TASK_DESCRIPTION_FILE_NAME,
            TASK_ACCEPTANCE_FILE_NAME,
            TASK_PLAN_FILE_NAME,
            TASK_EXECUTION_SUMMARY_FILE_NAME,
        ]
        .map(|name| {
            (
                name.to_string(),
                fs::read_to_string(dir.join(name)).unwrap(),
            )
        });
        Self {
            dir: dir.clone(),
            events_len: len(TASK_EVENTS_FILE_NAME),
            comments_len: len(TASK_COMMENTS_FILE_NAME),
            documents: documents.into(),
        }
    }

    fn write(&self) {
        let envelope = fs::read(self.dir.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME)).unwrap();
        let documents = self
            .documents
            .iter()
            .map(|(name, body)| format!("  {}: {}\n", json(name), json(body)))
            .collect::<String>();
        fs::write(
            self.dir.join(".pending-write.yaml"),
            format!(
                "schema_version: 1\nevents_len: {}\ncomments_len: {}\nenvelope_sha256: {}\ndocuments:\n{documents}",
                self.events_len,
                self.comments_len,
                orbit_common::security::release::sha256_hex(&envelope),
            ),
        )
        .unwrap();
    }
}

#[test]
fn torn_utf8_comment_tail_is_ignored_on_read_and_removed_before_append() {
    if !support::isolated(
        "jsonl::torn_utf8_comment_tail_is_ignored_on_read_and_removed_before_append",
    ) {
        return;
    }
    let temp = tempdir().expect("temporary directory");
    let store = store(&temp);
    let id = store
        .task
        .create_task(create_params("Torn comments", TaskStatus::Backlog))
        .unwrap()
        .id;
    let path = bundle_path(&id).join(orbit_types::task::TASK_COMMENTS_FILE_NAME);
    let first = comment("C-0001", "existing");
    let mut raw = serde_json::to_vec(&first).expect("serialize first comment");
    raw.extend_from_slice(b"\n{\"body\":\"caf\xC3");
    fs::write(&path, raw).expect("write torn comments file");

    let comments = store
        .history
        .get_task_comments(&id)
        .map(|rows| rows.unwrap())
        .expect("read before the torn tail");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].message, first.body);
    let recorded_first: TaskCommentRowV2 = serde_json::from_slice(
        fs::read(&path)
            .unwrap()
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(recorded_first.comment_id, first.comment_id);

    let second = comment("C-0002", "appended");
    store
        .history
        .update_task_history(
            &id,
            TaskHistoryUpdateParams {
                actor: "test".into(),
                append_comments: vec![TaskComment {
                    actor: None,
                    at: second.at,
                    by: second.by.clone(),
                    message: second.body.clone(),
                    operation_id: None,
                }],
                ..Default::default()
            },
        )
        .expect("repair torn tail and append");

    let repaired = fs::read(&path).expect("read repaired comments file");
    assert!(repaired.ends_with(b"\n"));
    assert_eq!(repaired.iter().filter(|byte| **byte == b'\n').count(), 2);
    let comments = store
        .history
        .get_task_comments(&id)
        .map(|rows| rows.unwrap())
        .expect("read both complete comments");
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[1].message, second.body);
    let recorded_second: TaskCommentRowV2 =
        serde_json::from_slice(repaired.split(|byte| *byte == b'\n').nth(1).unwrap()).unwrap();
    assert_eq!(recorded_second.comment_id, second.comment_id);

    let mut terminated_invalid = serde_json::to_vec(&first).expect("serialize first comment");
    terminated_invalid.extend_from_slice(b"\n{\"body\":\"caf\xC3\n");
    fs::write(&path, terminated_invalid).expect("write terminated invalid UTF-8 row");
    assert!(
        store
            .history
            .get_task_comments(&id)
            .map(|rows| rows.unwrap())
            .is_err(),
        "invalid UTF-8 in a newline-terminated row must still fail"
    );
}

fn comment(comment_id: &str, body: &str) -> TaskCommentRowV2 {
    TaskCommentRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        comment_id: comment_id.to_string(),
        at: Utc::now(),
        by: "test".to_string(),
        body: body.to_string(),
        operation_id: None,
    }
}

#[cfg(unix)]
#[test]
fn symlinked_bundle_files_and_directory_are_refused_without_touching_targets() {
    if !support::isolated(
        "jsonl::symlinked_bundle_files_and_directory_are_refused_without_touching_targets",
    ) {
        return;
    }
    let temp = tempdir().expect("temporary directory");
    let store = store(&temp);

    let create_with_outside = |title: &str| {
        let id = store
            .task
            .create_task(create_params(title, TaskStatus::Backlog))
            .unwrap()
            .id;
        let dir = bundle_path(&id);
        (id, dir)
    };

    let comment_update = || TaskHistoryUpdateParams {
        actor: "test".into(),
        append_comments: vec![TaskComment {
            actor: None,
            at: Utc::now(),
            by: "test".into(),
            message: "should fail".into(),
            operation_id: None,
        }],
        ..Default::default()
    };

    // 1. Symlinked comments.jsonl (both dangling and existing outside target)
    let (comments_id, comments_bundle) = create_with_outside("Symlinked comments");
    let comments_file = comments_bundle.join(orbit_types::task::TASK_COMMENTS_FILE_NAME);
    let outside_comments = temp.path().join("outside-comments.jsonl");
    fs::remove_file(&comments_file).unwrap();
    std::os::unix::fs::symlink(&outside_comments, &comments_file).unwrap();
    assert!(
        store
            .history
            .update_task_history(&comments_id, comment_update())
            .is_err(),
        "dangling symlinked comments.jsonl must be refused"
    );
    assert!(
        !outside_comments.exists(),
        "dangling symlink target must not be created"
    );
    let sentinel = b"unrelated outside bytes\n";
    fs::write(&outside_comments, sentinel).unwrap();
    assert!(
        store
            .history
            .update_task_history(&comments_id, comment_update())
            .is_err(),
        "symlinked comments.jsonl must be refused"
    );
    assert_eq!(fs::read(&outside_comments).unwrap(), sentinel);

    // 2. Symlinked .pending-write.yaml
    let (pending_id, pending_bundle) = create_with_outside("Symlinked pending");
    let pending_file = pending_bundle.join(".pending-write.yaml");
    let outside_pending = temp.path().join("outside-pending.yaml");
    fs::write(&outside_pending, sentinel).unwrap();
    std::os::unix::fs::symlink(&outside_pending, &pending_file).unwrap();
    assert!(
        store
            .history
            .update_task_history(&pending_id, comment_update())
            .is_err(),
        "symlinked .pending-write.yaml must be refused"
    );
    assert_eq!(fs::read(&outside_pending).unwrap(), sentinel);

    // 3. Symlinked description.md
    let (desc_id, desc_bundle) = create_with_outside("Symlinked description");
    let desc_file = desc_bundle.join(orbit_types::task::TASK_DESCRIPTION_FILE_NAME);
    let outside_desc = temp.path().join("outside-desc.md");
    fs::write(&outside_desc, "secret outside text").unwrap();
    fs::remove_file(&desc_file).unwrap();
    std::os::unix::fs::symlink(&outside_desc, &desc_file).unwrap();
    assert!(
        store.task.get_task(&desc_id).is_err(),
        "symlinked description.md must be refused"
    );

    // 4. Symlinked task.yaml pointing to a valid envelope outside the bundle
    let (env_id, env_bundle) = create_with_outside("Symlinked envelope");
    let env_file = env_bundle.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME);
    let outside_env = temp.path().join("outside-task.yaml");
    fs::copy(&env_file, &outside_env).unwrap();
    fs::remove_file(&env_file).unwrap();
    std::os::unix::fs::symlink(&outside_env, &env_file).unwrap();
    assert!(
        store.task.get_task(&env_id).is_err(),
        "symlinked task.yaml must be refused"
    );

    // 5. Symlinked bundle directory itself
    let (dir_id, dir_bundle) = create_with_outside("Symlinked bundle dir");
    let outside_dir = temp.path().join("outside-bundle-dir");
    fs::create_dir_all(&outside_dir).unwrap();
    for entry in fs::read_dir(&dir_bundle).unwrap() {
        let entry = entry.unwrap();
        let target = outside_dir.join(entry.file_name());
        if entry.file_type().unwrap().is_file() {
            fs::copy(entry.path(), target).unwrap();
        }
    }
    fs::remove_dir_all(&dir_bundle).unwrap();
    std::os::unix::fs::symlink(&outside_dir, &dir_bundle).unwrap();
    assert!(
        store.task.get_task(&dir_id).is_err(),
        "symlinked bundle directory must be refused"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_store_ancestor_keeps_bundle_reads_and_writes_working() {
    if !support::isolated("jsonl::symlinked_store_ancestor_keeps_bundle_reads_and_writes_working") {
        return;
    }
    let temp = tempdir().expect("temporary directory");
    let real_home = temp.path().join("real-home");
    let alias_home = temp.path().join("alias-home");
    fs::create_dir_all(&real_home).unwrap();
    std::os::unix::fs::symlink(&real_home, &alias_home).unwrap();

    let registry = TaskRegistryStore::open(&task_registry_path(&alias_home)).unwrap();
    let backends =
        repair_gate::bound_store_at(&registry, temp.path(), "orbit-alias-123456", "alias-repo");
    let created = backends
        .task
        .create_task(create_params("Alias ancestor", TaskStatus::Backlog))
        .unwrap();
    let initial_comments = backends
        .history
        .get_task_comments(&created.id)
        .expect("read initial comments beneath symlinked ancestor")
        .expect("comments present")
        .len();
    backends
        .history
        .update_task_history(
            &created.id,
            TaskHistoryUpdateParams {
                actor: "test".into(),
                append_comments: vec![TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: "test".into(),
                    message: "comment through symlinked ancestor".into(),
                    operation_id: None,
                }],
                ..Default::default()
            },
        )
        .expect("append comment beneath symlinked ancestor");
    let fetched = backends
        .task
        .get_task(&created.id)
        .expect("read task beneath symlinked ancestor")
        .expect("task present");
    assert_eq!(fetched.id, created.id);
    let comments = backends
        .history
        .get_task_comments(&created.id)
        .expect("read comments beneath symlinked ancestor")
        .expect("comments present");
    assert_eq!(comments.len(), initial_comments + 1);
    assert_eq!(
        comments.last().unwrap().message,
        "comment through symlinked ancestor"
    );
}

#[test]
fn envelope_sync_failure_preserves_committed_status_and_retry() {
    if !support::isolated("jsonl::envelope_sync_failure_preserves_committed_status_and_retry") {
        return;
    }
    let temp = tempdir().unwrap();
    let store = store(&temp);
    for after_rename in [false, true] {
        let id = store
            .task
            .create_task(create_params("sync failure", TaskStatus::Proposed))
            .unwrap()
            .id;
        let dir = bundle_path(&id);
        let before = store.history.get_task_history(&id).unwrap().unwrap();
        orbit_common::fs::io::fail_next_staged_commit(
            dir.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME),
            after_rename,
        );
        let update = || TaskHistoryUpdateParams {
            actor: "operator".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        };
        assert!(store.history.update_task_history(&id, update()).is_err());
        if after_rename {
            assert!(dir.join(".pending-write.yaml").exists());
            let id_set = std::collections::BTreeSet::from([id.clone()]);
            for error in [
                store.task.get_task(&id).unwrap_err().to_string(),
                store.history.get_task_history(&id).unwrap_err().to_string(),
                store
                    .task
                    .observe_task_envelopes_for_ids(&id_set)
                    .unwrap_err()
                    .to_string(),
            ] {
                assert!(error.contains("recovery required"), "{error}");
            }
        } else {
            assert!(!dir.join(".pending-write.yaml").exists());
            assert_eq!(
                store.task.get_task(&id).unwrap().unwrap().status,
                TaskStatus::Proposed
            );
            assert_eq!(
                store.history.get_task_history(&id).unwrap().unwrap().len(),
                before.len()
            );
        }
        // A writer recovers the pending record before retrying the transition.
        store.history.update_task_history(&id, update()).unwrap();
        store.history.update_task_history(&id, update()).unwrap();
        let task = store.task.get_task(&id).unwrap().unwrap();
        let history = store.history.get_task_history(&id).unwrap().unwrap();
        assert_eq!(task.status, TaskStatus::Backlog);
        assert_eq!(
            history
                .iter()
                .filter(|event| event.to_status == Some(TaskStatus::Backlog))
                .count(),
            1
        );
        assert!(!dir.join(".pending-write.yaml").exists());

        let original = store.task.get_task(&id).unwrap().unwrap().description;
        let update_document = || TaskDocumentUpdateParams {
            actor: "operator".into(),
            description: Some("changed document".into()),
            ..Default::default()
        };
        orbit_common::fs::io::fail_next_staged_commit(
            dir.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME),
            after_rename,
        );
        assert!(
            store
                .document
                .update_task_document(&id, update_document())
                .is_err()
        );
        if after_rename {
            let error = store.task.get_task(&id).unwrap_err().to_string();
            assert!(error.contains("recovery required"), "{error}");
        } else {
            assert_eq!(
                store.task.get_task(&id).unwrap().unwrap().description,
                original
            );
        }
        store
            .document
            .update_task_document(&id, update_document())
            .unwrap();
        assert_eq!(
            store.task.get_task(&id).unwrap().unwrap().description,
            "changed document"
        );
    }
}

/// JSON strings are valid YAML flow scalars.
fn json(value: &str) -> String {
    serde_json::to_string(value).unwrap()
}

fn files_in(dir: &std::path::Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path()).unwrap_or_default(),
            )
        })
        .collect()
}

#[test]
fn corrupt_pending_journal_is_refused_before_recovery_or_reads_change_anything() {
    if !support::isolated(
        "jsonl::corrupt_pending_journal_is_refused_before_recovery_or_reads_change_anything",
    ) {
        return;
    }
    use orbit_types::task::{TASK_COMMENTS_FILE_NAME, TASK_DESCRIPTION_FILE_NAME};
    let temp = tempdir().unwrap();
    let store = store(&temp);
    let id = store
        .task
        .create_task(create_params("Corrupt journal", TaskStatus::Backlog))
        .unwrap()
        .id;
    // Two comment rows, so a recorded length can fall inside the log.
    for message in ["first", "second"] {
        store
            .history
            .update_task_history(
                &id,
                TaskHistoryUpdateParams {
                    actor: "test".into(),
                    append_comments: vec![TaskComment {
                        actor: None,
                        at: Utc::now(),
                        by: "test".into(),
                        message: message.into(),
                        operation_id: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let dir = bundle_path(&id);
    let outside = dir.parent().unwrap().join("escaped.txt");
    let comments_len = fs::metadata(dir.join(TASK_COMMENTS_FILE_NAME))
        .unwrap()
        .len();

    type JournalCorruption = (&'static str, Box<dyn Fn(&mut Journal)>);
    let corruptions: Vec<JournalCorruption> = vec![
        (
            "unknown document",
            Box::new(|journal| {
                journal
                    .documents
                    .push(("../escaped.txt".into(), "overwritten".into()));
            }),
        ),
        (
            "missing document",
            Box::new(|journal| {
                journal
                    .documents
                    .retain(|(name, _)| name != TASK_DESCRIPTION_FILE_NAME);
            }),
        ),
        (
            "is past the",
            Box::new(|journal| journal.events_len += 4096),
        ),
        (
            "does not end a row",
            Box::new(move |journal| journal.comments_len = comments_len / 2),
        ),
    ];
    for (expected, corrupt) in corruptions {
        let mut journal = Journal::of(&id);
        corrupt(&mut journal);
        journal.write();
        let before = files_in(&dir);

        let read = store.history.get_task_history(&id);
        let write = store.history.update_task_history(
            &id,
            TaskHistoryUpdateParams {
                actor: "test".into(),
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        );

        for error in [
            read.expect_err("the read view refuses").to_string(),
            write.expect_err("recovery refuses").to_string(),
        ] {
            assert!(
                error.contains(expected) && error.contains("pending-write"),
                "{expected}: {error}"
            );
        }
        assert_eq!(
            files_in(&dir),
            before,
            "{expected}: bundle and journal kept"
        );
        assert!(!outside.exists(), "{expected}: nothing escaped the bundle");
        fs::remove_file(dir.join(".pending-write.yaml")).unwrap();
    }
}

#[test]
fn valid_pending_journal_recovers_through_the_ordinary_write_path() {
    if !support::isolated("jsonl::valid_pending_journal_recovers_through_the_ordinary_write_path") {
        return;
    }
    use orbit_types::task::{TASK_DESCRIPTION_FILE_NAME, TASK_EVENTS_FILE_NAME};
    let temp = tempdir().unwrap();
    let store = store(&temp);
    let created = store
        .task
        .create_task(create_params("Valid journal", TaskStatus::Backlog))
        .unwrap();
    let dir = bundle_path(&created.id);
    let events = dir.join(TASK_EVENTS_FILE_NAME);
    let before = fs::read(&events).unwrap();
    Journal::of(&created.id).write();
    // The interrupted write appended a row and rewrote a document.
    let mut grown = before.clone();
    grown.extend_from_slice(&before);
    fs::write(&events, grown).unwrap();
    fs::write(dir.join(TASK_DESCRIPTION_FILE_NAME), "half written").unwrap();

    let view = store.task.get_task(&created.id).unwrap().unwrap();
    assert_eq!(view.description, created.description);
    store
        .history
        .update_task_history(
            &created.id,
            TaskHistoryUpdateParams {
                actor: "test".into(),
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .unwrap();

    let task = store.task.get_task(&created.id).unwrap().unwrap();
    assert_eq!(task.description, created.description);
    assert_eq!(task.status, TaskStatus::Proposed);
    assert!(!dir.join(".pending-write.yaml").exists());
    assert!(fs::read(&events).unwrap().starts_with(&before));
}

#[test]
fn interrupted_history_write_that_repaired_a_torn_tail_reads_and_recovers_cleanly() {
    if !support::isolated(
        "jsonl::interrupted_history_write_that_repaired_a_torn_tail_reads_and_recovers_cleanly",
    ) {
        return;
    }
    use orbit_types::task::{TASK_COMMENTS_FILE_NAME, TASK_EVENTS_FILE_NAME};

    let temp = tempdir().unwrap();
    let store = store(&temp);
    let id = store
        .task
        .create_task(create_params(
            "Torn tail crash recovery",
            TaskStatus::Backlog,
        ))
        .unwrap()
        .id;
    store
        .history
        .update_task_history(
            &id,
            TaskHistoryUpdateParams {
                actor: "test".into(),
                append_comments: vec![TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: "test".into(),
                    message: "existing".into(),
                    operation_id: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();

    let dir = bundle_path(&id);
    let comments_path = dir.join(TASK_COMMENTS_FILE_NAME);
    let events_path = dir.join(TASK_EVENTS_FILE_NAME);
    let torn_comment = b"{\"body\":\"caf\xC3";
    let torn_event = b"{\"event\":\"torn";

    let mut expected_comments: Vec<String> = store
        .history
        .get_task_comments(&id)
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|c| c.message)
        .collect();

    for partial_bytes in [0usize, torn_comment.len() + 8] {
        let valid_comments = fs::read(&comments_path).unwrap();
        let valid_events = fs::read(&events_path).unwrap();
        let baseline_task = store.task.get_task(&id).unwrap().unwrap();
        let baseline_history = store.history.get_task_history(&id).unwrap().unwrap();

        let mut with_torn_comments = valid_comments.clone();
        with_torn_comments.extend_from_slice(torn_comment);
        fs::write(&comments_path, &with_torn_comments).unwrap();

        let mut with_torn_events = valid_events.clone();
        with_torn_events.extend_from_slice(torn_event);
        fs::write(&events_path, &with_torn_events).unwrap();

        orbit_store::test_support::abandon_next_pending_write(dir.clone());
        orbit_store::test_support::fail_next_jsonl_append_after_repair(
            comments_path.clone(),
            partial_bytes,
        );

        let err = store
            .history
            .update_task_history(
                &id,
                TaskHistoryUpdateParams {
                    actor: "test".into(),
                    status: Some(TaskStatus::Proposed),
                    append_comments: vec![TaskComment {
                        actor: None,
                        at: Utc::now(),
                        by: "test".into(),
                        message: "uncommitted replacement".into(),
                        operation_id: None,
                    }],
                    ..Default::default()
                },
            )
            .expect_err("simulated crash after comments tail repair");
        assert!(err.to_string().contains("injected jsonl append failure"));
        assert!(dir.join(".pending-write.yaml").exists());

        let expected_len_after_crash = valid_comments.len() as u64 + partial_bytes as u64;
        assert_eq!(
            fs::metadata(&comments_path).unwrap().len(),
            expected_len_after_crash
        );

        let viewed_task = store.task.get_task(&id).unwrap().unwrap();
        assert_eq!(viewed_task.status, baseline_task.status);
        let viewed_comments: Vec<String> = store
            .history
            .get_task_comments(&id)
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|c| c.message)
            .collect();
        assert_eq!(viewed_comments, expected_comments);
        assert_eq!(
            store.history.get_task_history(&id).unwrap().unwrap().len(),
            baseline_history.len()
        );
        // Reading must not extend or alter either log on disk.
        assert_eq!(
            fs::metadata(&comments_path).unwrap().len(),
            expected_len_after_crash
        );

        let recovered_msg = format!("recovered-{partial_bytes}");
        store
            .history
            .update_task_history(
                &id,
                TaskHistoryUpdateParams {
                    actor: "test".into(),
                    append_comments: vec![TaskComment {
                        actor: None,
                        at: Utc::now(),
                        by: "test".into(),
                        message: recovered_msg.clone(),
                        operation_id: None,
                    }],
                    ..Default::default()
                },
            )
            .expect("recover pending write and append new comment");

        assert!(!dir.join(".pending-write.yaml").exists());
        expected_comments.push(recovered_msg);
        let final_comments: Vec<String> = store
            .history
            .get_task_comments(&id)
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|c| c.message)
            .collect();
        assert_eq!(final_comments, expected_comments);
        assert_eq!(
            store.task.get_task(&id).unwrap().unwrap().status,
            TaskStatus::Backlog
        );
        let repaired_comments = fs::read(&comments_path).unwrap();
        assert!(repaired_comments.starts_with(&valid_comments));
        assert!(repaired_comments.ends_with(b"\n"));
        assert_eq!(
            repaired_comments.iter().filter(|b| **b == b'\n').count(),
            expected_comments.len()
        );
        let repaired_events = fs::read(&events_path).unwrap();
        assert!(repaired_events.starts_with(&valid_events));
        assert!(repaired_events.ends_with(b"\n"));
    }

    // Crash after repairing a torn tail on events.jsonl (zero and partial bytes).
    for partial_bytes in [0usize, torn_event.len() + 8] {
        let valid_events = fs::read(&events_path).unwrap();
        let baseline_history = store.history.get_task_history(&id).unwrap().unwrap();

        let mut with_torn_events = valid_events.clone();
        with_torn_events.extend_from_slice(torn_event);
        fs::write(&events_path, &with_torn_events).unwrap();

        orbit_store::test_support::abandon_next_pending_write(dir.clone());
        orbit_store::test_support::fail_next_jsonl_append_after_repair(
            events_path.clone(),
            partial_bytes,
        );

        store
            .history
            .update_task_history(
                &id,
                TaskHistoryUpdateParams {
                    actor: "test".into(),
                    status: Some(TaskStatus::Proposed),
                    ..Default::default()
                },
            )
            .expect_err("simulated crash after events tail repair");
        assert!(dir.join(".pending-write.yaml").exists());

        assert_eq!(
            store.task.get_task(&id).unwrap().unwrap().status,
            TaskStatus::Backlog
        );
        assert_eq!(
            store.history.get_task_history(&id).unwrap().unwrap().len(),
            baseline_history.len()
        );

        let after_msg = format!("after-events-crash-{partial_bytes}");
        store
            .history
            .update_task_history(
                &id,
                TaskHistoryUpdateParams {
                    actor: "test".into(),
                    append_comments: vec![TaskComment {
                        actor: None,
                        at: Utc::now(),
                        by: "test".into(),
                        message: after_msg.clone(),
                        operation_id: None,
                    }],
                    ..Default::default()
                },
            )
            .expect("recover events crash");
        assert!(!dir.join(".pending-write.yaml").exists());
        expected_comments.push(after_msg);
        assert_eq!(
            store.task.get_task(&id).unwrap().unwrap().status,
            TaskStatus::Backlog
        );
        assert!(fs::read(&events_path).unwrap().starts_with(&valid_events));
    }

    // In-process unwind (PendingWriteGuard::drop) after tail repair + partial write.
    let valid_comments = fs::read(&comments_path).unwrap();
    let mut with_torn_comments = valid_comments.clone();
    with_torn_comments.extend_from_slice(torn_comment);
    fs::write(&comments_path, &with_torn_comments).unwrap();

    orbit_store::test_support::fail_next_jsonl_append_after_repair(
        comments_path.clone(),
        torn_comment.len() + 8,
    );
    store
        .history
        .update_task_history(
            &id,
            TaskHistoryUpdateParams {
                actor: "test".into(),
                append_comments: vec![TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: "test".into(),
                    message: "unwound replacement".into(),
                    operation_id: None,
                }],
                ..Default::default()
            },
        )
        .expect_err("in-process append failure");
    assert!(!dir.join(".pending-write.yaml").exists());
    assert_eq!(fs::read(&comments_path).unwrap(), valid_comments);
}

#[test]
fn live_pending_write_between_rename_and_finish_is_skipped_by_settled_envelope_reads() {
    if !support::isolated(
        "jsonl::live_pending_write_between_rename_and_finish_is_skipped_by_settled_envelope_reads",
    ) {
        return;
    }
    let temp = tempdir().unwrap();
    let store = store(&temp);
    let id = store
        .task
        .create_task(create_params("Live pending writer", TaskStatus::Proposed))
        .unwrap()
        .id;
    let sibling_id = store
        .task
        .create_task(create_params("Healthy sibling", TaskStatus::Backlog))
        .unwrap()
        .id;
    let dir = bundle_path(&id);

    // Warm the index so `observe_task_candidates` exercises index freshness
    // (`read_envelope_if_settled`) rather than an empty-index scan.
    let initial = store
        .task
        .observe_task_candidates(&orbit_store::contract::TaskListFilter::default(), 50)
        .unwrap();
    assert_eq!(initial.items.len(), 2);
    let pre_image = fs::read(dir.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME)).unwrap();

    // One-shot handshakes: each signal is sent exactly once, so capacity 1
    // always has room for it. A sender that finds the slot full waits
    // (backpressure) until the receiver drains it; the test never reaches that.
    let (paused_tx, paused_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let timeout = std::time::Duration::from_secs(10);

    std::thread::scope(|scope| {
        let store_ref = &store;
        let id_ref = &id;
        let dir_ref = &dir;
        let writer = scope.spawn(move || {
            orbit_store::test_support::pause_next_pending_write_finish(
                dir_ref.clone(),
                move || {
                    paused_tx
                        .send(())
                        .expect("signal post-rename pre-finish window");
                    release_rx
                        .recv_timeout(timeout)
                        .expect("release pending.finish()");
                },
            );
            store_ref
                .history
                .update_task_history(
                    id_ref,
                    TaskHistoryUpdateParams {
                        actor: "operator".into(),
                        status: Some(TaskStatus::InProgress),
                        ..Default::default()
                    },
                )
                .unwrap();
        });

        paused_rx
            .recv_timeout(timeout)
            .expect("writer reached window between rewrite_envelope and pending.finish()");
        assert!(
            dir.join(".pending-write.yaml").is_file(),
            ".pending-write.yaml must exist before pending.finish()"
        );
        // The pause must land after the rename: the envelope on disk is the
        // rewritten one, not the pre-image the journal recorded.
        let paused_envelope = fs::read(dir.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME))
            .expect("read envelope inside the pause window");
        assert_ne!(
            pre_image, paused_envelope,
            "writer must be paused after the envelope rewrite"
        );
        let paused_status =
            serde_yaml::from_slice::<orbit_types::task::TaskEnvelopeV2>(&paused_envelope)
                .expect("parse rewritten envelope")
                .status;
        assert_eq!(paused_status, TaskStatus::InProgress);

        let ids = std::collections::BTreeSet::from([id.clone(), sibling_id.clone()]);
        let settled = store.task.observe_task_envelopes_for_ids(&ids).unwrap();
        assert_eq!(
            settled
                .iter()
                .map(|env| env.id.as_str())
                .collect::<Vec<_>>(),
            vec![sibling_id.as_str()],
            "settled envelope read must skip live PendingWriteGuard writer between rename and finish"
        );
        let observed = store
            .task
            .observe_task_candidates(&orbit_store::contract::TaskListFilter::default(), 50)
            .unwrap();
        assert_eq!(
            observed
                .items
                .iter()
                .map(|env| env.id.as_str())
                .collect::<Vec<_>>(),
            vec![sibling_id.as_str()],
            "index observation must skip live PendingWriteGuard writer instead of failing"
        );

        release_tx.send(()).expect("allow pending.finish()");
        writer.join().expect("join writer");
    });

    assert!(!dir.join(".pending-write.yaml").exists());
    let after_finish = store
        .task
        .observe_task_envelopes_for_ids(&std::collections::BTreeSet::from([
            id.clone(),
            sibling_id.clone(),
        ]))
        .unwrap();
    let updated = after_finish
        .iter()
        .find(|env| env.id == id)
        .expect("task present once pending.finish() completes");
    assert_eq!(updated.status, TaskStatus::InProgress);

    // After a failed parent-directory sync leaves `.pending-write.yaml` beside
    // a changed envelope with no active bundle writer holding the lock,
    // `read_envelope_if_settled` must still refuse to expose the unsettled envelope.
    orbit_common::fs::io::fail_next_staged_commit(
        dir.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME),
        true,
    );
    assert!(
        store
            .history
            .update_task_history(
                &id,
                TaskHistoryUpdateParams {
                    actor: "operator".into(),
                    status: Some(TaskStatus::Done),
                    ..Default::default()
                },
            )
            .is_err()
    );
    assert!(dir.join(".pending-write.yaml").is_file());
    let err = store
        .task
        .observe_task_envelopes_for_ids(&std::collections::BTreeSet::from([id]))
        .unwrap_err()
        .to_string();
    assert!(err.contains("recovery required"), "{err}");
}

#[test]
fn document_and_attribution_updates_record_typed_fields_updated_decisions() {
    use orbit_types::task::{
        TASK_FIELDS_UPDATED_EVENT, TaskDecision, TaskDocumentKind, TaskPriority,
    };

    if !support::isolated(
        "jsonl::document_and_attribution_updates_record_typed_fields_updated_decisions",
    ) {
        return;
    }
    let temp = tempdir().unwrap();
    let store = store(&temp);
    let created = store
        .task
        .create_task(create_params("Typed fields updated", TaskStatus::Backlog))
        .expect("create task");

    // Body document update: description + acceptance_criteria.
    store
        .document
        .update_task_document(
            &created.id,
            TaskDocumentUpdateParams {
                actor: "operator".into(),
                description: Some("Updated description".into()),
                acceptance_criteria: Some(vec!["Updated criterion".into()]),
                ..Default::default()
            },
        )
        .expect("update description and criteria");

    // Plan-only update.
    store
        .document
        .update_task_document(
            &created.id,
            TaskDocumentUpdateParams {
                actor: "operator".into(),
                plan: Some("Updated plan".into()),
                ..Default::default()
            },
        )
        .expect("update plan");

    // Execution summary update.
    store
        .document
        .update_task_document(
            &created.id,
            TaskDocumentUpdateParams {
                actor: "operator".into(),
                execution_summary: Some("Summary written".into()),
                ..Default::default()
            },
        )
        .expect("update execution summary");

    // Envelope-only document update (priority).
    store
        .document
        .update_task_document(
            &created.id,
            TaskDocumentUpdateParams {
                actor: "operator".into(),
                priority: Some(TaskPriority::Low),
                ..Default::default()
            },
        )
        .expect("update priority");

    // Envelope-only history update (`planned_by`/`implemented_by` writer).
    store
        .history
        .update_task_history(
            &created.id,
            TaskHistoryUpdateParams {
                actor: "system".into(),
                planned_by: Some(Some("gemini-4".into())),
                implemented_by: Some(Some("gemini".into())),
                ..Default::default()
            },
        )
        .expect("update agent attribution");

    let history = store
        .history
        .get_task_history(&created.id)
        .expect("read history")
        .expect("task history exists");
    let updated: Vec<_> = history
        .iter()
        .filter(|entry| entry.event == TASK_FIELDS_UPDATED_EVENT)
        .collect();
    assert_eq!(updated.len(), 5, "{updated:#?}");

    let expected: [(&str, Vec<TaskDocumentKind>); 5] = [
        (
            "task fields updated: description, acceptance_criteria",
            vec![
                TaskDocumentKind::Description,
                TaskDocumentKind::AcceptanceCriteria,
            ],
        ),
        ("task fields updated: plan", vec![TaskDocumentKind::Plan]),
        (
            "task fields updated: execution_summary",
            vec![TaskDocumentKind::ExecutionSummary],
        ),
        ("task fields updated", Vec::new()),
        ("task fields updated", Vec::new()),
    ];
    for (entry, (want_note, want_docs)) in updated.into_iter().zip(expected) {
        assert_eq!(entry.note.as_deref(), Some(want_note));
        assert_eq!(
            entry.decision,
            Some(TaskDecision::FieldsUpdated {
                documents: want_docs.clone(),
            })
        );
        assert_eq!(
            entry.updated_documents().as_deref(),
            Some(want_docs.as_slice())
        );
    }
}
