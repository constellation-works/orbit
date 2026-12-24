//! Retention of settled claims' mutation receipts [ORB-15705].

use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_store::contract::FrictionAddParams;
use orbit_types::record::{FrictionDedupeKey, FrictionRecord, FrictionStatus};

use super::*;

const RECEIPT: &str = "distributed-claim-mutation-v1";

const FRICTION: &str = "distributed-claim-friction-v1";

const CLAIM: &str = "distributed-execution-claim-v1";

const STATE: &str = "distributed-claim-lifecycle-v1";

/// One admitted claim, the bind that started its leaf, and the leaf's
/// invocation.
struct Attempt {
    claim: ExecutionClaim,
    unbound: ClaimInvocation,
    bind: ClaimMutation,
    worker: ClaimInvocation,
}

impl Coordinated {
    /// Pull `request_id` and bind the claim to a leaf run of its own.
    fn bound_attempt(&self, request_id: &str) -> Attempt {
        let request = owner_request(request_id);
        let claim = self.pull(&request).claim.expect("claim");
        let run = ClaimRun {
            machine_id: claim.executed_on.machine_id.clone(),
            run_id: format!("leaf-{request_id}"),
        };
        let unbound = ClaimInvocation::trusted_worker(
            claim.task_id.clone(),
            claim.claim_id.clone(),
            claim.executed_on.machine_id.clone(),
            None,
        );
        let bind = ClaimMutation::Bind {
            run: run.clone(),
            ship: request.ship,
        };
        self.mutate(&unbound, "bind", &bind).expect("bind");
        let worker = ClaimInvocation::trusted_worker(
            claim.task_id.clone(),
            claim.claim_id.clone(),
            claim.executed_on.machine_id.clone(),
            Some(run),
        );
        Attempt {
            claim,
            unbound,
            bind,
            worker,
        }
    }
}

fn fail() -> ClaimMutation {
    ClaimMutation::Fail(ClaimEvidence {
        summary: Some("stopped".into()),
        ..Default::default()
    })
}

fn friction() -> ClaimMutation {
    ClaimMutation::Friction(FrictionAddParams {
        actor: None,
        model: "codex".into(),
        title: None,
        body: "the leaf hit a gotcha".into(),
        tags: Vec::new(),
        status: Default::default(),
        during_task: None,
        applicable_workspace_ids: Vec::new(),
        created_at: Utc::now(),
    })
}

