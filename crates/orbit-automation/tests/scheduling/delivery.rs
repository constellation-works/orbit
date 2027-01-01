//! The delivery evaluator through `delivery::evaluate` against an in-memory
//! automation store and a scriptable [`DeliveryHost`]: one action per
//! concurrent admission, evidence that cannot manufacture coverage, receipt
//! failures that recover atomically and malformed evidence that settles.
//! `delivery_adopt` and `delivery_recovery` share this fixture.

use chrono::{TimeZone, Utc};
use orbit_automation::delivery::evidence::EvidenceFacts;
use orbit_automation::delivery::{self, ActionOutcome, DeliveryHost, Evaluation};
use orbit_automation::{AutomationError, DeferredReason};
use orbit_store::Store;
use orbit_types::workflow::automation::*;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub(super) const CONSUMER: &str = "ws/qa";

pub(super) struct Host {
    pub(super) page: Mutex<SourcePage>,
    pub(super) actions: Mutex<BTreeMap<String, String>>,
    pub(super) evidence: Mutex<Option<CoverageEvidence>>,
    /// Raw artifact bytes submitted instead of `evidence`, such as a file
    /// written before the Store validated coverage on put.
    pub(super) raw_evidence: Mutex<Option<Vec<u8>>>,
    /// The admitted action's task is terminal.
    pub(super) stopped: AtomicBool,
    pub(super) fail_admit: AtomicBool,
    pub(super) failed: AtomicBool,
    /// Repository identity the configured branch resolves to.
    pub(super) repository: Mutex<String>,
    /// The host adopts compatible definition edits, as auto-tasks do.
    pub(super) adopts_settings: AtomicBool,
    /// Each automatic adoption reported, as `previous -> epoch: changes`.
    pub(super) adoptions: Mutex<Vec<String>>,
    /// Why admission is deferred, such as a closed `when:` guard.
    pub(super) deferral: Mutex<Option<String>>,
}

impl Host {
    pub(super) fn new() -> Self {
        Self {
            page: Mutex::new(SourcePage {
                from: revision(0),
                through: revision(0),
                commits: vec![],
                deliveries: vec![],
                unresolved: BTreeMap::new(),
                associations: Default::default(),
                lookup_retries: Default::default(),
                exclusions: Default::default(),
                delivery_paths: Default::default(),
                complete: true,
            }),
            actions: Mutex::new(BTreeMap::new()),
            evidence: Mutex::new(None),
            raw_evidence: Mutex::new(None),
            stopped: AtomicBool::new(false),
            fail_admit: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            repository: Mutex::new("owner/repo".into()),
            adopts_settings: AtomicBool::new(true),
            adoptions: Mutex::new(vec![]),
            deferral: Mutex::new(None),
        }
    }

    pub(super) fn page(&self, from: usize, to: usize) {
        let commits = (from + 1..=to).map(|n| revision(n).commit).collect();
        *self.page.lock().unwrap() = SourcePage {
            from: revision(from),
            through: revision(to),
            commits,
            deliveries: (from + 1..=to).map(landing).collect(),
            unresolved: BTreeMap::new(),
            associations: Default::default(),
            lookup_retries: Default::default(),
            exclusions: Default::default(),
            delivery_paths: Default::default(),
            complete: true,
        };
    }

    pub(super) fn evidence(&self, attempt: &BatchAttempt) {
        let batch = &attempt.batch;
        *self.evidence.lock().unwrap() = Some(CoverageEvidence {
            schema_version: COVERAGE_EVIDENCE_SCHEMA_VERSION,
            batch_id: batch.id.clone(),
            consumer: batch.consumer.clone(),
            epoch: batch.epoch.clone(),
            input_digest: attempt.input_digest.clone(),
            action_id: attempt.action_id.clone().unwrap(),
            attempt: attempt.attempt,
            coverage: batch.coverage,
            from_exclusive: batch.from_exclusive.clone(),
            through_inclusive: batch.through_inclusive.clone(),
            examined_commits: batch.commits.clone(),
            examined_deliveries: batch.deliveries.iter().map(|d| d.key.clone()).collect(),
            examination_complete: true,
            delivery_examinations: batch
                .deliveries
                .iter()
                .map(|d| DeliveryExamination {
                    delivery: d.key.clone(),
                    examined_paths: vec![format!("src/{}.rs", d.after.commit)],
                    skipped_paths: vec![SkippedPath {
                        path: "Cargo.lock".into(),
                        reason: "generated lockfile".into(),
                    }],
                    verdict: DeliveryVerdict::Clean,
                    rationale: format!(
                        "{} keeps its error paths typed and its tests exercise them",
                        d.key
                    ),
                })
                .collect(),
            checks: vec![ExaminationCheck {
                subject: "complete captured range".into(),
                method: "cargo test".into(),
                observation: "all tests passed; finding recorded".into(),
            }],
            findings: vec!["A finding may remain open".into()],
            security: None,
        });
    }
}

