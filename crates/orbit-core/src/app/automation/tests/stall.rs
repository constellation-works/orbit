//! Concurrent and repeated stall reports share one friction per divergence.
//!
//! The miss hook is the deterministic interleaving seam: both reporters pass
//! the preliminary lookup, and the store is still empty, before either insert.

use chrono::{TimeZone, Utc};
use orbit_automation::delivery::stall::StallReport;
use orbit_common::OrbitError;
use orbit_store::Store;
use orbit_store::contract::{
    FrictionAddParams, FrictionListFilter, FrictionRehomeParams, FrictionUpdateParams,
};
use orbit_types::record::{FrictionDedupeKey, FrictionStatus};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::automation::recovery::HistoryDivergence;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::app::automation::stall::{self, dedupe_miss_hook};
use crate::runtime::Run;
use crate::runtime::stored::friction::WorkspaceFrictions as FrictionStore;

struct ClearHook;

impl Drop for ClearHook {
    fn drop(&mut self) {
        dedupe_miss_hook::clear();
    }
}

struct Gate {
    arrived: usize,
    scan_done: bool,
}

fn serialize_reports() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn runtime() -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir().expect("tempdir");
    let global_root = root.path().join("global");
    let workspace_root = root.path().join("repo").join(".orbit");
    std::fs::create_dir_all(&global_root).expect("global root");
    std::fs::create_dir_all(&workspace_root).expect("workspace root");
    let runtime = crate::composition::from_roots(&global_root, &workspace_root).expect("runtime");
    (root, runtime)
}

fn report(runtime: &Run, consumer: &str, commit: &str, at: chrono::DateTime<Utc>) -> String {
    let divergence = HistoryDivergence {
        observed: SourceRevision {
            commit: commit.to_string(),
            tree: format!("tree-{commit}"),
        },
        head: SourceRevision {
            commit: "head".to_string(),
            tree: "tree-head".to_string(),
        },
        refusal: "replay refused".to_string(),
        obligations: vec!["delivery d1 (evidence)".to_string()],
    };
    stall::report(
        runtime.host(),
        &StallReport {
            consumer,
            repository: "repo",
            branch: "agent-main",
            reason: "history_diverged",
            divergence: Some(&divergence),
            crew_hold: None,
            repaired: false,
            at,
        },
    )
    .expect("report stall")
    .expect("stall report returns the friction id")
}

fn list_all(store: &Store, workspace_id: &str, files_root: &std::path::Path) -> Vec<String> {
    FrictionStore::open(store.clone(), workspace_id, files_root)
        .expect("open friction store")
        .list(&FrictionListFilter::default())
        .expect("list frictions")
        .into_iter()
        .map(|row| row.record.id)
        .collect()
}

