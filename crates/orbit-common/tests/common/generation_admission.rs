//  Generation admission forgets participants that have exited, admits ordinary
//  startups in parallel, and lets exclusive waiters progress under startup load.
//
//  `.generation-compat.json` is the envelope of identities admitted since the
//  authority last had no holder of `.generation.lock`. A guard drop does not
//  rewrite that file; the next join must, or a departed writer keeps refusing
//  newcomers and forcing live, compatible processes to yield.
//
//  Joins that write nothing shared hold admission shared, so concurrent
//  startups are admitted side by side; a breaking upgrade or an update still
//  excludes them. A join that cannot get admission within its bound says
//  whether an upgrade held it or other startups did.
//
//  An updater waits for short-lived participants and refuses long-lived ones,
//  except those a candidate-aware admission knows will hand over after the
//  rename.
//
//  A feature schema widens like the store schema: a newer binary whose newer
//  feature migrations are all additive or data-only joins live older ones.
//  The task registry ledger does too, and a participant that predates it
//  counts as knowing none of its migrations.

fn digest(n: u64) -> String {
    format!("{n:064x}")
}

fn identity(version: u32, writer_floor: u32) -> CompatibilityIdentity {
    CompatibilityIdentity {
        store_schema: LedgerCompatibility {
            version,
            writer_floor,
            reader_floor: 0,
        },
        task_registry: LedgerCompatibility {
            version: 1,
            writer_floor: 0,
            reader_floor: 0,
        },
        workspace_layout: LedgerCompatibility {
            version: 1,
            writer_floor: 0,
            reader_floor: 0,
        },
        features: BTreeMap::new(),
        feature_floors: BTreeMap::new(),
    }
}

fn join(
    root: &Path,
    digest: &str,
    identity: &CompatibilityIdentity,
    role: ParticipantRole,
    access: Access,
) -> Result<GenerationGuard, orbit_common::OrbitError> {
    let participant = Participant {
        digest,
        identity,
        role,
        access,
        handover: None,
        in_activity: false,
    };
    // A zero bound fails immediately if join decides to quiesce. Success
    // therefore means no live participant was asked to yield.
    GenerationGuard::join(root, &participant, Duration::ZERO, || Ok(0))
}

fn compat(root: &Path) -> Value {
    let raw = std::fs::read_to_string(root.join(".generation-compat.json")).expect("compat record");
    serde_json::from_str(&raw).expect("compat json")
}

/// Every identity here holds the task registry and workspace layout ledgers
/// at version 1, so both share `writer_min_v1`.
fn assert_envelope(root: &Path, store: Value, writer_min_v1: Option<u32>) {
    let record = compat(root);
    let lock = std::fs::read_to_string(root.join(".generation.lock")).expect("generation lock");
    let recorded = lock
        .strip_prefix("1:")
        .and_then(|body| body.strip_suffix('\n'))
        .expect("v1 generation record");
    assert_eq!(record["contract"], "compatibility-generation-v2");
    assert_eq!(record["record_digest"], recorded);
    assert_eq!(
        record["envelope"],
        json!({
            "store_schema": store,
            "task_registry": {
                "min_version": 1,
                "max_version": 1,
                "max_reader_floor": 0,
                "max_writer_floor": 0,
                "writer_min_version": writer_min_v1,
            },
            "workspace_layout": {
                "min_version": 1,
                "max_version": 1,
                "max_reader_floor": 0,
                "max_writer_floor": 0,
                "writer_min_version": writer_min_v1,
            },
            "features": {}
        })
    );
}

fn store(
    min_version: u32,
    max_version: u32,
    max_writer_floor: u32,
    writer_min_version: Option<u32>,
) -> Value {
    json!({
        "min_version": min_version,
        "max_version": max_version,
        "max_reader_floor": 0,
        "max_writer_floor": max_writer_floor,
        "writer_min_version": writer_min_version,
    })
}

#[test]
fn exited_writer_does_not_refuse_a_later_reader() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let old = identity(10, 0);
    let old_guard = join(
        root,
        &digest(10),
        &old,
        ParticipantRole::Command,
        Access::Write,
    )
    .expect("v10 writer joins");
    assert_envelope(root, store(10, 10, 0, Some(10)), Some(1));
    drop(old_guard);

    let reader = identity(12, 12);
    let reader_guard = join(
        root,
        &digest(12),
        &reader,
        ParticipantRole::Command,
        Access::ReadOnly,
    )
    .expect("read-only v12 joins after the v10 writer has exited");
    assert_envelope(root, store(12, 12, 12, None), None);
    drop(reader_guard);
}

#[test]
fn exited_writer_does_not_force_a_compatible_live_participant_to_yield() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let old = identity(10, 0);
    drop(
        join(
            root,
            &digest(10),
            &old,
            ParticipantRole::Command,
            Access::Write,
        )
        .expect("v10 writer joins"),
    );

    let mid = identity(11, 0);
    let live = join(
        root,
        &digest(11),
        &mid,
        ParticipantRole::McpServe,
        Access::Write,
    )
    .expect("additive v11 writer joins an empty authority");
    assert_envelope(root, store(11, 11, 0, Some(11)), Some(1));
    assert!(
        pending_switch(root).is_none(),
        "reseeding an empty authority records no switch"
    );

    let newer = identity(12, 11);
    let admitted = join(
        root,
        &digest(12),
        &newer,
        ParticipantRole::Command,
        Access::Write,
    )
    .expect("v12 writer joins beside the live v11 process");
    assert!(
        pending_switch(root).is_none(),
        "a departed v10 writer must not ask the live v11 process to yield"
    );
    assert_envelope(root, store(11, 12, 11, Some(11)), Some(1));
    drop(admitted);
    drop(live);
}

