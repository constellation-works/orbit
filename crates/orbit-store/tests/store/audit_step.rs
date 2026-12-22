//  A reserved call's host-store commits record ordered steps in their own
//  transactions, and the owner settles a call Orbit did not see finish once.

fn steps_of(store: &Store, execution_id: &str) -> Vec<orbit_store::contract::AuditStep> {
    store
        .read()
        .unwrap()
        .audit_step()
        .list(execution_id)
        .unwrap()
}

fn owner_finding(
    finding: orbit_types::telemetry::AuditOwnerFinding,
) -> orbit_types::telemetry::AuditOwnerResolution {
    orbit_types::telemetry::AuditOwnerResolution {
        finding,
        note: "checked the task bundle".to_string(),
    }
}

#[test]
fn a_reserved_calls_commits_record_steps_in_their_own_transactions() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    let store = Store::open(&path).unwrap();
    store
        .write(|tx| tx.audit_reservation().insert(&reserved_call("call")))
        .unwrap();
    assert!(
        store
            .read()
            .unwrap()
            .audit_reservation()
            .get("call")
            .unwrap()
            .is_some_and(|held| held.records_steps),
        "a new reservation records steps"
    );

    {
        let _steps = orbit_store::AuditStepScope::record_for("call");
        store
            .write(|tx| tx.audit_reservation().insert(&reserved_call("first")))
            .unwrap();
        // A write that changes nothing is no step.
        store
            .write(|tx| tx.audit_reservation().list().map(drop))
            .unwrap();
        // A write that fails commits nothing and records nothing.
        store
            .write(|tx| {
                tx.audit_reservation().insert(&reserved_call("failed"))?;
                Err::<(), _>(OrbitError::Store("the change fails".to_string()))
            })
            .expect_err("the failed write fails");
        // Audit bookkeeping under a paused frame is not a step of the call.
        {
            let _bookkeeping = orbit_store::AuditStepScope::paused();
            store
                .write(|tx| tx.audit_reservation().insert(&reserved_call("paused")))
                .unwrap();
        }
        store
            .write(|tx| tx.audit_reservation().insert(&reserved_call("second")))
            .unwrap();
    }
    // A call whose reservation is in another database records no step here,
    // and its commit stands.
    {
        let _steps = orbit_store::AuditStepScope::record_for("elsewhere");
        store
            .write(|tx| tx.audit_reservation().insert(&reserved_call("foreign")))
            .unwrap();
    }
    assert!(steps_of(&store, "elsewhere").is_empty());
    // Outside the call's frame nothing is recorded.
    store
        .write(|tx| tx.audit_reservation().insert(&reserved_call("after")))
        .unwrap();

    let steps = steps_of(&store, "call");
    assert_eq!(
        steps.iter().map(|step| step.step).collect::<Vec<_>>(),
        vec![1, 2],
        "one step per committed change, in order: {steps:?}"
    );
    assert!(
        steps
            .iter()
            .all(|step| step.kind == "store_commit" && step.code_path.contains("audit_step.rs")),
        "each step names the commit's writer: {steps:?}"
    );
    for id in ["first", "failed", "paused", "second", "foreign", "after"] {
        assert!(steps_of(&store, id).is_empty(), "no steps under {id}");
    }

    // A step that cannot be written takes its commit down with it.
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER refuse_step BEFORE INSERT ON audit_steps
         BEGIN SELECT RAISE(ABORT, 'refused step'); END;",
    )
    .unwrap();
    drop(conn);
    {
        let _steps = orbit_store::AuditStepScope::record_for("call");
        store
            .write(|tx| tx.audit_reservation().insert(&reserved_call("unrecorded")))
            .expect_err("a commit whose step fails is refused");
    }
    assert!(
        store
            .read()
            .unwrap()
            .audit_reservation()
            .get("unrecorded")
            .unwrap()
            .is_none(),
        "the change rolled back with its step"
    );
    assert_eq!(steps_of(&store, "call").len(), 2);
}

