//! Exclusive maintenance lock admission while a generation switch is pending.

use fs2::FileExt;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crate::fs::generation::identity::{CompatibilityIdentity, LedgerCompatibility};
use crate::fs::generation::paths::{ADMISSION_LOCK, GENERATION_LOCK};
use crate::fs::generation::records::open;
use crate::fs::generation::registry::{
    self, PENDING_RECORD, ParticipantRole, PendingClaim, PendingSwitch,
};
use crate::fs::generation::{ExclusiveMaintenanceGuard, acquire_exclusive_maintenance};
use crate::{OrbitError, UpgradeAdmissionRefusalKind};

#[derive(Debug, PartialEq, Eq)]
struct RootEntry {
    mode: u32,
    bytes: Option<Vec<u8>>,
}

fn identity_for(store_schema_version: u32) -> CompatibilityIdentity {
    let store_schema = LedgerCompatibility {
        version: store_schema_version,
        writer_floor: 0,
        reader_floor: 0,
    };
    let ledger = LedgerCompatibility {
        version: 1,
        writer_floor: 0,
        reader_floor: 0,
    };
    CompatibilityIdentity {
        store_schema,
        task_registry: ledger,
        workspace_layout: ledger,
        features: BTreeMap::new(),
        feature_floors: BTreeMap::new(),
    }
}

fn identity() -> CompatibilityIdentity {
    identity_for(1)
}

/// Bytes and permission bits of every entry under `root`, including `root`.
fn snapshot_root(root: &Path) -> BTreeMap<PathBuf, RootEntry> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, RootEntry>) {
        for entry in std::fs::read_dir(dir).expect("read authority root") {
            let entry = entry.expect("authority entry");
            let path = entry.path();
            let rel = path
                .strip_prefix(root)
                .expect("entry stays inside the authority root")
                .to_path_buf();
            let metadata = std::fs::symlink_metadata(&path).expect("entry metadata");
            let mode = metadata.permissions().mode();
            if metadata.file_type().is_dir() {
                out.insert(rel, RootEntry { mode, bytes: None });
                walk(root, &path, out);
            } else {
                let bytes = std::fs::read(&path).expect("entry bytes");
                out.insert(
                    rel,
                    RootEntry {
                        mode,
                        bytes: Some(bytes),
                    },
                );
            }
        }
    }

    let metadata = std::fs::symlink_metadata(root).expect("root metadata");
    let mut out = BTreeMap::new();
    out.insert(
        PathBuf::new(),
        RootEntry {
            mode: metadata.permissions().mode(),
            bytes: None,
        },
    );
    walk(root, root, &mut out);
    out
}

/// Authority content plus the lock files a quiescing waiter has already
/// opened. Neither lock is held when this returns.
fn authority_root() -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("authority");
    let path = root.path();
    std::fs::write(path.join("config.toml"), b"keep-config\n").expect("config");
    std::fs::create_dir(path.join("tasks")).expect("tasks");
    std::fs::write(path.join("tasks/keep.txt"), b"keep-task\n").expect("task");
    drop(open(path, ADMISSION_LOCK).expect("admission lock file"));
    drop(open(path, GENERATION_LOCK).expect("generation lock file"));
    root
}

fn pending_switch(pid: u32, target: &CompatibilityIdentity) -> PendingSwitch {
    let requested_at = chrono::Utc::now();
    PendingSwitch {
        pid,
        role: ParticipantRole::Command,
        digest: format!("{pid:064x}"),
        target: target.clone(),
        requested_at,
        deadline: requested_at
            .checked_add_signed(chrono::Duration::seconds(60))
            .expect("deadline"),
        refresh: false,
    }
}

fn claim_switch(root: &Path, pid: u32, target: &CompatibilityIdentity) -> PendingClaim {
    let switch = pending_switch(pid, target);
    registry::claim_pending(root, &switch).expect("live pending claim")
}

fn expect_refused(result: Result<ExclusiveMaintenanceGuard, OrbitError>) -> OrbitError {
    match result {
        Ok(_guard) => panic!("exclusive maintenance returned a guard"),
        Err(error) => error,
    }
}

fn assert_switch_pending(error: OrbitError, pid: u32, target: &CompatibilityIdentity) {
    let OrbitError::UpgradeAdmissionRefused(refusal) = error else {
        panic!("expected UpgradeAdmissionRefused, got {error:?}");
    };
    assert_eq!(
        refusal.kind,
        UpgradeAdmissionRefusalKind::SwitchPending,
        "{}",
        refusal.message
    );
    let pid_label = format!("pid {pid}");
    assert!(
        refusal.message.contains(&pid_label),
        "waiter pid missing from {}",
        refusal.message
    );
    let target_label = target.to_string();
    assert!(
        refusal.message.contains(&target_label),
        "migration target missing from {}",
        refusal.message
    );
}