#[test]
fn live_writer_is_not_treated_as_an_empty_authority() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let old = identity(10, 0);
    let live = join(
        root,
        &digest(10),
        &old,
        ParticipantRole::McpServe,
        Access::Write,
    )
    .expect("v10 writer holds the authority");

    let breaking = identity(12, 12);
    let refused = match join(
        root,
        &digest(12),
        &breaking,
        ParticipantRole::Command,
        Access::Write,
    ) {
        Ok(_guard) => panic!("a live v10 writer still refuses a breaking v12 writer"),
        Err(error) => error.to_string(),
    };
    assert!(refused.contains("live writer at version 10"), "{refused}");
    assert!(refused.contains("did not yield"), "{refused}");
    assert!(pending_switch(root).is_none(), "{refused}");
    assert_envelope(root, store(10, 10, 0, Some(10)), Some(1));
    drop(live);
}

/// A store-schema-10 identity carrying the automation feature schema at
/// `version`, whose newest breaking migration is `floor` — or, with `None`,
/// as a binary that predates feature floors recorded it.
fn automation(version: u32, floor: Option<(u32, &str)>) -> CompatibilityIdentity {
    let mut identity = identity(10, 0);
    identity.features.insert("automation".into(), version);
    if let Some((floor, name)) = floor {
        identity.feature_floors.insert(
            "automation".into(),
            FeatureFloor {
                version: floor,
                name: Some(name.into()),
            },
        );
    }
    identity
}

/// The incident [ORB-15260]: a drain started by the old binary at automation
/// 4 kept every command of a binary that only added a data-only automation 5
/// waiting for it to yield. A data-only v5 joins beside it, and the envelope
/// keeps binaries that compare feature versions exactly out; a breaking v5
/// still refuses, naming the feature and the migration.
#[test]
fn a_data_only_feature_migration_joins_beside_an_older_live_participant() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let drain = join(
        root,
        &digest(4),
        &automation(4, None),
        ParticipantRole::Drain,
        Access::Write,
    )
    .expect("the pre-change drain holds the authority");
    // Record the envelope as the pre-change binary wrote it: feature versions
    // alone, with no feature ledgers.
    let mut record = compat(root);
    record["envelope"]
        .as_object_mut()
        .expect("envelope")
        .remove("feature_ledgers");
    std::fs::write(
        root.join(".generation-compat.json"),
        serde_json::to_string(&record).expect("record"),
    )
    .expect("rewrite the envelope as the pre-change binary");

    let breaking = automation(5, Some((5, "release_misread_pilot_failures")));
    let refused = refusal(join(
        root,
        &digest(51),
        &breaking,
        ParticipantRole::Command,
        Access::Write,
    ));
    assert!(refused.contains("feature schema automation"), "{refused}");
    assert!(
        refused.contains("v5 (release_misread_pilot_failures)"),
        "{refused}"
    );
    assert!(refused.contains("did not yield"), "{refused}");
    assert!(pending_switch(root).is_none(), "{refused}");

    let data_only = automation(5, Some((4, "release_stale_source_failures")));
    let command = join(
        root,
        &digest(5),
        &data_only,
        ParticipantRole::Command,
        Access::Write,
    )
    .expect("a data-only automation 5 joins beside the live automation 4 drain");
    assert!(
        pending_switch(root).is_none(),
        "the live drain is not asked to yield"
    );
    let envelope = &compat(root)["envelope"];
    assert_eq!(envelope["features"], json!({"automation": 5}));
    assert_eq!(envelope["feature_ledgers"]["automation"]["min_version"], 4);

    // An older binary that declares its floors widens the envelope too.
    let older = join(
        root,
        &digest(41),
        &automation(4, Some((4, "release_stale_source_failures"))),
        ParticipantRole::Command,
        Access::Write,
    )
    .expect("an automation 4 binary that declares its floor joins beside automation 5");
    drop((older, command, drain));
}