#[test]
fn a_recorded_guarded_mutation_replays_before_its_guard() {
    if !allocation_admission_isolated(
        "claim_retention::a_recorded_guarded_mutation_replays_before_its_guard",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    owner.create_task_in("guarded", &["src/a.rs"]);
    let attempt = owner.bound_attempt("guarded");
    let boundary = &owner.backends.task.coordination;
    let mutation = friction();
    let refuse = || {
        Err(orbit_common::OrbitError::InvalidInput(
            "guard refuses".into(),
        ))
    };
    let receipts = || rows_of(root.path(), RECEIPT);

    // A first commit the guard refuses writes nothing.
    let before = receipts();
    let refused = boundary
        .mutate_execution_claim_guarded(Some(&attempt.worker), "guarded", &mutation, refuse)
        .unwrap_err();
    assert!(refused.to_string().contains("guard refuses"), "{refused}");
    assert_eq!(receipts(), before);

    let first = boundary
        .mutate_execution_claim_guarded(Some(&attempt.worker), "guarded", &mutation, || Ok(()))
        .unwrap();
    assert!(first.committed);
    let recorded = receipts();

    // A guard that now refuses does not stop the retry from replaying.
    let retry = boundary
        .mutate_execution_claim_guarded(Some(&attempt.worker), "guarded", &mutation, refuse)
        .unwrap();
    assert!(!retry.committed);
    assert_eq!(retry.result, first.result);
    assert_eq!(receipts(), recorded);

    // A different mutation id is a first commit and meets the guard.
    let fresh = boundary
        .mutate_execution_claim_guarded(Some(&attempt.worker), "guarded-2", &mutation, refuse)
        .unwrap_err();
    assert!(fresh.to_string().contains("guard refuses"), "{fresh}");
}

#[test]
fn friction_projection_follows_commit_and_silences_replays_and_rollbacks() {
    if !allocation_admission_isolated(
        "claim_retention::friction_projection_follows_commit_and_silences_replays_and_rollbacks",
    ) {
        return;
    }
    use orbit_common::observability::logging;

    // SAFETY: this exact test runs alone in its re-executed child, before
    // installing the subscriber and starting its background writer.
    unsafe { std::env::set_var("RUST_LOG", "warn") };
    logging::init_default_subscriber(&orbit_common::EnvSnapshot::capture(), "warn");
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    owner.create_task_in("reporting", &["src/a.rs"]);
    let attempt = owner.bound_attempt("reporting");
    let token = format!("ghp_{}", "b".repeat(36));
    let params = FrictionAddParams {
        actor: None,
        model: "gpt-6.1-sol".into(),
        title: Some(format!("Build exposed GITHUB_TOKEN={token}")),
        body: "Private claim evidence must stay out of live tracing".into(),
        tags: vec!["other".into()],
        status: Default::default(),
        during_task: None,
        applicable_workspace_ids: Vec::new(),
        created_at: Utc::now(),
    };
    let mutation = ClaimMutation::Friction(params.clone());
    let first = owner.mutate(&attempt.worker, "report", &mutation).unwrap();
    let record = first.friction.as_ref().unwrap();
    assert_eq!(
        record.during_task.as_deref(),
        Some(attempt.claim.task_id.as_str())
    );
    assert_eq!(
        owner.mutate(&attempt.worker, "report", &mutation).unwrap(),
        first
    );

    // Fail after allocation and insertion, when writing the replay row. A
    // projection emitted inside the transaction would falsely report success.
    let conn = sql(root.path());
    conn.execute_batch(
        "CREATE TRIGGER refuse_friction_receipt BEFORE INSERT ON task_coordination_rows
         WHEN NEW.kind = 'distributed-claim-friction-v1'
         BEGIN SELECT RAISE(ABORT, 'fixture refuses friction receipt'); END;",
    )
    .unwrap();
    let error = owner
        .mutate(&attempt.worker, "rolled-back", &mutation)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("fixture refuses friction receipt")
    );
    conn.execute_batch("DROP TRIGGER refuse_friction_receipt")
        .unwrap();

    let store = Store::open(&root.path().join("state.sqlite")).unwrap();
    let files_root = root.path().join("frictions");
    orbit_store::migrate::friction::prepare_workspace_frictions(&store, PARTITION_ID, &files_root)
        .unwrap();
    assert_eq!(
        store
            .read()
            .unwrap()
            .friction()
            .list(PARTITION_ID, &Default::default())
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .friction()
            .get(PARTITION_ID, &record.id)
            .unwrap()
            .unwrap()
            .record,
        *record
    );

    let mut automatic = params;
    automatic.body = "dedupe-key: report-once\nPrivate automation evidence".into();
    let created = orbit_store::friction_submission::add_or_reuse(
        &store,
        PARTITION_ID,
        &files_root,
        "report-once",
        automatic.clone(),
    )
    .unwrap();
    assert_eq!(
        store
            .read()
            .unwrap()
            .friction()
            .dedupe_key(PARTITION_ID, &created.record.id)
            .unwrap(),
        Some(FrictionDedupeKey::new("report-once").unwrap()),
    );
    assert_eq!(
        orbit_store::friction_submission::add_or_reuse(
            &store,
            PARTITION_ID,
            &files_root,
            "report-once",
            automatic
        )
        .unwrap()
        .record,
        created.record
    );
    let typed_key = FrictionDedupeKey::new("typed-no-body-marker").unwrap();
    let typed_created = orbit_store::friction_submission::add_or_reuse_with_key(
        &store,
        PARTITION_ID,
        &files_root,
        &typed_key,
        FrictionAddParams {
            actor: None,
            model: record.model.clone(),
            title: Some(format!("Typed key exposed GITHUB_TOKEN={token}")),
            body: "Private typed evidence without any embedded marker".into(),
            tags: vec!["other".into()],
            status: Default::default(),
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: Utc::now(),
        },
    )
    .unwrap();
    // Mutating the body must not disturb typed dedupe reuse or trigger another log event.
    store
        .write(|tx| {
            let mut edited = typed_created.record.clone();
            edited.body = "Edited body with marker still absent".into();
            let month = edited.id[1..8].to_string();
            let seq: u32 = edited.id[9..12].parse().unwrap();
            tx.friction().put(PARTITION_ID, &edited, &month, seq, None)
        })
        .unwrap();
    let typed_reused = orbit_store::friction_submission::add_or_reuse_with_key(
        &store,
        PARTITION_ID,
        &files_root,
        &typed_key,
        FrictionAddParams {
            actor: None,
            model: record.model.clone(),
            title: Some("Replay after edit".into()),
            body: "Different body".into(),
            tags: vec!["other".into()],
            status: Default::default(),
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: Utc::now(),
        },
    )
    .unwrap();
    assert_eq!(typed_reused.record.id, typed_created.record.id);
    assert_eq!(
        typed_reused.record.body,
        "Edited body with marker still absent"
    );
    conn.execute_batch(
        "CREATE TRIGGER refuse_friction_insert BEFORE INSERT ON friction_records
         BEGIN SELECT RAISE(ABORT, 'fixture refuses friction insert'); END;",
    )
    .unwrap();
    let failed = FrictionAddParams {
        actor: None,
        model: record.model.clone(),
        title: None,
        body: "Refused insert".into(),
        tags: vec!["other".into()],
        status: Default::default(),
        during_task: None,
        applicable_workspace_ids: Vec::new(),
        created_at: Utc::now(),
    };
    assert!(
        orbit_store::friction_submission::add(&store, PARTITION_ID, &files_root, failed)
            .unwrap_err()
            .to_string()
            .contains("fixture refuses friction insert")
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .friction()
            .list(PARTITION_ID, &Default::default())
            .unwrap()
            .len(),
        3
    );

    logging::shutdown_jsonl_writer();
    let log = std::fs::read_to_string(
        logging::global_jsonl_log_path(&orbit_common::EnvSnapshot::capture()).unwrap(),
    )
    .unwrap();
    let events = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["target"] == "orbit.friction.reported")
        .collect::<Vec<_>>();
    assert_eq!(
        events.len(),
        3,
        "only newly committed friction records project"
    );
    for (stored, task_id) in [
        (record, attempt.claim.task_id.as_str()),
        (&created.record, ""),
        (&typed_created.record, ""),
    ] {
        let event = events
            .iter()
            .find(|event| event["fields"]["friction_id"] == stored.id)
            .unwrap();
        assert_eq!(event["fields"]["workspace_id"], PARTITION_ID);
        assert_eq!(event["fields"]["task_id"], task_id);
        assert_eq!(event["fields"]["agent"], "codex");
        assert_eq!(event["fields"]["model"], stored.model);
        assert!(
            event["fields"]["summary"]
                .as_str()
                .unwrap()
                .contains("[REDACTED_SECRET]")
        );
        assert!(event["fields"].get("body").is_none());
    }
    let projected = serde_json::to_string(&events).unwrap();
    assert!(!projected.contains(&token));
    assert!(!projected.contains(&record.body));
    assert!(!projected.contains(&created.record.body));
    assert!(!projected.contains(&typed_created.record.body));
}