#[test]
fn concurrent_reporters_for_one_divergence_persist_one_friction() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &concurrent_reporters_for_one_divergence_persist_one_friction,
    )) {
        return;
    }
    let _serialize = serialize_reports();
    let (_root, runtime) = runtime();
    let store = runtime.stored().sqlite_store().expect("store");
    let workspace_id = runtime.base().workspace_id().expect("workspace");
    let files_root = crate::runtime::data_root(runtime.base()).join("frictions");
    let saw_empty = Arc::new(AtomicBool::new(false));
    let gate = Arc::new((
        Mutex::new(Gate {
            arrived: 0,
            scan_done: false,
        }),
        Condvar::new(),
    ));

    let saw = Arc::clone(&saw_empty);
    let gate_hook = Arc::clone(&gate);
    let listed_store = store.clone();
    let listed_workspace = workspace_id.clone();
    let listed_root = files_root.clone();
    dedupe_miss_hook::install(move || {
        let (lock, cv) = &*gate_hook;
        let mut gate = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        gate.arrived += 1;
        if gate.arrived == 1 {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !gate.scan_done {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    panic!("peer reporter did not pass the dedupe lookup");
                }
                let (guard, waited) = cv
                    .wait_timeout(gate, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                gate = guard;
                if waited.timed_out() && !gate.scan_done {
                    panic!("peer reporter did not pass the dedupe lookup");
                }
            }
        } else {
            drop(gate);
            let rows = list_all(&listed_store, &listed_workspace, &listed_root);
            assert!(
                rows.is_empty(),
                "ORB-13928: both reporters passed the lookup before either insert"
            );
            saw.store(true, Ordering::SeqCst);
            let mut gate = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            gate.scan_done = true;
            cv.notify_all();
        }
    });
    let _clear = ClearHook;

    let at = Utc.with_ymd_and_hms(2026, 10, 4, 12, 0, 0).unwrap();
    let runtime_a = runtime.clone();
    let runtime_b = runtime.clone();
    let (id_a, id_b) = std::thread::scope(|scope| {
        let alpha = scope.spawn(|| report(&runtime_a, "host/ws/auto-task/alpha", "commit-a", at));
        let beta = scope.spawn(|| report(&runtime_b, "host/ws/auto-task/beta", "commit-a", at));
        (alpha.join().expect("alpha"), beta.join().expect("beta"))
    });

    assert!(
        saw_empty.load(Ordering::SeqCst),
        "ORB-13928: the race window must be forced, not left to timing"
    );
    assert_eq!(
        id_a, id_b,
        "ORB-13928: concurrent reports for one divergence return one friction id"
    );
    let ids = list_all(&store, &workspace_id, &files_root);
    assert_eq!(
        ids,
        vec![id_a.clone()],
        "ORB-13928: one persisted friction for one divergence"
    );
    let expected_key =
        FrictionDedupeKey::new("automation-stall:repo:agent-main:history_diverged:commit-a")
            .expect("valid key");
    assert_eq!(
        store
            .read()
            .expect("read store")
            .friction()
            .dedupe_key(&workspace_id, &id_a)
            .expect("read dedupe key"),
        Some(expected_key.clone()),
        "concurrent keyed insert persists the typed automatic_dedupe_key atomically"
    );
    let stored = FrictionStore::open(store.clone(), &workspace_id, &files_root)
        .expect("open friction store")
        .show(&id_a)
        .expect("show friction")
        .expect("persisted friction");
    assert!(
        stored
            .record
            .body
            .contains(&expected_key.legacy_body_marker_line()),
        "report body stays compatible with older consumers"
    );
}

