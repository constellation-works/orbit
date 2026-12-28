//! Targeted claim reads and batched lifecycle inspection through composition.

use orbit_common::ClaimRefusalKind;
use orbit_common::fs::io::{FileLockOptions, with_exclusive_file_lock_options};
use orbit_store::contract::{BranchObservationOutcome, DeferredBranchObservation};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::*;

const CLAIM: &str = "distributed-execution-claim-v1";

const STATE: &str = "distributed-claim-lifecycle-v1";

/// Every reader a store opens on one database.
const ALL_READERS: usize = 32;

#[test]
fn targeted_claim_reads_ignore_unrelated_payloads_and_refuse_missing_claims() {
    if !allocation_admission_isolated(
        "claim_reads::targeted_claim_reads_ignore_unrelated_payloads_and_refuse_missing_claims",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    owner.create_task_in("first", &["src/a.rs"]);
    owner.create_task_in("second", &["src/b.rs"]);
    let request = owner_request("target");
    let target = owner.pull(&request).claim.unwrap();
    let unrelated = owner.pull(&owner_request("unrelated")).claim.unwrap();
    let conn = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    conn.execute(
        "UPDATE task_coordination_rows SET payload_json = '{}' WHERE kind = ?1 AND row_id = ?2",
        rusqlite::params![CLAIM, unrelated.claim_id],
    )
    .unwrap();
    let identity = AdmissionIdentity::trusted_local(target.executed_on.clone());
    let lookup = owner
        .backends
        .task
        .coordination
        .lookup_admission(&identity, &request.request_id)
        .unwrap();
    let AdmissionLookup::Found { current_claim, .. } = lookup else {
        panic!("expected the target receipt");
    };
    assert_eq!(current_claim.as_deref(), Some(&target));

    let outcome = owner
        .backends
        .task
        .task
        .record_deferred_branch_observation(&DeferredBranchObservation {
            schema_version: 1,
            task_id: target.task_id.clone(),
            run_id: serde_json::json!(1),
            job_id: serde_json::json!(2),
            artifact_path: "ci/observation.json".into(),
            content: "failure evidence".into(),
            claiming_run_id: None,
            comment: None,
            applied: false,
        })
        .unwrap();
    assert_eq!(
        outcome,
        BranchObservationOutcome::Deferred {
            claiming_run_id: target.run_context.run_id.clone(),
        }
    );

    let auth = ClaimInvocation::trusted_worker(
        target.task_id.clone(),
        target.claim_id.clone(),
        target.executed_on.machine_id.clone(),
        None,
    );
    let bind = ClaimMutation::Bind {
        run: leaf_run(&target),
        ship: request.ship,
    };
    owner
        .backends
        .task
        .coordination
        .mutate_execution_claim(Some(&auth), "bind", &bind)
        .unwrap();
    let AdmissionLookup::Found { current_claim, .. } = owner
        .backends
        .task
        .coordination
        .lookup_admission(&identity, &request.request_id)
        .unwrap()
    else {
        panic!("expected the target receipt after binding");
    };
    assert_eq!(current_claim.unwrap().phase, ExecutionClaimPhase::Running);

    conn.execute(
        "DELETE FROM task_coordination_rows WHERE kind = ?1 AND row_id = ?2",
        rusqlite::params![CLAIM, target.claim_id],
    )
    .unwrap();
    let AdmissionLookup::Found { current_claim, .. } = owner
        .backends
        .task
        .coordination
        .lookup_admission(&identity, &request.request_id)
        .unwrap()
    else {
        panic!("the original receipt survives a missing claim");
    };
    assert!(current_claim.is_none());
    let refused = owner
        .backends
        .task
        .coordination
        .mutate_execution_claim(Some(&auth), "bind", &bind)
        .expect_err("missing claim must not replay launch authority");
    assert_eq!(refused.claim_refusal(), Some(ClaimRefusalKind::StaleClaim));
}

#[test]
fn inspection_joins_only_matching_states_and_preserves_legacy_defaults() {
    if !allocation_admission_isolated(
        "claim_reads::inspection_joins_only_matching_states_and_preserves_legacy_defaults",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    owner.create_task_in("bound", &["src/a.rs"]);
    owner.create_task_in("legacy", &["src/b.rs"]);
    let request = owner_request("bound");
    let bound = owner.pull(&request).claim.unwrap();
    let auth = ClaimInvocation::trusted_worker(
        bound.task_id.clone(),
        bound.claim_id.clone(),
        bound.executed_on.machine_id.clone(),
        None,
    );
    let run = leaf_run(&bound);
    owner
        .backends
        .task
        .coordination
        .mutate_execution_claim(
            Some(&auth),
            "bind",
            &ClaimMutation::Bind {
                run: run.clone(),
                ship: request.ship,
            },
        )
        .unwrap();
    let legacy = owner.pull(&owner_request("legacy")).claim.unwrap();
    let conn = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    let created = (Utc::now() - chrono::Duration::seconds(60)).to_rfc3339();
    conn.execute(
        "UPDATE task_coordination_rows
         SET payload_json = json_set(payload_json, '$.claim.phase', 'claimed', '$.created_at', ?1)
         WHERE kind = ?2 AND row_id = ?3",
        rusqlite::params![created, STATE, bound.claim_id],
    )
    .unwrap();
    // A same-id state in another workspace must not join a legacy claim.
    conn.execute(
        "INSERT INTO task_coordination_rows(workspace_id,kind,row_id,payload_json,journal_id,created_at)
         SELECT 'other-workspace', ?1, row_id, '{}', journal_id, created_at
         FROM task_coordination_rows WHERE kind = ?2 AND row_id = ?3",
        rusqlite::params![STATE, CLAIM, legacy.claim_id],
    ).unwrap();
    // Nor should inspection decode an orphan lifecycle row in its workspace.
    conn.execute(
        "INSERT INTO task_coordination_rows(workspace_id,kind,row_id,payload_json,journal_id,created_at)
         SELECT workspace_id, ?1, row_id || ':orphan', '{}', journal_id, created_at
         FROM task_coordination_rows WHERE kind = ?2 AND row_id = ?3",
        rusqlite::params![STATE, CLAIM, bound.claim_id],
    ).unwrap();

    for states in [
        owner
            .backends
            .task
            .coordination
            .inspect_execution_claims()
            .unwrap(),
        owner
            .backends
            .task
            .coordination
            .resolve_execution_claims()
            .unwrap(),
    ] {
        assert_eq!(states.len(), 2);
        assert!(
            states
                .windows(2)
                .all(|pair| pair[0].claim.claim_id < pair[1].claim.claim_id)
        );
        let persisted = states
            .iter()
            .find(|state| state.claim.claim_id == bound.claim_id)
            .unwrap();
        assert_eq!(persisted.bound_run.as_ref(), Some(&run));
        assert_eq!(
            persisted.claim.phase,
            ExecutionClaimPhase::Running,
            "the claim row overrides a stale claim embedded in lifecycle state"
        );
        assert_eq!(persisted.created_at, created);
        assert_eq!(persisted.last_event, "claim_bound");
        assert!(persisted.age_seconds.unwrap() >= 60);
        let missing = states
            .iter()
            .find(|state| state.claim.claim_id == legacy.claim_id)
            .unwrap();
        let expected_created = chrono::DateTime::parse_from_rfc3339(&legacy.reservation_expires_at)
            .unwrap()
            - chrono::Duration::seconds(14_400);
        assert_eq!(missing.claim, legacy);
        assert_eq!(missing.created_at, expected_created.to_rfc3339());
        assert_eq!(missing.updated_at, missing.created_at);
        assert_eq!(missing.last_event, "claimed");
        assert!(
            missing.bound_run.is_none()
                && missing.release.is_none()
                && missing.settlement.is_none()
        );
        assert!(missing.age_seconds.is_some());
    }
}

#[cfg(unix)]
#[test]
fn commit_leases_refuses_a_symlinked_lease_directory() {
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let registry = TaskRegistryStore::open(&task_registry_path(root.path())).unwrap();
    let partition_dir = registry
        .workspace_partition_dir(owner.backends.commit_boundary.workspace_id())
        .unwrap();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("ORB-99999"), b"").unwrap();
    let lease_dir = partition_dir.join(".task-commit-applying");
    assert!(!lease_dir.exists(), "fresh partition has no lease dir yet");
    std::os::unix::fs::symlink(outside.path(), &lease_dir).unwrap();

    let error = owner
        .backends
        .commit_boundary
        .recover_if_pending()
        .expect_err("a symlinked commit lease directory must be refused");
    assert!(
        error.to_string().contains("must not be a symlink"),
        "unexpected error: {error}"
    );
}

/// A burst of dashboard reads kept every database reader busy while claim
/// inspections and ordinary sections waited for one inside the boundary, so
/// the shared task-commit lock was held for up to 107 s and every task writer
/// on the host queued behind it. A section waits with its locks released.
#[test]
fn a_claim_read_releases_the_commit_lock_while_it_waits_for_a_reader() {
    if !allocation_admission_isolated(
        "claim_reads::a_claim_read_releases_the_commit_lock_while_it_waits_for_a_reader",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    owner.create_task_in("claimed", &["src/a.rs"]);
    let claim = owner.pull(&owner_request("claimed")).claim.unwrap();
    let coordination = &owner.backends.task.coordination;
    let store = Store::open(&root.path().join("state.sqlite")).unwrap();

    let (held_tx, held_rx) = mpsc::channel();
    let release = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..ALL_READERS {
            let (store, held, release) = (&store, held_tx.clone(), &release);
            scope.spawn(move || {
                let _snapshot = store.read().unwrap();
                held.send(()).unwrap();
                while !release.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        }
        for _ in 0..ALL_READERS {
            held_rx.recv_timeout(Duration::from_secs(20)).unwrap();
        }
        let inspected = scope.spawn(|| coordination.inspect_live_execution_claims());
        let resolved = scope.spawn(|| coordination.resolve_live_execution_claims());
        // Long enough for both to reach their wait. One still short of it
        // would only make the acquisition below easier.
        std::thread::sleep(Duration::from_millis(200));

        let writer = with_exclusive_file_lock_options(
            &root.path().join("tasks/host-task-commit"),
            "writer",
            FileLockOptions {
                timeout: Duration::from_secs(2),
                ..FileLockOptions::default()
            },
            || Ok::<_, OrbitError>(()),
        );
        let waiting = !inspected.is_finished() && !resolved.is_finished();
        // Before any assertion, so a failure cannot leave the scope waiting.
        release.store(true, Ordering::Release);
        writer.expect("a writer gets the lock while the reads wait for a reader");
        assert!(waiting, "both reads wait: no reader was free");
        for read in [inspected, resolved] {
            let claims = read.join().unwrap().unwrap();
            assert_eq!(claims.len(), 1);
            assert_eq!(claims[0].claim.claim_id, claim.claim_id);
        }
    });
}
