// Historical run ids can collide across workspaces. Keep their invocation
// listings and reliability counts partitioned even though new allocations
// now reserve identities across the host's shared store.

/// Replay a historical collision through the public import/upsert boundary.
fn colliding_runs() -> (Store, String) {
    let store = Store::open_in_memory().expect("memory store");
    let now = Utc::now();
    let run = orbit_types::workflow::JobRun {
        build: None,
        executed_on: None,
        run_id: "jrun-collision".into(),
        job_id: "job".into(),
        attempt: 1,
        state: JobRunState::Pending,
        scheduled_at: now,
        started_at: None,
        finished_at: None,
        duration_ms: None,
        created_at: now,
        pid: None,
        pid_start_time: None,
        input: None,
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: None,
        steps: Vec::new(),
    };
    store
        .write(|tx| tx.job_run().put("ws_a", &run, None))
        .expect("insert run");
    store
        .write(|tx| tx.job_run().put("ws_b", &run, None))
        .expect("import legacy colliding run");
    (store, run.run_id)
}

fn record_invocation(store: &Store, workspace_id: &str, run_id: &str, activity_id: &str) {
    store
        .write(|tx| {
            tx.invocation().insert(
                workspace_id,
                &InvocationInsertParams {
                    agent_execution_id: None,
                    job_run_id: run_id.to_string(),
                    account: None,
                    activity_id: activity_id.to_string(),
                    agent: "claude".to_string(),
                    provider: None,
                    model: None,
                    task_ids: Vec::new(),
                    trace: InvocationTrace::default(),
                },
            )
        })
        .expect("record invocation");
}

#[test]
fn colliding_run_ids_keep_invocations_in_their_own_workspace() {
    if !provider_ledger_isolated("colliding_run_ids_keep_invocations_in_their_own_workspace") {
        return;
    }
    let (store, run_id) = colliding_runs();
    record_invocation(&store, "ws_b", &run_id, "implement_one");
    let since = Utc::now() - invocation_workspace_scope_Duration::hours(1);
    let until = Utc::now() + invocation_workspace_scope_Duration::hours(1);

    let run_listing = |workspace: &str| {
        store
            .read()
            .unwrap()
            .invocation()
            .list(&InvocationQuery {
                workspace_id: Some(workspace.to_string()),
                job_run_id: Some(run_id.clone()),
                ..InvocationQuery::default()
            })
            .expect("list run invocations")
    };
    assert!(
        run_listing("ws_a").is_empty(),
        "ws_a's run listing read ws_b's invocation"
    );
    assert_eq!(run_listing("ws_b").len(), 1);

    assert!(
        store
            .read()
            .unwrap()
            .reliability()
            .count_invocations_by_activity("ws_a", since, until)
            .expect("count ws_a")
            .is_empty(),
        "ws_a's reliability counts included ws_b's invocation"
    );
    let b_counts = store
        .read()
        .unwrap()
        .reliability()
        .count_invocations_by_activity("ws_b", since, until)
        .expect("count ws_b");
    assert_eq!(b_counts.len(), 1);
    assert_eq!(b_counts[0].invocation_count, 1);

    let coverage = |workspace: &str| {
        store
            .read()
            .unwrap()
            .reliability()
            .count_invocation_job_runs(workspace, since, until, &["implement_one".to_string()])
            .expect("count run coverage")
    };
    assert_eq!(coverage("ws_a").total_job_runs, 0);
    assert_eq!(coverage("ws_b").matching_job_runs, 1);
}

