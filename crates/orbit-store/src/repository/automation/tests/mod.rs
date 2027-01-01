//! `delivery_intents` returns one page instead of refusing a legal window.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::workflow::automation::{Delivery, SourceRevision};

use crate::Store;

const REPOSITORY: &str = "example/repo";

const BRANCH: &str = "main";

fn revision(n: u32, salt: u32) -> SourceRevision {
    SourceRevision {
        commit: format!("{:040x}", n + salt),
        tree: format!("{:040x}", n + salt + 1),
    }
}

/// One intent per commit. Keys sort in the opposite order from `n`, so a
/// record-id truncation of the whole set is not the caller-order page.
fn intent(n: u32) -> Delivery {
    let after = revision(n, 0);
    Delivery {
        key: format!("direct:{REPOSITORY}:{BRANCH}:{:03}", 1_000 - n),
        repository: REPOSITORY.into(),
        branch: BRANCH.into(),
        before: revision(n, 10_000),
        after: after.clone(),
        commits: vec![after.commit],
        task_ids: vec![],
        unattributed: None,
        evidence_reference: format!("run:{n}"),
        evidence_digest: format!("digest-{n}"),
        landed_at: "2026-01-01T00:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("landed_at"),
    }
}

#[test]
fn delivery_intent_lookup_returns_a_bounded_page() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(&dir.path().join("orbit.db")).expect("open");
    let deliveries: Vec<Delivery> = (1..=51).map(intent).collect();
    store
        .write(|tx| {
            for delivery in &deliveries {
                tx.automation().insert_delivery_intent(delivery)?;
            }
            Ok(())
        })
        .expect("insert");

    let commits: Vec<String> = deliveries
        .iter()
        .map(|delivery| delivery.after.commit.clone())
        .collect();
    let page = store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, &commits)
        .expect("bounded page");
    let got: Vec<String> = page
        .iter()
        .map(|delivery| delivery.after.commit.clone())
        .collect();
    let mut expected: Vec<String> = commits[..50].to_vec();
    expected.sort();
    let mut got_sorted = got;
    got_sorted.sort();
    assert_eq!(
        got_sorted, expected,
        "the page is the first 50 commits in caller order, not the lowest record ids"
    );

    let remainder = store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, &commits[50..])
        .expect("remainder");
    assert_eq!(
        remainder
            .iter()
            .map(|delivery| delivery.after.commit.as_str())
            .collect::<Vec<_>>(),
        vec![commits[50].as_str()]
    );

    let exact = store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, &commits[..50])
        .expect("exact page");
    assert_eq!(exact.len(), 50);

    let wide: Vec<String> = (0..201).map(|n| format!("{n:040x}")).collect();
    let error = store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, &wide)
        .expect_err("over the commit window");
    assert!(
        matches!(
            error,
            OrbitError::InvalidInput(ref message)
                if message == "delivery lookup exceeds page limit"
        ),
        "{error}"
    );

    assert_same_commit_intents_stay_intact();
}

fn intent_for_commits(key: &str, commits: Vec<String>) -> Delivery {
    let after = SourceRevision {
        commit: commits.last().expect("commit").clone(),
        tree: format!("{:040x}", 999),
    };
    Delivery {
        key: format!("direct:{REPOSITORY}:{BRANCH}:{key}"),
        repository: REPOSITORY.into(),
        branch: BRANCH.into(),
        before: revision(0, 10_000),
        after,
        commits,
        task_ids: vec![],
        unattributed: None,
        evidence_reference: format!("run:{key}"),
        evidence_digest: format!("digest-{key}"),
        landed_at: "2026-01-01T00:00:00Z"
            .parse::<DateTime<Utc>>()
            .expect("landed_at"),
    }
}

