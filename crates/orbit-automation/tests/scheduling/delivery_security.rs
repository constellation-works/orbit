//! Scoped security review on the frozen delivery review path:
//! trust-boundary triggers, low-risk controls, fail-closed unmapped paths,
//! renames, mixed batches, manual commits, retries, overlapping batches,
//! public-CI redaction, and low-risk overhead verification.

use chrono::{TimeZone, Utc};
use orbit_automation::delivery::evidence::{EvidenceFacts, public_security_status};
use orbit_automation::delivery::{self, ActionOutcome, DeliveryHost, Evaluation, adopt};
use orbit_automation::{AutomationError, DeferredReason};
use orbit_store::Store;
use orbit_types::workflow::automation::recovery::refusal;
use orbit_types::workflow::automation::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const CONSUMER: &str = "ws/security-delivery";

/// Answers an observation from the state the evaluator handed over, so a test
/// can model a provider that depends on the retained debt.
type StateResponder = Box<dyn Fn(&AutomationState) -> SourcePage + Send>;

struct SecurityHost {
    page: Mutex<SourcePage>,
    responder: Mutex<Option<StateResponder>>,
    actions: Mutex<BTreeMap<String, String>>,
    evidence: Mutex<Option<CoverageEvidence>>,
    changed_paths: Mutex<BTreeMap<String, Vec<String>>>,
    stopped: AtomicBool,
    fail_admit: AtomicBool,
    failed: AtomicBool,
    source_verified: AtomicBool,
}

impl SecurityHost {
    fn new() -> Self {
        Self {
            page: Mutex::new(empty_page(0)),
            responder: Mutex::new(None),
            actions: Mutex::new(BTreeMap::new()),
            evidence: Mutex::new(None),
            changed_paths: Mutex::new(BTreeMap::new()),
            stopped: AtomicBool::new(false),
            fail_admit: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            source_verified: AtomicBool::new(true),
        }
    }

    fn set_deliveries(&self, from: usize, items: Vec<(Delivery, Vec<String>)>) {
        let mut commits = Vec::new();
        let mut deliveries = Vec::new();
        let mut delivery_paths = BTreeMap::new();
        let mut through = revision(from);
        for (delivery, paths) in items {
            commits.extend(delivery.commits.iter().cloned());
            through = delivery.after.clone();
            delivery_paths.insert(delivery.key.clone(), paths.clone());
            self.changed_paths
                .lock()
                .unwrap()
                .insert(delivery.key.clone(), paths);
            deliveries.push(delivery);
        }
        *self.page.lock().unwrap() = SourcePage {
            from: revision(from),
            through,
            commits,
            deliveries,
            unresolved: BTreeMap::new(),
            associations: Default::default(),
            lookup_retries: Default::default(),
            exclusions: Default::default(),
            delivery_paths,
            complete: true,
        };
    }

    fn clear_page_at(&self, at: usize) {
        *self.page.lock().unwrap() = empty_page(at);
    }

    fn set_valid_clean_evidence(&self, attempt: &BatchAttempt) {
        let evidence = valid_security_evidence(attempt, SecurityReviewDecision::Clean, &[], &[]);
        *self.evidence.lock().unwrap() = Some(evidence);
    }
}

impl DeliveryHost for SecurityHost {
    fn head(&self, _: &str) -> Result<(String, SourceRevision), AutomationError> {
        Ok(("owner/repo".into(), revision(0)))
    }

    fn observe(&self, _: &str, state: &AutomationState) -> Result<SourcePage, AutomationError> {
        if let Some(responder) = self.responder.lock().unwrap().as_ref() {
            return Ok(responder(state));
        }
        Ok(self.page.lock().unwrap().clone())
    }

    fn admit(&self, attempt: &BatchAttempt) -> Result<String, AutomationError> {
        let mut actions = self.actions.lock().unwrap();
        let len = actions.len();
        let id = actions
            .entry(attempt.action_key.clone())
            .or_insert_with(|| format!("sec-action-{len}"))
            .clone();
        if self.fail_admit.swap(false, Ordering::SeqCst) {
            return Err(AutomationError::Deferred(DeferredReason::SourceIo(
                std::io::Error::other("crash_after_mint").into(),
            )));
        }
        Ok(id)
    }

    fn action_id(&self, attempt: &BatchAttempt) -> Result<Option<String>, AutomationError> {
        if let Some(id) = &attempt.action_id {
            return Ok(Some(id.clone()));
        }
        Ok(self
            .actions
            .lock()
            .unwrap()
            .get(&attempt.action_key)
            .cloned())
    }

    fn outcome(&self, attempt: &BatchAttempt) -> Result<ActionOutcome, AutomationError> {
        if self.failed.load(Ordering::SeqCst) {
            return Ok(ActionOutcome::Failed {
                retryable: true,
                reason: "security worker failed".into(),
            });
        }
        let Some(evidence) = self.evidence.lock().unwrap().clone() else {
            return Ok(ActionOutcome::Pending);
        };
        let bytes = serde_json::to_vec(&evidence).unwrap();
        let all_paths = self.changed_paths.lock().unwrap();
        let changed_paths = attempt
            .batch
            .deliveries
            .iter()
            .filter_map(|delivery| {
                all_paths
                    .get(&delivery.key)
                    .map(|paths| (delivery.key.clone(), paths.clone()))
            })
            .collect();
        Ok(ActionOutcome::Evidence(EvidenceFacts {
            artifact_digest: delivery::digest(&bytes),
            bytes,
            reference: "task:sec-action/artifacts/automation-coverage.json".into(),
            submitted_by: "authorized-run".into(),
            authorized: true,
            source_verified: self.source_verified.load(Ordering::SeqCst),
            action_stopped: self.stopped.load(Ordering::SeqCst),
            changed_paths,
        }))
    }
}

fn revision(n: usize) -> SourceRevision {
    SourceRevision {
        commit: format!("sec-c{n}"),
        tree: format!("sec-t{n}"),
    }
}

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, 8, 0, 0).unwrap()
}