/// A binary from before the task registry ledger records the registry neither
/// in its identity nor in the envelope. Admission reads both as knowing no
/// registry migration: a newcomer whose registry migrations are all additive
/// joins beside it, and one carrying a registry migration older writers cannot
/// keep is refused, as the registry's `user_version` fence refuses it at open.
#[test]
fn a_registry_ledger_a_live_participant_lacks_fails_closed() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let mut recorded = serde_json::to_value(identity(10, 0)).expect("identity");
    recorded
        .as_object_mut()
        .expect("identity")
        .remove("task_registry");
    let pre_ledger: CompatibilityIdentity =
        serde_json::from_value(recorded).expect("a pre-ledger identity still parses");
    let drain = join(
        root,
        &digest(10),
        &pre_ledger,
        ParticipantRole::Drain,
        Access::Write,
    )
    .expect("the pre-ledger drain holds the authority");
    let mut record = compat(root);
    record["envelope"]
        .as_object_mut()
        .expect("envelope")
        .remove("task_registry");
    std::fs::write(
        root.join(".generation-compat.json"),
        serde_json::to_string(&record).expect("record"),
    )
    .expect("rewrite the envelope as the pre-ledger binary");

    let mut fenced = identity(10, 0);
    fenced.task_registry = LedgerCompatibility {
        version: 2,
        writer_floor: 2,
        reader_floor: 0,
    };
    let refused = refusal(join(
        root,
        &digest(12),
        &fenced,
        ParticipantRole::Command,
        Access::Write,
    ));
    assert!(refused.contains("task registry"), "{refused}");
    assert!(refused.contains("live writer at version 0"), "{refused}");

    let additive = join(
        root,
        &digest(11),
        &identity(10, 0),
        ParticipantRole::Command,
        Access::Write,
    )
    .expect("an all-additive registry ledger joins beside the pre-ledger drain");
    drop((additive, drain));
}

fn join_within(
    root: &Path,
    digest: &str,
    identity: &CompatibilityIdentity,
    access: Access,
    bound: Duration,
    store_schema: impl FnOnce() -> Result<u32, orbit_common::OrbitError>,
) -> Result<GenerationGuard, orbit_common::OrbitError> {
    let participant = Participant {
        digest,
        identity,
        role: ParticipantRole::Command,
        access,
        handover: None,
        in_activity: false,
    };
    GenerationGuard::join(root, &participant, bound, store_schema)
}

/// Start `count` joins at once and return each outcome with the elapsed time.
fn concurrent_joins<F>(count: usize, join: F) -> (Vec<Result<GenerationGuard, String>>, Duration)
where
    F: Fn(usize) -> Result<GenerationGuard, orbit_common::OrbitError> + Send + Sync + 'static,
{
    let join = Arc::new(join);
    let start = Arc::new(Barrier::new(count + 1));
    let handles = (0..count)
        .map(|index| {
            let (join, start) = (Arc::clone(&join), Arc::clone(&start));
            std::thread::spawn(move || {
                start.wait();
                join(index).map_err(|error| error.to_string())
            })
        })
        .collect::<Vec<_>>();
    start.wait();
    let began = Instant::now();
    let outcomes = handles
        .into_iter()
        .map(|handle| handle.join().expect("join thread"))
        .collect();
    (outcomes, began.elapsed())
}

#[test]
fn concurrent_readers_of_a_v1_record_read_the_store_schema_in_parallel() {
    const JOINERS: usize = 32;
    const SCHEMA_READ: Duration = Duration::from_millis(250);
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    // A v1 process owns the record, so each reader consults the store schema.
    std::fs::write(root.join(".generation.lock"), format!("1:{}\n", digest(1)))
        .expect("v1 generation record");
    let reader = identity(5, 0);

    let (outcomes, elapsed) = concurrent_joins(JOINERS, {
        let root = root.clone();
        move |_| {
            // A zero bound refuses at once if any join waited for admission.
            join_within(
                &root,
                &digest(2),
                &reader,
                Access::ReadOnly,
                Duration::ZERO,
                || {
                    std::thread::sleep(SCHEMA_READ);
                    Ok(5)
                },
            )
        }
    });

    for outcome in &outcomes {
        let guard = outcome
            .as_ref()
            .expect("every concurrent reader is admitted");
        assert!(guard.joined_foreign_generation());
    }
    let serial = SCHEMA_READ * JOINERS as u32;
    assert!(
        elapsed < serial / 4,
        "{JOINERS} joins took {elapsed:?}; serialised schema reads would take {serial:?}"
    );
}

#[test]
fn concurrent_compatible_joins_beside_a_live_writer_never_wait() {
    const JOINERS: usize = 32;
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    let live_identity = identity(10, 0);
    let live = join(
        &root,
        &digest(10),
        &live_identity,
        ParticipantRole::McpServe,
        Access::Write,
    )
    .expect("v10 writer holds the authority");

    let (outcomes, _) = concurrent_joins(JOINERS, {
        let root = root.clone();
        move |index| {
            let access = if index % 2 == 0 {
                Access::Write
            } else {
                Access::ReadOnly
            };
            join_within(
                &root,
                &digest(10),
                &identity(10, 0),
                access,
                Duration::ZERO,
                || Ok(10),
            )
        }
    });

    for outcome in &outcomes {
        assert!(
            outcome.is_ok(),
            "{outcome:?}",
            outcome = outcome.as_ref().err()
        );
    }
    assert_envelope(&root, store(10, 10, 0, Some(10)), Some(1));
    drop(outcomes);
    drop(live);
}