#[test]
fn retries_and_sibling_consumers_reuse_one_divergence_record() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &retries_and_sibling_consumers_reuse_one_divergence_record,
    )) {
        return;
    }
    let _serialize = serialize_reports();
    let (root, runtime) = runtime();
    let store = runtime.stored().sqlite_store().expect("store");
    let workspace_id = runtime.base().workspace_id().expect("workspace");
    let files_root = crate::runtime::data_root(runtime.base()).join("frictions");
    let frictions =
        FrictionStore::open(store.clone(), &workspace_id, &files_root).expect("open friction");
    let at = Utc.with_ymd_and_hms(2026, 10, 4, 12, 0, 0).unwrap();

    let first = report(&runtime, "host/ws/auto-task/alpha", "commit-a", at);
    let retry = report(&runtime, "host/ws/auto-task/alpha", "commit-a", at);
    let sibling = report(&runtime, "host/ws/auto-task/beta", "commit-a", at);
    let distinct = report(&runtime, "host/ws/auto-task/alpha", "commit-b", at);

    assert_eq!(first, retry, "a retry reuses the divergence record");
    assert_eq!(
        first, sibling,
        "a sibling consumer reuses the divergence record"
    );
    assert_ne!(
        first, distinct,
        "a different divergence gets its own record"
    );

    let ids = list_all(&store, &workspace_id, &files_root);
    assert_eq!(ids.len(), 2, "two divergences persist two frictions");
    assert!(ids.contains(&first));
    assert!(ids.contains(&distinct));

    // 1. Editing the body to drop the marker still reuses the record on both
    //    the preliminary typed lookup and direct keyed write.
    let key_a =
        FrictionDedupeKey::new("automation-stall:repo:agent-main:history_diverged:commit-a")
            .expect("valid key");
    let key_c =
        FrictionDedupeKey::new("automation-stall:repo:agent-main:history_diverged:commit-c")
            .expect("valid key");
    frictions
        .update(
            &first,
            FrictionUpdateParams {
                status: None,
                tags: None,
                title: None,
                body: Some(format!(
                    "Body rewritten without its original marker.\n{}",
                    key_c.legacy_body_marker_line()
                )),
                resolved_by_task: None,
                rehome_to: None,
                updated_at: at + chrono::Duration::minutes(1),
            },
        )
        .expect("update body");

    // Preliminary lookup must hit the typed column directly (miss hook must not fire).
    dedupe_miss_hook::install(|| {
        panic!("preliminary typed lookup must hit without falling through to insert");
    });
    let _clear = ClearHook;
    let reused_preliminary = report(&runtime, "host/ws/auto-task/beta", "commit-a", at);
    assert_eq!(reused_preliminary, first);
    dedupe_miss_hook::clear();

    // Keyed write path must also reuse the record despite the edited body.
    let reused_write = frictions
        .add_or_reuse_with_key(
            &key_a,
            FrictionAddParams {
                actor: None,
                model: "system".to_string(),
                title: Some("Duplicate".to_string()),
                body: "Different body with no marker".to_string(),
                tags: vec![],
                status: FrictionStatus::Open,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: at + chrono::Duration::minutes(2),
            },
        )
        .expect("add_or_reuse_with_key");
    assert_eq!(reused_write.record.id, first);

    // Body-marker fallback must not fire for a row whose typed column is set.
    assert!(
        frictions
            .find_by_dedupe_key(&key_c)
            .expect("lookup key_c")
            .is_none(),
        "body edit mentioning another key must not match a typed row"
    );

    // 2. Equal keys in a different workspace remain isolated.
    let other_files_root = root.path().join("other-ws").join("frictions");
    orbit_store::migrate::friction::prepare_workspace_frictions(
        &store,
        "ws_other",
        &other_files_root,
    )
    .expect("prepare ws_other");
    let other_frictions =
        FrictionStore::open(store.clone(), "ws_other", &other_files_root).expect("open other");
    let other_created = other_frictions
        .add_or_reuse_with_key(
            &key_a,
            FrictionAddParams {
                actor: None,
                model: "system".to_string(),
                title: Some("Other workspace".to_string()),
                body: "Independent workspace record".to_string(),
                tags: vec![],
                status: FrictionStatus::Open,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: at + chrono::Duration::minutes(3),
            },
        )
        .expect("insert in ws_other");
    assert_eq!(
        store
            .read()
            .expect("read store")
            .friction()
            .dedupe_key("ws_other", &other_created.record.id)
            .expect("dedupe key in ws_other"),
        Some(key_a.clone())
    );
    assert_eq!(
        list_all(&store, "ws_other", &other_files_root),
        vec![other_created.record.id]
    );

    // 3. Re-home preserves typed key metadata on both the source and copied target.
    let target_files_root = root.path().join("target-ws").join("frictions");
    orbit_store::migrate::friction::prepare_workspace_frictions(
        &store,
        "ws_target",
        &target_files_root,
    )
    .expect("prepare ws_target");
    let rehomed = frictions
        .rehome(
            &first,
            FrictionRehomeParams {
                target_workspace_id: "ws_target".to_string(),
                target_files_root: target_files_root.clone(),
                target_label: "ws_target".to_string(),
                source_label: workspace_id.clone(),
                rehomed_at: at + chrono::Duration::minutes(4),
            },
        )
        .expect("rehome keyed friction");
    assert_eq!(
        store
            .read()
            .expect("read store")
            .friction()
            .dedupe_key(&workspace_id, &first)
            .expect("source key"),
        Some(key_a.clone()),
        "source retains its typed dedupe key after re-home"
    );
    assert_eq!(
        store
            .read()
            .expect("read store")
            .friction()
            .dedupe_key("ws_target", &rehomed.target.record.id)
            .expect("target key"),
        Some(key_a.clone()),
        "re-homed copy preserves the typed dedupe key"
    );
    let target_frictions =
        FrictionStore::open(store.clone(), "ws_target", &target_files_root).expect("open target");
    target_frictions
        .update(
            &rehomed.target.record.id,
            FrictionUpdateParams {
                status: None,
                tags: None,
                title: None,
                body: Some("Target body edited without any marker".to_string()),
                resolved_by_task: None,
                rehome_to: None,
                updated_at: at + chrono::Duration::minutes(5),
            },
        )
        .expect("edit target body");
    assert_eq!(
        target_frictions
            .find_by_dedupe_key(&key_a)
            .expect("find target by key")
            .map(|row| row.record.id),
        Some(rehomed.target.record.id.clone()),
        "re-homed copy remains reusable by typed key after body edits"
    );
    assert_eq!(
        target_frictions
            .add_or_reuse_with_key(
                &key_a,
                FrictionAddParams {
                    actor: None,
                    model: "system".to_string(),
                    title: Some("Retry in target".to_string()),
                    body: "Should reuse re-homed copy".to_string(),
                    tags: vec![],
                    status: FrictionStatus::Open,
                    during_task: None,
                    applicable_workspace_ids: Vec::new(),
                    created_at: at + chrono::Duration::minutes(6),
                },
            )
            .expect("reuse in target")
            .record
            .id,
        rehomed.target.record.id
    );

    // 4. Invalid empty, whitespace-only, or multiline keys are refused.
    for invalid in ["", "   ", "line1\nline2", "line1\rline2"] {
        assert!(
            FrictionDedupeKey::new(invalid).is_err(),
            "key {invalid:?} must be refused"
        );
        let error = frictions
            .add_or_reuse(
                invalid,
                FrictionAddParams {
                    actor: None,
                    model: "system".to_string(),
                    title: Some("Invalid".to_string()),
                    body: "Should never be persisted".to_string(),
                    tags: vec![],
                    status: FrictionStatus::Open,
                    during_task: None,
                    applicable_workspace_ids: Vec::new(),
                    created_at: at,
                },
            )
            .expect_err("adapter must refuse invalid dedupe key");
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "expected InvalidInput, got {error:?}"
        );
    }
    assert_eq!(
        list_all(&store, &workspace_id, &files_root).len(),
        2,
        "refused keys must not create rows"
    );
}

