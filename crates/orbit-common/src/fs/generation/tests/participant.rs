//! Reading the live participants of an authority without collecting them.

use chrono::Utc;
use fs2::FileExt;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::Path;

use crate::fs::generation::identity::{Access, CompatibilityIdentity, LedgerCompatibility};
use crate::fs::generation::registry::{
    ParticipantRecord, ParticipantRole, Registration, observe_participants, register,
};

const DIR: &str = ".generation-participants";

fn ledger() -> LedgerCompatibility {
    LedgerCompatibility {
        version: 1,
        writer_floor: 0,
        reader_floor: 0,
    }
}

fn record(pid: u32, role: ParticipantRole) -> ParticipantRecord {
    ParticipantRecord {
        pid,
        role,
        started_at: Utc::now(),
        access: Access::Write,
        digest: format!("{pid:064x}"),
        identity: CompatibilityIdentity {
            store_schema: ledger(),
            task_registry: ledger(),
            workspace_layout: ledger(),
            features: BTreeMap::new(),
            feature_floors: BTreeMap::new(),
        },
        handover: None,
    }
}

fn held(root: &Path, pid: u32, role: ParticipantRole) -> Registration {
    register(root, &record(pid, role)).expect("register a participant")
}

/// A record file whose lock nobody holds, as a process killed mid-run leaves.
fn abandon(root: &Path, name: &str, record: &ParticipantRecord) -> std::path::PathBuf {
    let path = root.join(DIR).join(name);
    std::fs::write(&path, serde_json::to_vec(record).expect("encode")).expect("write");
    path
}

/// A held record is returned with its registration name and the canonical root;
/// a free one is not returned and stays on disk.
#[test]
fn only_a_record_whose_lock_is_held_is_returned_and_nothing_is_collected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("authority");
    std::fs::create_dir(&root).expect("root");
    let _dashboard = held(&root, 4101, ParticipantRole::Dashboard);
    let _command = held(&root, 4102, ParticipantRole::Command);
    let free = abandon(
        &root,
        "4103-0000000000000000.json",
        &record(4103, ParticipantRole::Drain),
    );

    let lookup = observe_participants(&root);

    assert!(lookup.is_complete(), "unread: {:?}", lookup.unread);
    let canonical = root.canonicalize().expect("canonical root");
    let mut found: Vec<_> = lookup
        .participants
        .iter()
        .map(|found| (found.record.pid, found.record.role))
        .collect();
    found.sort_by_key(|(pid, _)| *pid);
    assert_eq!(
        found,
        vec![
            (4101, ParticipantRole::Dashboard),
            (4102, ParticipantRole::Command)
        ]
    );
    for found in &lookup.participants {
        assert_eq!(found.authority_root, canonical);
        let prefix = format!("{}-", found.record.pid);
        let nonce = found
            .registration
            .strip_prefix(&prefix)
            .expect("<pid>-<nonce>");
        assert_eq!(nonce.len(), 16, "registration {}", found.registration);
        assert!(
            root.join(DIR)
                .join(format!("{}.json", found.registration))
                .exists()
        );
    }
    assert!(
        free.exists(),
        "the read must not collect an abandoned record"
    );
}

/// No participants directory is a complete, empty answer; a directory that
/// cannot be listed or a held record that cannot be decoded is not.
#[test]
fn a_missing_directory_is_complete_and_an_unreadable_one_is_not() {
    let dir = tempfile::tempdir().expect("tempdir");
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).expect("root");
    let lookup = observe_participants(&empty);
    assert!(lookup.is_complete() && lookup.participants.is_empty());

    let unlistable = dir.path().join("unlistable");
    std::fs::create_dir(&unlistable).expect("root");
    std::fs::write(unlistable.join(DIR), b"not a directory").expect("file in place of dir");
    let lookup = observe_participants(&unlistable);
    assert!(!lookup.is_complete());
    assert!(
        lookup.unread[0].contains("cannot be listed") && lookup.unread[0].contains("unlistable"),
        "{:?}",
        lookup.unread
    );

    let garbled = dir.path().join("garbled");
    std::fs::create_dir_all(garbled.join(DIR)).expect("participants dir");
    let path = garbled.join(DIR).join("4201-1111111111111111.json");
    std::fs::write(&path, b"{ not json").expect("write");
    let owner = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .expect("open");
    FileExt::try_lock_exclusive(&owner).expect("hold the record");
    let lookup = observe_participants(&garbled);
    assert!(lookup.participants.is_empty());
    assert!(!lookup.is_complete());
    assert!(
        lookup.unread[0].contains("4201-1111111111111111")
            && lookup.unread[0].contains("cannot be decoded"),
        "{:?}",
        lookup.unread
    );
}
