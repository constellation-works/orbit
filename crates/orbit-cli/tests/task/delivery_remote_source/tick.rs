//! Record real subprocesses at the clock boundary, in an isolated fixture.

use orbit_types::workflow::automation::{
    CoverageBatch, CoverageClass, Delivery, DeliveryAssociation, DeliveryExclusion,
    ExcludedDelivery, SourceRevision,
};
use std::collections::{BTreeMap, BTreeSet};

use super::*;

const SECOND: &str = "tick-other-consumer";

fn consumers(fixture: &Fixture) -> orbit_core::runtime::Run {
    let runtime = baselined_remote_consumer(fixture);
    fixture.json(&[
        "auto-task",
        "add",
        "--name",
        SECOND,
        "--deliveries-landed",
        &trigger(60).to_string(),
        "--title",
        "Observe the same source",
        "--json",
    ]);
    fixture.json(&["auto-task", "enable", SECOND, "--json"]);
    evaluate_auto_task(
        &runtime,
        &orbit_core::app::auto_task::auto_task_show(runtime.base(), SECOND)
            .unwrap()
            .unwrap(),
        false,
        Utc::now(),
    )
    .unwrap();
    runtime
}

fn land(fixture: &Fixture, count: usize) -> Vec<String> {
    let publisher = publisher(fixture);
    let mut commits = vec![];
    for i in 0..count {
        fs::write(publisher.join("fixture.txt"), format!("landing {i}\n")).unwrap();
        git_at(
            &publisher,
            &fixture.home,
            &["commit", "-am", "Fixture landing"],
        );
        commits.push(git_at(&publisher, &fixture.home, &["rev-parse", "HEAD"]));
    }
    git_at(&publisher, &fixture.home, &["push", "origin", BRANCH]);
    commits
}