/// The waiter's quiesce poll leaves the pending claim live and both locks
/// free. Exclusive maintenance must refuse and leave the root unchanged,
/// then proceed once that claim is dropped.
#[test]
fn exclusive_maintenance_refuses_while_a_pending_switch_is_live_and_succeeds_once_it_drops() {
    let dir = authority_root();
    let root = dir.path();
    let target = identity();
    let pid = 424_242;
    let claim = claim_switch(root, pid, &target);
    let before = snapshot_root(root);

    let refused = expect_refused(acquire_exclusive_maintenance(root));
    assert_switch_pending(refused, pid, &target);
    assert_eq!(
        snapshot_root(root),
        before,
        "refusing exclusive maintenance leaves the authority root unmodified"
    );

    drop(claim);
    let guard = acquire_exclusive_maintenance(root).expect("succeeds once the claim is dropped");
    assert_eq!(
        guard.root(),
        std::fs::canonicalize(root).expect("canonical root")
    );
    assert_eq!(
        std::fs::read(root.join("config.toml")).expect("config"),
        b"keep-config\n"
    );
    assert_eq!(
        std::fs::read(root.join("tasks/keep.txt")).expect("task"),
        b"keep-task\n"
    );
}

/// A waiter that still holds admission while its pending claim is live is
/// refused as that switch, and the refusal names the waiter.
#[test]
fn exclusive_maintenance_refuses_a_pending_switch_that_holds_admission() {
    let dir = authority_root();
    let root = dir.path();
    let target = identity();
    let pid = 424_243;
    let claim = claim_switch(root, pid, &target);
    let admission = open(root, ADMISSION_LOCK).expect("admission lock");
    FileExt::try_lock_exclusive(&admission.file).expect("hold admission");
    let before = snapshot_root(root);

    let refused = expect_refused(acquire_exclusive_maintenance(root));
    assert_switch_pending(refused, pid, &target);
    assert_eq!(
        snapshot_root(root),
        before,
        "refusing exclusive maintenance leaves the authority root unmodified"
    );

    drop(admission);
    drop(claim);
}

/// An interrupted prior publisher leaves decodable JSON on disk without a
/// lock. While a new publisher holds exclusive admission and has not yet
/// published its replacement record, exclusive maintenance must refuse
/// without reporting the prior waiter as current. Once published, it reports
/// the new waiter, and once released it succeeds.
#[test]
fn exclusive_maintenance_does_not_report_prior_waiter_while_new_switch_is_staging() {
    let dir = authority_root();
    let root = dir.path();
    let prior_target = identity_for(1);
    let prior_pid = 424_244;
    let prior_bytes =
        serde_json::to_vec(&pending_switch(prior_pid, &prior_target)).expect("encode prior switch");
    let pending_path = root.join(PENDING_RECORD);
    std::fs::write(&pending_path, &prior_bytes).expect("write stale pending record");

    let next_target = identity_for(2);
    let next_pid = 424_245;
    let next_switch = pending_switch(next_pid, &next_target);

    let (paused_tx, paused_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel::<()>();
    let (claim_tx, claim_rx) = mpsc::channel();

    // Hold exclusive admission like `GenerationGuard::quiesce` does while publishing.
    let admission = open(root, ADMISSION_LOCK).expect("admission lock");
    FileExt::try_lock_exclusive(&admission.file).expect("hold admission");
    let publisher_root = root.to_path_buf();
    let publisher = std::thread::spawn(move || {
        let claim = registry::claim_pending_pausing(&publisher_root, &next_switch, || {
            paused_tx.send(()).expect("report staging pause");
            resume_rx.recv().expect("resume publish");
        })
        .expect("publish next switch");
        claim_tx.send(claim).expect("send live claim");
    });
    paused_rx.recv().expect("publisher pauses before publish");

    let refused = expect_refused(acquire_exclusive_maintenance(root));
    match &refused {
        OrbitError::InvalidInput(message) => {
            assert!(
                message.contains("admission lock"),
                "expected admission-lock contention, got {message}"
            );
            assert!(
                !message.contains(&format!("pid {prior_pid}")),
                "reported interrupted prior waiter pid: {message}"
            );
            assert!(
                !message.contains(&prior_target.to_string()),
                "reported interrupted prior waiter target: {message}"
            );
            assert!(
                !message.contains(&format!("pid {next_pid}")),
                "reported unpublished waiter pid: {message}"
            );
        }
        other => panic!("expected InvalidInput admission contention, got {other:?}"),
    }
    assert_eq!(
        std::fs::read(&pending_path).expect("pending record while staging"),
        prior_bytes,
        "refusing maintenance leaves the pending record untouched"
    );

    resume_tx.send(()).expect("resume publisher");
    let claim = claim_rx.recv().expect("live claim");
    publisher.join().expect("publisher thread");

    let refused_after_publish = expect_refused(acquire_exclusive_maintenance(root));
    let message = refused_after_publish.to_string();
    assert!(
        !message.contains(&format!("pid {prior_pid}")),
        "reported prior waiter pid after replacement: {message}"
    );
    assert_switch_pending(refused_after_publish, next_pid, &next_target);

    drop(claim);
    drop(admission);
    let guard = acquire_exclusive_maintenance(root)
        .expect("succeeds once claim and admission are released");
    assert_eq!(
        guard.root(),
        std::fs::canonicalize(root).expect("canonical root")
    );
}