#[test]
fn envelope_widening_progresses_beside_a_continuous_shared_join_stream() {
    const JOINERS: usize = 32;
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    let live = join(
        &root,
        &digest(10),
        &identity(10, 0),
        ParticipantRole::McpServe,
        Access::Write,
    )
    .expect("v10 writer holds the authority");
    // Model an in-flight shared admission that takes time to finish, while
    // real startups keep replenishing the shared holders around it.
    let in_flight = OpenOptions::new()
        .read(true)
        .open(root.join(".generation-admission.lock"))
        .expect("admission lock");
    in_flight.lock_shared().expect("in-flight shared admission");
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, started) = sync_channel(JOINERS);
    let streams = (0..JOINERS)
        .map(|_| {
            let (root, stop, ready) = (root.clone(), Arc::clone(&stop), ready.clone());
            std::thread::spawn(move || {
                let mut count = 0;
                loop {
                    drop(
                        join_within(
                            &root,
                            &digest(10),
                            &identity(10, 0),
                            Access::ReadOnly,
                            Duration::from_secs(10),
                            || Ok(10),
                        )
                        .expect("ordinary startups in the stream are admitted"),
                    );
                    count += 1;
                    if count == 1 {
                        ready.send(()).expect("stream started");
                    }
                    if stop.load(Ordering::Acquire) {
                        return count;
                    }
                }
            })
        })
        .collect::<Vec<_>>();
    drop(ready);
    for _ in 0..JOINERS {
        started
            .recv_timeout(Duration::from_secs(10))
            .expect("every shared stream has started");
    }
    let widening = std::thread::spawn({
        let root = root.clone();
        move || {
            join_within(
                &root,
                &digest(11),
                &identity(11, 0),
                Access::Write,
                Duration::from_secs(3),
                || Ok(10),
            )
            .map_err(|error| error.to_string())
        }
    });
    // An exclusive widening publishes a locked .waiting record before it
    // polls, which is what makes the shared stream yield to it.
    let waiting = Instant::now();
    let waiters = root.join(".generation-admission-waiters");
    loop {
        let published = std::fs::read_dir(&waiters)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|entry| {
                entry
                    .path()
                    .extension()
                    .and_then(|extension| extension.to_str())
                    == Some("waiting")
            });
        if published {
            break;
        }
        assert!(
            waiting.elapsed() < Duration::from_secs(10),
            "the widening join publishes an exclusive waiter"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(in_flight);
    let outcome = widening.join().expect("widening thread");
    stop.store(true, Ordering::Release);
    for stream in streams {
        assert!(stream.join().expect("shared stream") > 0);
    }
    let widened = outcome.expect(
        "an ordinary envelope-widening startup must progress while shared startups keep arriving",
    );
    assert_envelope(&root, store(10, 11, 0, Some(10)), Some(1));
    assert!(pending_switch(&root).is_none());
    drop(widened);
    drop(live);
}

#[test]
fn timed_out_and_abandoned_exclusive_waiters_do_not_block_shared_startups() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let live = join(
        root,
        &digest(10),
        &identity(10, 0),
        ParticipantRole::McpServe,
        Access::Write,
    )
    .expect("live v10 writer");
    let in_flight = OpenOptions::new()
        .read(true)
        .open(root.join(".generation-admission.lock"))
        .expect("admission lock");
    in_flight.lock_shared().expect("in-flight admission");
    let outcome = join_within(
        root,
        &digest(11),
        &identity(11, 0),
        Access::Write,
        Duration::from_millis(100),
        || Ok(10),
    );
    assert!(outcome.is_err(), "a held admission outlives the bound");
    // An exited waiter's file survives but its OS lock does not. Liveness
    // must be decided by that lock, without waiting for a lease to expire.
    std::fs::write(
        root.join(".generation-admission-waiters/abandoned.waiting"),
        [],
    )
    .expect("abandoned waiter record");
    let reader = join_within(
        root,
        &digest(10),
        &identity(10, 0),
        Access::ReadOnly,
        Duration::ZERO,
        || Ok(10),
    )
    .expect("neither timed-out nor abandoned waiters delay shared startups");
    drop(reader);
    drop(in_flight);
    let widened = join_within(
        root,
        &digest(11),
        &identity(11, 0),
        Access::Write,
        Duration::from_secs(3),
        || Ok(10),
    )
    .expect("a later exclusive join can progress too");
    assert_envelope(root, store(10, 11, 0, Some(10)), Some(1));
    drop(widened);
    drop(live);
}

#[test]
fn contended_admission_waits_for_the_bound_then_names_contention() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".generation-admission.lock"))
        .expect("admission lock");
    held.lock_exclusive().expect("hold admission");

    // Longer than the point where a wait asks whether an upgrade holds it.
    let bound = Duration::from_millis(1500);
    let began = Instant::now();
    let refused = match join_within(
        root,
        &digest(10),
        &identity(10, 0),
        Access::Write,
        bound,
        || Ok(10),
    ) {
        Ok(_guard) => panic!("a held admission lock refuses past the bound"),
        Err(error) => error.to_string(),
    };
    assert!(began.elapsed() >= bound, "waited the configured bound");
    assert!(refused.contains("contended"), "{refused}");
    assert!(refused.contains("no upgrade pending"), "{refused}");
    assert!(!refused.contains("upgrade is"), "{refused}");
}

#[test]
fn an_update_holding_admission_refuses_joins_promptly_as_an_upgrade_in_progress() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let update = GenerationUpdate::acquire(&orbit_common::EnvSnapshot::capture(), root)
        .expect("updater takes the authority");

    let began = Instant::now();
    let refused = match join_within(
        root,
        &digest(10),
        &identity(10, 0),
        Access::ReadOnly,
        Duration::from_secs(60),
        || Ok(10),
    ) {
        Ok(_guard) => panic!("an update excludes ordinary joins"),
        Err(error) => error.to_string(),
    };
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "a join is refused during an update, not queued for the whole bound"
    );
    assert!(refused.contains("upgrade is in progress"), "{refused}");
    assert!(!refused.contains("contended"), "{refused}");
    drop(update);
}