fn recorded_commands(fixture: &Fixture) -> Vec<String> {
    fs::read_to_string(fixture._temp.path().join("commands.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn recording_runner(fixture: &Fixture) -> String {
    use std::os::unix::fs::PermissionsExt;
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .unwrap();
    let bin = fixture._temp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let quote = |path: &Path| format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"));
    let log = quote(&fixture._temp.path().join("commands.log"));
    for (program, script) in [
        (
            "git",
            format!(
                "#!/bin/sh\nif [ \"$1\" = fetch ]; then printf 'fetch\\n' >> {log}; fi\nexec {} \"$@\"\n",
                quote(&real_git)
            ),
        ),
        (
            "gh",
            // The host quota guard's rate-limit read is free and is not a
            // provider lookup.
            format!(
                "#!/bin/sh\n[ \"$2\" = rate_limit ] || printf '%s\\n' \"$2\" >> {log}\nprintf '[]\\n'\n"
            ),
        ),
    ] {
        let path = bin.join(program);
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    gh_path(fixture)
}

fn tick(fixture: &Fixture, path: &str) -> Value {
    let output = fixture
        .command(&["clock", "tick", "--format", "json"])
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "clock tick: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["lock_busy"], false);
    for name in [CONSUMER, SECOND] {
        let row = report["reports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        assert_ne!(row["action"], "error", "{row}");
    }
    report
}

#[cfg(unix)]
fn clock_tick_expired_source_preserves_debt_without_running_commands() {
    let fixture = Fixture::new();
    let runtime = consumers(&fixture);
    land(&fixture, 1);
    let path = recording_runner(&fixture);
    let store = runtime.stored().sqlite_store().unwrap();
    let before = [CONSUMER, SECOND].map(|name| {
        let key =
            orbit_core::app::automation::consumer_key(runtime.stored(), "auto-task", name).unwrap();
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&key))
            .unwrap()
            .unwrap()
    });

    // Expire before any command starts, without sleeping or host load. The
    // CLI must see the same injected clock as in-process Core evaluation.
    let output = fixture
        .command(&["clock", "tick", "--format", "json"])
        .env("PATH", &path)
        .env(orbit_core::test_support::SOURCE_ELAPSED_ENV, "30001")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    for name in [CONSUMER, SECOND] {
        let row = report["reports"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        assert_eq!(row["action"], "error", "{row}");
        assert!(
            row["reason"].as_str().unwrap().contains("source_deadline"),
            "{row}"
        );
    }
    assert!(recorded_commands(&fixture).is_empty());
    for state in before {
        assert_eq!(
            store
                .read()
                .and_then(|snapshot| snapshot.automation().state(&state.consumer))
                .unwrap()
                .as_ref(),
            Some(&state),
            "expired source must preserve the consumer's debt and coverage"
        );
    }

    // A separate pass uses frozen zero elapsed time and waits for real child
    // completion. Neither pass retries a failed operation.
    tick(&fixture, &path);
    assert_eq!(
        recorded_commands(&fixture)
            .iter()
            .filter(|command| *command == "fetch")
            .count(),
        1
    );
}

#[cfg(unix)]
fn clock_tick_shares_fetch_and_each_lookup_across_consumers() {
    let fixture = Fixture::new();
    let runtime = consumers(&fixture);
    land(&fixture, 24);
    let path = recording_runner(&fixture);
    tick(&fixture, &path);
    let commands = recorded_commands(&fixture);
    assert_eq!(
        commands.iter().filter(|cmd| *cmd == "fetch").count(),
        1,
        "consumers share one fetched head per tick"
    );
    let lookups: BTreeSet<_> = commands
        .iter()
        .filter(|cmd| *cmd != "fetch")
        .cloned()
        .collect();
    assert!(
        !lookups.is_empty(),
        "the fixture must exercise provider observation"
    );
    assert_eq!(
        lookups.len(),
        commands.len() - 1,
        "each commit is queried once across both consumers"
    );
    let store = runtime.stored().sqlite_store().unwrap();
    for name in [CONSUMER, SECOND] {
        let key =
            orbit_core::app::automation::consumer_key(runtime.stored(), "auto-task", name).unwrap();
        let state = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&key))
            .unwrap()
            .unwrap();
        assert_eq!(state.pending_commits.len(), 24);
        assert_eq!(
            state.associations.len(),
            lookups.len(),
            "both consumers persist the shared response"
        );
    }
    // A new tick gets a fresh fetch and resolves another slice of debt; the
    // already recorded results are never sent to the provider again.
    fs::write(fixture._temp.path().join("commands.log"), "").unwrap();
    tick(&fixture, &path);
    let commands = recorded_commands(&fixture);
    assert_eq!(commands.iter().filter(|cmd| *cmd == "fetch").count(), 1);
    let next: BTreeSet<_> = commands
        .iter()
        .filter(|cmd| *cmd != "fetch")
        .cloned()
        .collect();
    assert!(!next.is_empty());
    assert_eq!(next.len(), commands.len() - 1);
    assert!(
        lookups.is_disjoint(&next),
        "recorded results survive the cache's tick lifetime"
    );
}

#[cfg(unix)]
fn clock_tick_leaves_two_parked_consumers_with_24_obligations_untouched() {
    let fixture = Fixture::new();
    let runtime = consumers(&fixture);
    let commits = land(&fixture, 24);
    // Read the remote object from the publisher without a consumer fetch.
    let publisher = fixture._temp.path().join("publisher");
    let after = SourceRevision {
        commit: commits.last().unwrap().clone(),
        tree: git_at(&publisher, &fixture.home, &["rev-parse", "HEAD^{tree}"]),
    };
    let store = runtime.stored().sqlite_store().unwrap();
    let mut originals = vec![];
    for (name, parked) in [
        (CONSUMER, BatchState::Exhausted),
        (SECOND, BatchState::Failed),
    ] {
        let key =
            orbit_core::app::automation::consumer_key(runtime.stored(), "auto-task", name).unwrap();
        let mut state = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&key))
            .unwrap()
            .unwrap();
        state.observed = after.clone();
        state.pending_commits = commits.clone();
        state.unresolved = commits
            .iter()
            .map(|sha| (sha.clone(), "landing_span_pending".into()))
            .collect();
        let association = DeliveryAssociation {
            key: "pr:owner/repository:fixture-delivery:42".into(),
            anchor: after.commit.clone(),
            reference: "https://github.com/owner/repository/pull/42".into(),
            landed_at: Utc::now(),
            head: None,
        };
        state.associations = commits
            .iter()
            .map(|sha| (sha.clone(), Some(association.clone())))
            .collect();
        state.active = Some(BatchAttempt {
            batch: CoverageBatch {
                schema_version: 1,
                id: format!("parked-{name}"),
                consumer: key.clone(),
                epoch: state.epoch.clone(),
                repository: state.repository.clone(),
                branch: BRANCH.into(),
                coverage: CoverageClass::LandedCodeReviewV1,
                from_exclusive: state.baseline.clone(),
                through_inclusive: after.clone(),
                commits: commits.clone(),
                deliveries: vec![],
                exclusions: vec![],
                created_at: Utc::now(),
                max_attempts: 1,
                retry_until: Utc::now(),
                security: None,
            },
            input_digest: "parked-input".into(),
            attempt: 1,
            action_key: format!("parked-{name}"),
            action_id: Some("stopped-action".into()),
            state: parked,
            reason: Some("operator recovery required".into()),
            retry_after: None,
            reissue: None,
        });
        let raw = serde_json::to_string(&state).unwrap();
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                tx.connection()
                    .execute(
                        "UPDATE automation_consumers SET state_json=?1 WHERE consumer=?2",
                        [raw.as_str(), key.as_str()],
                    )
                    .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
                Ok(())
            })
            .unwrap();
        originals.push(state);
    }
    let path = recording_runner(&fixture);
    for dry_run in [false, true] {
        let report = if dry_run {
            let output = fixture
                .command(&["clock", "tick", "--dry-run", "--format", "json"])
                .env("PATH", &path)
                .output()
                .unwrap();
            assert!(output.status.success());
            serde_json::from_slice::<Value>(&output.stdout).unwrap()
        } else {
            tick(&fixture, &path)
        };
        for name in [CONSUMER, SECOND] {
            let row = report["reports"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == name)
                .unwrap();
            assert_eq!(row["reason"], "needs_attention", "{row}");
        }
        assert!(
            recorded_commands(&fixture).is_empty(),
            "parked consumers perform zero fetches and zero provider lookups"
        );
        for state in &originals {
            assert_eq!(
                store
                    .read()
                    .and_then(|snapshot| snapshot.automation().state(&state.consumer))
                    .unwrap()
                    .as_ref(),
                Some(state),
                "parked debt and coverage remain unchanged"
            );
        }
    }
}