impl DeliveryHost for Host {
    fn admission_deferral(&self) -> Result<Option<String>, AutomationError> {
        Ok(self.deferral.lock().unwrap().clone())
    }

    fn head(&self, _: &str) -> Result<(String, SourceRevision), AutomationError> {
        Ok((self.repository.lock().unwrap().clone(), revision(0)))
    }

    fn adopts_settings(&self) -> bool {
        self.adopts_settings.load(Ordering::SeqCst)
    }

    fn report_adoption(
        &self,
        report: &delivery::adopt::AdoptionReport<'_>,
    ) -> Result<Option<String>, AutomationError> {
        let mut adoptions = self.adoptions.lock().unwrap();
        adoptions.push(format!(
            "{} -> {}: {}",
            report.previous_epoch,
            report.epoch,
            report.changes.join(", ")
        ));
        Ok(Some(format!("friction-{}", adoptions.len())))
    }

    fn observe(&self, _: &str, _: &AutomationState) -> Result<SourcePage, AutomationError> {
        Ok(self.page.lock().unwrap().clone())
    }

    fn admit(&self, a: &BatchAttempt) -> Result<String, AutomationError> {
        let mut actions = self.actions.lock().unwrap();
        let len = actions.len();
        let id = actions
            .entry(a.action_key.clone())
            .or_insert_with(|| format!("action-{len}"))
            .clone();
        if self.fail_admit.swap(false, Ordering::SeqCst) {
            return Err(AutomationError::Deferred(DeferredReason::SourceIo(
                std::io::Error::other("crash_after_mint").into(),
            )));
        }
        Ok(id)
    }

    fn outcome(&self, attempt: &BatchAttempt) -> Result<ActionOutcome, AutomationError> {
        if self.failed.load(Ordering::SeqCst) {
            return Ok(ActionOutcome::Failed {
                retryable: true,
                reason: "worker failed".into(),
            });
        }
        let raw = self.raw_evidence.lock().unwrap().clone();
        let bytes = match (raw, &*self.evidence.lock().unwrap()) {
            (Some(bytes), _) => bytes,
            (None, Some(e)) => serde_json::to_vec(e).unwrap(),
            (None, None) => return Ok(ActionOutcome::Pending),
        };
        Ok(ActionOutcome::Evidence(EvidenceFacts {
            artifact_digest: delivery::digest(&bytes),
            bytes,
            reference: "task:action/artifacts/automation-coverage.json".into(),
            submitted_by: "authorized-run".into(),
            authorized: true,
            source_verified: true,
            action_stopped: self.stopped.load(Ordering::SeqCst),
            changed_paths: attempt
                .batch
                .deliveries
                .iter()
                .map(|d| (d.key.clone(), changed_paths(d)))
                .collect(),
        }))
    }
}

pub(super) fn revision(n: usize) -> SourceRevision {
    SourceRevision {
        commit: format!("c{n}"),
        tree: format!("t{n}"),
    }
}

pub(super) fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 9, 6, 0, 0, 0).unwrap()
}

pub(super) fn trigger() -> DeliveryTrigger {
    DeliveryTrigger {
        owner_machine: Some("fixture-machine".into()),
        branch: "agent-main".into(),
        threshold: 2,
        max_wait_minutes: 60,
        coverage: CoverageClass::IntegratedQaV1,
        max_items: 2,
        retries: 1,
        security_policy: None,
    }
}

pub(super) fn landing(n: usize) -> Delivery {
    Delivery {
        key: format!("pr:owner/repo:{n}"),
        repository: "owner/repo".into(),
        branch: "agent-main".into(),
        before: revision(n - 1),
        after: revision(n),
        commits: vec![revision(n).commit],
        task_ids: vec!["task-a".into(), "task-b".into()],
        unattributed: None,
        evidence_reference: format!("https://github.com/owner/repo/pull/{n}"),
        evidence_digest: format!("evidence-{n}"),
        landed_at: now(),
    }
}

/// The paths each fixture delivery's diff changes: one source file and a
/// lockfile that complete evidence skips with a reason.
fn changed_paths(delivery: &Delivery) -> Vec<String> {
    vec![
        format!("src/{}.rs", delivery.after.commit),
        "Cargo.lock".into(),
    ]
}