#[test]
fn a_breaking_upgrade_refuses_ordinary_joins_until_live_participants_yield() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    let old = identity(10, 0);
    let live = join(
        &root,
        &digest(10),
        &old,
        ParticipantRole::McpServe,
        Access::Write,
    )
    .expect("v10 writer holds the authority");

    let upgrader = std::thread::spawn({
        let root = root.clone();
        move || {
            join_within(
                &root,
                &digest(12),
                &identity(12, 12),
                Access::Write,
                Duration::from_secs(30),
                || Ok(10),
            )
            .map_err(|error| error.to_string())
        }
    });
    let waiting = Instant::now();
    while pending_switch(&root).is_none() {
        assert!(
            waiting.elapsed() < Duration::from_secs(10),
            "the breaking writer records a pending switch"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let refused = match join(
        &root,
        &digest(10),
        &old,
        ParticipantRole::Command,
        Access::ReadOnly,
    ) {
        Ok(_guard) => panic!("a pending switch refuses an old-identity newcomer"),
        Err(error) => error.to_string(),
    };
    assert!(
        refused.contains("generation switch is pending"),
        "{refused}"
    );
    assert!(!refused.contains("contended"), "{refused}");
    assert!(
        GenerationUpdate::acquire(&orbit_common::EnvSnapshot::capture(), &root).is_err(),
        "an update is refused while a switch is pending"
    );

    drop(live);
    let upgraded = upgrader
        .join()
        .expect("upgrader thread")
        .expect("the breaking writer takes over once the live writer yields");
    assert!(pending_switch(&root).is_none());
    assert_envelope(&root, store(12, 12, 12, Some(12)), Some(1));
    drop(upgraded);
}

/// A command inside an Orbit-managed activity (an agent's nested `orbit`)
/// may resolve to a newer binary than the drain that started its step. It
/// never records a pending switch, which that drain could yield to only at
/// the step boundary this command holds up, nor waits behind one: it is
/// refused at once, typed `[upgrade_pending]`, whichever generation it is.
#[test]
fn a_command_inside_an_activity_is_refused_typed_instead_of_switching_the_generation() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    let old = identity(10, 0);
    let newer = identity(12, 12);
    let live = join(
        &root,
        &digest(10),
        &old,
        ParticipantRole::Drain,
        Access::Write,
    )
    .expect("the drain holds the authority");
    let nested = |digest: &str, identity: &CompatibilityIdentity| {
        let participant = Participant {
            digest,
            identity,
            role: ParticipantRole::Command,
            access: Access::Write,
            handover: None,
            in_activity: true,
        };
        let started = Instant::now();
        let refused = refusal(GenerationGuard::join(
            &root,
            &participant,
            Duration::from_secs(30),
            || Ok(10),
        ));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "refused at once, not after the quiesce bound: {refused}"
        );
        assert!(
            refused.contains(orbit_types::workflow::UPGRADE_PENDING_MARKER),
            "{refused}"
        );
        refused
    };

    let refused = nested(&digest(12), &newer);
    assert!(
        refused.contains("would switch the store generation"),
        "{refused}"
    );
    assert!(
        pending_switch(&root).is_none(),
        "the nested command records no pending switch"
    );

    // An upgrader outside any activity records the switch; a nested command
    // of either generation is refused behind it rather than waiting.
    let upgrader = std::thread::spawn({
        let root = root.clone();
        let newer = newer.clone();
        move || {
            join_within(
                &root,
                &digest(12),
                &newer,
                Access::Write,
                Duration::from_secs(30),
                || Ok(10),
            )
            .map_err(|error| error.to_string())
        }
    });
    let waiting = Instant::now();
    while pending_switch(&root).is_none() {
        assert!(
            waiting.elapsed() < Duration::from_secs(10),
            "the upgrader records a pending switch"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    for (digest, identity) in [(digest(10), &old), (digest(12), &newer)] {
        let refused = nested(&digest, identity);
        assert!(
            refused.contains("generation switch is pending"),
            "{refused}"
        );
    }

    drop(live);
    let upgraded = upgrader
        .join()
        .expect("upgrader thread")
        .expect("the upgrader takes over once the drain yields");
    drop(upgraded);
}

/// A live participant registered in `role`, handing over with `handover`.
fn holding_as(root: &Path, role: ParticipantRole, handover: Option<&str>) -> GenerationGuard {
    let identity = identity(10, 0);
    let digest = digest(10);
    let participant = Participant {
        digest: &digest,
        identity: &identity,
        role,
        access: Access::Write,
        handover,
        in_activity: false,
    };
    GenerationGuard::join(root, &participant, Duration::ZERO, || Ok(10)).expect("joins")
}

fn refusal<T>(result: Result<T, orbit_common::OrbitError>) -> String {
    match result {
        Ok(_) => panic!("admission must refuse"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn a_candidate_admission_admits_beside_a_server_that_hands_over_to_it() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let server = holding_as(root, ParticipantRole::McpServe, Some(RESUME_MCP_STDIO));
    let pid = std::process::id();

    let candidate = HandoverCandidate::reporting([RESUME_MCP_STDIO]);
    let admitted =
        GenerationUpdate::acquire_for_candidate(
            &orbit_common::EnvSnapshot::capture(),
            root,
            &candidate,
        )
        .expect("the server hands over to this candidate after the rename");
    let handover = admitted.handover();
    assert_eq!(handover.len(), 1, "{handover:?}");
    assert_eq!(handover[0].pid, pid);
    assert_eq!(handover[0].role, ParticipantRole::McpServe);
    assert_eq!(handover[0].handover.as_deref(), Some(RESUME_MCP_STDIO));
    drop(admitted);

    // Without a candidate nothing will hand the session over; the remedy
    // names the updates that rename one in, not an observation.
    let plain = refusal(GenerationUpdate::acquire(
        &orbit_common::EnvSnapshot::capture(),
        root,
    ));
    assert!(plain.contains(&format!("pid {pid} (mcp serve")), "{plain}");
    assert!(
        plain.contains("`orbit update --local-candidate`"),
        "{plain}"
    );
    assert!(!plain.contains("--preflight"), "{plain}");

    // A candidate that cannot resume the session cannot take it over either.
    let unable = refusal(GenerationUpdate::acquire_for_candidate(
        &orbit_common::EnvSnapshot::capture(),
        root,
        &HandoverCandidate::reporting(Vec::<String>::new()),
    ));
    assert!(
        unable.contains(&format!("pid {pid} (mcp serve")),
        "{unable}"
    );
    assert!(
        unable.contains(&format!("does not report the {RESUME_MCP_STDIO}")),
        "{unable}"
    );
    drop(server);
    drop(
        GenerationUpdate::acquire(&orbit_common::EnvSnapshot::capture(), root)
            .expect("nothing is live"),
    );
}

#[test]
fn a_candidate_admission_pins_once_the_server_has_handed_over() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    let server = holding_as(&root, ParticipantRole::McpServe, Some(RESUME_MCP_STDIO));
    let candidate = HandoverCandidate::reporting([RESUME_MCP_STDIO]);
    let admitted =
        GenerationUpdate::acquire_for_candidate(
            &orbit_common::EnvSnapshot::capture(),
            &root,
            &candidate,
        )
        .expect("the server hands over to this candidate after the rename");
    assert_eq!(admitted.handover().len(), 1);

    // The exec that hands over releases the server's generation lock.
    let hold = Duration::from_millis(1500);
    let began = Instant::now();
    let handing_over = std::thread::spawn(move || {
        std::thread::sleep(hold);
        drop(server);
    });
    let pinned = admitted
        .pin(&digest(11), Some(&identity(11, 0)))
        .expect("pins once the server has handed over");
    assert!(
        began.elapsed() >= hold,
        "the candidate was recorded while the server still held the replaced generation"
    );
    handing_over.join().expect("server thread");
    assert_envelope(&root, store(11, 11, 0, Some(11)), Some(1));

    // The resumed image joins the generation the update pinned.
    let resumed_identity = identity(11, 0);
    let resumed_digest = digest(11);
    let resumed = GenerationGuard::join(
        &root,
        &Participant {
            digest: &resumed_digest,
            identity: &resumed_identity,
            role: ParticipantRole::McpServe,
            access: Access::Write,
            handover: Some(RESUME_MCP_STDIO),
            in_activity: false,
        },
        Duration::from_secs(10),
        || Ok(11),
    )
    .expect("the resumed server joins the pinned candidate");
    drop((resumed, pinned));
}

#[test]
fn a_candidate_admission_refuses_holders_that_cannot_hand_over() {
    let candidate = HandoverCandidate::reporting([RESUME_MCP_STDIO]);
    let pid = std::process::id();
    for (role, handover, named, remedy) in [
        (
            ParticipantRole::McpServe,
            None,
            "mcp serve",
            "cannot hand over",
        ),
        (
            ParticipantRole::McpListen,
            None,
            "mcp listen",
            "TCP listener is never handed over",
        ),
        (
            ParticipantRole::McpListen,
            Some(RESUME_MCP_STDIO),
            "mcp listen",
            "TCP listener is never handed over",
        ),
        (
            ParticipantRole::Dashboard,
            None,
            "dashboard",
            "stop the dashboard",
        ),
    ] {
        let root = tempfile::tempdir().expect("authority");
        let root = root.path();
        let holder = holding_as(root, role, handover);
        // The server that does hand over is named too, but does not block.
        let server = holding_as(root, ParticipantRole::McpServe, Some(RESUME_MCP_STDIO));
        let began = Instant::now();
        let refused = refusal(GenerationUpdate::acquire_for_candidate(
            &orbit_common::EnvSnapshot::capture(),
            root,
            &candidate,
        ));
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "a long-lived holder refuses at once"
        );
        assert!(
            refused.contains(&format!("pid {pid} ({named}, started")),
            "{refused}"
        );
        assert!(refused.contains(remedy), "{refused}");
        assert!(refused.contains("hands over to the candidate"), "{refused}");
        drop((server, holder));
    }

    // A holder that never registered (an executable-generation-v1 binary)
    // cannot be asked to hand over, whatever the candidate supports.
    let root = tempfile::tempdir().expect("authority");
    let root = root.path();
    let v1 = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".generation.lock"))
        .expect("generation lock");
    v1.lock_shared().expect("hold the generation as v1 does");
    let refused = refusal(GenerationUpdate::acquire_for_candidate(
        &orbit_common::EnvSnapshot::capture(),
        root,
        &candidate,
    ));
    assert!(refused.contains("did not register"), "{refused}");
    assert!(refused.contains("executable-generation-v1"), "{refused}");
}