fn assert_same_commit_intents_stay_intact() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(&dir.path().join("orbit.db")).expect("open");
    let mut deliveries: Vec<Delivery> = (1..=49).map(intent).collect();
    let slot_50 = format!("{:040x}", 50);
    // Give the two conflicting intents on commit 50 keys that sort before the
    // earlier commits so record-id order alone cannot explain the result.
    let slot_50_a = intent_for_commits("000-a", vec![slot_50.clone()]);
    let slot_50_b = intent_for_commits("000-b", vec![slot_50.clone()]);
    deliveries.push(slot_50_a.clone());
    deliveries.push(slot_50_b.clone());
    store
        .write(|tx| {
            for delivery in &deliveries {
                tx.automation().insert_delivery_intent(delivery)?;
            }
            Ok(())
        })
        .expect("insert");

    let mut commits: Vec<String> = (1..=49).map(|n| format!("{n:040x}")).collect();
    commits.push(slot_50.clone());
    let first = store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, &commits)
        .expect("first page");
    assert_eq!(first.len(), 49, "commit 50 must not be split across pages");
    assert!(
        first.iter().all(|d| d.after.commit != slot_50),
        "neither conflicting intent on commit 50 may be returned alone"
    );

    let second = store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, std::slice::from_ref(&slot_50))
        .expect("second page");
    let mut got_keys: Vec<&str> = second.iter().map(|d| d.key.as_str()).collect();
    got_keys.sort();
    assert_eq!(
        got_keys,
        vec![slot_50_a.key.as_str(), slot_50_b.key.as_str()]
    );

    // When commit 50 shares one intent with commit 49 and adds only one new
    // intent, both intents fit inside the 50-delivery page and are returned.
    let shared_dir = tempfile::tempdir().expect("tempdir");
    let shared_store = Store::open(&shared_dir.path().join("orbit.db")).expect("open");
    let commit_49 = format!("{:040x}", 49);
    let shared_intent = intent_for_commits("shared", vec![commit_49.clone(), slot_50.clone()]);
    let extra_50 = intent_for_commits("extra-50", vec![slot_50.clone()]);
    shared_store
        .write(|tx| {
            for n in 1..=48 {
                tx.automation().insert_delivery_intent(&intent(n))?;
            }
            tx.automation().insert_delivery_intent(&shared_intent)?;
            tx.automation().insert_delivery_intent(&extra_50)?;
            Ok(())
        })
        .expect("insert shared");
    let shared_page = shared_store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, &commits)
        .expect("shared page");
    assert_eq!(shared_page.len(), 50);
    assert!(shared_page.iter().any(|d| d.key == shared_intent.key));
    assert!(shared_page.iter().any(|d| d.key == extra_50.key));

    // A commit carrying 51 intents on its own stays bounded at 50 when `found`
    // is empty, and when preceded by a shared intent (`found` non-empty) it
    // overflows the 51-row fetch limit and is deferred whole instead of split.
    let overflow_dir = tempfile::tempdir().expect("tempdir");
    let overflow_store = Store::open(&overflow_dir.path().join("orbit.db")).expect("open");
    let first_sha = format!("{:040x}", 1);
    let second_sha = format!("{:040x}", 2);
    let spanning = intent_for_commits("000-span", vec![first_sha.clone(), second_sha.clone()]);
    overflow_store
        .write(|tx| {
            tx.automation().insert_delivery_intent(&spanning)?;
            for n in 0..50 {
                tx.automation().insert_delivery_intent(&intent_for_commits(
                    &format!("dup-{n:02}"),
                    vec![second_sha.clone()],
                ))?;
            }
            Ok(())
        })
        .expect("insert overflow");

    let deferred = overflow_store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, &[first_sha, second_sha.clone()])
        .expect("overflow deferred");
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred[0].key, spanning.key);

    let capped = overflow_store
        .read()
        .expect("read")
        .automation()
        .delivery_intents(REPOSITORY, BRANCH, std::slice::from_ref(&second_sha))
        .expect("single-commit cap");
    assert_eq!(capped.len(), 50);
}
