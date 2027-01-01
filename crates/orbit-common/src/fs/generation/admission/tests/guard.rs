//! Releasing a pin while an updater probes who holds the generation.

use fs2::FileExt;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::fs::generation::admission::guard::{GenerationGuard, Participant};
use crate::fs::generation::admission::lock::PROBE_SETTLE;
use crate::fs::generation::identity::{Access, CompatibilityIdentity, LedgerCompatibility};
use crate::fs::generation::paths::{ADMISSION_LOCK, GENERATION_LOCK};
use crate::fs::generation::records::open;
use crate::fs::generation::registry::{self, ParticipantRole, PendingClaim, PendingSwitch};
use crate::fs::generation::update::GenerationUpdate;
use crate::fs::generation::{ExclusiveMaintenanceGuard, acquire_exclusive_maintenance};
use crate::{OrbitError, UpgradeAdmissionRefusalKind};

#[derive(Debug, PartialEq, Eq)]
struct RootEntry {
    mode: u32,
    bytes: Option<Vec<u8>>,
}

fn identity() -> CompatibilityIdentity {
    let ledger = LedgerCompatibility {
        version: 1,
        writer_floor: 0,
        reader_floor: 0,
    };
    CompatibilityIdentity {
        store_schema: ledger,
        task_registry: ledger,
        workspace_layout: ledger,
        features: BTreeMap::new(),
        feature_floors: BTreeMap::new(),
    }
}

/// Wait until an updater holds admission exclusively, so it is probing the
/// generation lock.
fn await_updater_admission(root: &Path) {
    let admission = open(root, ADMISSION_LOCK).expect("admission lock");
    let deadline = Instant::now() + Duration::from_secs(60);
    while FileExt::try_lock_shared(&admission.file).is_ok() {
        FileExt::unlock(&admission.file).expect("unlock admission");
        assert!(
            Instant::now() < deadline,
            "the updater never took admission"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Criterion 2, deterministic interleaving [ORB-14869]: a registered clock
/// tick paused after withdrawing its record from the live set, but before
/// releasing the generation lock, is still a registered participant, so an
/// updater waits for it instead of refusing it as an unregistered
/// `executable-generation-v1` holder. A guard that withdrew its record first
/// left exactly this state, and a tick descheduled in it for longer than the
/// updater's settle refused an update in a coverage run.
#[test]
fn an_update_waits_for_a_participant_paused_mid_release() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    let identity = identity();
    let digest = format!("{:064x}", 1);
    let tick = GenerationGuard::join(
        &root,
        &Participant {
            digest: &digest,
            identity: &identity,
            role: ParticipantRole::Clock,
            access: Access::Write,
            handover: None,
            in_activity: false,
        },
        Duration::ZERO,
        || Ok(1),
    )
    .expect("the tick joins");

    let (paused_tx, paused_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel::<()>();
    let releasing = std::thread::spawn(move || {
        tick.release_pausing(|| {
            paused_tx.send(()).expect("report the pause");
            resume_rx.recv().expect("resume the release");
        });
    });
    paused_rx.recv().expect("the tick pauses mid-release");

    let (outcome_tx, outcome_rx) = mpsc::channel();
    let updater_root = root.clone();
    let updater = std::thread::spawn(move || {
        let outcome = GenerationUpdate::acquire(&crate::Env::capture(), &updater_root).map(drop);
        outcome_tx.send(outcome).expect("report the update");
    });
    await_updater_admission(&root);
    // The updater refuses an unregistered holder after one settle; give it
    // many while the tick stays paused.
    match outcome_rx.recv_timeout(PROBE_SETTLE * 25) {
        Err(RecvTimeoutError::Timeout) => {}
        Ok(outcome) => panic!(
            "the update did not wait for the releasing tick: {:?}",
            outcome.err()
        ),
        Err(RecvTimeoutError::Disconnected) => panic!("the updater thread panicked"),
    }

    resume_tx.send(()).expect("resume the tick");
    releasing.join().expect("tick thread");
    outcome_rx
        .recv()
        .expect("the updater reports")
        .expect("the update takes the generation once the tick released it");
    updater.join().expect("updater thread");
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

fn claim_switch(root: &Path, pid: u32, target: &CompatibilityIdentity) -> PendingClaim {
    let requested_at = chrono::Utc::now();
    let switch = PendingSwitch {
        pid,
        role: ParticipantRole::Command,
        digest: format!("{pid:064x}"),
        target: target.clone(),
        requested_at,
        deadline: requested_at
            .checked_add_signed(chrono::Duration::seconds(60))
            .expect("deadline"),
        refresh: false,
    };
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