#[test]
fn an_update_waits_for_a_short_lived_participant_instead_of_refusing() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    let tick = holding_as(&root, ParticipantRole::Clock, None);
    let hold = Duration::from_millis(1500);
    let began = Instant::now();
    let finishing = std::thread::spawn(move || {
        std::thread::sleep(hold);
        drop(tick);
    });
    let update = GenerationUpdate::acquire(&orbit_common::EnvSnapshot::capture(), &root)
        .expect("the tick finishes within the bound");
    assert!(began.elapsed() >= hold, "the update waited for the tick");
    finishing.join().expect("tick thread");
    drop(update);
}

#[cfg(unix)]
#[test]
fn generation_admission_refuses_symlinks_at_lock_files() {
    for lock_name in [".generation.lock", ".generation-admission.lock"] {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("authority");
        std::fs::create_dir(&root).expect("authority dir");
        let outside = temp.path().join("outside-target");
        std::fs::write(&outside, format!("1:{}\n", digest(1))).expect("outside target");
        std::os::unix::fs::symlink(&outside, root.join(lock_name)).expect("symlink");

        for access in [Access::ReadOnly, Access::Write] {
            let Err(error) = join(
                &root,
                &digest(1),
                &identity(0, 0),
                ParticipantRole::Command,
                access,
            ) else {
                panic!("symlink at generation lock file {lock_name} must be refused");
            };
            assert!(
                matches!(error, OrbitError::UpgradeAdmissionRefused(_)),
                "expected UpgradeAdmissionRefused for {lock_name}, got: {error:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn generation_admission_refuses_fifos_at_lock_files_without_blocking() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::mpsc;

    for lock_name in [".generation.lock", ".generation-admission.lock"] {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().to_path_buf();
        let fifo = root.join(lock_name);
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).expect("fifo cstring");
        assert_eq!(
            // SAFETY: `c_fifo` is a valid, NUL-terminated path and remains
            // alive for the call.
            unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) },
            0,
            "mkfifo failed: {}",
            std::io::Error::last_os_error()
        );

        for access in [Access::ReadOnly, Access::Write] {
            let (tx, rx) = mpsc::channel();
            let thread_root = root.clone();
            let handle = std::thread::spawn(move || {
                let result = join(
                    &thread_root,
                    &digest(10),
                    &identity(10, 0),
                    ParticipantRole::Command,
                    access,
                );
                let _ = tx.send(result);
            });
            let Err(error) = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("FIFO at generation lock file must fail immediately without blocking")
            else {
                panic!("FIFO at generation lock file {lock_name} must be refused");
            };
            handle.join().expect("join thread");
            assert!(
                matches!(error, OrbitError::UpgradeAdmissionRefused(_)),
                "expected UpgradeAdmissionRefused for {lock_name}, got: {error:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn read_only_participation_on_read_only_authority_directory_succeeds() {
    struct ReadOnlyRestore {
        dirs: Vec<PathBuf>,
        files: Vec<PathBuf>,
    }

    impl Drop for ReadOnlyRestore {
        fn drop(&mut self) {
            for dir in &self.dirs {
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
            }
            for file in &self.files {
                let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
            }
        }
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("authority");
    let writer = join(
        &root,
        &digest(10),
        &identity(10, 0),
        ParticipantRole::McpServe,
        Access::Write,
    )
    .expect("initial writer initializes the authority");

    let participants_dir = root.join(".generation-participants");
    let files = vec![
        root.join(".generation.lock"),
        root.join(".generation-admission.lock"),
        root.join(".generation-compat.json"),
    ];
    let dirs = vec![root.clone(), participants_dir.clone()];
    for file in &files {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o444))
            .expect("make generation file read-only");
    }
    for dir in dirs.iter().rev() {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555))
            .expect("make authority directory read-only");
    }
    let _restore = ReadOnlyRestore { dirs, files };

    let reader_beside_live = join(
        &root,
        &digest(10),
        &identity(10, 0),
        ParticipantRole::Command,
        Access::ReadOnly,
    )
    .expect("read-only participant joins beside live writer on read-only authority");
    drop(reader_beside_live);
    drop(writer);

    let reader_after_exit = join(
        &root,
        &digest(11),
        &identity(11, 0),
        ParticipantRole::Command,
        Access::ReadOnly,
    )
    .expect("read-only participant still joins empty read-only authority");
    drop(reader_after_exit);
}

