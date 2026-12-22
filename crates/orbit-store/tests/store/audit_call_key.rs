//  A caller's key for one call is claimed once per run and workspace, in
//  the transaction that reserves the call, and reads back with what is
//  known of that call.

fn call_scope(run_id: &str, workspace_id: &str) -> orbit_store::contract::AuditCallScope {
    orbit_store::contract::AuditCallScope {
        origin: orbit_store::contract::AUDIT_CALL_KEY_ORIGIN_BROKER.to_string(),
        run_id: run_id.to_string(),
        workspace_id: workspace_id.to_string(),
    }
}

fn call_key(
    scope: &orbit_store::contract::AuditCallScope,
    key: &str,
    digest: &str,
) -> orbit_store::contract::AuditCallKey {
    orbit_store::contract::AuditCallKey {
        scope: scope.clone(),
        key: key.to_string(),
        tool_name: "orbit.task.add".to_string(),
        input_digest: digest.to_string(),
    }
}

/// Reserve `execution_id` and claim `key` for it in one write.
fn reserve_keyed(
    store: &Store,
    execution_id: &str,
    key: &orbit_store::contract::AuditCallKey,
) -> Result<(), OrbitError> {
    store.write(|tx| {
        tx.audit_reservation().insert(&reserved_call(execution_id))?;
        tx.audit_call_key().claim(key, execution_id)
    })
}

fn claim_of(
    store: &Store,
    scope: &orbit_store::contract::AuditCallScope,
    key: &str,
) -> Option<orbit_store::contract::AuditCallKeyClaim> {
    store.read().unwrap().audit_call_key().get(scope, key).unwrap()
}

fn is_reserved(store: &Store, execution_id: &str) -> bool {
    store
        .read()
        .unwrap()
        .audit_reservation()
        .get(execution_id)
        .unwrap()
        .is_some()
}

#[test]
fn a_call_key_is_claimed_once_per_run_and_workspace_and_bound_to_its_call() {
    use orbit_store::contract::AuditCallState;

    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    let run = call_scope("run-1", "ws");
    let key = call_key(&run, "k0000000000000001", "sha256:v2:same");
    reserve_keyed(&store, "first", &key).unwrap();

    // The same call again under its key does not run: nothing is reserved
    // and the error names the call that claimed the key.
    let repeat = reserve_keyed(&store, "repeat", &key).expect_err("a repeat is refused");
    assert!(
        matches!(
            &repeat,
            OrbitError::CallKeyClaimed { reused: true, execution_id, .. } if execution_id == "first"
        ),
        "{repeat:?}"
    );
    assert_eq!(repeat.wire_code(), "call_key_reused");
    assert!(!is_reserved(&store, "repeat"), "the refused reservation rolled back");

    // Another call under the same key is refused as a mismatch.
    let other = call_key(&run, "k0000000000000001", "sha256:v2:other");
    let mismatch = reserve_keyed(&store, "other", &other).expect_err("a mismatch is refused");
    assert!(
        matches!(&mismatch, OrbitError::CallKeyClaimed { reused: false, .. }),
        "{mismatch:?}"
    );
    assert_eq!(mismatch.wire_code(), "call_key_mismatch");
    assert!(!is_reserved(&store, "other"));

    // Another run, or the same run in another workspace, has keys of its own.
    let elsewhere = call_scope("run-2", "ws");
    let other_workspace = call_scope("run-1", "ws-2");
    reserve_keyed(&store, "run-2-call", &call_key(&elsewhere, "k0000000000000001", "d")).unwrap();
    reserve_keyed(
        &store,
        "ws-2-call",
        &call_key(&other_workspace, "k0000000000000001", "d"),
    )
    .unwrap();

    let first = claim_of(&store, &run, "k0000000000000001").unwrap();
    assert_eq!(first.execution_id, "first");
    assert_eq!(first.key, key);
    assert_eq!(first.state, AuditCallState::Pending);
    assert_eq!(
        claim_of(&store, &elsewhere, "k0000000000000001")
            .unwrap()
            .execution_id,
        "run-2-call",
        "a run reads its own claim of a key, never another's"
    );
    assert_eq!(
        claim_of(&store, &other_workspace, "k0000000000000001")
            .unwrap()
            .execution_id,
        "ws-2-call"
    );
    assert!(claim_of(&store, &call_scope("run-3", "ws"), "k0000000000000001").is_none());
    assert!(claim_of(&store, &run, "k0000000000000002").is_none());
}