#[cfg(unix)]
fn excluded_deliveries_behind_unresolved_commit_do_not_starve_next_delivery() {
    let fixture = Fixture::new();
    let runtime = baselined_remote_consumer(&fixture);
    let commits = land(&fixture, 52);
    let publisher = fixture._temp.path().join("publisher");
    let revision = |sha: &str| SourceRevision {
        commit: sha.to_string(),
        tree: git_at(
            &publisher,
            &fixture.home,
            &["rev-parse", &format!("{sha}^{{tree}}")],
        ),
    };
    let landed_at = Utc::now();
    let key = |number: u64| format!("pr:{REPOSITORY}:{BRANCH}:{number}");
    // Commit 0 stays unresolved with its (empty) provider lookup recorded, so
    // the excluded prefix behind it cannot retire. Commits 1..=50 are the
    // retained certificate-excluded deliveries; commit 51 is unexcluded.
    let mut associations = BTreeMap::new();
    associations.insert(commits[0].clone(), None);
    let mut excluded = vec![];
    for (index, sha) in commits[1..51].iter().enumerate() {
        let number = 101 + index as u64;
        let after = revision(sha);
        let association = DeliveryAssociation {
            key: key(number),
            anchor: sha.clone(),
            reference: format!("https://github.com/{REPOSITORY}/pull/{number}"),
            landed_at,
            head: None,
        };
        associations.insert(sha.clone(), Some(association.clone()));
        excluded.push(ExcludedDelivery {
            delivery: Delivery {
                key: association.key.clone(),
                repository: REPOSITORY.into(),
                branch: BRANCH.into(),
                before: revision(&commits[index]),
                after: after.clone(),
                commits: vec![sha.clone()],
                task_ids: vec![],
                unattributed: None,
                evidence_reference: association.reference.clone(),
                evidence_digest: format!("fixture-evidence-{number}"),
                landed_at,
            },
            exclusion: DeliveryExclusion {
                attempt_id: format!("certificate-{number}"),
                assurance: "reviewed".into(),
                task_meaning_digest: format!("meaning-{number}"),
                final_candidate_tree: after.tree.clone(),
            },
            decided_at: landed_at,
        });
    }
    let store = runtime.stored().sqlite_store().unwrap();
    let consumer =
        orbit_core::app::automation::consumer_key(runtime.stored(), "auto-task", CONSUMER).unwrap();
    let mut state = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();
    state.observed = revision(&commits[50]);
    state.pending_commits = commits[..51].to_vec();
    state.unresolved = [(commits[0].clone(), "landing_span_pending".into())].into();
    state.associations = associations;
    state.excluded = excluded;
    let raw = serde_json::to_string(&state).unwrap();
    store
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE automation_consumers SET state_json=?1 WHERE consumer=?2",
                    [raw.as_str(), consumer.as_str()],
                )
                .map_err(|error| orbit_common::OrbitError::Store(error.to_string()))?;
            Ok(())
        })
        .unwrap();

    install_pull(&fixture, &commits[51], 151);
    let diagnostic = with_pull_lookup(&fixture, || evaluate_consumer(&runtime))
        .expect("observe the delivery after the excluded prefix");
    let state = diagnostic.state.expect("state after observation");
    assert_eq!(
        state.excluded.len(),
        50,
        "exclusions behind the unresolved commit are retained: {state:#?}"
    );
    assert!(
        state.unresolved.contains_key(&commits[0]),
        "the blocking commit stays unresolved: {state:#?}"
    );
    let batch = state
        .active
        .as_ref()
        .expect("the unexcluded delivery minted a batch");
    assert_eq!(
        batch
            .batch
            .deliveries
            .iter()
            .map(|d| d.key.clone())
            .collect::<Vec<_>>(),
        vec![key(151)],
        "the delivery after 50 excluded landings is emitted, not starved"
    );
    assert_eq!(batch.batch.exclusions.len(), 50);
    assert!(batch.batch.commits.contains(&commits[51]));
}

#[cfg(unix)]
#[test]
fn clock_source_contracts() {
    if !in_isolated_child("delivery_remote_source::tick::clock_source_contracts") {
        return;
    }
    for (name, check) in [
        (
            "clock_tick_expired_source_preserves_debt_without_running_commands",
            clock_tick_expired_source_preserves_debt_without_running_commands as fn(),
        ),
        (
            "clock_tick_shares_fetch_and_each_lookup_across_consumers",
            clock_tick_shares_fetch_and_each_lookup_across_consumers as fn(),
        ),
        (
            "clock_tick_leaves_two_parked_consumers_with_24_obligations_untouched",
            clock_tick_leaves_two_parked_consumers_with_24_obligations_untouched as fn(),
        ),
        (
            "excluded_deliveries_behind_unresolved_commit_do_not_starve_next_delivery",
            excluded_deliveries_behind_unresolved_commit_do_not_starve_next_delivery as fn(),
        ),
    ] {
        tracing::info!(case = name, "Recovery contract row");
        check();
    }
}