#[test]
fn non_divergence_stalls_scope_by_consumer_and_reopen_after_resolution() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &non_divergence_stalls_scope_by_consumer_and_reopen_after_resolution,
    )) {
        return;
    }
    let _serialize = serialize_reports();
    let (_root, runtime) = runtime();
    let store = runtime.stored().sqlite_store().expect("store");
    let workspace_id = runtime.base().workspace_id().expect("workspace");
    let files_root = crate::runtime::data_root(runtime.base()).join("frictions");
    let frictions =
        FrictionStore::open(store.clone(), &workspace_id, &files_root).expect("open friction");
    let at = Utc.with_ymd_and_hms(2026, 10, 4, 12, 0, 0).unwrap();

    let report_hold = |consumer: &str, at: chrono::DateTime<Utc>| {
        stall::report(
            runtime.host(),
            &StallReport {
                consumer,
                repository: "repo",
                branch: "agent-main",
                reason: "crew_os_ineligible",
                divergence: None,
                crew_hold: None,
                repaired: false,
                at,
            },
        )
        .expect("report crew hold")
        .expect("friction id")
    };

    let alpha_1 = report_hold("host/ws/auto-task/alpha", at);
    let alpha_1_retry = report_hold("host/ws/auto-task/alpha", at + chrono::Duration::minutes(1));
    let beta_1 = report_hold("host/ws/auto-task/beta", at);

    assert_eq!(
        alpha_1, alpha_1_retry,
        "retries during an open episode reuse the same friction"
    );
    assert_ne!(
        alpha_1, beta_1,
        "distinct consumers on the same repo/branch must not conflate non-divergence holds"
    );

    // Resolving alpha's first episode means a recurring stall opens a fresh friction.
    frictions
        .update(
            &alpha_1,
            FrictionUpdateParams {
                status: Some(FrictionStatus::Resolved),
                tags: None,
                title: None,
                body: None,
                resolved_by_task: None,
                rehome_to: None,
                updated_at: at + chrono::Duration::minutes(2),
            },
        )
        .expect("resolve alpha_1");

    let alpha_2 = report_hold("host/ws/auto-task/alpha", at + chrono::Duration::minutes(3));
    let alpha_2_retry = report_hold("host/ws/auto-task/alpha", at + chrono::Duration::minutes(4));
    assert_ne!(
        alpha_1, alpha_2,
        "recurring non-divergence stall must not reuse a resolved friction"
    );
    assert_eq!(
        alpha_2, alpha_2_retry,
        "retries of the new episode reuse the new open friction"
    );
    assert_eq!(
        frictions
            .show(&alpha_2)
            .expect("show alpha_2")
            .expect("alpha_2 exists")
            .record
            .status,
        FrictionStatus::Open
    );
    assert_eq!(list_all(&store, &workspace_id, &files_root).len(), 3);
}