#[test]
fn clock_hold_json_escaped_refusal_stays_within_1024_bytes_and_round_trips() {
    use orbit_common::fs::generation::{
        clock_generation_hold, finish_clock_generation_hold, record_clock_generation_hold,
        record_clock_upgrade_refusal,
    };

    let temp = tempfile::tempdir().expect("authority");
    let root = temp.path();
    let clock_digest = digest(42);
    let hold_path = root.join(".generation-clock-hold.json");

    let payloads = [
        "\"".repeat(700),
        "\\\n\r\t\x00".repeat(200),
        // Shorter than raw REFUSAL_MAX_BYTES (640) yet 2400 bytes once JSON-escaped.
        "\x00".repeat(400),
        "🦀\\\"\x07\n".repeat(150),
    ];

    for (index, payload) in payloads.iter().enumerate() {
        let recorded = record_clock_upgrade_refusal(
            root,
            &clock_digest,
            Utc::now(),
            &OrbitError::Execution(payload.clone()),
        )
        .expect("record escaped refusal");
        let on_disk_len = std::fs::metadata(&hold_path)
            .expect("clock hold file exists")
            .len();
        assert!(
            on_disk_len <= 1024,
            "payload {index} serialized to {on_disk_len} bytes (> 1024)"
        );
        let decoded = clock_generation_hold(root)
            .expect("decode clock hold")
            .expect("clock hold present");
        assert_eq!(decoded, recorded);
        assert_eq!(decoded.refused_ticks, (index + 1) as u64);
        assert!(
            decoded
                .refusal
                .as_deref()
                .is_some_and(|text| text.ends_with('…')),
            "expected truncated refusal ending with ellipsis: {:?}",
            decoded.refusal
        );
    }

    record_clock_generation_hold(root, &clock_digest, Utc::now())
        .expect("subsequent hold tick succeeds");
    let decoded = clock_generation_hold(root)
        .expect("decode after hold")
        .expect("hold present");
    assert_eq!(decoded.refused_ticks, (payloads.len() + 1) as u64);
    assert!(decoded.refusal.is_none());

    let summary = finish_clock_generation_hold(root, &clock_digest, Utc::now())
        .expect("finish clock hold")
        .expect("summary emitted");
    assert!(
        summary.contains(&format!("refused_ticks={}", payloads.len() + 1)),
        "{summary}"
    );
    assert!(
        clock_generation_hold(root)
            .expect("decode after finish")
            .is_none()
    );

    // An unexpectedly long digest + escaped refusal must still fit within 1024 bytes.
    let long_digest = "d".repeat(950);
    let recorded = record_clock_upgrade_refusal(
        root,
        &long_digest,
        Utc::now(),
        &OrbitError::Execution("\"".repeat(200)),
    )
    .expect("record long digest hold");
    let on_disk_len = std::fs::metadata(&hold_path)
        .expect("clock hold file exists")
        .len();
    assert!(
        on_disk_len <= 1024,
        "long digest hold took {on_disk_len} bytes"
    );
    let decoded = clock_generation_hold(root)
        .expect("decode long digest hold")
        .expect("hold present");
    assert_eq!(decoded, recorded);
}