/// Evaluate the consumer under epoch `v1` at `now() + minutes`.
pub(super) fn evaluate_at(
    store: &Store,
    host: &Host,
    trigger: &DeliveryTrigger,
    enabled: bool,
    minutes: i64,
) -> Result<AutomationDiagnostic, AutomationError> {
    delivery::evaluate(
        store,
        host,
        Evaluation {
            consumer: CONSUMER,
            epoch: "v1",
            trigger,
            enabled,
            dry_run: false,
            now: now() + chrono::Duration::minutes(minutes),
        },
    )
}

pub(super) fn evaluate(
    store: &Store,
    host: &Host,
    trigger: &DeliveryTrigger,
    enabled: bool,
) -> AutomationDiagnostic {
    evaluate_at(store, host, trigger, enabled, 0).unwrap()
}

pub(super) fn setup() -> (Store, Host, DeliveryTrigger) {
    let (_, store, host, trigger) = setup_raw();
    (store, host, trigger)
}

/// [`setup`], also handing back the SQLite store under it so a fixture can
/// seed retained history no evaluation pass could build cheaply.
pub(super) fn setup_raw() -> (Store, Store, Host, DeliveryTrigger) {
    let raw = Store::open_in_memory().unwrap();
    let store = raw.clone();
    let host = Host::new();
    let trigger = trigger();
    assert_eq!(evaluate(&store, &host, &trigger, true).reason, "baselined");
    (raw, store, host, trigger)
}

#[test]
fn concurrent_evaluators_admit_one_action() {
    let (store, host, trigger) = setup();
    host.page(0, 2);
    let host = Arc::new(host);
    std::thread::scope(|scope| {
        let handles = (0..8)
            .map(|_| {
                let store = store.clone();
                let host = host.clone();
                let trigger = &trigger;
                scope.spawn(move || evaluate_at(&store, host.as_ref(), trigger, true, 0))
            })
            .collect::<Vec<_>>();
        for handle in handles {
            let _ = handle.join().unwrap();
        }
    });
    assert_eq!(host.actions.lock().unwrap().len(), 1);
    let state = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(CONSUMER))
        .unwrap()
        .unwrap();
    assert_eq!(state.pending.len(), 2);
    assert_eq!(state.covered, revision(0));
}

