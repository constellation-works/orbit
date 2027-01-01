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
}