#[test]
fn pre_migration_friction_dedupe_rows_remain_readable_and_coexist_with_typed_keys() {
    if !allocation_admission_isolated(
        "claim_retention::pre_migration_friction_dedupe_rows_remain_readable_and_coexist_with_typed_keys",
    ) {
        return;
    }
    use chrono::TimeZone;
    use orbit_common::observability::logging;

    // SAFETY: isolated child process before subscriber initialization.
    unsafe { std::env::set_var("RUST_LOG", "warn") };
    logging::init_default_subscriber(&orbit_common::EnvSnapshot::capture(), "warn");

    let root = TempDir::new().unwrap();
    let db_path = root.path().join("state.sqlite");
    let files_a = root.path().join("frictions_a");
    let files_b = root.path().join("frictions_b");
    let files_c = root.path().join("frictions_c");

    // Seed a genuine pre-migration (v99) schema without `automatic_dedupe_key`.
    {
        let initial = Store::open(&db_path).unwrap();
        drop(initial);
    }
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        crate::support::rewind_friction_applicability(&conn).unwrap();
        crate::support::rewind_drain_start_cutoff(&conn).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_friction_records_automatic_dedupe_key;
             ALTER TABLE friction_records DROP COLUMN automatic_dedupe_key;
             DROP TABLE run_memory_pressure;
             DELETE FROM schema_meta WHERE key LIKE 'migration.v%' AND key >= 'migration.v0100';",
        )
        .unwrap();
        let insert_legacy = |ws: &str, id: &str, seq: i64, at: &str, body: &str| {
            conn.execute(
                "INSERT INTO friction_records (
                     workspace_id, friction_id, month, seq, title, model, status, created_at,
                     resolved_at, during_task, resolved_by_task, tags_json, body, legacy_path,
                     rehome_to
                 ) VALUES (?1, ?2, '2026-09', ?3, 'Legacy', 'system', 'open', ?4, NULL, NULL, NULL, '[\"other\"]', ?5, NULL, NULL)",
                rusqlite::params![ws, id, seq, at, body],
            )
            .unwrap();
        };
        // Older row in another workspace must not satisfy ws_a.
        insert_legacy(
            "ws_b",
            "F2026-09-001",
            1,
            "2026-09-01T00:00:00.000000000Z",
            "Other workspace\ndedupe-key: legacy-key\n",
        );
        // Older row with a longer prefix-sharing key must stay distinct from `legacy-key`.
        insert_legacy(
            "ws_a",
            "F2026-09-001",
            1,
            "2026-09-02T00:00:00.000000000Z",
            "Longer key\ndedupe-key: legacy-key-longer\n",
        );
        // Oldest exact match in ws_a.
        insert_legacy(
            "ws_a",
            "F2026-09-002",
            2,
            "2026-09-03T00:00:00.000000000Z",
            "Oldest legacy match\ndedupe-key: legacy-key\n",
        );
        // Newer duplicate match in ws_a.
        insert_legacy(
            "ws_a",
            "F2026-09-003",
            3,
            "2026-09-04T00:00:00.000000000Z",
            "Newer legacy match\ndedupe-key: legacy-key\n",
        );
    }

    // Re-open to run migration v100 over the pre-migration fixture.
    let store = Store::open(&db_path).unwrap();
    assert_eq!(
        store.schema_version().unwrap(),
        orbit_store::maintenance::migration::SUPPORTED_SCHEMA_VERSION
    );
    orbit_store::migrate::friction::prepare_workspace_frictions(&store, "ws_a", &files_a).unwrap();
    orbit_store::migrate::friction::prepare_workspace_frictions(&store, "ws_b", &files_b).unwrap();
    orbit_store::migrate::friction::prepare_workspace_frictions(&store, "ws_c", &files_c).unwrap();

    // All pre-migration rows remain readable with NULL automatic_dedupe_key.
    let ws_a_rows = store
        .read()
        .unwrap()
        .friction()
        .list("ws_a", &Default::default())
        .unwrap();
    assert_eq!(ws_a_rows.len(), 3);
    for row in &ws_a_rows {
        assert_eq!(
            store
                .read()
                .unwrap()
                .friction()
                .dedupe_key("ws_a", &row.record.id)
                .unwrap(),
            None
        );
    }

    let exact_key = FrictionDedupeKey::new("legacy-key").unwrap();
    let longer_key = FrictionDedupeKey::new("legacy-key-longer").unwrap();

    // Exact lookup selects the oldest exact match; longer prefix-sharing key is distinct.
    assert_eq!(
        store
            .read()
            .unwrap()
            .friction()
            .first_with_dedupe_key("ws_a", &exact_key)
            .unwrap()
            .unwrap()
            .record
            .id,
        "F2026-09-002"
    );
    assert_eq!(
        store
            .read()
            .unwrap()
            .friction()
            .first_with_dedupe_key("ws_a", &longer_key)
            .unwrap()
            .unwrap()
            .record
            .id,
        "F2026-09-001"
    );

    // Retry via typed and string-entry APIs reuses the oldest legacy match without logging.
    let retry_params = FrictionAddParams {
        actor: None,
        model: "system".into(),
        title: Some("Retry".into()),
        body: "Retry body without marker".into(),
        tags: vec!["other".into()],
        status: FrictionStatus::Open,
        during_task: None,
        applicable_workspace_ids: Vec::new(),
        created_at: Utc.with_ymd_and_hms(2026, 9, 10, 0, 0, 0).unwrap(),
    };
    assert_eq!(
        orbit_store::friction_submission::add_or_reuse_with_key(
            &store,
            "ws_a",
            &files_a,
            &exact_key,
            retry_params.clone(),
        )
        .unwrap()
        .record
        .id,
        "F2026-09-002"
    );
    assert_eq!(
        orbit_store::friction_submission::add_or_reuse(
            &store,
            "ws_a",
            &files_a,
            "legacy-key",
            retry_params.clone(),
        )
        .unwrap()
        .record
        .id,
        "F2026-09-002"
    );

    // Coexistence: newer typed row beside older legacy row still selects the older legacy row.
    let newer_typed = FrictionRecord {
        actor: None,
        id: "F2026-09-004".into(),
        title: Some("Newer typed".into()),
        model: "system".into(),
        created_at: Utc.with_ymd_and_hms(2026, 9, 5, 0, 0, 0).unwrap(),
        status: FrictionStatus::Open,
        tags: vec!["other".into()],
        resolved_at: None,
        during_task: None,
        resolved_by_task: None,
        rehome_to: None,
        body: "No body marker".into(),
    };
    store
        .write(|tx| {
            tx.friction().put_with_dedupe_key(
                "ws_a",
                &newer_typed,
                "2026-09",
                4,
                None,
                Some(&exact_key),
            )
        })
        .unwrap();
    assert_eq!(
        store
            .read()
            .unwrap()
            .friction()
            .first_with_dedupe_key("ws_a", &exact_key)
            .unwrap()
            .unwrap()
            .record
            .id,
        "F2026-09-002",
        "oldest legacy row still wins when a newer typed row shares the key"
    );

    // Coexistence: older typed row beside newer legacy row selects the older typed row.
    let coexist_key = FrictionDedupeKey::new("coexist-key").unwrap();
    let older_typed = FrictionRecord {
        actor: None,
        id: "F2026-09-005".into(),
        title: Some("Older typed".into()),
        model: "system".into(),
        created_at: Utc.with_ymd_and_hms(2026, 9, 1, 12, 0, 0).unwrap(),
        status: FrictionStatus::Open,
        tags: vec!["other".into()],
        resolved_at: None,
        during_task: None,
        resolved_by_task: None,
        rehome_to: None,
        body: "Typed row without body marker\ndedupe-key: decoy-only-in-body\n".into(),
    };
    let newer_legacy = FrictionRecord {
        actor: None,
        id: "F2026-09-006".into(),
        title: Some("Newer legacy".into()),
        model: "system".into(),
        created_at: Utc.with_ymd_and_hms(2026, 9, 6, 0, 0, 0).unwrap(),
        status: FrictionStatus::Open,
        tags: vec!["other".into()],
        resolved_at: None,
        during_task: None,
        resolved_by_task: None,
        rehome_to: None,
        body: "Legacy row\ndedupe-key: coexist-key\n".into(),
    };
    store
        .write(|tx| {
            tx.friction().put_with_dedupe_key(
                "ws_a",
                &older_typed,
                "2026-09",
                5,
                None,
                Some(&coexist_key),
            )?;
            tx.friction().put("ws_a", &newer_legacy, "2026-09", 6, None)
        })
        .unwrap();
    assert_eq!(
        store
            .read()
            .unwrap()
            .friction()
            .first_with_dedupe_key("ws_a", &coexist_key)
            .unwrap()
            .unwrap()
            .record
            .id,
        "F2026-09-005",
        "older typed row wins over newer legacy row"
    );
    assert!(
        store
            .read()
            .unwrap()
            .friction()
            .first_with_dedupe_key(
                "ws_a",
                &FrictionDedupeKey::new("decoy-only-in-body").unwrap(),
            )
            .unwrap()
            .is_none(),
        "body marker is ignored when automatic_dedupe_key is non-null"
    );

    // Equal key in a fresh workspace creates one new row and emits exactly one log event.
    let created_ws_c = orbit_store::friction_submission::add_or_reuse_with_key(
        &store,
        "ws_c",
        &files_c,
        &exact_key,
        retry_params.clone(),
    )
    .unwrap();
    assert_eq!(
        orbit_store::friction_submission::add_or_reuse_with_key(
            &store,
            "ws_c",
            &files_c,
            &exact_key,
            retry_params.clone(),
        )
        .unwrap()
        .record
        .id,
        created_ws_c.record.id
    );

    // Invalid empty or multiline keys are refused without creating rows or log events.
    for invalid in ["", "   ", "a\nb", "a\rb"] {
        let error = orbit_store::friction_submission::add_or_reuse(
            &store,
            "ws_c",
            &files_c,
            invalid,
            retry_params.clone(),
        )
        .unwrap_err();
        assert!(matches!(error, OrbitError::InvalidInput(_)), "{error:?}");
    }

    logging::shutdown_jsonl_writer();
    let log = std::fs::read_to_string(
        logging::global_jsonl_log_path(&orbit_common::EnvSnapshot::capture()).unwrap(),
    )
    .unwrap();
    let events = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["target"] == "orbit.friction.reported")
        .collect::<Vec<_>>();
    assert_eq!(
        events.len(),
        1,
        "only the newly committed creation in ws_c emits a reported event"
    );
    assert_eq!(events[0]["fields"]["workspace_id"], "ws_c");
    assert_eq!(events[0]["fields"]["friction_id"], created_ws_c.record.id);
}