#[test]
fn adversarial_evidence_cannot_manufacture_coverage() {
    let (store, host, trigger) = setup();
    host.page(0, 2);
    let state = evaluate(&store, &host, &trigger, true).state.unwrap();
    let attempt = state.active.unwrap();
    host.evidence(&attempt);
    let valid = host.evidence.lock().unwrap().clone().unwrap();
    let mut variants = vec![];
    let mut e = valid.clone();
    e.examination_complete = false;
    variants.push(e);
    let mut e = valid.clone();
    e.examined_commits.pop();
    variants.push(e);
    let mut e = valid.clone();
    e.action_id = "unrelated-action".into();
    variants.push(e);
    let mut e = valid.clone();
    e.attempt += 1;
    variants.push(e);
    let mut e = valid.clone();
    e.input_digest = "stale".into();
    variants.push(e);
    let mut e = valid.clone();
    e.coverage = CoverageClass::LandedCodeReviewV1;
    variants.push(e);
    let mut e = valid.clone();
    e.through_inclusive.tree = "wrong-tree".into();
    variants.push(e);
    let mut e = valid.clone();
    e.checks.clear();
    variants.push(e);
    // Each refusal names its typed reason on the attempt.
    let mut typed = vec![];
    // A stamp: the commit and delivery lists alone, as version 1 accepted.
    let mut e = valid.clone();
    e.schema_version = 1;
    e.delivery_examinations.clear();
    typed.push(("unsupported_schema_version", e));
    let mut e = valid.clone();
    e.delivery_examinations.clear();
    typed.push(("missing_delivery_examination", e));
    let mut e = valid.clone();
    e.delivery_examinations.pop();
    typed.push(("missing_delivery_examination", e));
    let mut e = valid.clone();
    let duplicate = e.delivery_examinations[0].clone();
    e.delivery_examinations[1] = duplicate;
    typed.push(("duplicate_delivery_examination", e));
    // A changed source path neither examined nor skipped.
    let mut e = valid.clone();
    e.delivery_examinations[0].examined_paths.clear();
    typed.push(("examined_paths_mismatch", e));
    // A path outside the frozen diff.
    let mut e = valid.clone();
    e.delivery_examinations[0]
        .examined_paths
        .push("src/unrelated.rs".into());
    typed.push(("examined_paths_mismatch", e));
    let mut e = valid.clone();
    e.delivery_examinations[0].skipped_paths[0].reason = " ".into();
    typed.push(("skipped_path_without_reason", e));
    let mut e = valid.clone();
    e.delivery_examinations[0].verdict = DeliveryVerdict::Findings(vec![]);
    typed.push(("invalid_verdict", e));
    let mut e = valid.clone();
    e.delivery_examinations[0].rationale = "looks good".into();
    typed.push(("trivial_rationale", e));
    let mut e = valid.clone();
    let rationale = e.delivery_examinations[0].rationale.clone();
    e.delivery_examinations[1].rationale = rationale;
    typed.push(("trivial_rationale", e));
    host.page(2, 2);
    for e in variants {
        *host.evidence.lock().unwrap() = Some(e);
        let result = evaluate(&store, &host, &trigger, true);
        assert_eq!(result.state.unwrap().covered, revision(0));
        assert!(result.receipts.is_empty());
    }
    for (reason, e) in typed {
        *host.evidence.lock().unwrap() = Some(e);
        let result = evaluate(&store, &host, &trigger, true);
        let state = result.state.unwrap();
        assert_eq!(state.covered, revision(0), "{reason}");
        assert!(result.receipts.is_empty(), "{reason}");
        let recorded = state.active.unwrap().reason.unwrap_or_default();
        assert!(recorded.ends_with(reason), "{reason}: {recorded}");
    }
    let bytes = serde_json::to_vec(&valid).unwrap();
    let mut facts = EvidenceFacts {
        artifact_digest: delivery::digest(&bytes),
        bytes,
        reference: "artifact".into(),
        submitted_by: "run".into(),
        authorized: false,
        source_verified: true,
        action_stopped: false,
        changed_paths: attempt
            .batch
            .deliveries
            .iter()
            .map(|d| (d.key.clone(), changed_paths(d)))
            .collect(),
    };
    assert!(delivery::evidence::validate(&attempt, &facts, now()).is_err());
    facts.authorized = true;
    facts.source_verified = false;
    assert!(delivery::evidence::validate(&attempt, &facts, now()).is_err());
    facts.source_verified = true;
    let mut findings = valid.clone();
    findings.delivery_examinations[0].verdict = DeliveryVerdict::Findings(vec!["task-c".into()]);
    facts.bytes = serde_json::to_vec(&findings).unwrap();
    facts.artifact_digest = delivery::digest(&facts.bytes);
    assert!(delivery::evidence::validate(&attempt, &facts, now()).is_ok());
    facts.changed_paths.clear();
    assert!(delivery::evidence::validate(&attempt, &facts, now()).is_err());
    facts.bytes = b"{}".to_vec();
    assert!(delivery::evidence::validate(&attempt, &facts, now()).is_err());
}

#[test]
fn receipt_failure_recovers_atomically() {
    let (store, host, trigger) = setup();
    host.page(0, 2);
    let state = evaluate(&store, &host, &trigger, true).state.unwrap();
    host.evidence(&state.active.unwrap());
    host.page(2, 2);
    store
        .connection()
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_receipt BEFORE INSERT ON automation_coverage
         BEGIN SELECT RAISE(ABORT, 'injected receipt failure'); END;",
        )
        .unwrap();
    assert!(evaluate_at(&store, &host, &trigger, true, 0).is_err());
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(CONSUMER))
            .unwrap()
            .unwrap()
            .covered,
        revision(0)
    );
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().receipts(CONSUMER, 20))
            .unwrap()
            .is_empty()
    );
    store
        .connection()
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_receipt")
        .unwrap();
    let recovered = evaluate(&store, &host, &trigger, true);
    assert_eq!(recovered.state.unwrap().covered, revision(2));
    assert_eq!(recovered.receipts.len(), 1);
}