#[test]
fn the_owner_settles_an_unresolved_call_once() {
    use orbit_store::contract::AuditOwnerResolved;
    use orbit_types::telemetry::AuditOwnerFinding;

    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    store
        .write(|tx| {
            tx.audit_reservation().insert(&reserved_call("held"))?;
            tx.audit_reservation().insert(&reserved_call("observed"))?;
            tx.audit_event()
                .insert_with_invocation(&completed_row("observed"), Default::default())?;
            tx.audit_reservation().consume("observed")
        })
        .unwrap();
    let resolve = |execution_id: &str, finding| {
        store.write(|tx| {
            tx.audit_step()
                .resolve_by_owner(execution_id, &owner_finding(finding), |held| {
                    Ok(completed_row(&held.reservation.execution_id))
                })
        })
    };

    // A row built for another call, or a refusal from the caller, writes
    // nothing and keeps the reservation.
    store
        .write(|tx| {
            tx.audit_step()
                .resolve_by_owner("held", &owner_finding(AuditOwnerFinding::Made), |_| {
                    Ok(completed_row("elsewhere"))
                })
        })
        .expect_err("a row for another call is refused");
    store
        .write(|tx| {
            tx.audit_step()
                .resolve_by_owner("held", &owner_finding(AuditOwnerFinding::Made), |_| {
                    Err(OrbitError::InvalidInput("still running".to_string()))
                })
        })
        .expect_err("the caller's refusal stands");
    assert!(!store.read().unwrap().audit_event().execution_exists("held").unwrap());

    assert_eq!(
        resolve("held", AuditOwnerFinding::Partial).unwrap(),
        AuditOwnerResolved::Resolved
    );
    let snapshot = store.read().unwrap();
    assert!(snapshot.audit_reservation().get("held").unwrap().is_none());
    let rows: Vec<_> = snapshot
        .audit_event()
        .list(&orbit_store::contract::AuditEventFilter::default())
        .unwrap()
        .into_iter()
        .filter(|row| row.execution_id == "held")
        .collect();
    assert_eq!(rows.len(), 1, "one final row");
    assert_eq!(
        rows[0].owner_resolution,
        Some(owner_finding(AuditOwnerFinding::Partial)),
        "the row is marked as the owner's finding"
    );
    drop(snapshot);

    assert_eq!(
        resolve("held", AuditOwnerFinding::Partial).unwrap(),
        AuditOwnerResolved::AlreadyResolved,
        "the same finding again changes nothing"
    );
    resolve("held", AuditOwnerFinding::Made).expect_err("a different finding is refused");
    resolve("observed", AuditOwnerFinding::Made)
        .expect_err("a call Orbit observed has nothing to resolve");
    resolve("unknown", AuditOwnerFinding::Made).expect_err("an unknown call is refused");
}

#[test]
fn pruning_a_row_takes_its_steps_and_leaves_a_held_calls_steps() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    for id in ["held", "done", "batched"] {
        store
            .write(|tx| tx.audit_reservation().insert(&reserved_call(id)))
            .unwrap();
        let _steps = orbit_store::AuditStepScope::record_for(id);
        store
            .write(|tx| tx.audit_reservation().insert(&reserved_call(&format!("{id}-change"))))
            .unwrap();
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
    assert!(["held", "done", "batched"]
        .iter()
        .all(|id| steps_of(&store, id).len() == 1));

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
    let left: Vec<_> = ["done", "batched"]
        .iter()
        .filter(|id| !steps_of(&store, id).is_empty())
        .collect();
    assert_eq!(left.len(), 1, "a retention batch takes its rows' steps only");

    store.write(|tx| tx.audit_event().prune(&later)).unwrap();
    assert!(steps_of(&store, "done").is_empty());
    assert!(steps_of(&store, "batched").is_empty());
    assert_eq!(
        steps_of(&store, "held").len(),
        1,
        "a call still reserved keeps its steps"
    );
}