#[test]
fn a_claim_reads_back_with_what_is_known_of_its_call() {
    use orbit_store::contract::AuditCallState;
    use orbit_types::telemetry::{AuditEventStatus, AuditOwnerFinding};

    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    let run = call_scope("run-1", "ws");
    let state = |key: &str| claim_of(&store, &run, key).unwrap().state;
    for (execution_id, key) in [
        ("pending", "k-pending-0000001"),
        ("completed", "k-completed-00001"),
        ("unresolved", "k-unresolved-0001"),
        ("resolved", "k-resolved-000001"),
    ] {
        reserve_keyed(&store, execution_id, &call_key(&run, key, "d")).unwrap();
    }
    // A claim whose call left neither a reservation nor a row.
    store
        .write(|tx| {
            tx.audit_call_key()
                .claim(&call_key(&run, "k-unknown-000001", "d"), "unknown")
        })
        .unwrap();

    store
        .write(|tx| {
            tx.audit_event()
                .insert_with_invocation(&completed_row("completed"), Default::default())?;
            tx.audit_reservation().consume("completed")?;
            for id in ["unresolved", "resolved"] {
                tx.audit_reservation().mark_unresolved(id, Utc::now())?;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(state("k-pending-0000001"), AuditCallState::Pending);
    assert_eq!(state("k-unresolved-0001"), AuditCallState::Unresolved);
    assert_eq!(state("k-unknown-000001"), AuditCallState::Unknown);
    assert_eq!(
        state("k-completed-00001"),
        AuditCallState::Completed {
            status: AuditEventStatus::Success,
            owner_finding: None,
        }
    );

    store
        .write(|tx| {
            tx.audit_step()
                .resolve_by_owner("resolved", &owner_finding(AuditOwnerFinding::Made), |held| {
                    Ok(completed_row(&held.reservation.execution_id))
                })
        })
        .unwrap();
    let resolved = state("k-resolved-000001");
    assert_eq!(
        resolved,
        AuditCallState::Completed {
            status: AuditEventStatus::Success,
            owner_finding: Some(AuditOwnerFinding::Made),
        }
    );
    assert_eq!(resolved.as_str(), "completed");

    // A completed call whose effect has no receipt is not settled: what the
    // effect did is unknown until the owner records what they found.
    {
        use orbit_store::contract::{AuditEffect, AuditEffectReceipt};

        reserve_keyed(&store, "effect", &call_key(&run, "k-effect-0000001", "d")).unwrap();
        {
            let _steps = orbit_store::AuditStepScope::record_for("effect");
            store
                .run_audit_effect(
                    AuditEffect::PullRequestClose,
                    "pull request #3",
                    || (),
                    |()| AuditEffectReceipt::Unknown,
                )
                .unwrap();
        }
        store
            .write(|tx| {
                tx.audit_event()
                    .insert_with_invocation(&completed_row("effect"), Default::default())?;
                tx.audit_reservation().consume("effect")
            })
            .unwrap();
    }
    let unsettled = state("k-effect-0000001");
    assert_eq!(
        unsettled,
        AuditCallState::Unsettled {
            status: AuditEventStatus::Success,
        }
    );
    assert_eq!(unsettled.as_str(), "unsettled");
    store
        .write(|tx| {
            tx.audit_step()
                .resolve_by_owner("effect", &owner_finding(AuditOwnerFinding::NotMade), |held| {
                    Ok(completed_row(&held.reservation.execution_id))
                })
        })
        .unwrap();
    assert!(
        matches!(
            state("k-effect-0000001"),
            AuditCallState::Completed {
                owner_finding: Some(AuditOwnerFinding::NotMade),
                ..
            }
        ),
        "the owner's finding settles it"
    );

    // A repeat names the claimed call's state.
    let repeat = reserve_keyed(&store, "again", &call_key(&run, "k-completed-00001", "d"))
        .expect_err("a completed call is not run again");
    assert!(repeat.to_string().contains("completed (success)"), "{repeat}");
}

#[test]
fn a_listing_shows_its_own_runs_newest_claims_and_every_match() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    let run = call_scope("run-1", "ws");
    // Two calls alike in tool and input are both listed: which was the
    // caller's cannot be told from them.
    for (execution_id, key, digest) in [
        ("oldest", "k-oldest-0000001", "alike"),
        ("middle", "k-middle-0000001", "alike"),
        ("newest", "k-newest-0000001", "different"),
    ] {
        reserve_keyed(&store, execution_id, &call_key(&run, key, digest)).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    reserve_keyed(
        &store,
        "foreign",
        &call_key(&call_scope("run-2", "ws"), "k-foreign-000001", "alike"),
    )
    .unwrap();
    reserve_keyed(
        &store,
        "other-ws",
        &call_key(&call_scope("run-1", "ws-2"), "k-other-ws-00001", "alike"),
    )
    .unwrap();

    let snapshot = store.read().unwrap();
    let listed: Vec<_> = snapshot
        .audit_call_key()
        .list(&run, 50)
        .unwrap()
        .into_iter()
        .map(|claim| claim.execution_id)
        .collect();
    assert_eq!(listed, vec!["newest", "middle", "oldest"]);
    let limited: Vec<_> = snapshot
        .audit_call_key()
        .list(&run, 2)
        .unwrap()
        .into_iter()
        .map(|claim| claim.execution_id)
        .collect();
    assert_eq!(limited, vec!["newest", "middle"]);
    assert!(snapshot
        .audit_call_key()
        .list(&call_scope("run-3", "ws"), 50)
        .unwrap()
        .is_empty());
}

#[test]
fn concurrent_calls_under_one_key_run_once() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    drop(Store::open(&path).unwrap());
    let run = call_scope("run-1", "ws");
    let key = call_key(&run, "k-concurrent-0001", "d");
    let barrier = Arc::new(Barrier::new(4));
    let threads: Vec<_> = (0..4)
        .map(|n| {
            let (path, key, barrier) = (path.clone(), key.clone(), Arc::clone(&barrier));
            std::thread::spawn(move || {
                let store = Store::open(&path).unwrap();
                barrier.wait();
                reserve_keyed(&store, &format!("call-{n}"), &key)
            })
        })
        .collect();
    let outcomes: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    let claimed = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    assert_eq!(claimed, 1, "exactly one call claims the key: {outcomes:?}");
    assert!(
        outcomes.iter().filter_map(|outcome| outcome.as_ref().err()).all(|error| matches!(
            error,
            OrbitError::CallKeyClaimed { reused: true, .. }
        )),
        "every other call is refused as a repeat: {outcomes:?}"
    );
    let store = Store::open(&path).unwrap();
    let winner = claim_of(&store, &run, "k-concurrent-0001").unwrap().execution_id;
    let reserved: Vec<_> = store
        .read()
        .unwrap()
        .audit_reservation()
        .list()
        .unwrap()
        .into_iter()
        .map(|held| held.reservation.execution_id)
        .collect();
    assert_eq!(reserved, vec![winner], "only the claiming call is reserved");
}

#[test]
fn the_narrow_path_claims_a_key_with_its_reservation() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    drop(Store::open(&path).unwrap());
    let run = call_scope("run-1", "ws");
    let key = call_key(&run, "k-narrow-0000001", "d");
    Store::reserve_audit_at_path(&path, &reserved_call("narrow"), Some(&key)).unwrap();
    let error = Store::reserve_audit_at_path(&path, &reserved_call("narrow-again"), Some(&key))
        .expect_err("a repeat on the narrow path is refused");
    assert!(
        matches!(error, OrbitError::CallKeyClaimed { reused: true, .. }),
        "{error:?}"
    );
    let store = Store::open(&path).unwrap();
    assert_eq!(
        claim_of(&store, &run, "k-narrow-0000001").unwrap().execution_id,
        "narrow"
    );
    assert!(!is_reserved(&store, "narrow-again"));
}

#[test]
fn pruning_a_row_takes_its_claim_and_leaves_a_held_calls_claim() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    let run = call_scope("run-1", "ws");
    for (execution_id, key) in [
        ("held", "k-held-000000001"),
        ("done", "k-done-000000001"),
        ("batched", "k-batched-000001"),
    ] {
        reserve_keyed(&store, execution_id, &call_key(&run, key, "d")).unwrap();
    }
    for id in ["done", "batched"] {
        store
            .write(|tx| {
                tx.audit_event()
                    .insert_with_invocation(&completed_row(id), Default::default())?;
                tx.audit_reservation().consume(id)
            })
            .unwrap();
    }

    let later = Utc::now() + chrono::Duration::hours(1);
    store
        .write(|tx| {
            tx.retention().delete_audit_batch(
                AuditRetentionTable::Command,
                workspace_only("ws"),
                later,
                1,
            )
        })
        .unwrap();
    let left = ["k-done-000000001", "k-batched-000001"]
        .iter()
        .filter(|key| claim_of(&store, &run, key).is_some())
        .count();
    assert_eq!(left, 1, "a retention batch takes its rows' claims only");

    store.write(|tx| tx.audit_event().prune(&later)).unwrap();
    assert!(claim_of(&store, &run, "k-done-000000001").is_none());
    assert!(claim_of(&store, &run, "k-batched-000001").is_none());
    assert!(
        claim_of(&store, &run, "k-held-000000001").is_some(),
        "a call still reserved keeps its claim"
    );
}