fn sql(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join("state.sqlite")).unwrap()
}

/// Receipt rows per claim id.
fn receipts_by_claim(root: &Path) -> BTreeMap<String, usize> {
    let conn = sql(root);
    let mut stmt = conn
        .prepare(
            "SELECT json_extract(json_extract(payload_json, '$.input'), '$[1]'), COUNT(*)
             FROM task_coordination_rows WHERE kind = ?1 GROUP BY 1",
        )
        .unwrap();
    stmt.query_map([RECEIPT], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn rows_of(root: &Path, kind: &str) -> usize {
    sql(root)
        .query_row(
            "SELECT COUNT(*) FROM task_coordination_rows WHERE kind = ?1",
            [kind],
            |row| row.get(0),
        )
        .unwrap()
}

/// Settled claims, a live claim and one recently settled: a settlement
/// deletes only the receipts (and friction replay rows) of claims settled
/// longer than the retention window ago. Claim and lifecycle rows all stay,
/// and a replay of a pruned mutation is refused `stale_claim` instead of
/// running again, while kept receipts still replay their recorded outcome.
#[test]
fn a_settlement_prunes_only_receipts_of_claims_settled_past_retention() {
    if !allocation_admission_isolated(
        "claim_retention::a_settlement_prunes_only_receipts_of_claims_settled_past_retention",
    ) {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    for (title, file) in [
        ("old", "src/a.rs"),
        ("live", "src/b.rs"),
        ("recent", "src/c.rs"),
    ] {
        owner.create_task_in(title, &[file]);
    }

    let old = owner.bound_attempt("old");
    owner
        .mutate(&old.worker, "friction", &friction())
        .expect("friction");
    owner
        .mutate(&old.worker, "fail", &fail())
        .expect("fail old");
    let live = owner.bound_attempt("live");
    assert_eq!(rows_of(root.path(), FRICTION), 1);

    // Age every receipt and the old claim's last mutation past the window.
    let aged = (Utc::now() - chrono::Duration::days(30)).to_rfc3339();
    let conn = sql(root.path());
    conn.execute(
        "UPDATE task_coordination_rows SET created_at = ?1 WHERE kind IN (?2, ?3)",
        rusqlite::params![aged, RECEIPT, FRICTION],
    )
    .unwrap();
    conn.execute(
        "UPDATE task_coordination_rows SET payload_json = json_set(payload_json, '$.updated_at', ?1)
         WHERE kind = ?2 AND row_id = ?3",
        rusqlite::params![aged, STATE, old.claim.claim_id],
    )
    .unwrap();
    let before = receipts_by_claim(root.path());
    assert_eq!(
        before.get(&old.claim.claim_id),
        Some(&3),
        "bind, friction, fail"
    );
    assert_eq!(before.get(&live.claim.claim_id), Some(&1), "bind");

    // A later settlement is the automatic path.
    let recent = owner.bound_attempt("recent");
    owner
        .mutate(&recent.worker, "fail", &fail())
        .expect("fail recent");

    let after = receipts_by_claim(root.path());
    assert_eq!(
        after.get(&old.claim.claim_id),
        None,
        "a claim settled past retention loses its receipts"
    );
    assert_eq!(
        after.get(&live.claim.claim_id),
        Some(&1),
        "an unsettled claim keeps its receipts however old"
    );
    assert_eq!(
        after.get(&recent.claim.claim_id),
        Some(&2),
        "a claim settled inside the window keeps its receipts"
    );
    assert_eq!(
        rows_of(root.path(), FRICTION),
        0,
        "a pruned receipt's friction replay row goes with it"
    );
    assert_eq!(
        rows_of(root.path(), CLAIM),
        3,
        "claim rows are never pruned"
    );
    assert_eq!(
        rows_of(root.path(), STATE),
        3,
        "lifecycle rows are never pruned"
    );

    let replay = owner
        .mutate(&old.worker, "fail", &fail())
        .expect_err("a pruned mutation does not run again");
    assert_eq!(
        replay.claim_refusal(),
        Some(ClaimRefusalKind::StaleClaim),
        "a pruned mutation replays as stale_claim: {replay}"
    );
    assert_eq!(owner.task_status(&old.claim.task_id), TaskStatus::Blocked);
    let kept = owner
        .mutate(&recent.worker, "fail", &fail())
        .expect("a kept receipt replays");
    assert_eq!(kept.phase, ExecutionClaimPhase::Failed);
    let bound = owner
        .mutate(&live.unbound, "bind", &live.bind)
        .expect("a live claim's old receipt replays");
    assert_eq!(bound.phase, ExecutionClaimPhase::Running);
}