/// A registry at `root` with one bound workspace, `ws_steps`, bound outside
/// any call.
fn bound_registry(root: &Path) -> TaskRegistryStore {
    let registry = TaskRegistryStore::open(&task_registry_path(root)).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    registry
        .bind_workspace(BindWorkspaceParams {
            partition_id: Some("ws_steps".to_string()),
            slug: "ws_steps".to_string(),
            repo_root: repo.clone(),
            workspace_path: repo.clone(),
            orbit_dir: repo.join(".orbit"),
            repo_fingerprint: None,
        })
        .unwrap();
    registry
}

#[test]
fn a_reserved_calls_registry_and_authority_commits_record_steps_in_those_stores() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let registry = bound_registry(root.path());
    let authority_root = root.path().join("state/recovery-authority");
    std::fs::create_dir_all(&authority_root).unwrap();
    let authority = orbit_store::recovery_authority::RecoveryAuthorityStore::open(
        &authority_root.join(orbit_store::recovery_authority::FILE_NAME),
    )
    .unwrap();
    {
        let _steps = orbit_store::AuditStepScope::record_for("call");
        registry.allocate_task_id("ws_steps").unwrap();
        authority
            .insert_or_get_worker_namespace_binding("namespace", "{}")
            .unwrap();
        // A write that changes nothing is no step.
        authority
            .insert_or_get_worker_namespace_binding("namespace", "{}")
            .unwrap();
        // Audit bookkeeping under a paused frame is not a step of the call.
        {
            let _bookkeeping = orbit_store::AuditStepScope::paused();
            registry.allocate_task_id("ws_steps").unwrap();
        }
    }
    // Outside the call's frame nothing is recorded.
    registry.allocate_task_id("ws_steps").unwrap();

    let steps = registry.audit_steps("call").unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|step| (step.step, step.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![(1, "registry_commit")],
        "the registry keeps the call's one registry commit: {steps:?}"
    );
    assert!(
        steps[0].code_path.contains("allocator.rs"),
        "the step names the registry's writer: {steps:?}"
    );
    let steps = authority.audit_steps("call").unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|step| (step.step, step.kind.as_str()))
            .collect::<Vec<_>>(),
        vec![(1, "authority_commit")],
        "the authority keeps the call's one changing commit: {steps:?}"
    );
    assert!(
        steps[0].code_path.contains("audit_step.rs"),
        "the step names the writer that called in: {steps:?}"
    );
}

#[test]
fn pruning_another_stores_steps_keeps_those_of_calls_still_on_record() {
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let registry = bound_registry(root.path());
    for id in ["held", "done", "gone"] {
        let _steps = orbit_store::AuditStepScope::record_for(id);
        registry.allocate_task_id("ws_steps").unwrap();
    }
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    store
        .write(|tx| tx.audit_reservation().insert(&reserved_call("held")))
        .unwrap();
    store
        .write(|tx| {
            tx.audit_event()
                .insert_with_invocation(&completed_row("done"), Default::default())
                .map(drop)
        })
        .unwrap();

    let earlier = Utc::now() - chrono::Duration::hours(1);
    assert!(registry.audit_step_calls_before(&earlier).unwrap().is_empty());
    let later = Utc::now() + chrono::Duration::hours(1);
    let mut calls = registry.audit_step_calls_before(&later).unwrap();
    calls.sort();
    assert_eq!(calls, vec!["done", "gone", "held"]);
    let mut on_record = store
        .read()
        .unwrap()
        .audit_step()
        .calls_on_record(&calls)
        .unwrap();
    on_record.sort();
    assert_eq!(
        on_record,
        vec!["done", "held"],
        "a held reservation and a final row keep their calls on record"
    );
    assert_eq!(registry.prune_audit_steps(&later, &on_record).unwrap(), 1);
    assert!(registry.audit_steps("gone").unwrap().is_empty());
    assert_eq!(registry.audit_steps("held").unwrap().len(), 1);
    assert_eq!(registry.audit_steps("done").unwrap().len(), 1);
}