fn empty_page(at: usize) -> SourcePage {
    SourcePage {
        from: revision(at),
        through: revision(at),
        commits: vec![],
        deliveries: vec![],
        unresolved: BTreeMap::new(),
        associations: Default::default(),
        lookup_retries: Default::default(),
        exclusions: Default::default(),
        delivery_paths: Default::default(),
        complete: true,
    }
}

fn security_trigger(policy: Option<SecurityRiskPolicy>) -> DeliveryTrigger {
    DeliveryTrigger {
        owner_machine: Some("fixture-machine".into()),
        branch: "agent-main".into(),
        // Weekly wait + high threshold prove scoped security reviews trigger
        // immediately on trust-boundary hits without waiting for the weekly slot.
        threshold: 5,
        max_wait_minutes: 10_080,
        coverage: CoverageClass::ScopedSecurityReviewV1,
        max_items: 20,
        retries: 1,
        security_policy: policy,
    }
}

fn pr_delivery(n: usize) -> Delivery {
    Delivery {
        key: format!("pr:owner/repo:agent-main:{n}"),
        repository: "owner/repo".into(),
        branch: "agent-main".into(),
        before: revision(n - 1),
        after: revision(n),
        commits: vec![revision(n).commit],
        task_ids: vec![format!("ORB-{n}")],
        unattributed: None,
        evidence_reference: format!("https://github.com/owner/repo/pull/{n}"),
        evidence_digest: format!("pr-evidence-{n}"),
        landed_at: now(),
    }
}

fn manual_delivery(n: usize) -> Delivery {
    Delivery {
        key: format!("commit:owner/repo:agent-main:{}", revision(n).commit),
        repository: "owner/repo".into(),
        branch: "agent-main".into(),
        before: revision(n - 1),
        after: revision(n),
        commits: vec![revision(n).commit],
        task_ids: vec![],
        unattributed: Some(UNATTRIBUTED_MANUAL_COMMIT.into()),
        evidence_reference: format!("git:owner/repo:agent-main@{}", revision(n).commit),
        evidence_digest: format!("manual-evidence-{n}"),
        landed_at: now(),
    }
}

fn eval_at(
    store: &Store,
    host: &SecurityHost,
    trigger: &DeliveryTrigger,
    minutes: i64,
) -> AutomationDiagnostic {
    delivery::evaluate(
        store,
        host,
        Evaluation {
            consumer: CONSUMER,
            epoch: "sec-v1",
            trigger,
            enabled: true,
            dry_run: false,
            now: now() + chrono::Duration::minutes(minutes),
        },
    )
    .unwrap()
}

fn setup_security(policy: Option<SecurityRiskPolicy>) -> (Store, SecurityHost, DeliveryTrigger) {
    let store = Store::open_in_memory().unwrap();
    let host = SecurityHost::new();
    let trigger = security_trigger(policy);
    let baselined = eval_at(&store, &host, &trigger, 0);
    assert_eq!(baselined.reason, "baselined");
    (store, host, trigger)
}

#[test]
fn scoped_security_lookahead_advances_without_claiming_low_risk_coverage() {
    let (store, host, trigger) = setup_security(None);
    for page in 0..19 {
        let start = page * 50;
        host.set_deliveries(
            start,
            (start + 1..=start + 50)
                .map(|n| (pr_delivery(n), vec![format!("docs/page-{n}.md")]))
                .collect(),
        );
        eval_at(&store, &host, &trigger, page as i64);
    }
    for page in 19..22 {
        let start = page * 50;
        host.set_deliveries(
            start,
            (start + 1..=start + 50)
                .map(|n| (pr_delivery(n), vec![format!("docs/page-{n}.md")]))
                .collect(),
        );
        let result = eval_at(&store, &host, &trigger, page as i64);
        assert_eq!(result.reason, "low_risk_only");
        assert!(result.receipts.is_empty());
        let state = result.state.unwrap();
        assert_eq!(state.covered, revision(0));
        assert_eq!(state.observed, revision(950));
        assert_eq!(
            state.security_lookahead.unwrap().through,
            revision(start + 50)
        );
        assert!(state.active.is_none());
    }
    assert!(host.actions.lock().unwrap().is_empty());
    // A temporarily unresolved provider identity is retained for retry, not
    // treated as a qualifying delivery or silently skipped by the cursor.
    let mut unresolved = empty_page(1100);
    unresolved.through = revision(1101);
    unresolved.commits.push(revision(1101).commit.clone());
    unresolved
        .unresolved
        .insert(revision(1101).commit, "evidence_pending".into());
    *host.page.lock().unwrap() = unresolved;
    let waiting = eval_at(&store, &host, &trigger, 22);
    assert_eq!(waiting.reason, "low_risk_only");
    assert!(waiting.state.unwrap().active.is_none());
    assert!(host.actions.lock().unwrap().is_empty());
    host.set_deliveries(
        1100,
        vec![(
            pr_delivery(1101),
            vec!["crates/orbit-auth/src/policy.rs".into()],
        )],
    );
    let mut resolved = host.page.lock().unwrap().clone();
    resolved.from = revision(1101);
    resolved.commits.clear();
    *host.page.lock().unwrap() = resolved;
    let result = eval_at(&store, &host, &trigger, 23);
    assert_eq!(result.reason, "security_boundary_triggered");
    assert_eq!(result.state.unwrap().covered, revision(0));
    assert!(result.receipts.is_empty());
}

