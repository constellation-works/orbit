//  Automation checkpoints through public composition, a separate store area
//  from task admission and readiness. Mutable fixtures run in isolated children.

fn automation_isolated(test: &str) -> bool {
    const MARKER: &str = "ORBIT_TEST_AUTOMATION_STORE_CHILD";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return false;
    }
    let home = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    let output =
        process::run_bounded_capped(&mut command, test_env::CHILD_TEST_DEADLINE, 64 * 1024)
            .expect("run isolated automation fixture");
    test_env::assert_child_test_passed(test, output.status, output.stdout, output.stderr);
    true
}

/// Upgrade admission reports each frozen feature schema at the version a store
/// opened by this binary holds, so binaries from before the store ledger
/// absorbed the feature ledgers keep comparing them. The automation repair at
/// v5 stays data-only [ORB-15260]: a binary whose registry stops at v4 keeps
/// running beside this one.
#[test]
fn upgrade_admission_reports_the_feature_versions_a_store_holds() {
    if automation_isolated("upgrade_admission_reports_the_feature_versions_a_store_holds") {
        return;
    }
    let base = Store::open_in_memory().unwrap();
    let held: std::collections::BTreeMap<String, u32> = base
        .connection()
        .lock()
        .unwrap()
        .prepare("SELECT feature, MAX(version) FROM feature_schema_meta GROUP BY feature")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let compiled = orbit_store::migrate::compiled_compatibility();
    assert_eq!(compiled.features, held);
    let floor = &compiled.feature_floors["automation"];
    assert!(
        floor.version < 5,
        "release_misread_pilot_failures must stay data-only, or older binaries refuse: {floor:?}"
    );
}

#[test]
fn fact_caches_are_scoped_and_rebuild_after_a_drop() {
    use orbit_store::contract::{AgentTaskFactsRow, CodebaseTaskFactsRow};

    let store = Store::open_in_memory().unwrap();
    let codebase = CodebaseTaskFactsRow {
        task_id: "one".into(),
        format_version: 1,
        source: "code".into(),
        facts_json: "{}".into(),
    };
    let agent = AgentTaskFactsRow {
        task_id: "one".into(),
        format_version: 2,
        source: "agent".into(),
        facts_json: "[]".into(),
    };
    store
        .write(|tx| {
            tx.codebase_fact()
                .put_many("a", std::slice::from_ref(&codebase))?;
            tx.agent_fact()
                .put_many("a", std::slice::from_ref(&agent))?;
            tx.agent_fact().put_many("b", std::slice::from_ref(&agent))
        })
        .unwrap();
    let snapshot = store.read().unwrap();
    assert_eq!(
        snapshot.codebase_fact().list("a").unwrap(),
        vec![codebase.clone()]
    );
    assert_eq!(
        snapshot.agent_fact().list("a").unwrap(),
        vec![agent.clone()]
    );
    assert!(snapshot.codebase_fact().list("b").unwrap().is_empty());
    drop(snapshot);
    store
        .write(|tx| tx.agent_fact().delete_many("a", &["one".into()]))
        .unwrap();
    assert_eq!(
        store.read().unwrap().agent_fact().list("b").unwrap(),
        vec![agent]
    );
    store
        .connection()
        .lock()
        .unwrap()
        .execute_batch("DROP TABLE codebase_task_facts")
        .unwrap();
    assert!(
        store
            .read()
            .unwrap()
            .codebase_fact()
            .list("a")
            .unwrap()
            .is_empty()
    );
    store
        .write(|tx| {
            tx.codebase_fact()
                .put_many("a", std::slice::from_ref(&codebase))
        })
        .unwrap();
    assert_eq!(
        store.read().unwrap().codebase_fact().list("a").unwrap(),
        vec![codebase]
    );
}

#[test]
fn condition_pages_and_compare_swap_preserve_persisted_bytes() {
    use orbit_types::workflow::automation::ConditionState;

    let store = Store::open_in_memory().unwrap();
    let first = ConditionState::new("prefix/a", "epoch");
    let other = ConditionState::new("prefix/b", "epoch");
    store
        .write(|tx| {
            assert!(tx.condition().insert_state(&first)?);
            assert!(tx.condition().insert_state(&other)?);
            Ok(())
        })
        .unwrap();
    let raw = serde_json::to_string_pretty(&first).unwrap();
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE automation_condition_states SET state_json=?1 WHERE consumer=?2",
            rusqlite::params![raw, first.consumer],
        )
        .unwrap();
    let mut next = first.clone();
    next.generation = 1;
    next.enabled = true;
    store
        .write(|tx| {
            assert!(tx.condition().replace_state(&first, &next)?);
            assert!(!tx.condition().replace_state(&first, &next)?);
            Ok(())
        })
        .unwrap();
    let snapshot = store.read().unwrap();
    assert_eq!(
        snapshot
            .condition()
            .states_page("prefix/", None, 1)
            .unwrap(),
        vec![next]
    );
    assert_eq!(
        snapshot
            .condition()
            .states_page("prefix/", Some("prefix/a"), 100)
            .unwrap(),
        vec![other]
    );
    assert!(
        snapshot
            .condition()
            .states_page("prefix/", None, 0)
            .is_err()
    );
}

#[test]
fn batch_run_reads_cross_chunk_boundaries_and_keep_workspace_scope() {
    let store = Store::open_in_memory().unwrap();
    store
        .connection()
        .lock()
        .unwrap()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i < 500) \
         INSERT INTO job_runs(workspace_id,run_id,job_id,attempt,state,scheduled_at,created_at) \
         SELECT 'a', printf('run-%03d',i), 'job', 1, 'success', \
         '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z' FROM n; \
         INSERT INTO job_runs(workspace_id,run_id,job_id,attempt,state,scheduled_at,created_at) \
         VALUES('b','foreign','job',1,'success','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'); \
         INSERT INTO job_run_states VALUES('a','run-500','{}'),('b','foreign','{}');",
        )
        .unwrap();
    let mut ids: Vec<String> = (0..=500).map(|i| format!("run-{i:03}")).collect();
    ids.push("foreign".into());
    let snapshot = store.read().unwrap();
    let repo = snapshot.job_run();
    assert_eq!(repo.get_many("a", &ids).unwrap().len(), 501);
    let states = repo.get_pipeline_state_jsons("a", &ids).unwrap();
    assert_eq!(states.get("run-500"), Some(&Some("{}".into())));
    assert_eq!(states.get("run-000"), Some(&None));
    assert_eq!(states.get("foreign"), Some(&None));
    assert_eq!(repo.get_many("b", &ids).unwrap().len(), 1);
}
