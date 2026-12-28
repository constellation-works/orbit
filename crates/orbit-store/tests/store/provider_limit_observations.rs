//  [ORB-14695] The host's provider usage limits: the latest observation per
//  provider, model and window wins, and the table arrives in an existing
//  store by an additive migration.

/// Run `test` in a child process with its own home, so opening a store
/// cannot touch the caller's Orbit state. Returns whether this is the child.
fn provider_limit_observations_isolated(test: &str) -> bool {
    const MARKER: &str = "ORBIT_PROVIDER_LIMIT_STORE_TEST_CHILD";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return true;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .env("HOME", root.path())
        .env("USERPROFILE", root.path())
        .current_dir(root.path());
    let result =
        process::run_bounded_capped(&mut command, std::time::Duration::from_secs(60), 256 * 1024)
            .unwrap();
    test_env::assert_child_test_passed(test, result.status, result.stdout, result.stderr);
    false
}

fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 8, hour, minute, 0).unwrap()
}

fn observation(
    provider: &str,
    observed_at: DateTime<Utc>,
    resets_at: Option<DateTime<Utc>>,
) -> ProviderLimitObservation {
    ProviderLimitObservation {
        provider: provider.to_string(),
        account: None,
        model: None,
        window: None,
        exhausted: true,
        source: ProviderLimitSource::Error,
        resets_at,
        observed_at,
        run_id: Some(format!("run-{}", observed_at.timestamp())),
        crew: Some("gemini-flash".to_string()),
        detail: "Individual quota reached.".to_string(),
        used_percent: None,
        window_minutes: None,
        gating: true,
        partial: false,
    }
}

/// One row per provider, model and window: a newer observation replaces it,
/// an older one does not, and another scope gets its own row.
#[test]
fn the_latest_observation_per_provider_scope_wins() {
    if !provider_limit_observations_isolated("the_latest_observation_per_provider_scope_wins") {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();

    let first = observation("antigravity", at(14, 0), Some(at(15, 37)));
    assert!(store.write(|tx| tx.provider_limit().put(&first)).unwrap());
    let newer = observation("antigravity", at(14, 30), Some(at(16, 7)));
    assert!(
        store.write(|tx| tx.provider_limit().put(&newer)).unwrap(),
        "a newer one replaces it"
    );
    let older = observation("antigravity", at(13, 0), Some(at(13, 30)));
    assert!(
        !store.write(|tx| tx.provider_limit().put(&older)).unwrap(),
        "an older one is not stored"
    );
    assert_eq!(
        store.read().unwrap().provider_limit().list().unwrap(),
        std::slice::from_ref(&newer)
    );

    // Microseconds survive, so two failures in one second still order.
    let close = observation(
        "antigravity",
        at(14, 30) + provider_limit_observations_Duration::microseconds(7),
        None,
    );
    assert!(store.write(|tx| tx.provider_limit().put(&close)).unwrap());
    assert_eq!(
        store.read().unwrap().provider_limit().list().unwrap(),
        std::slice::from_ref(&close)
    );

    let opus = ProviderLimitObservation {
        model: Some("opus".to_string()),
        window: Some("seven_day_opus".to_string()),
        ..observation("claude", at(12, 0), Some(at(23, 0)))
    };
    assert!(store.write(|tx| tx.provider_limit().put(&opus)).unwrap());
    assert_eq!(
        store.read().unwrap().provider_limit().list().unwrap(),
        [close.clone(), opus.clone()],
        "newest first, one row per scope"
    );

    // [ORB-14696] A provider's own reading of a window keeps its percent,
    // length and gating, and replaces the older failure on the same key.
    let reading = ProviderLimitObservation {
        exhausted: false,
        source: ProviderLimitSource::Event,
        used_percent: Some(91.5),
        window_minutes: Some(10080),
        gating: false,
        partial: false,
        detail: "status=allowed".to_string(),
        ..observation("claude", at(12, 30), Some(at(23, 0)))
    };
    let reading = ProviderLimitObservation {
        model: opus.model.clone(),
        window: opus.window.clone(),
        ..reading
    };
    assert!(store.write(|tx| tx.provider_limit().put(&reading)).unwrap());
    assert_eq!(
        store.read().unwrap().provider_limit().list().unwrap(),
        [close, reading]
    );
}

/// A complete, newer Antigravity reading clears a stale account-wide error,
/// including when its unused windows have no reset instant.
#[test]
fn a_complete_antigravity_reading_clears_account_wide_error() {
    if !provider_limit_observations_isolated(
        "a_complete_antigravity_reading_clears_account_wide_error",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();

    let stale_error = observation("antigravity", at(14, 0), Some(at(23, 25)));
    store
        .write(|tx| tx.provider_limit().put(&stale_error))
        .unwrap();

    let unused_window = |model: &str, window: &str, minutes| ProviderLimitObservation {
        model: Some(model.to_string()),
        window: Some(window.to_string()),
        exhausted: false,
        source: ProviderLimitSource::Event,
        resets_at: None,
        used_percent: Some(0.0),
        window_minutes: Some(minutes),
        detail: "Antigravity CLI /usage command.data.groups[].buckets[]".to_string(),
        ..observation("antigravity", at(14, 30), None)
    };
    let reading = [
        unused_window("claude", "3p-weekly", 10080),
        unused_window("gpt", "3p-5h", 300),
    ];
    store
        .write(|tx| tx.provider_limit().put_reading(&reading))
        .unwrap();

    let rows = store.read().unwrap().provider_limit().list().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| {
        row.source == ProviderLimitSource::Event
            && !row.exhausted
            && row.used_percent == Some(0.0)
            && row.resets_at.is_none()
    }));
}