#[test]
fn scoped_security_keeps_observing_at_low_risk_capacity() {
    let (store, host, trigger) = setup_security(None);

    // Persist the same full observation window over successive bounded pages.
    for page in 0..19 {
        let start = page * 50;
        host.set_deliveries(
            start,
            (start + 1..=start + 50)
                .map(|n| (pr_delivery(n), vec![format!("docs/page-{n}.md")]))
                .collect(),
        );
        let low = eval_at(&store, &host, &trigger, page as i64);
        assert_eq!(low.reason, "low_risk_only");
        assert!(low.state.unwrap().active.is_none());
        assert!(low.receipts.is_empty());
    }
    assert!(host.actions.lock().unwrap().is_empty());

    host.set_deliveries(
        950,
        vec![(
            pr_delivery(951),
            vec!["crates/orbit-auth/src/policy.rs".into()],
        )],
    );
    let qualifying = eval_at(&store, &host, &trigger, 19);
    assert_eq!(qualifying.reason, "security_boundary_triggered");
    assert!(qualifying.receipts.is_empty());
    let state = qualifying.state.unwrap();
    assert_eq!(state.covered, revision(0));
    let mut attempt = state.active.unwrap();
    assert_eq!(attempt.batch.through_inclusive, revision(20));

    // Only accepted evidence advances coverage through each bounded prefix.
    // The qualifying landing is replayed into the real window and eventually
    // appears in a batch, rather than being claimed by the lookahead cursor.
    let mut covered = 0;
    loop {
        let contains_qualifying = attempt.batch.deliveries.contains(&pr_delivery(951));
        if contains_qualifying {
            assert!(
                attempt
                    .batch
                    .security
                    .as_ref()
                    .unwrap()
                    .risk_level
                    .requires_security_review()
            );
        }
        let mut evidence =
            valid_security_evidence(&attempt, SecurityReviewDecision::Clean, &[], &[]);
        let paths = host.changed_paths.lock().unwrap();
        for examination in &mut evidence.delivery_examinations {
            examination.examined_paths = paths[&examination.delivery].clone();
        }
        drop(paths);
        *host.evidence.lock().unwrap() = Some(evidence);
        let next = eval_at(&store, &host, &trigger, 20 + covered as i64);
        covered += attempt.batch.deliveries.len();
        assert_eq!(next.state.as_ref().unwrap().covered, revision(covered));
        if contains_qualifying {
            assert_eq!(covered, 951);
            break;
        }
        host.clear_page_at(951);
        attempt = next.state.unwrap().active.unwrap();
    }
}

/// Observe 19 pages of low-risk deliveries; the last commit of the final page
/// is a retained commit without a delivery (`tail`), so the window is at
/// capacity with unexamined tail debt.
fn fill_capacity_with_tail(store: &Store, host: &SecurityHost, trigger: &DeliveryTrigger) {
    for page in 0..19 {
        let start = page * 50;
        host.set_deliveries(
            start,
            (start + 1..=start + 50)
                .map(|n| (pr_delivery(n), vec![format!("docs/page-{n}.md")]))
                .collect(),
        );
        if page == 18 {
            let mut tail = host.page.lock().unwrap();
            tail.commits.push(revision(951).commit);
            tail.through = revision(951);
            tail.unresolved
                .insert(revision(951).commit, "evidence_pending".into());
        }
        let low = eval_at(store, host, trigger, page as i64);
        assert_eq!(
            low.reason,
            if page == 18 {
                "evidence_unavailable"
            } else {
                "low_risk_only"
            }
        );
    }
}

fn tail_page(state: &AutomationState, delivery: Option<(Delivery, Vec<String>)>) -> SourcePage {
    let mut page = empty_page(0);
    page.from = state.observed.clone();
    page.through = state.observed.clone();
    if let Some((delivery, paths)) = delivery {
        page.delivery_paths.insert(delivery.key.clone(), paths);
        page.deliveries.push(delivery);
    }
    page
}

#[test]
fn scoped_security_lookahead_retries_unresolved_tail_at_capacity() {
    let (store, host, trigger) = setup_security(None);
    fill_capacity_with_tail(&store, &host, &trigger);
    let tail = revision(951);

    // The provider answers for the tail commit only when the probe still
    // carries it as unresolved, as the real observation does.
    *host.responder.lock().unwrap() = Some(Box::new(move |state| {
        if state.unresolved.contains_key(&tail.commit)
            && state.pending_commits.contains(&tail.commit)
        {
            let mut delivery = pr_delivery(951);
            delivery.before = revision(950);
            return tail_page(
                state,
                Some((delivery, vec!["crates/orbit-auth/src/policy.rs".into()])),
            );
        }
        tail_page(state, None)
    }));

    let result = eval_at(&store, &host, &trigger, 19);
    assert_eq!(result.reason, "security_boundary_triggered");
    let state = result.state.unwrap();
    assert_eq!(state.covered, revision(0));
    assert_eq!(state.observed, revision(951));
    assert!(state.active.is_some());
}

#[test]
fn scoped_security_lookahead_keeps_waiting_while_the_tail_stays_unresolved() {
    let (store, host, trigger) = setup_security(None);
    fill_capacity_with_tail(&store, &host, &trigger);

    *host.responder.lock().unwrap() = Some(Box::new(|state| tail_page(state, None)));

    let result = eval_at(&store, &host, &trigger, 19);
    assert_eq!(result.reason, "evidence_unavailable");
    assert!(result.state.unwrap().active.is_none());
    assert!(host.actions.lock().unwrap().is_empty());
}

#[test]
fn scoped_security_lookahead_groups_a_delivery_straddling_the_observed_cursor() {
    let (store, host, trigger) = setup_security(None);
    fill_capacity_with_tail(&store, &host, &trigger);
    let lead = revision(951);
    let anchor = revision(952);

    // A multi-commit PR whose first commit landed before the cursor and whose
    // anchor lands after it. The provider groups it from the commits the probe
    // retains, so a probe that dropped the lead commit sees only the anchor.
    *host.responder.lock().unwrap() = Some(Box::new(move |state| {
        let mut page = tail_page(state, None);
        page.through = anchor.clone();
        page.commits = vec![anchor.commit.clone()];
        let spans_lead = state.pending_commits.contains(&lead.commit);
        let (before, commits, paths) = if spans_lead {
            (
                revision(950),
                vec![lead.commit.clone(), anchor.commit.clone()],
                vec![
                    "crates/orbit-auth/src/policy.rs".to_string(),
                    "docs/anchor.md".to_string(),
                ],
            )
        } else {
            (
                lead.clone(),
                vec![anchor.commit.clone()],
                vec!["docs/anchor.md".to_string()],
            )
        };
        let mut delivery = pr_delivery(952);
        delivery.before = before;
        delivery.commits = commits;
        page.delivery_paths.insert(delivery.key.clone(), paths);
        page.deliveries.push(delivery);
        page
    }));

    let result = eval_at(&store, &host, &trigger, 19);
    assert_eq!(result.reason, "security_boundary_triggered");
    let state = result.state.unwrap();
    assert_eq!(state.covered, revision(0));
    assert_eq!(state.observed, revision(951));
}