#[cfg(feature = "test-support")]
#[test]
fn quiesce_clears_pending_switch_before_admission_reopens() {
    let root = tempfile::tempdir().expect("authority");
    let root = root.path().to_path_buf();
    let old = identity(10, 0);
    let newer = identity(12, 12);
    let live = join(
        &root,
        &digest(10),
        &old,
        ParticipantRole::McpServe,
        Access::Write,
    )
    .expect("v10 writer holds the authority");
    let (observed_tx, observed_rx) = std::sync::mpsc::channel();
    let upgrader = std::thread::spawn({
        let root = root.clone();
        let newer = newer.clone();
        move || {
            let probe_root = root.clone();
            orbit_common::fs::generation::on_pending_claim_drop(move || {
                let lock = File::open(probe_root.join(".generation-admission.lock"))
                    .expect("admission lock");
                let pending = pending_switch(&probe_root).is_some();
                let attempt = FileExt::try_lock_shared(&lock);
                observed_tx
                    .send((pending, attempt.map_err(|error| error.kind())))
                    .expect("observer is alive");
            });
            join_within(
                &root,
                &digest(12),
                &newer,
                Access::Write,
                Duration::from_secs(30),
                || Ok(10),
            )
            .map_err(|error| error.to_string())
        }
    });
    let waiting = Instant::now();
    while pending_switch(&root).is_none() {
        assert!(
            waiting.elapsed() < Duration::from_secs(10),
            "the breaking writer records a pending switch"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(live);
    let upgraded = upgrader
        .join()
        .expect("upgrader thread")
        .expect("upgrader takes over once live yields");
    let (pending, admission) = observed_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("claim drop observed");
    assert!(
        pending,
        "the probe must run before the pending claim is cleared"
    );
    assert_eq!(
        admission,
        Err(std::io::ErrorKind::WouldBlock),
        "admission must remain locked while the claim exists"
    );
    assert!(pending_switch(&root).is_none());
    let nested_digest = digest(12);
    let nested = GenerationGuard::join(
        &root,
        &Participant {
            digest: &nested_digest,
            identity: &newer,
            role: ParticipantRole::Command,
            access: Access::Write,
            handover: None,
            in_activity: true,
        },
        Duration::ZERO,
        || Ok(10),
    )
    .expect("in_activity command is admitted immediately after quiesce");
    drop((nested, upgraded));
}