/// A review task that closed with malformed coverage once held its consumer
/// `admitted` forever: the bytes could never change, so it never settled.
#[test]
fn a_stopped_action_with_malformed_evidence_settles_and_spends_its_retry_budget() {
    let (store, host, trigger) = setup();
    host.page(0, 2);
    let first = evaluate(&store, &host, &trigger, true)
        .state
        .unwrap()
        .active
        .unwrap();
    host.page(2, 2);
    // The incident's shape: an object where the schema expects a string.
    *host.raw_evidence.lock().unwrap() = Some(br#"{"schema_version":1,"batch_id":{}}"#.to_vec());

    // While the task is open its executor can still re-put the file.
    let open = evaluate(&store, &host, &trigger, true)
        .state
        .unwrap()
        .active
        .unwrap();
    assert_eq!(open.state, BatchState::Admitted);
    assert!(open.reason.unwrap().contains("malformed"));

    host.stopped.store(true, Ordering::SeqCst);
    let settled = evaluate(&store, &host, &trigger, true)
        .state
        .unwrap()
        .active
        .unwrap();
    assert_eq!(settled.state, BatchState::Claimed);
    assert_eq!(settled.attempt, 2);
    assert!(settled.action_id.is_none());
    assert!(
        settled
            .reason
            .as_deref()
            .unwrap()
            .contains("invalid type: map, expected a string"),
        "the parse error is recorded: {:?}",
        settled.reason
    );

    // After the backoff the next fire admits a fresh action over the same debt.
    let retried = evaluate_at(&store, &host, &trigger, true, 6)
        .unwrap()
        .state
        .unwrap();
    let attempt = retried.active.unwrap();
    assert_eq!(attempt.state, BatchState::Admitted);
    assert_ne!(attempt.action_id, first.action_id);
    assert_eq!(attempt.batch, first.batch);
    assert_eq!(retried.covered, revision(0));

    // The retry closes the same way: the budget is spent, nothing is covered.
    let exhausted = evaluate_at(&store, &host, &trigger, true, 7).unwrap();
    assert_eq!(exhausted.reason, "needs_attention");
    let state = exhausted.state.unwrap();
    assert_eq!(state.active.unwrap().state, BatchState::Exhausted);
    assert_eq!(state.covered, revision(0));
    assert!(exhausted.receipts.is_empty());
}

#[test]
fn a_lost_baseline_race_defers_instead_of_reporting_its_unwritten_state() {
    let store = Store::open_in_memory().unwrap();
    let host = Host::new();
    let trigger = trigger();
    let winner = AutomationState {
        members: None,
        consumer: CONSUMER.into(),
        epoch: "v1".into(),
        trigger: Some(trigger.clone()),
        repository: "owner/repo".into(),
        branch: trigger.branch.clone(),
        generation: 0,
        baseline: revision(7),
        observed: revision(7),
        covered: revision(7),
        pending_commits: vec![],
        pending: vec![],
        waived: vec![],
        excluded: vec![],
        unresolved: Default::default(),
        associations: Default::default(),
        lookup_retries: Default::default(),
        risk_classifications: Default::default(),
        security_lookahead: None,
        active: None,
        stall: None,
    };
    // Let the competing baseline win at the write boundary, after the
    // evaluator has read an empty checkpoint.
    {
        let connection = store.connection();
        let conn = connection.lock().unwrap();
        conn.execute_batch(
            "CREATE TEMP TABLE baseline_winner (consumer, state_json);
             CREATE TEMP TRIGGER win_baseline BEFORE INSERT ON automation_consumers
             BEGIN
               INSERT INTO automation_consumers
               SELECT consumer, 0, state_json FROM baseline_winner;
             END;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO baseline_winner VALUES (?1, ?2)",
            [&winner.consumer, &serde_json::to_string(&winner).unwrap()],
        )
        .unwrap();
    }

    let lost = evaluate_at(&store, &host, &trigger, true, 0);
    assert!(
        matches!(
            lost,
            Err(AutomationError::Deferred(
                DeferredReason::ConcurrentEvaluation
            ))
        ),
        "the losing evaluator must not report its own baseline at {:?}: {lost:?}",
        revision(0)
    );
    assert_eq!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(CONSUMER))
            .unwrap(),
        Some(winner)
    );
}

fn exclusion_for(commits: &[usize], after: SourceRevision, key: &str) -> ExcludedDelivery {
    let first = commits[0];
    ExcludedDelivery {
        delivery: Delivery {
            key: key.into(),
            repository: "owner/repo".into(),
            branch: "agent-main".into(),
            before: revision(first - 1),
            after,
            commits: commits.iter().map(|n| revision(*n).commit).collect(),
            task_ids: vec![format!("task-{key}")],
            unattributed: None,
            evidence_reference: format!("https://github.com/owner/repo/pull/{key}"),
            evidence_digest: format!("evidence-{key}"),
            landed_at: now(),
        },
        exclusion: DeliveryExclusion {
            attempt_id: format!("attempt-{key}"),
            assurance: "accepted".into(),
            task_meaning_digest: format!("digest-{key}"),
            final_candidate_tree: format!("tree-{key}"),
        },
        decided_at: now(),
    }
}