fn valid_security_evidence(
    attempt: &BatchAttempt,
    decision: SecurityReviewDecision,
    finding_ids: &[&str],
    follow_up_owners: &[&str],
) -> CoverageEvidence {
    let batch = &attempt.batch;
    let scope = batch.security.as_ref().expect("batch has security scope");
    let has_findings = !finding_ids.is_empty();

    let delivery_examinations = batch
        .deliveries
        .iter()
        .enumerate()
        .map(|(index, delivery)| {
            let paths = scope
                .deliveries
                .iter()
                .find(|entry| entry.delivery == delivery.key)
                .map(|entry| {
                    let mut all = BTreeSet::new();
                    for boundary_paths in entry.boundary_paths.values() {
                        for path in boundary_paths {
                            all.insert(path.clone());
                        }
                    }
                    all.into_iter().collect::<Vec<_>>()
                })
                .unwrap_or_default();
            // For low-risk deliveries whose boundary_paths is empty, the caller
            // supplies the exact paths via Host::changed_paths; populate from
            // scope or patch in caller when mixing low-risk paths.
            DeliveryExamination {
                delivery: delivery.key.clone(),
                examined_paths: paths,
                skipped_paths: vec![],
                verdict: if has_findings && index == 0 {
                    DeliveryVerdict::Findings(
                        finding_ids.iter().map(|s| (*s).to_string()).collect(),
                    )
                } else {
                    DeliveryVerdict::Clean
                },
                rationale: format!(
                    "Verified {} security invariants across exact frozen revisions cleanly",
                    delivery.key
                ),
            }
        })
        .collect();

    let boundary_evidence = scope
        .affected_boundaries
        .iter()
        .enumerate()
        .map(|(index, boundary)| {
            let paths = scope
                .deliveries
                .iter()
                .flat_map(|delivery| {
                    delivery
                        .boundary_paths
                        .get(boundary)
                        .into_iter()
                        .flatten()
                        .cloned()
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            BoundaryEvidence {
                boundary: *boundary,
                property: format!(
                    "Verified {boundary} boundary enforcement and fail-closed checks"
                ),
                examined_paths: paths,
                supporting_evidence: vec![format!("cargo test security_{boundary}")],
                status: if has_findings && index == 0 {
                    BoundaryCheckStatus::FindingFiled
                } else {
                    BoundaryCheckStatus::Verified
                },
            }
        })
        .collect();

    CoverageEvidence {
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
        delivery_examinations,
        checks: vec![ExaminationCheck {
            subject: "frozen security range".into(),
            method: "boundary diff inspection and unit tests".into(),
            observation: "all affected boundaries checked at exact pinned revisions".into(),
        }],
        findings: if has_findings {
            finding_ids
                .iter()
                .map(|id| format!("{id}: private security finding recorded in owner store"))
                .collect()
        } else {
            vec![]
        },
        security: Some(SecurityCoverageReport {
            base: batch.from_exclusive.clone(),
            head: batch.through_inclusive.clone(),
            affected_boundaries: scope.affected_boundaries.clone(),
            boundary_evidence,
            unresolved_gaps: vec![],
            decision,
            follow_up_owners: follow_up_owners.iter().map(|s| (*s).to_string()).collect(),
            commit_coverage: scope.commits.clone(),
        }),
    }
}

#[test]
fn trust_boundaries_trigger_immediately_while_low_risk_stays_idle_and_unmapped_fails_closed() {
    // 1. Every one of the five trust boundaries (including shipped procedures)
    // triggers review immediately at t=0 without waiting for the weekly slot or threshold=5.
    let boundary_cases = [
        (
            "authority",
            vec!["src/rooms/role_permissions.ts".into()],
            SecurityBoundary::Authority,
        ),
        (
            "secret handling in code",
            vec!["crates/orbit-common/src/security/redaction.rs".into()],
            SecurityBoundary::SecretHandling,
        ),
        (
            "secret handling in shipped procedure",
            vec!["docs/runbooks/RB-25-orphaned-and-stuck-runs.md".into()],
            SecurityBoundary::SecretHandling,
        ),
        (
            "installers and update provenance",
            vec!["crates/orbit-core/src/app/update/provenance.rs".into()],
            SecurityBoundary::Installers,
        ),
        (
            "command execution",
            vec!["crates/orbit-exec/src/spawn.rs".into()],
            SecurityBoundary::CommandExecution,
        ),
        (
            "generated context",
            vec!["AGENTS.md".into()],
            SecurityBoundary::GeneratedContext,
        ),
    ];

    for (label, paths, expected_boundary) in boundary_cases {
        let (store, host, trigger) = setup_security(None);
        host.set_deliveries(0, vec![(pr_delivery(1), paths.clone())]);

        let diagnostic = eval_at(&store, &host, &trigger, 0);
        assert_eq!(
            diagnostic.reason, "security_boundary_triggered",
            "{label} must trigger immediately without waiting for the weekly slot"
        );
        let attempt = diagnostic
            .state
            .unwrap()
            .active
            .expect("batch admitted immediately");
        let scope = attempt.batch.security.expect("frozen security scope");
        assert_eq!(
            scope.risk_level,
            SecurityRiskLevel::TrustBoundary,
            "{label}"
        );
        assert!(
            scope.affected_boundaries.contains(&expected_boundary),
            "{label}: expected {expected_boundary:?} in {:?}",
            scope.affected_boundaries
        );
        assert_eq!(attempt.batch.from_exclusive, revision(0));
        assert_eq!(attempt.batch.through_inclusive, revision(1));
        assert_eq!(host.actions.lock().unwrap().len(), 1);
    }

    // 2. Low-risk control: even reaching threshold=5 and exceeding the weekly wait
    // mints ZERO scoped security reviews.
    let (store, host, trigger) = setup_security(None);
    host.set_deliveries(
        0,
        vec![
            (pr_delivery(1), vec!["README.md".into()]),
            (pr_delivery(2), vec!["docs/guide/overview.md".into()]),
            (pr_delivery(3), vec!["website/src/pages/index.astro".into()]),
            (pr_delivery(4), vec!["styles/dashboard.css".into()]),
            (pr_delivery(5), vec!["CHANGELOG.md".into()]),
        ],
    );
    let low_risk = eval_at(&store, &host, &trigger, 20_000);
    assert_eq!(low_risk.reason, "low_risk_only");
    let state = low_risk.state.unwrap();
    assert!(
        state.active.is_none(),
        "low-risk control mints no security review"
    );
    assert!(host.actions.lock().unwrap().is_empty());
    assert_eq!(
        state.covered,
        revision(0),
        "unreviewed low-risk commits do not forge a security review receipt"
    );

    // Meanwhile, ordinary LandedCodeReviewV1 still reviews those exact low-risk deliveries.
    let ordinary_store = Store::open_in_memory().unwrap();
    let ordinary_host = SecurityHost::new();
    let ordinary_trigger = DeliveryTrigger {
        owner_machine: Some("fixture-machine".into()),
        branch: "agent-main".into(),
        threshold: 2,
        max_wait_minutes: 60,
        coverage: CoverageClass::LandedCodeReviewV1,
        max_items: 20,
        retries: 1,
        security_policy: None,
    };
    assert_eq!(
        eval_at(&ordinary_store, &ordinary_host, &ordinary_trigger, 0).reason,
        "baselined"
    );
    ordinary_host.set_deliveries(
        0,
        vec![
            (pr_delivery(1), vec!["README.md".into()]),
            (pr_delivery(2), vec!["docs/guide/overview.md".into()]),
        ],
    );
    let ordinary_due = eval_at(&ordinary_store, &ordinary_host, &ordinary_trigger, 0);
    assert_eq!(ordinary_due.reason, "threshold_reached");
    assert!(ordinary_due.state.unwrap().active.is_some());

    // 3. Unmapped change: fails closed and triggers immediate scoped security review.
    let (store, host, trigger) = setup_security(None);
    host.set_deliveries(
        0,
        vec![(pr_delivery(1), vec!["src/novel_subsystem/engine.rs".into()])],
    );
    let unmapped = eval_at(&store, &host, &trigger, 0);
    assert_eq!(unmapped.reason, "unmapped_security_change");
    let attempt = unmapped
        .state
        .unwrap()
        .active
        .expect("unmapped fails closed");
    let scope = attempt.batch.security.unwrap();
    assert_eq!(scope.risk_level, SecurityRiskLevel::Unmapped);
    assert_eq!(scope.affected_boundaries, vec![SecurityBoundary::Unmapped]);
    assert_eq!(
        scope.deliveries[0].unmapped_paths,
        vec!["src/novel_subsystem/engine.rs".to_string()]
    );
}

#[test]
fn skipped_failed_stale_incomplete_and_gap_reviews_cannot_advance_security_coverage() {
    let (store, host, trigger) = setup_security(None);
    // Before-PR code-review exclusion must NEVER bypass ScopedSecurityReviewV1.
    let mut delivery = pr_delivery(1);
    delivery.task_ids = vec!["ORB-100".into()];
    host.set_deliveries(
        0,
        vec![(
            delivery.clone(),
            vec![
                "crates/orbit-auth/src/scope.rs".into(),
                "crates/orbit-common/src/security/redaction.rs".into(),
            ],
        )],
    );
    host.page.lock().unwrap().exclusions.insert(
        delivery.key.clone(),
        DeliveryExclusion {
            attempt_id: "before-pr-cert-1".into(),
            assurance: "accepted".into(),
            task_meaning_digest: "digest-1".into(),
            final_candidate_tree: revision(1).tree,
        },
    );

    let admitted = eval_at(&store, &host, &trigger, 0);
    assert_eq!(admitted.reason, "security_boundary_triggered");
    let state = admitted.state.unwrap();
    assert!(
        state.excluded.is_empty(),
        "before-PR code review exclusion cannot exclude security coverage"
    );
    let attempt = state.active.unwrap();
    host.clear_page_at(1);

    let valid = valid_security_evidence(&attempt, SecurityReviewDecision::Clean, &[], &[]);

    let mut invalid_cases: Vec<(&str, CoverageEvidence)> = Vec::new();

    // Missing security report
    let mut e = valid.clone();
    e.security = None;
    invalid_cases.push(("missing_security_report", e));

    // Skipped, Failed, Incomplete decisions
    for decision in [
        SecurityReviewDecision::Skipped,
        SecurityReviewDecision::Failed,
        SecurityReviewDecision::Incomplete,
    ] {
        let mut e = valid.clone();
        e.security.as_mut().unwrap().decision = decision;
        invalid_cases.push(("security_decision_not_certified", e));
    }

    // Unresolved gaps even when decision claims Clean
    let mut e = valid.clone();
    e.security
        .as_mut()
        .unwrap()
        .unresolved_gaps
        .push(SecurityGap {
            boundary: SecurityBoundary::Authority,
            description: "room role escalation path not yet tested".into(),
            follow_up_owner: Some("security-captain".into()),
        });
    invalid_cases.push(("security_unresolved_gaps", e));

    // BoundaryCheckStatus::Gap
    let mut e = valid.clone();
    e.security.as_mut().unwrap().boundary_evidence[0].status = BoundaryCheckStatus::Gap;
    invalid_cases.push(("security_unresolved_gaps", e));

    // Omitted affected boundary
    let mut e = valid.clone();
    e.security.as_mut().unwrap().affected_boundaries.pop();
    invalid_cases.push(("security_boundaries_mismatch", e));

    // Missing boundary evidence entry
    let mut e = valid.clone();
    e.security.as_mut().unwrap().boundary_evidence.pop();
    invalid_cases.push(("security_boundary_evidence_incomplete", e));

    // Missing boundary-flagged examined path
    let mut e = valid.clone();
    e.security.as_mut().unwrap().boundary_evidence[0]
        .examined_paths
        .clear();
    invalid_cases.push(("security_boundary_paths_incomplete", e));

    // Stale base / head in security report
    let mut e = valid.clone();
    e.security.as_mut().unwrap().head = revision(99);
    invalid_cases.push(("security_revision_mismatch", e));

    let mut e = valid.clone();
    e.security.as_mut().unwrap().base = revision(99);
    invalid_cases.push(("security_revision_mismatch", e));

    // Stale outer revision / input_digest
    let mut e = valid.clone();
    e.input_digest = "stale-digest".into();
    invalid_cases.push(("batch_or_attempt_mismatch", e));

    // Tampered commit coverage
    let mut e = valid.clone();
    e.security.as_mut().unwrap().commit_coverage.clear();
    invalid_cases.push(("security_commit_coverage_mismatch", e));

    // Clean decision inconsistent with findings
    let mut e = valid.clone();
    e.findings.push("ORB-999: open finding".into());
    invalid_cases.push(("security_decision_inconsistent", e));

    // FindingsRecorded without follow-up owner
    let mut e = valid_security_evidence(
        &attempt,
        SecurityReviewDecision::FindingsRecorded,
        &["ORB-999"],
        &[],
    );
    e.security.as_mut().unwrap().follow_up_owners.clear();
    invalid_cases.push(("security_decision_inconsistent", e));

    for (expected_reason, bad_evidence) in invalid_cases {
        *host.evidence.lock().unwrap() = Some(bad_evidence);
        let result = eval_at(&store, &host, &trigger, 1);
        let state = result.state.unwrap();
        assert_eq!(
            state.covered,
            revision(0),
            "{expected_reason}: security coverage must NOT advance"
        );
        assert!(result.receipts.is_empty(), "{expected_reason}");
        let recorded = state.active.unwrap().reason.unwrap_or_default();
        assert!(
            recorded.ends_with(expected_reason),
            "expected suffix {expected_reason}, got {recorded}"
        );
    }

    // Stale / unverified source also refuses valid evidence.
    *host.evidence.lock().unwrap() = Some(valid.clone());
    host.source_verified.store(false, Ordering::SeqCst);
    let unverified = eval_at(&store, &host, &trigger, 2);
    assert_eq!(unverified.state.unwrap().covered, revision(0));
    assert!(unverified.receipts.is_empty());

    // Once source is verified and valid evidence is present, coverage advances atomically.
    host.source_verified.store(true, Ordering::SeqCst);
    let settled = eval_at(&store, &host, &trigger, 3);
    let state = settled.state.unwrap();
    assert_eq!(state.covered, revision(1));
    assert!(state.active.is_none());
    assert!(state.risk_classifications.is_empty());
    assert_eq!(settled.receipts.len(), 1);
}

#[test]
fn synthetic_renames_mixed_batches_and_manual_commits_preserve_per_commit_coverage() {
    // 1. Rename INTO trust boundary (`--no-renames` emits both old and new paths).
    let (store, host, trigger) = setup_security(None);
    host.set_deliveries(
        0,
        vec![(
            pr_delivery(1),
            vec![
                "docs/notes/old.md".into(),
                "crates/orbit-auth/src/gate.rs".into(),
            ],
        )],
    );
    let rename_in = eval_at(&store, &host, &trigger, 0);
    assert_eq!(rename_in.reason, "security_boundary_triggered");
    let scope_in = rename_in
        .state
        .unwrap()
        .active
        .unwrap()
        .batch
        .security
        .unwrap();
    assert_eq!(
        scope_in.affected_boundaries,
        vec![SecurityBoundary::Authority]
    );

    // 2. Rename OUT OF trust boundary (`--no-renames` still emits the old boundary path).
    let (store, host, trigger) = setup_security(None);
    host.set_deliveries(
        0,
        vec![(
            pr_delivery(1),
            vec![
                "crates/orbit-exec/src/old_runner.rs".into(),
                "docs/archive/old_runner.txt".into(),
            ],
        )],
    );
    let rename_out = eval_at(&store, &host, &trigger, 0);
    assert_eq!(rename_out.reason, "security_boundary_triggered");
    let scope_out = rename_out
        .state
        .unwrap()
        .active
        .unwrap()
        .batch
        .security
        .unwrap();
    assert_eq!(
        scope_out.affected_boundaries,
        vec![SecurityBoundary::CommandExecution]
    );

    // 3. Mixed batch containing low-risk PR, manual unattributed commit touching
    // installer + shell script, and trailing low-risk PR.
    let (store, host, trigger) = setup_security(None);
    host.set_deliveries(
        0,
        vec![(pr_delivery(1), vec!["docs/guide/intro.md".into()])],
    );
    let low_only = eval_at(&store, &host, &trigger, 0);
    assert_eq!(low_only.reason, "low_risk_only");
    assert!(low_only.state.unwrap().active.is_none());

    // Now manual commit c2 (installer script) + low-risk PR c3 land.
    host.set_deliveries(
        1,
        vec![
            (manual_delivery(2), vec!["scripts/install.sh".into()]),
            (pr_delivery(3), vec!["README.md".into()]),
        ],
    );
    let mixed = eval_at(&store, &host, &trigger, 1);
    assert_eq!(mixed.reason, "security_boundary_triggered");
    let attempt = mixed.state.unwrap().active.unwrap();
    assert_eq!(attempt.batch.from_exclusive, revision(0));
    assert_eq!(attempt.batch.through_inclusive, revision(3));
    assert_eq!(
        attempt.batch.commits,
        vec![revision(1).commit, revision(2).commit, revision(3).commit]
    );
    let scope = attempt.batch.security.as_ref().unwrap();
    assert_eq!(
        scope.affected_boundaries,
        vec![
            SecurityBoundary::Installers,
            SecurityBoundary::CommandExecution
        ]
    );
    assert_eq!(scope.commits.len(), 3);
    assert_eq!(scope.commits[0].risk, SecurityRiskLevel::LowRisk);
    assert_eq!(scope.commits[1].risk, SecurityRiskLevel::TrustBoundary);
    assert_eq!(
        scope.commits[1].unattributed.as_deref(),
        Some(UNATTRIBUTED_MANUAL_COMMIT)
    );
    assert_eq!(scope.commits[2].risk, SecurityRiskLevel::LowRisk);

    // Supply complete evidence covering all 3 deliveries (including low-risk paths).
    let mut evidence = valid_security_evidence(&attempt, SecurityReviewDecision::Clean, &[], &[]);
    evidence.delivery_examinations[0].examined_paths = vec!["docs/guide/intro.md".into()];
    evidence.delivery_examinations[2].examined_paths = vec!["README.md".into()];
    *host.evidence.lock().unwrap() = Some(evidence);
    host.clear_page_at(3);

    let covered = eval_at(&store, &host, &trigger, 2);
    let state = covered.state.unwrap();
    assert_eq!(state.covered, revision(3));
    assert!(state.pending.is_empty());
    assert!(state.risk_classifications.is_empty());
    assert_eq!(covered.receipts.len(), 1);
}

#[test]
fn retries_and_overlapping_batches_never_duplicate_work() {
    let (store, host, trigger) = setup_security(None);
    host.set_deliveries(
        0,
        vec![(
            pr_delivery(1),
            vec!["crates/orbit-auth/src/policy.rs".into()],
        )],
    );

    // Concurrent evaluators admit at most one action for Batch 1.
    let host = Arc::new(host);
    std::thread::scope(|scope| {
        let handles = (0..6)
            .map(|_| {
                let store = store.clone();
                let host = host.clone();
                let trigger = &trigger;
                scope.spawn(move || {
                    let _ = delivery::evaluate(
                        &store,
                        host.as_ref(),
                        Evaluation {
                            consumer: CONSUMER,
                            epoch: "sec-v1",
                            trigger,
                            enabled: true,
                            dry_run: false,
                            now: now(),
                        },
                    );
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            handle.join().unwrap();
        }
    });
    assert_eq!(host.actions.lock().unwrap().len(), 1);
    let first = store
        .read()
        .and_then(|s| s.automation().state(CONSUMER))
        .unwrap()
        .unwrap()
        .active
        .unwrap();

    // New trust-boundary commit c2 arrives while Batch 1 is in flight:
    // it queues into pending without spawning an overlapping batch.
    host.set_deliveries(
        1,
        vec![(
            pr_delivery(2),
            vec!["crates/orbit-exec/src/sandbox.rs".into()],
        )],
    );
    let pending = eval_at(&store, host.as_ref(), &trigger, 1);
    assert_eq!(pending.reason, "batch_pending");
    assert_eq!(host.actions.lock().unwrap().len(), 1);
    assert_eq!(pending.state.unwrap().pending.len(), 2);

    // Attempt 1 closes with a Skipped decision: settles without advancing
    // coverage and schedules Attempt 2 over the exact same frozen batch c0..=c1.
    host.clear_page_at(2);
    let mut skipped = valid_security_evidence(&first, SecurityReviewDecision::Clean, &[], &[]);
    skipped.security.as_mut().unwrap().decision = SecurityReviewDecision::Skipped;
    *host.evidence.lock().unwrap() = Some(skipped);
    host.stopped.store(true, Ordering::SeqCst);

    let after_skip = eval_at(&store, host.as_ref(), &trigger, 2);
    let state = after_skip.state.unwrap();
    assert_eq!(
        state.covered,
        revision(0),
        "skipped attempt never advances coverage"
    );
    let retry_claim = state.active.unwrap();
    assert_eq!(retry_claim.attempt, 2);
    assert_eq!(retry_claim.batch, first.batch);
    assert_eq!(retry_claim.input_digest, first.input_digest);
    assert!(retry_claim.action_id.is_none());

    // During backoff, no duplicate action is minted.
    let backoff = eval_at(&store, host.as_ref(), &trigger, 4);
    assert_eq!(backoff.reason, "retry_backoff");
    assert_eq!(host.actions.lock().unwrap().len(), 1);

    // Simulate crash-after-mint on retry admission; next tick resolves the same action id.
    *host.evidence.lock().unwrap() = None;
    host.stopped.store(false, Ordering::SeqCst);
    host.fail_admit.store(true, Ordering::SeqCst);
    let crashed = delivery::evaluate(
        &store,
        host.as_ref(),
        Evaluation {
            consumer: CONSUMER,
            epoch: "sec-v1",
            trigger: &trigger,
            enabled: true,
            dry_run: false,
            now: now() + chrono::Duration::minutes(8),
        },
    );
    assert!(
        crashed.is_err(),
        "crash after mint defers the pass: {crashed:?}"
    );
    assert_eq!(host.actions.lock().unwrap().len(), 2);

    let recovered = eval_at(&store, host.as_ref(), &trigger, 9);
    assert_eq!(recovered.reason, "batch_pending");
    assert_eq!(
        host.actions.lock().unwrap().len(),
        2,
        "resolving the crashed mint must not duplicate the retry action"
    );
    let attempt2 = recovered.state.unwrap().active.unwrap();
    assert_eq!(attempt2.attempt, 2);
    assert!(attempt2.action_id.is_some());

    // Valid evidence on Attempt 2 retires Batch 1 (c0..=c1) and immediately
    // freezes non-overlapping Batch 2 (c1..=c2) on the same or next pass.
    host.set_valid_clean_evidence(&attempt2);
    let batch2_diag = eval_at(&store, host.as_ref(), &trigger, 10);
    assert_eq!(batch2_diag.reason, "security_boundary_triggered");
    let state2 = batch2_diag.state.unwrap();
    assert_eq!(state2.covered, revision(1));
    assert_eq!(batch2_diag.receipts.len(), 1);
    let batch2 = state2.active.unwrap();
    assert_eq!(batch2.batch.from_exclusive, revision(1));
    assert_eq!(batch2.batch.through_inclusive, revision(2));
    assert_eq!(batch2.batch.commits, vec![revision(2).commit]);
    assert_eq!(host.actions.lock().unwrap().len(), 3);
}

#[test]
fn public_ci_status_never_exposes_private_finding_details() {
    let (store, host, trigger) = setup_security(None);
    host.set_deliveries(
        0,
        vec![(
            pr_delivery(1),
            vec!["crates/orbit-auth/src/token_validator.rs".into()],
        )],
    );
    let attempt = eval_at(&store, &host, &trigger, 0)
        .state
        .unwrap()
        .active
        .unwrap();
    host.clear_page_at(1);

    let mut evidence = valid_security_evidence(
        &attempt,
        SecurityReviewDecision::FindingsRecorded,
        &["ORB-99999"],
        &["orbit-captain"],
    );
    evidence.findings =
        vec!["ORB-99999: PRIVATE-EXPLOIT-PAYLOAD bearer token replay allows room takeover".into()];
    evidence.delivery_examinations[0].rationale =
        "PRIVATE-RATIONALE: token validator accepted forged session cookie in bypass path".into();
    *host.evidence.lock().unwrap() = Some(evidence);

    let settled = eval_at(&store, &host, &trigger, 1);
    assert_eq!(settled.state.unwrap().covered, revision(1));
    let full_receipt = store
        .read()
        .and_then(|s| s.automation().receipt(CONSUMER, &attempt.batch.id))
        .unwrap()
        .expect("stored immutable receipt");

    let public = public_security_status(&full_receipt)
        .unwrap()
        .expect("security receipt projects public status");
    assert_eq!(public.base, revision(0));
    assert_eq!(public.head, revision(1));
    assert_eq!(
        public.affected_boundaries,
        vec![
            SecurityBoundary::Authority,
            SecurityBoundary::SecretHandling
        ]
    );
    assert_eq!(public.decision, SecurityReviewDecision::FindingsRecorded);
    assert!(public.covered);
    assert_eq!(public.finding_count, 1);
    assert_eq!(public.unresolved_gap_count, 0);
    assert_eq!(public.commit_count, 1);

    let encoded = serde_json::to_string(&public).unwrap();
    for secret in [
        "PRIVATE-EXPLOIT-PAYLOAD",
        "PRIVATE-RATIONALE",
        "ORB-99999",
        "orbit-captain",
        "forged session cookie",
        "room takeover",
    ] {
        assert!(
            !encoded.contains(secret),
            "public CI security status leaked private string `{secret}`: {encoded}"
        );
    }
}

#[test]
fn custom_workspace_policy_never_weakens_builtins_and_keeps_low_risk_overhead_zero() {
    // Workspace policy mimicking Formation/Scribe extensions, including an overly
    // broad low_risk_paths entry that must NEVER override built-in trust boundaries.
    let policy = SecurityRiskPolicy {
        boundaries: [(
            SecurityBoundary::Authority,
            vec!["src/formation/room_broker/**".into()],
        )]
        .into(),
        low_risk_paths: vec!["assets/themes/**".into(), "crates/**".into()],
    };
    let (store, host, trigger) = setup_security(Some(policy.clone()));

    // 50 low-risk deliveries across built-in and workspace low-risk paths:
    // ZERO actions minted, negligible classification overhead.
    let low_batch: Vec<(Delivery, Vec<String>)> = (1..=50)
        .map(|n| {
            (
                pr_delivery(n),
                vec![
                    format!("assets/themes/theme-{n}.json"),
                    format!("docs/guide/page-{n}.md"),
                ],
            )
        })
        .collect();
    host.set_deliveries(0, low_batch);
    let low = eval_at(&store, &host, &trigger, 0);
    assert_eq!(low.reason, "low_risk_only");
    assert!(low.state.as_ref().unwrap().active.is_none());
    assert!(host.actions.lock().unwrap().is_empty());

    // Built-in authority boundary under `crates/**` STILL triggers even though
    // `crates/**` was placed in `low_risk_paths`.
    host.set_deliveries(
        50,
        vec![(pr_delivery(51), vec!["crates/orbit-auth/src/lib.rs".into()])],
    );
    let override_check = eval_at(&store, &host, &trigger, 1);
    assert_eq!(override_check.reason, "security_boundary_triggered");
    assert_eq!(host.actions.lock().unwrap().len(), 1);

    // Custom workspace boundary (`src/formation/room_broker/**`) also triggers Authority.
    let (store2, host2, trigger2) = setup_security(Some(policy));
    host2.set_deliveries(
        0,
        vec![(
            pr_delivery(1),
            vec!["src/formation/room_broker/dispatch.ts".into()],
        )],
    );
    let custom_hit = eval_at(&store2, &host2, &trigger2, 0);
    assert_eq!(custom_hit.reason, "security_boundary_triggered");
    let state2 = custom_hit.state.unwrap();
    let scope = state2
        .active
        .as_ref()
        .unwrap()
        .batch
        .security
        .as_ref()
        .unwrap();
    assert_eq!(scope.affected_boundaries, vec![SecurityBoundary::Authority]);

    // Changing security_policy refuses silent automatic adoption.
    let mut edited = trigger2.clone();
    edited.security_policy = None;
    let refusals =
        adopt::refusals(&store2, &state2, "sec-v2", &edited, "owner/repo", true).unwrap();
    assert!(
        refusals
            .iter()
            .any(|reason| reason == refusal::SECURITY_POLICY_CHANGED),
        "security_policy edit must refuse automatic adoption: {refusals:?}"
    );
}