#[test]
fn stored_sol_costs_preserve_history_and_reprice_from_the_august_21_cut() {
    if !provider_ledger_isolated(
        "stored_sol_costs_preserve_history_and_reprice_from_the_august_21_cut",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("sol.db");
    let store = Store::open(&path).unwrap();
    // Observed 2026-08-22T04:00:04.449861486Z: replay the same usage at
    // selected boundaries, without treating an invocation total as context size.
    let observed = TokenUsage {
        input: 13_424_851,
        cache_read: 13_090_560,
        output: 41_263,
        ..Default::default()
    };
    let old_cost = (334_291.0 * 5.0 + 13_090_560.0 * 0.5 + 41_263.0 * 30.0) / 1e6;
    let current_cost = (334_291.0 * 4.0 + 13_090_560.0 * 0.4 + 41_263.0 * 20.0) / 1e6;
    // Reviewer decision 2026-12-08 [ORB-33998]: from the November 22 cutoff the
    // standard $5 input, $0.50 cached read and $30 output rates apply again.
    let standard_cost = (334_291.0 * 5.0 + 13_090_560.0 * 0.5 + 41_263.0 * 30.0) / 1e6;
    let mut cases = Vec::new();
    for (at, expected) in [
        ("2026-07-16T23:59:59.999999999Z", None),
        ("2026-07-17T00:00:00Z", Some(old_cost)),
        ("2026-07-29T23:59:59.999999999Z", Some(old_cost)),
        ("2026-07-30T00:00:00Z", Some(old_cost)),
        // Reviewer decision 2026-11-01: the July 30 row holds until the
        // August 21 cut, then the cut rates apply with no unpriced gap.
        ("2026-08-20T23:59:59.999999999Z", Some(old_cost)),
        ("2026-08-21T00:00:00Z", Some(current_cost)),
        ("2026-08-22T04:00:04.449861486Z", Some(current_cost)),
        ("2026-09-21T23:59:59.999999999Z", Some(current_cost)),
        ("2026-09-22T00:00:00Z", Some(current_cost)),
        ("2026-10-23T03:09:14.111506999Z", Some(current_cost)),
        ("2026-10-23T03:09:14.111507Z", Some(current_cost)),
        ("2026-10-23T03:09:14.111507001Z", Some(current_cost)),
        // [ORB-19680] Before the prompt-size tier's observation boundary,
        // totals keep their shipped pricing.
        ("2026-10-29T04:23:09.999999999Z", Some(current_cost)),
        // From it, totals over 272K input tokens without per-request usage
        // cannot show which requests were long context: unknown, never
        // estimated.
        ("2026-10-29T04:23:10Z", None),
        ("2027-01-01T00:00:00Z", None),
    ] {
        cases.push((at, observed.clone(), None, expected));
    }
    // [ORB-19680] Per-request usage persists with the invocation and reaches
    // both stored-cost readers. A request over 272K input tokens adds its
    // long-context minus short-context cost; with none, the totals price at
    // short-context rates.
    let long_request = TokenUsage {
        input: 400_000,
        cache_read: 350_000,
        output: 5_000,
        ..Default::default()
    };
    // The open 4/20 row still prices the instant before the cutoff; the
    // standard $5/$30 rates and the $10/$1/$45 long-context tier apply from it.
    let standard_long_premium = (50_000.0 * 5.0 + 350_000.0 * 0.5 + 5_000.0 * 15.0) / 1e6;
    cases.push((
        "2026-11-21T23:59:59.999999999Z",
        observed.clone(),
        Some(Vec::new()),
        Some(current_cost),
    ));
    for (requests, expected) in [
        (Vec::new(), standard_cost),
        (vec![long_request], standard_cost + standard_long_premium),
    ] {
        cases.push((
            "2026-11-22T00:00:00Z",
            observed.clone(),
            Some(requests),
            Some(expected),
        ));
    }
    let current = "2026-10-23T03:09:14.111507Z";
    for (usage, expected) in [
        // Ordinary input and every cache bucket are charged exactly once.
        (
            TokenUsage {
                input: 1_000_000,
                ..Default::default()
            },
            Some(4.0),
        ),
        (
            TokenUsage {
                input: 1_000_000,
                cache_read: 1_000_000,
                ..Default::default()
            },
            Some(0.4),
        ),
        (
            TokenUsage {
                input: 1_000_000,
                cache_create: 1_000_000,
                ..Default::default()
            },
            Some(5.0),
        ),
        // Legacy malformed 1h data retains a nonzero fallback, not a 12h rate.
        (
            TokenUsage {
                input: 1_000_000,
                cache_create_1h: 1_000_000,
                ..Default::default()
            },
            Some(5.0),
        ),
        (
            TokenUsage {
                output: 1_000_000,
                ..Default::default()
            },
            Some(20.0),
        ),
        (
            TokenUsage {
                input: 1,
                cache_read: 2,
                ..Default::default()
            },
            None,
        ),
        (
            TokenUsage {
                input: 1,
                cache_create: 1,
                cache_create_1h: 1,
                ..Default::default()
            },
            None,
        ),
    ] {
        cases.push((current, usage, None, expected));
    }
    let conn = Connection::open(&path).unwrap();
    for (index, (at, usage, requests, _)) in cases.iter().enumerate() {
        let activity = format!("sol-{index}");
        store
            .write(|tx| {
                tx.invocation().insert(
                    "ws_sol",
                    &InvocationInsertParams {
                        agent_execution_id: None,
                        job_run_id: "pricing-replay".to_string(),
                        account: None,
                        activity_id: activity.clone(),
                        agent: "codex".to_string(),
                        provider: Some("openai".to_string()),
                        model: Some("gpt-5.6-sol".to_string()),
                        task_ids: Vec::new(),
                        trace: InvocationTrace {
                            usage: usage.clone(),
                            provider_cost_usd: Some(42.125),
                            long_prompt_requests: requests.clone(),
                            ..Default::default()
                        },
                    },
                )
            })
            .unwrap();
        // Timestamp setup is private to this disposable fixture; assertions
        // exercise the public stored-invocation read boundary.
        conn.execute(
            "UPDATE invocations SET ts = ?1 WHERE activity_id = ?2",
            rusqlite::params![at, activity],
        )
        .unwrap();
    }
    let rows = store
        .read()
        .unwrap()
        .invocation()
        .list(&InvocationQuery {
            workspace_id: Some("ws_sol".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rows.len(), cases.len());
    let facts = store
        .read()
        .unwrap()
        .invocation()
        .list_accounting_facts(&InvocationAccountingQuery {
            workspace_id: Some("ws_sol".to_string()),
            since: None,
            until: "2030-01-01T00:00:00Z".parse().unwrap(),
        })
        .unwrap();
    assert_eq!(facts.len(), cases.len());
    for (index, (at, usage, _, expected)) in cases.iter().enumerate() {
        let row = rows
            .iter()
            .find(|row| row.activity_id == format!("sol-{index}"))
            .unwrap();
        match (row.derived_cost_usd, expected) {
            (Some(actual), Some(expected)) => assert!(
                (actual - expected).abs() < 1e-10,
                "Sol stored-cost regression at {at}: {usage:?}: {actual} != {expected}"
            ),
            (actual, expected) => assert_eq!(
                actual, *expected,
                "Sol stored-cost regression at {at}: {usage:?}"
            ),
        }
        let fact = facts.iter().find(|fact| fact.id == row.id).unwrap();
        assert_eq!(
            fact.derived_cost_usd, row.derived_cost_usd,
            "accounting facts and invocation listings must price a stored invocation alike"
        );
        assert_eq!(row.ts, at.parse::<DateTime<Utc>>().unwrap());
        assert_eq!(row.input_tokens, usage.input);
        assert_eq!(row.cache_read_tokens, usage.cache_read);
        assert_eq!(row.cache_create_tokens, usage.cache_create);
        assert_eq!(row.cache_create_1h_tokens, usage.cache_create_1h);
        assert_eq!(row.output_tokens, usage.output);
        assert_eq!(
            row.provider_cost_usd,
            Some(42.125),
            "derived estimates never replace the provider's own cost"
        );
    }
}

#[test]
fn antigravity_cached_neon_costs_reach_both_read_paths() {
    if !provider_ledger_isolated("antigravity_cached_neon_costs_reach_both_read_paths") {
        return;
    }
    let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let path = root.path().join("neon.db");
    let store = Store::open(&path).unwrap();
    for input in [10, 110] {
        store
            .write(|tx| {
                tx.invocation().insert(
                    "ws_neon",
                    &InvocationInsertParams {
                        agent_execution_id: None,
                        job_run_id: "pricing-replay".into(),
                        account: None,
                        activity_id: format!("neon-{input}"),
                        agent: "antigravity".into(),
                        provider: Some("antigravity".into()),
                        model: Some("gemini-4-neon-high".into()),
                        task_ids: Vec::new(),
                        trace: InvocationTrace {
                            usage: TokenUsage {
                                input,
                                cache_read: 100,
                                output: 5,
                                ..Default::default()
                            },
                            ..Default::default()
                        },
                    },
                )
            })
            .unwrap();
    }
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute("UPDATE invocations SET ts = '2026-12-13T00:00:00Z'", [])
        .unwrap();
    let read = store.read().unwrap();
    let rows = read
        .invocation()
        .list(&InvocationQuery {
            workspace_id: Some("ws_neon".into()),
            ..Default::default()
        })
        .unwrap();
    let facts = read
        .invocation()
        .list_accounting_facts(&InvocationAccountingQuery {
            workspace_id: Some("ws_neon".into()),
            since: None,
            until: "2027-01-01T00:00:00Z".parse().unwrap(),
        })
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(facts.len(), 2);
    for row in rows {
        let expected = if row.input_tokens == 10 {
            0.000120
        } else {
            0.000420
        };
        assert!((row.derived_cost_usd.unwrap() - expected).abs() < 1e-12);
        let fact = facts.iter().find(|fact| fact.id == row.id).unwrap();
        assert_eq!(fact.derived_cost_usd, row.derived_cost_usd);
        assert_eq!(fact.input_tokens, row.input_tokens);
        assert_eq!(fact.cache_read_tokens, 100);
        assert_eq!(fact.output_tokens, 5);
    }
}