fn seed_consumer_state(raw: &Store, state: &AutomationState) {
    let json = serde_json::to_string(state).unwrap();
    raw.connection()
        .lock()
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO automation_consumers VALUES (?1, ?2, ?3)",
            [state.consumer.clone(), state.generation.to_string(), json],
        )
        .unwrap();
}

#[test]
fn excluded_prefix_planner_picks_longest_prefix_and_first_closing_boundary() {
    let (raw, store, host, mut trigger) = setup_raw();
    trigger.coverage = CoverageClass::LandedCodeReviewV1;

    // Two consecutive exclusions (`c1`, `c2..=c3`), a second exclusion at `c1`
    // with a distinct tree, and an unresolved `c4` stopping the prefix.
    let first_c1 = SourceRevision {
        commit: revision(1).commit,
        tree: "t1-first".into(),
    };
    let second_c1 = SourceRevision {
        commit: revision(1).commit,
        tree: "t1-second".into(),
    };
    let d1_first = exclusion_for(&[1], first_c1.clone(), "d1-first");
    let d1_second = exclusion_for(&[1], second_c1, "d1-second");
    let d2 = exclusion_for(&[2, 3], revision(3), "d2");
    let d_tail = exclusion_for(&[5], revision(5), "d-tail");

    let mut base = AutomationState {
        members: None,
        consumer: CONSUMER.into(),
        epoch: "v1".into(),
        trigger: Some(trigger.clone()),
        repository: "owner/repo".into(),
        branch: trigger.branch.clone(),
        generation: 1,
        baseline: revision(0),
        observed: revision(5),
        covered: revision(0),
        pending_commits: (1..=5).map(|n| revision(n).commit).collect(),
        pending: vec![],
        waived: vec![],
        excluded: vec![
            d1_first.clone(),
            d1_second.clone(),
            d2.clone(),
            d_tail.clone(),
        ],
        unresolved: [(revision(4).commit, "missing".into())].into(),
        associations: [(revision(1).commit, None), (revision(3).commit, None)].into(),
        lookup_retries: [(
            revision(4).commit,
            AssociationLookupRetry {
                last_checked_at: now(),
                attempts: 1,
            },
        )]
        .into(),
        risk_classifications: Default::default(),
        security_lookahead: None,
        active: None,
        stall: None,
    };

    // Preview and live evaluation retire `[c1, c2, c3]` (longest eligible prefix)
    // and retain `d_tail` and `c4..=c5` without creating any receipt.
    seed_consumer_state(&raw, &base);
    *host.page.lock().unwrap() = SourcePage {
        from: revision(5),
        through: revision(5),
        commits: vec![],
        deliveries: vec![],
        unresolved: Default::default(),
        associations: Default::default(),
        lookup_retries: Default::default(),
        exclusions: Default::default(),
        delivery_paths: Default::default(),
        complete: true,
    };

    let preview = delivery::evaluate(
        &store,
        &host,
        Evaluation {
            consumer: CONSUMER,
            epoch: "v1",
            trigger: &trigger,
            enabled: true,
            dry_run: true,
            now: now(),
        },
    )
    .unwrap();
    let preview_state = preview.state.unwrap();
    assert_eq!(preview_state.covered, revision(3));
    assert_eq!(preview_state.pending_commits, ["c4", "c5"]);
    assert_eq!(preview_state.excluded, std::slice::from_ref(&d_tail));
    assert!(!preview_state.associations.contains_key("c1"));
    assert!(!preview_state.associations.contains_key("c3"));
    assert!(preview_state.unresolved.contains_key("c4"));
    assert!(preview_state.lookup_retries.contains_key("c4"));

    let live = evaluate(&store, &host, &trigger, true);
    let live_state = live.state.unwrap();
    assert_eq!(live_state.covered, revision(3));
    assert_eq!(live_state.pending_commits, ["c4", "c5"]);
    assert_eq!(live_state.excluded, std::slice::from_ref(&d_tail));
    assert!(live.receipts.is_empty());

    // When `c2..=c3` is blocked by an unresolved `c3`, the split exclusion
    // leaves only `[c1]` eligible, and the planner picks the first matching
    // boundary (`d1_first.delivery.after`) in exclusion order.
    base.generation += 1;
    base.unresolved.insert(revision(3).commit, "missing".into());
    base.excluded = vec![d1_first, d1_second, d2];
    seed_consumer_state(&raw, &base);
    let split = evaluate(&store, &host, &trigger, true).state.unwrap();
    assert_eq!(split.covered, first_c1);
    assert_eq!(split.pending_commits, ["c2", "c3", "c4", "c5"]);
    assert_eq!(split.excluded.len(), 1);
    assert_eq!(split.excluded[0].delivery.key, "d2");
}