#[test]
fn an_effect_is_recorded_before_it_is_attempted_and_settled_by_its_receipt() {
    use orbit_store::contract::{AuditEffect, AuditEffectReceipt, AuditStepOutcome};

    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    store
        .write(|tx| tx.audit_reservation().insert(&reserved_call("call")))
        .unwrap();
    {
        let _steps = orbit_store::AuditStepScope::record_for("call");
        let before = store
            .run_audit_effect(
                AuditEffect::PullRequestMerge,
                "pull request #7 at abc",
                || steps_of(&store, "call"),
                |_| AuditEffectReceipt::Made("merged as def".to_string()),
            )
            .unwrap();
        assert_eq!(before.len(), 1, "the step exists before the attempt");
        assert_eq!(before[0].outcome, AuditStepOutcome::Prepared);
        store
            .run_audit_effect(
                AuditEffect::PullRequestRefresh,
                "pull request #7",
                || (),
                |()| AuditEffectReceipt::NotMade("already up to date".to_string()),
            )
            .unwrap();
        store
            .run_audit_effect(
                AuditEffect::PullRequestClose,
                "pull request #8",
                || (),
                |()| AuditEffectReceipt::Unknown,
            )
            .unwrap();
    }
    let steps = steps_of(&store, "call");
    let settled: Vec<_> = steps
        .iter()
        .map(|step| {
            (
                step.kind.as_str(),
                step.target.as_deref(),
                step.outcome,
                step.receipt.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        settled,
        [
            (
                "pull_request_merge",
                Some("pull request #7 at abc"),
                AuditStepOutcome::Committed,
                Some("merged as def"),
            ),
            (
                "pull_request_refresh",
                Some("pull request #7"),
                AuditStepOutcome::Aborted,
                Some("already up to date"),
            ),
            (
                "pull_request_close",
                Some("pull request #8"),
                AuditStepOutcome::Prepared,
                None,
            ),
        ]
    );
    assert!(steps.iter().all(|step| step.code_path.contains("audit_step.rs")
        && step.generation.is_none()));

    // Outside a reserved call, under a paused frame, or for a call reserved
    // elsewhere, the effect still runs and nothing is recorded.
    let mut ran = 0;
    let mut attempt = |store: &Store| {
        store
            .run_audit_effect(
                AuditEffect::ChildProcess,
                "git",
                || ran += 1,
                |()| AuditEffectReceipt::Made("exited with code 0".to_string()),
            )
            .unwrap();
    };
    attempt(&store);
    {
        let _steps = orbit_store::AuditStepScope::record_for("call");
        let _bookkeeping = orbit_store::AuditStepScope::paused();
        attempt(&store);
    }
    {
        let _steps = orbit_store::AuditStepScope::record_for("elsewhere");
        attempt(&store);
    }
    assert_eq!(ran, 3);
    assert_eq!(steps_of(&store, "call").len(), 3);
    assert!(steps_of(&store, "elsewhere").is_empty());
}

#[test]
fn an_effect_whose_step_cannot_be_recorded_is_not_attempted() {
    use orbit_store::contract::{AuditEffect, AuditEffectReceipt};

    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    let store = Store::open(&path).unwrap();
    store
        .write(|tx| tx.audit_reservation().insert(&reserved_call("call")))
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_closes BEFORE INSERT ON audit_steps
             WHEN NEW.kind = 'pull_request_close'
             BEGIN SELECT RAISE(ABORT, 'the step cannot be written'); END;",
        )
        .unwrap();

    let _steps = orbit_store::AuditStepScope::record_for("call");
    let mut attempted = false;
    store
        .run_audit_effect(
            AuditEffect::PullRequestClose,
            "pull request #9",
            || attempted = true,
            |()| AuditEffectReceipt::Made("closed".to_string()),
        )
        .expect_err("an effect that cannot be recorded is refused");
    assert!(!attempted, "the effect was not attempted");
    assert!(steps_of(&store, "call").is_empty());
}

#[test]
fn a_completed_calls_unknown_effect_keeps_its_row_until_the_owner_resolves_it() {
    use orbit_store::contract::{AuditEffect, AuditEffectReceipt, AuditOwnerResolved};
    use orbit_types::telemetry::AuditOwnerFinding;

    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    let store = Store::open(&path).unwrap();
    for id in ["call", "writing"] {
        store
            .write(|tx| tx.audit_reservation().insert(&reserved_call(id)))
            .unwrap();
        let _steps = orbit_store::AuditStepScope::record_for(id);
        store
            .run_audit_effect(
                AuditEffect::PullRequestClose,
                "pull request #3",
                || (),
                |()| AuditEffectReceipt::Unknown,
            )
            .unwrap();
    }
    // A task write of `writing` is still prepared: its journal settles it.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO audit_steps
                 (execution_id, step, recorded_at, kind, code_path, target, generation, outcome)
             VALUES ('writing', 2, '2026-01-01T00:00:00Z', 'task_bundle', 'commit.rs:1',
                     'ORB-1', 1, 'prepared')",
            [],
        )
        .unwrap();
    for id in ["call", "writing"] {
        store
            .write(|tx| {
                tx.audit_event()
                    .insert_with_invocation(&completed_row(id), Default::default())?;
                tx.audit_reservation().consume(id)
            })
            .unwrap();
    }
    let held = |store: &Store| -> Vec<String> {
        store
            .read()
            .unwrap()
            .audit_event()
            .held_by_unknown_steps()
            .unwrap()
            .into_iter()
            .map(|row| row.execution_id)
            .collect()
    };
    assert_eq!(held(&store), ["call", "writing"]);

    let later = Utc::now() + chrono::Duration::hours(1);
    store.write(|tx| tx.audit_event().prune(&later)).unwrap();
    assert_eq!(held(&store), ["call", "writing"], "an unknown step keeps its row");
    assert_eq!(steps_of(&store, "call").len(), 1);

    let resolve = |execution_id: &str, finding| {
        store.write(|tx| {
            tx.audit_step()
                .resolve_by_owner(execution_id, &owner_finding(finding), |_| {
                    Err(OrbitError::InvalidInput("no reservation is held".to_string()))
                })
        })
    };
    resolve("writing", AuditOwnerFinding::Made)
        .expect_err("a task write still settling is not the owner's to resolve");
    assert_eq!(
        resolve("call", AuditOwnerFinding::NotMade).unwrap(),
        AuditOwnerResolved::Resolved
    );
    assert_eq!(
        resolve("call", AuditOwnerFinding::NotMade).unwrap(),
        AuditOwnerResolved::AlreadyResolved
    );
    resolve("call", AuditOwnerFinding::Made).expect_err("a different finding is refused");
    assert_eq!(held(&store), ["writing"]);

    store.write(|tx| tx.audit_event().prune(&later)).unwrap();
    let snapshot = store.read().unwrap();
    assert!(!snapshot.audit_event().execution_exists("call").unwrap());
    assert!(snapshot.audit_event().execution_exists("writing").unwrap());
    drop(snapshot);
    assert!(steps_of(&store, "call").is_empty(), "its steps go with its row");
}

#[test]
fn an_effects_target_and_receipt_are_stored_redacted() {
    use orbit_store::contract::{AuditEffect, AuditEffectReceipt};

    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    store
        .write(|tx| tx.audit_reservation().insert(&reserved_call("call")))
        .unwrap();
    let token = format!("github_pat_{}", "A".repeat(30));
    let _steps = orbit_store::AuditStepScope::record_for("call");
    store
        .run_audit_effect(
            AuditEffect::BranchPush,
            &format!("https://{token}@example.invalid/repo.git"),
            || (),
            |()| AuditEffectReceipt::NotMade(format!("refused for {token}")),
        )
        .unwrap();
    let steps = steps_of(&store, "call");
    let target = steps[0].target.as_deref().unwrap_or_default();
    let receipt = steps[0].receipt.as_deref().unwrap_or_default();
    for text in [target, receipt] {
        assert!(
            !text.contains(&token) && text.contains("[REDACTED_SECRET]"),
            "{text}"
        );
    }
}