/// [ORB-25967] A complete usage reading retires the same account's older
/// `event` windows it no longer reports, and only those: another account, an
/// `error` observation and a newer reading keep theirs.
#[test]
fn a_usage_reading_retires_the_event_windows_it_no_longer_reports() {
    if !provider_limit_observations_isolated(
        "a_usage_reading_retires_the_event_windows_it_no_longer_reports",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();
    let window =
        |account: Option<&str>, model: &str, label: &str, hour: u32| ProviderLimitObservation {
            account: account.map(ToOwned::to_owned),
            model: Some(model.to_string()),
            window: Some(label.to_string()),
            exhausted: false,
            source: ProviderLimitSource::Event,
            used_percent: Some(50.0),
            window_minutes: Some(300),
            ..observation("antigravity", at(hour, 0), Some(at(23, 0)))
        };
    let keys = |store: &Store| {
        let mut keys = store
            .read()
            .unwrap()
            .provider_limit()
            .list()
            .unwrap()
            .into_iter()
            .map(|limit| {
                format!(
                    "{}/{}/{}",
                    limit.account.unwrap_or_default(),
                    limit.model.unwrap_or_default(),
                    limit.window.unwrap_or_default()
                )
            })
            .collect::<Vec<_>>();
        keys.sort();
        keys
    };

    for older in [
        window(None, "argon", "wtu", 10),
        window(None, "flash", "5h", 10),
        window(Some("crew-a"), "argon", "wtu", 10),
        window(Some("crew-b"), "argon", "wtu", 10),
    ] {
        store.write(|tx| tx.provider_limit().put(&older)).unwrap();
    }
    let failure = ProviderLimitObservation {
        model: Some("neon".to_string()),
        window: Some("failure".to_string()),
        ..observation("antigravity", at(10, 0), Some(at(23, 0)))
    };
    store.write(|tx| tx.provider_limit().put(&failure)).unwrap();

    store
        .write(|tx| tx.provider_limit().put_reading(&[]))
        .unwrap();
    assert_eq!(keys(&store).len(), 5, "an empty reading retires nothing");

    store
        .write(|tx| {
            tx.provider_limit()
                .put_reading(&[window(None, "gemini", "5h", 11)])
        })
        .unwrap();
    store
        .write(|tx| {
            tx.provider_limit()
                .put_reading(&[window(Some("crew-a"), "gemini", "5h", 11)])
        })
        .unwrap();
    assert_eq!(
        keys(&store),
        [
            "/gemini/5h",
            "/neon/failure",
            "crew-a/gemini/5h",
            "crew-b/argon/wtu",
        ],
        "each account's reading retires its own older event windows only"
    );

    // An older reading, delivered late, does not retire a newer one's windows.
    // Nor does it restore a window the newer one retired, for the default
    // login or a named account.
    store
        .write(|tx| {
            tx.provider_limit()
                .put_reading(&[window(None, "flash", "5h", 9)])
        })
        .unwrap();
    store
        .write(|tx| {
            tx.provider_limit()
                .put_reading(&[window(Some("crew-a"), "argon", "wtu", 9)])
        })
        .unwrap();
    assert_eq!(
        keys(&store),
        [
            "/gemini/5h",
            "/neon/failure",
            "crew-a/gemini/5h",
            "crew-b/argon/wtu",
        ],
        "a late older reading leaves exactly the newer windows"
    );
}

/// A failed run leaves a model's Claude window as an `error` row. Account-wide
/// readings, complete or not, say nothing about that window; a reading naming
/// it does. An account-wide failure is still cleared by them.
#[test]
fn only_a_reading_of_a_claude_model_window_clears_its_error() {
    if !provider_limit_observations_isolated(
        "only_a_reading_of_a_claude_model_window_clears_its_error",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let store = Store::open(&root.path().join("orbit.db")).unwrap();

    let opus_error = ProviderLimitObservation {
        model: Some("opus".to_string()),
        window: Some("seven_day_opus".to_string()),
        ..observation("claude", at(14, 0), Some(at(23, 0)))
    };
    let account_error = observation("claude", at(14, 0), Some(at(23, 0)));
    for error in [&opus_error, &account_error] {
        store.write(|tx| tx.provider_limit().put(error)).unwrap();
    }
    let event = |model: Option<&str>, window: &str, minute| ProviderLimitObservation {
        model: model.map(str::to_string),
        window: Some(window.to_string()),
        exhausted: false,
        source: ProviderLimitSource::Event,
        used_percent: Some(20.0),
        ..observation("claude", at(14, minute), Some(at(23, 0)))
    };
    let errors = || {
        store
            .read()
            .unwrap()
            .provider_limit()
            .list()
            .unwrap()
            .into_iter()
            .filter(|limit| limit.source == ProviderLimitSource::Error)
            .collect::<Vec<_>>()
    };

    store
        .write(|tx| tx.provider_limit().put(&event(None, "five_hour", 10)))
        .unwrap();
    assert_eq!(errors(), std::slice::from_ref(&opus_error));
    store
        .write(|tx| {
            tx.provider_limit()
                .put_reading(&[event(None, "five_hour", 20)])
        })
        .unwrap();
    assert_eq!(errors(), std::slice::from_ref(&opus_error));

    let opus_reading = event(Some("opus"), "seven_day_opus", 30);
    store
        .write(|tx| tx.provider_limit().put_reading(&[opus_reading]))
        .unwrap();
    assert!(errors().is_empty());
}

/// A store from before the table gains it, with its v41 reading columns, on
/// open without touching what it held, and records limits afterwards.
#[test]
fn an_existing_store_gains_the_provider_limit_table_additively() {
    if !provider_limit_observations_isolated(
        "an_existing_store_gains_the_provider_limit_table_additively",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    drop(Store::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    // Recreate schema v39, with a row the older binary wrote.
    crate::support::drop_replayed_migration_tables(&conn).unwrap();
    conn.execute_batch(
        "DROP TABLE provider_limit_observations;
        DROP INDEX idx_v2_audit_events_ws_event_type_ts;
        DROP TABLE run_resource_minutes;
        DROP TABLE host_resource_minutes;
        ALTER TABLE job_run_steps DROP COLUMN lock_wait_ms;
        DROP TABLE admission_reservations;
        DROP TABLE admission_forecasts;
        CREATE INDEX idx_v2_audit_events_ws_event_type ON v2_audit_events(workspace_id, event_type);
        DELETE FROM schema_meta WHERE key LIKE 'migration.v%' AND key >= 'migration.v0040';
        INSERT INTO audit_events (execution_id, timestamp, command, role, status,
            exit_code, duration_ms, working_directory, pid)
        VALUES ('preserved', '2026-10-01T00:00:00Z', 'tool', 'codex', 'failure', 1, 1, '.', 1);",
    )
    .unwrap();
    drop(conn);

    for _ in 0..2 {
        let store = Store::open(&path).unwrap();
        let conn = Connection::open(&path).unwrap();
        let migration: String = conn
            .query_row(
                "SELECT value FROM schema_meta WHERE key = 'migration.v0040'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(migration, "provider_limit_observations");
        let row: (String, String) = conn
            .query_row("SELECT execution_id, status FROM audit_events", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(row, ("preserved".into(), "failure".into()));

        let limit = observation("codex", Utc::now(), None);
        assert!(store.write(|tx| tx.provider_limit().put(&limit)).unwrap());
        assert_eq!(
            store.read().unwrap().provider_limit().list().unwrap().len(),
            1
        );
    }
}

/// [ORB-14696] A v40 table gains the reading columns on open. A row an older
/// binary wrote reads back as a gating failure with no percent.
#[test]
fn a_v40_table_gains_the_reading_columns_additively() {
    if !provider_limit_observations_isolated("a_v40_table_gains_the_reading_columns_additively") {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    drop(Store::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    // Recreate schema v40, with a row the older binary wrote.
    crate::support::drop_replayed_migration_tables(&conn).unwrap();
    conn.execute_batch(
        "ALTER TABLE provider_limit_observations DROP COLUMN used_percent;
        ALTER TABLE provider_limit_observations DROP COLUMN window_minutes;
        ALTER TABLE provider_limit_observations DROP COLUMN gating;
        DROP INDEX idx_v2_audit_events_ws_event_type_ts;
        DROP TABLE run_resource_minutes;
        DROP TABLE host_resource_minutes;
        ALTER TABLE job_run_steps DROP COLUMN lock_wait_ms;
        DROP TABLE admission_reservations;
        DROP TABLE admission_forecasts;
        CREATE INDEX idx_v2_audit_events_ws_event_type ON v2_audit_events(workspace_id, event_type);
        DELETE FROM schema_meta WHERE key LIKE 'migration.v%' AND key >= 'migration.v0041';
        INSERT INTO provider_limit_observations (provider, model_scope, window_label,
            exhausted, source, resets_at, observed_at, run_id, crew, detail)
        VALUES ('codex', '', '', 1, 'error', NULL, '2026-10-08T14:00:00.000000Z',
            'run-1', 'sol', 'You''ve hit your usage limit.');",
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&path).unwrap();
    let [row] = store
        .read()
        .unwrap()
        .provider_limit()
        .list()
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(row.source, ProviderLimitSource::Error);
    assert_eq!((row.used_percent, row.window_minutes), (None, None));
    assert!(row.gating, "a failure an older binary recorded still gates");
}

/// [ORB-17288] A crew account's readings are kept apart from its provider's
/// default login's: the same provider, scope and window holds one row per
/// account, and neither replaces the other. A store from before accounts
/// were named gains their table on open, and the row an older binary wrote
/// reads back as the default login's.
#[test]
fn crew_account_readings_are_kept_apart_from_the_default_login() {
    if !provider_limit_observations_isolated(
        "crew_account_readings_are_kept_apart_from_the_default_login",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("orbit.db");
    drop(Store::open(&path).unwrap());
    let conn = Connection::open(&path).unwrap();
    // Recreate schema v55, with a row the older binary wrote.
    crate::support::drop_replayed_migration_tables(&conn).unwrap();
    conn.execute_batch(
        "DROP TABLE provider_account_limit_observations;
        ALTER TABLE invocations DROP COLUMN account;
        DELETE FROM schema_meta WHERE key LIKE 'migration.v%' AND key >= 'migration.v0056';
        INSERT INTO provider_limit_observations (provider, model_scope, window_label,
            exhausted, source, resets_at, observed_at, run_id, crew, detail,
            used_percent, window_minutes, gating)
        VALUES ('claude', '', 'five_hour', 0, 'event', NULL, '2026-10-08T14:00:00.000000Z',
            'run-1', 'opus-credits', 'status=allowed', 97.0, 300, 1);",
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&path).unwrap();
    let [legacy] = store
        .read()
        .unwrap()
        .provider_limit()
        .list()
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(
        (legacy.account, legacy.crew.as_deref()),
        (None, Some("opus-credits")),
        "a row written before accounts were named is the default login's, whatever crew ran"
    );

    let five_hour = |account: Option<&str>, observed_at| ProviderLimitObservation {
        account: account.map(str::to_string),
        window: Some("five_hour".to_string()),
        ..observation("claude", observed_at, Some(at(19, 0)))
    };
    let credits = five_hour(Some("opus-credits"), at(14, 10));
    assert!(store.write(|tx| tx.provider_limit().put(&credits)).unwrap());
    let subscription = five_hour(None, at(14, 20));
    assert!(
        store
            .write(|tx| tx.provider_limit().put(&subscription))
            .unwrap()
    );
    assert_eq!(
        store.read().unwrap().provider_limit().list().unwrap(),
        [subscription.clone(), credits.clone()],
        "one row per account, newest first"
    );

    let older_credits = five_hour(Some("opus-credits"), at(14, 5));
    assert!(
        !store
            .write(|tx| tx.provider_limit().put(&older_credits))
            .unwrap(),
        "an older reading of the account does not replace its newer one"
    );
    assert_eq!(
        store.read().unwrap().provider_limit().list().unwrap(),
        [subscription, credits]
    );
}