#[test]
fn excluded_prefix_validator_accepts_shorter_prefixes_and_enforces_exact_rules() {
    let (raw, store, _host, trigger) = setup_raw();
    let first_c1 = SourceRevision {
        commit: revision(1).commit,
        tree: "t1-first".into(),
    };
    let second_c1 = SourceRevision {
        commit: revision(1).commit,
        tree: "t1-second".into(),
    };
    let d1_first = exclusion_for(&[1], first_c1.clone(), "d1-first");
    let d1_second = exclusion_for(&[1], second_c1.clone(), "d1-second");
    let d2 = exclusion_for(&[2, 3], revision(3), "d2");

    let previous = AutomationState {
        members: None,
        consumer: CONSUMER.into(),
        epoch: "v1".into(),
        trigger: Some(trigger.clone()),
        repository: "owner/repo".into(),
        branch: trigger.branch.clone(),
        generation: 1,
        baseline: revision(0),
        observed: revision(4),
        covered: revision(0),
        pending_commits: (1..=4).map(|n| revision(n).commit).collect(),
        pending: vec![],
        waived: vec![],
        excluded: vec![d1_first, d1_second, d2.clone()],
        unresolved: [(revision(4).commit, "missing".into())].into(),
        associations: [(revision(1).commit, None), (revision(2).commit, None)].into(),
        lookup_retries: [(
            revision(4).commit,
            AssociationLookupRetry {
                last_checked_at: now(),
                attempts: 1,
            },
        )]
        .into(),
        risk_classifications: Default::default(),
        security_lookahead: None,
        active: None,
        stall: None,
    };
    seed_consumer_state(&raw, &previous);

    // Shorter eligible prefix `[c1]` is accepted with either closing exclusion's
    // exact full `SourceRevision` (and no receipt is created).
    for matching_c1 in [first_c1.clone(), second_c1] {
        let mut shorter = previous.clone();
        shorter.generation += 1;
        shorter.covered = matching_c1;
        shorter.pending_commits = (2..=4).map(|n| revision(n).commit).collect();
        shorter.excluded = vec![d2.clone()];
        shorter.associations.remove("c1");
        assert!(
            store
                .write(|tx| orbit_automation::checkpoint::commit_state(
                    tx, &previous, &shorter, None
                ))
                .unwrap()
        );
        assert!(
            store
                .read()
                .and_then(|snapshot| snapshot.automation().receipts(CONSUMER, 10))
                .unwrap()
                .is_empty()
        );
        seed_consumer_state(&raw, &previous);
    }

    // Wrong tree at a matching commit, split exclusion (`[c1, c2]`), wrong
    // generation, mutated `observed`, and stale `excluded` / `associations`
    // are all refused.
    let mut wrong_tree = previous.clone();
    wrong_tree.generation += 1;
    wrong_tree.covered = SourceRevision {
        commit: revision(1).commit,
        tree: "wrong-tree".into(),
    };
    wrong_tree.pending_commits = (2..=4).map(|n| revision(n).commit).collect();
    wrong_tree.excluded = vec![d2.clone()];
    wrong_tree.associations.remove("c1");

    let mut split = previous.clone();
    split.generation += 1;
    split.covered = revision(2);
    split.pending_commits = (3..=4).map(|n| revision(n).commit).collect();
    split.excluded = vec![d2.clone()];
    split.associations.remove("c1");
    split.associations.remove("c2");

    let mut bad_generation = previous.clone();
    bad_generation.generation += 2;
    bad_generation.covered = first_c1.clone();
    bad_generation.pending_commits = (2..=4).map(|n| revision(n).commit).collect();
    bad_generation.excluded = vec![d2.clone()];
    bad_generation.associations.remove("c1");

    let mut mutated_observed = previous.clone();
    mutated_observed.generation += 1;
    mutated_observed.observed = revision(5);
    mutated_observed.covered = first_c1.clone();
    mutated_observed.pending_commits = (2..=4).map(|n| revision(n).commit).collect();
    mutated_observed.excluded = vec![d2.clone()];
    mutated_observed.associations.remove("c1");

    let mut leaked_association = previous.clone();
    leaked_association.generation += 1;
    leaked_association.covered = first_c1;
    leaked_association.pending_commits = (2..=4).map(|n| revision(n).commit).collect();
    leaked_association.excluded = vec![d2];

    for invalid in [
        wrong_tree,
        split,
        bad_generation,
        mutated_observed,
        leaked_association,
    ] {
        assert!(
            store
                .write(|tx| orbit_automation::checkpoint::commit_state(
                    tx, &previous, &invalid, None
                ))
                .is_err()
        );
    }
}

#[test]
fn check_frozen_identity_reports_first_differing_field_and_matches_settlement() {
    let (store, host, trigger) = setup();
    host.page(0, 2);
    let state = evaluate(&store, &host, &trigger, true).state.unwrap();
    let attempt = state.active.unwrap();
    host.evidence(&attempt);
    let valid = host.evidence.lock().unwrap().clone().unwrap();
    assert!(delivery::evidence::check_frozen_identity(&attempt, &valid).is_ok());

    let mut cases = vec![];
    let mut e = valid.clone();
    e.schema_version = 1;
    cases.push(("unsupported_schema_version", "schema_version", "2", "1", e));
    let mut e = valid.clone();
    e.batch_id = "other".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "batch_id",
        attempt.batch.id.as_str(),
        "other",
        e,
    ));
    let mut e = valid.clone();
    e.consumer = "other/consumer".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "consumer",
        attempt.batch.consumer.as_str(),
        "other/consumer",
        e,
    ));
    let mut e = valid.clone();
    e.epoch = "other-epoch".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "epoch",
        attempt.batch.epoch.as_str(),
        "other-epoch",
        e,
    ));
    let mut e = valid.clone();
    e.input_digest = "stale".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "input_digest",
        attempt.input_digest.as_str(),
        "stale",
        e,
    ));
    let mut e = valid.clone();
    e.action_id = "wrong-action".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "action_id",
        attempt.action_id.as_deref().unwrap(),
        "wrong-action",
        e,
    ));
    let mut e = valid.clone();
    e.attempt = 9;
    cases.push(("batch_or_attempt_mismatch", "attempt", "1", "9", e));
    let mut e = valid.clone();
    e.coverage = CoverageClass::LandedCodeReviewV1;
    cases.push((
        "batch_or_attempt_mismatch",
        "coverage",
        "integrated_qa_v1",
        "landed_code_review_v1",
        e,
    ));
    let mut e = valid.clone();
    e.from_exclusive.commit = "bad-from-commit".into();
    cases.push((
        "revision_mismatch",
        "from_exclusive.commit",
        attempt.batch.from_exclusive.commit.as_str(),
        "bad-from-commit",
        e,
    ));
    let mut e = valid.clone();
    e.from_exclusive.tree = "bad-from-tree".into();
    cases.push((
        "revision_mismatch",
        "from_exclusive.tree",
        attempt.batch.from_exclusive.tree.as_str(),
        "bad-from-tree",
        e,
    ));
    let mut e = valid.clone();
    e.through_inclusive.commit = "bad-through-commit".into();
    cases.push((
        "revision_mismatch",
        "through_inclusive.commit",
        attempt.batch.through_inclusive.commit.as_str(),
        "bad-through-commit",
        e,
    ));
    let mut e = valid.clone();
    e.through_inclusive.tree = "bad-through-tree".into();
    cases.push((
        "revision_mismatch",
        "through_inclusive.tree",
        attempt.batch.through_inclusive.tree.as_str(),
        "bad-through-tree",
        e,
    ));

    for (reason, field, expected, given, evidence) in cases {
        let mismatch = delivery::evidence::check_frozen_identity(&attempt, &evidence)
            .expect_err("mismatch expected");
        assert_eq!(mismatch.reason, reason, "{field}");
        assert_eq!(mismatch.field, field, "{field}");
        assert_eq!(mismatch.expected, expected, "{field}");
        assert_eq!(mismatch.given, given, "{field}");

        let bytes = serde_json::to_vec(&evidence).unwrap();
        let facts = EvidenceFacts {
            artifact_digest: delivery::digest(&bytes),
            bytes,
            reference: "artifact".into(),
            submitted_by: "run".into(),
            authorized: true,
            source_verified: true,
            action_stopped: false,
            changed_paths: attempt
                .batch
                .deliveries
                .iter()
                .map(|d| (d.key.clone(), changed_paths(d)))
                .collect(),
        };
        let err = delivery::evidence::validate(&attempt, &facts, now())
            .expect_err("settlement must refuse")
            .to_string();
        assert!(err.ends_with(reason), "{field}: {err}");
    }

    let mut unset_action = attempt.clone();
    unset_action.action_id = None;
    let mismatch = delivery::evidence::check_frozen_identity(&unset_action, &valid)
        .expect_err("unset action_id must mismatch");
    assert_eq!(mismatch.field, "action_id");
    assert_eq!(mismatch.expected, "<none>");
}
