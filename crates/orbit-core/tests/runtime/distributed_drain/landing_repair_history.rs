//! Typed task-history evidence for candidate-check landing requeues and
//! resumed repairs [F2026-12-113].
//!
//! Exercises the owner-local resume path, negative cases (queued-only,
//! unrelated next run, discarded candidate, missing producer), an actual
//! pre-change serialized `events.jsonl` history fixture, secret redaction and
//! cause bounding, and same-workspace vs mismatched-workspace `orbit.task.show`
//! reads.

#[path = "landing_repair_history_recovery.rs"]
mod recovery;

use orbit_core::app::task;
use orbit_engine::HandoffLandingStep;
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, CANDIDATE_RESUME_EVENT, CLAIM_CANDIDATE_KEPT_EVENT,
    CandidateResumeDecision, CandidateResumeOutcome, CandidateResumeTrigger, ClaimCandidateKept,
    LandingRepairEvidence, LandingRepairLinkStatus, MAX_LANDING_REPAIR_CAUSE_CHARS,
    TASK_EVENTS_FILE_NAME, TaskDecision, TaskHistoryEntry, correlate_landing_repairs,
};
use orbit_types::workflow::handoff::LANDING_REPAIR_REQUEUED_EVENT;

use super::*;
use recovery::{
    claimed_resume_recovers_after_transient_and_outcome_unknown_history_write_errors,
    claimed_resume_recovers_when_attributes_cannot_normalize_checkout,
    claimed_resume_recovery_refuses_stale_authority_and_dirty_checkout,
};

fn show_history_via_tool(runtime: &Run, task_id: &str) -> (Vec<Value>, Vec<TaskHistoryEntry>) {
    let shown = orbit_core::adapter::tool_execution::run_tool(
        runtime,
        "orbit.task.show",
        json!({"id": task_id, "fields": ["history"]}),
    )
    .expect("orbit.task.show history projection");
    let raw = shown["history"].as_array().expect("history array").clone();
    let typed: Vec<TaskHistoryEntry> =
        serde_json::from_value(Value::Array(raw.clone())).expect("typed TaskHistoryEntry list");
    (raw, typed)
}

/// Owner-local resume of a candidate-check landing requeue records typed
/// `landing_repair_requeued`, `claim_candidate_kept`, and `candidate_resume`
/// evidence; redacts secrets and bounds oversize failure causes; and preserves
/// same-workspace vs mismatched-workspace `orbit.task.show` access checks.
fn owner_resume_redaction_and_workspace_checks() {
    const SECRET: &str = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
    const SENTINEL: &str = "owner-refusal-diagnostic-sentinel";

    let owner = OwnerLocal::new();
    let first = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), FIRST).unwrap();
        "Outcome: success\nImplemented the first change."
    });
    let task = owner.pair.claimed_task(&first);
    let first_claim = owner.claim_of(&first);
    let kept_sha = owner.accepted_candidate(&first_claim);

    let oversize_detail = "x".repeat(MAX_LANDING_REPAIR_CAUSE_CHARS + 500);
    let raw_reason = format!(
        "required check `CI / test` failed with token {SECRET}: {oversize_detail} tail-marker"
    );
    let checked_sha = "abcdef0123456789abcdef0123456789abcdef01";
    let mut refusal: Value =
        serde_json::from_str(&owner_landing_refusal(&raw_reason, SENTINEL)).unwrap();
    refusal["observation"]["pr"] =
        json!({"state": "collected", "head": {"state": "collected", "value": checked_sha}});
    let requeued_handoff = owner.stop_landing(
        &task,
        HandoffLandingStep::StopForRequeue,
        &refusal.to_string(),
    );
    assert_eq!(owner.pair.owner_status(&task), "backlog");

    let (raw_before, history_before) = show_history_via_tool(&owner.pair.wire.owner, &task);
    let requeue_entry = history_before
        .iter()
        .rev()
        .find(|entry| entry.event == LANDING_REPAIR_REQUEUED_EVENT)
        .expect("landing_repair_requeued");
    let requeue =
        LandingRepairEvidence::requeued_from_entry(requeue_entry).expect("typed requeue decision");
    assert_eq!(requeue.handoff_id, requeued_handoff);
    assert_eq!(requeue.claim_id, first_claim);
    assert_eq!(requeue.failed_head_sha, checked_sha);
    assert_eq!(
        requeue.preserved_head_sha.as_deref(),
        Some(kept_sha.as_str())
    );
    assert_eq!(requeue.producing_run_id.as_deref(), Some(first.as_str()));
    assert!(
        !requeue.cause.contains(SECRET),
        "secret must be redacted from typed cause: {}",
        requeue.cause
    );
    assert!(
        !requeue.cause.contains(SENTINEL) && !requeue.cause.contains("owner_landing_refusal"),
        "raw refusal diagnostic must stay out of typed cause: {}",
        requeue.cause
    );
    assert!(
        requeue.cause.chars().count() <= MAX_LANDING_REPAIR_CAUSE_CHARS,
        "typed cause must remain bounded: {} chars",
        requeue.cause.chars().count()
    );
    assert!(
        requeue_entry
            .note
            .as_deref()
            .is_some_and(|note| !note.contains(SECRET) && !note.contains(SENTINEL)),
        "status note must remain redacted and free of diagnostic sentinel"
    );
    let kept_entry = history_before
        .iter()
        .rev()
        .find(|entry| entry.event == CLAIM_CANDIDATE_KEPT_EVENT)
        .expect("claim_candidate_kept");
    let kept = ClaimCandidateKept::from_entry(kept_entry).expect("typed claim_candidate_kept");
    assert_eq!(kept.head_sha, kept_sha);
    assert_eq!(kept.source_run_id.as_deref(), Some(first.as_str()));
    assert_eq!(kept.handoff_id.as_deref(), Some(requeued_handoff.as_str()));
    assert!(
        kept.landing_stop.as_deref().is_some_and(|stop| {
            !stop.contains(SECRET)
                && !stop.contains(SENTINEL)
                && stop.chars().count() <= MAX_LANDING_REPAIR_CAUSE_CHARS
        }),
        "kept landing_stop must stay redacted and bounded: {kept:?}"
    );
    let links_before = correlate_landing_repairs(&history_before);
    assert_eq!(links_before.len(), 1, "{raw_before:#?}");
    assert_eq!(links_before[0].status, LandingRepairLinkStatus::Queued);
    assert_eq!(links_before[0].repair_run_id, None);
    assert!(!links_before[0].is_complete_link());

    // Owner-local run picks up the kept candidate directly from backlog.
    let owner_run = owner
        .pair
        .follower_jobs
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .expect("owner run")
        .run_id;
    let setup = engine_action(
        &owner.pair.wire.owner,
        "worktree_setup",
        &json!({
            "job_run_id": owner_run,
            "run_id": owner_run,
            "task_ids": [task],
            "base": "main",
            "base_sync": "local",
            "dependency_delivery": "ignore",
        }),
    );
    let resumed = engine_action(
        &owner.pair.wire.owner,
        "candidate_resume",
        &json!({
            "job_run_id": owner_run,
            "task_ids": [task],
            "workspace_path": setup["workspace_path"],
            "base_sha": setup["base_sha"],
            "prior_job_run_id": setup["prior_job_run_id"],
            "prior_foreign_run": setup["prior_foreign_run"],
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["repair"]["trigger"], "landing", "{resumed}");

    let (_, history_after) = show_history_via_tool(&owner.pair.wire.owner, &task);
    let resume_entry = history_after
        .iter()
        .rev()
        .find(|entry| entry.event == CANDIDATE_RESUME_EVENT)
        .expect("owner-local candidate_resume entry");
    let resume =
        CandidateResumeDecision::from_entry(resume_entry).expect("typed candidate_resume decision");
    assert_eq!(resume.outcome, CandidateResumeOutcome::ResumedRepaired);
    assert_eq!(resume.repair_trigger, Some(CandidateResumeTrigger::Landing));
    assert!(resume.landing_repair);
    assert_eq!(resume.run_id.as_deref(), Some(owner_run.as_str()));
    assert_eq!(resume.claim_id, None);
    assert_eq!(resume.source_head_sha, kept_sha);
    assert_eq!(resume.source_run_id.as_deref(), Some(first.as_str()));
    assert_eq!(
        resume.source_claim_id.as_deref(),
        Some(first_claim.as_str())
    );
    assert_eq!(
        resume.source_handoff_id.as_deref(),
        Some(requeued_handoff.as_str())
    );
    let links_after = correlate_landing_repairs(&history_after);
    assert_eq!(links_after.len(), 1);
    assert!(links_after[0].is_complete_link());
    assert_eq!(links_after[0].status, LandingRepairLinkStatus::Linked);
    assert_eq!(
        links_after[0].repair_run_id.as_deref(),
        Some(owner_run.as_str())
    );
    assert_eq!(links_after[0].repair_claim_id, None);

    // Same-workspace history read through a bound worker succeeds; mismatched
    // workspace refuses.
    let same_workspace_worker = owner.bound(&first);
    let (_, worker_history) = show_history_via_tool(&same_workspace_worker, &task);
    assert_eq!(correlate_landing_repairs(&worker_history), links_after);

    let mut wrong_binding = same_workspace_worker
        .claim_owner()
        .expect("worker binding")
        .binding()
        .clone();
    wrong_binding.owner_workspace_id = "ws_other_workspace".to_string();
    let mismatched_worker = owner.bound_as(wrong_binding);
    let refused = orbit_core::adapter::tool_execution::run_tool(
        &mismatched_worker,
        "orbit.task.show",
        json!({"id": task, "fields": ["history"]}),
    )
    .expect_err("mismatched workspace binding must refuse history read");
    assert!(
        matches!(refused, OrbitError::PolicyDenied(_))
            && refused
                .to_string()
                .contains("worker owner destination mismatch"),
        "expected workspace mismatch policy denial, got: {refused}"
    );

    // A separate workspace neither sees this workspace's landing history under
    // the same local task number nor resolves tasks that exist only here.
    let other_workspace = OwnerLocal::new();
    let (_, other_history) = show_history_via_tool(&other_workspace.pair.wire.owner, &task);
    assert!(
        correlate_landing_repairs(&other_history).is_empty(),
        "another workspace must never read this workspace's landing repair history"
    );
    let owner_only_task = backlog_task(
        &owner.pair.wire.owner,
        &owner.pair.owner_repo,
        "src/owner_only.rs",
        None,
    );
    let cross_workspace_err = orbit_core::adapter::tool_execution::run_tool(
        &other_workspace.pair.wire.owner,
        "orbit.task.show",
        json!({"id": owner_only_task, "fields": ["history"]}),
    )
    .expect_err("unrelated workspace must refuse a task outside its workspace");
    assert!(
        matches!(cross_workspace_err, OrbitError::NotFound { .. }),
        "expected task not found in unrelated workspace, got: {cross_workspace_err}"
    );
}

/// A queued repair alone (including admitted and bound before resume), an
/// unrelated next run, a discarded candidate, or a missing producer must never
/// imply a completed link, and unknown fields stay absent.
fn negative_cases_never_imply_completed_link() {
    // 1. Queued & bound leaf (never ran candidate_resume) + unrelated fresh resume.
    {
        let owner = OwnerLocal::new();
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let first_claim = owner.claim_of(&first);
        let kept_sha = owner.accepted_candidate(&first_claim);
        let requeued_handoff = owner.stop_landing(
            &task,
            HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / test` failed, classified `candidate`",
                "queued-sentinel",
            ),
        );

        // Admit and bind the next leaf, but do NOT run candidate_resume yet.
        let queued_leaf = owner.pair.running_leaf(&owner.drain, 1);
        assert_eq!(owner.pair.claimed_task(&queued_leaf), task);
        let (_, queued_history) = show_history_via_tool(&owner.pair.wire.owner, &task);
        let queued_links = correlate_landing_repairs(&queued_history);
        assert_eq!(queued_links.len(), 1);
        assert_eq!(queued_links[0].status, LandingRepairLinkStatus::Queued);
        assert_eq!(queued_links[0].repair_run_id, None);
        assert!(!queued_links[0].is_complete_link());

        // An unrelated next run (different source head / non-landing trigger or
        // fresh fallback) must never complete the link.
        let mut with_unrelated = queued_history.clone();
        with_unrelated.push(
            TaskHistoryEntry::new(Utc::now(), "system", CANDIDATE_RESUME_EVENT).with_decision(
                Some(TaskDecision::CandidateResume(CandidateResumeDecision {
                    outcome: CandidateResumeOutcome::Fresh,
                    run_id: Some("jrun-unrelated-fresh".into()),
                    machine_id: Some(OWNER.into()),
                    claim_id: None,
                    repair_trigger: None,
                    fresh_reason_code: Some("candidate_missing".into()),
                    source_head_sha: kept_sha.clone(),
                    source_branch: Some("orbit/other".into()),
                    source_run_id: Some(first.clone()),
                    source_claim_id: Some(first_claim.clone()),
                    source_machine_id: Some(OWNER.into()),
                    source_handoff_id: Some(requeued_handoff.clone()),
                    landing_repair: true,
                })),
            ),
        );
        with_unrelated.push(
            TaskHistoryEntry::new(Utc::now(), "system", CANDIDATE_RESUME_EVENT).with_decision(
                Some(TaskDecision::CandidateResume(CandidateResumeDecision {
                    outcome: CandidateResumeOutcome::ResumedRepaired,
                    run_id: Some("jrun-unrelated-head".into()),
                    machine_id: Some(OWNER.into()),
                    claim_id: None,
                    repair_trigger: Some(CandidateResumeTrigger::Landing),
                    fresh_reason_code: None,
                    source_head_sha: "deadbeef".repeat(5),
                    source_branch: Some("orbit/different".into()),
                    source_run_id: Some("jrun-other-producer".into()),
                    source_claim_id: Some("claim-other".into()),
                    source_machine_id: Some(OWNER.into()),
                    source_handoff_id: Some("handoff-other".into()),
                    landing_repair: true,
                })),
            ),
        );
        let unrelated_links = correlate_landing_repairs(&with_unrelated);
        assert_eq!(unrelated_links.len(), 1);
        assert_eq!(unrelated_links[0].status, LandingRepairLinkStatus::Queued);
        assert_eq!(unrelated_links[0].repair_run_id, None);
        assert!(!unrelated_links[0].is_complete_link());
    }

    // 2. Discarded candidate: claimed admission records fresh typed decision and
    //    no completed link is ever implied.
    {
        let owner = OwnerLocal::new();
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let first_claim = owner.claim_of(&first);
        let kept_sha = owner.accepted_candidate(&first_claim);
        let requeued_handoff = owner.stop_landing(
            &task,
            HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / test` failed, classified `candidate`",
                "discard-sentinel",
            ),
        );

        task::update_task_as_human(
            &owner.pair.wire.owner,
            &task,
            task::TaskUpdateParams {
                discard_candidate: true,
                ..Default::default()
            },
            "human:operator".into(),
        )
        .expect("operator discards kept candidate");

        let next = owner.pair.running_leaf(&owner.drain, 1);
        assert_eq!(owner.pair.claimed_task(&next), task);
        assert!(
            owner.leaf_input(&next)["resume_candidate"].is_null(),
            "discarded candidate is not offered"
        );
        let (raw_history, history) = show_history_via_tool(&owner.pair.wire.owner, &task);
        assert!(
            history
                .iter()
                .any(|entry| entry.event == CANDIDATE_DISCARDED_EVENT)
        );
        let fresh_entry = history
            .iter()
            .rev()
            .find(|entry| entry.event == CANDIDATE_RESUME_EVENT)
            .expect("fresh_offer_history entry after discard");
        let fresh = CandidateResumeDecision::from_entry(fresh_entry)
            .expect("typed fresh candidate_resume decision");
        assert_eq!(fresh.outcome, CandidateResumeOutcome::Fresh);
        assert_eq!(fresh.fresh_reason_code.as_deref(), Some("discarded"));
        assert_eq!(fresh.run_id, None);
        assert_eq!(fresh.source_head_sha, kept_sha);
        assert_eq!(
            fresh.source_handoff_id.as_deref(),
            Some(requeued_handoff.as_str())
        );
        let raw_fresh = raw_history
            .iter()
            .rev()
            .find(|entry| entry["event"] == CANDIDATE_RESUME_EVENT)
            .expect("raw fresh entry");
        assert!(
            raw_fresh["decision"].get("run_id").is_none(),
            "unknown run_id stays absent in serialized JSON: {raw_fresh}"
        );
        let links = correlate_landing_repairs(&history);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].status, LandingRepairLinkStatus::Discarded);
        assert_eq!(links[0].repair_run_id, None);
        assert!(!links[0].is_complete_link());
    }

    // 3. Missing producer: producing_run_id and source_run_id stay absent in
    //    serialized JSON (never `"an earlier claim"` or invented) and never
    //    imply a completed producer-to-repair link even after resume.
    {
        let owner = OwnerLocal::new();
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let first_claim = owner.claim_of(&first);
        let kept_sha = owner.accepted_candidate(&first_claim);

        let requeued_handoff = owner.stop_landing(
            &task,
            HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / lint` failed, classified `candidate`",
                "missing-producer-sentinel",
            ),
        );

        // Simulate a preserved claim candidate and requeue record whose
        // producing run was unknown (absent), then drive the real claimed
        // resume leaf against it.
        let workspace_id = owner.pair.wire.owner.base().workspace_id().unwrap();
        owner
            .pair
            .wire
            .owner
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                let payload: String = tx
                    .connection()
                    .query_row(
                        "SELECT payload_json FROM task_coordination_rows \
                         WHERE workspace_id = ?1 AND kind = 'distributed-claim-lifecycle-v1' AND row_id = ?2",
                        [workspace_id.as_str(), first_claim.as_str()],
                        |row| row.get(0),
                    )
                    .expect("claim state row");
                let mut state: orbit_store::contract::ClaimInspection =
                    serde_json::from_str(&payload).expect("claim state");
                state
                    .preserved_candidate
                    .as_mut()
                    .expect("preserved candidate")
                    .candidate
                    .source_run_id = None;
                let updated = serde_json::to_string(&state).expect("encode state");
                tx.connection()
                    .execute(
                        "UPDATE task_coordination_rows SET payload_json = ?1 \
                         WHERE workspace_id = ?2 AND kind = 'distributed-claim-lifecycle-v1' AND row_id = ?3",
                        [updated.as_str(), workspace_id.as_str(), first_claim.as_str()],
                    )
                    .expect("clear source_run_id");
                Ok(())
            })
            .unwrap();
        let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
            &orbit_store::maintenance::task_registry::task_registry_path(
                &owner.pair.wire.owner.base().global_root(),
            ),
        )
        .expect("task registry");
        let events_path = registry
            .find_task_binding(&task)
            .expect("binding query")
            .expect("task binding")
            .canonical_path
            .join(TASK_EVENTS_FILE_NAME);
        let rewritten_events: Vec<String> = std::fs::read_to_string(&events_path)
            .expect("read events")
            .lines()
            .map(|line| {
                let mut row: orbit_types::task::TaskEventRowV2 =
                    serde_json::from_str(line).expect("event row");
                match &mut row.decision {
                    Some(TaskDecision::LandingRepairRequeued(evidence)) => {
                        evidence.producing_run_id = None;
                    }
                    Some(TaskDecision::ClaimCandidateKept(kept)) => {
                        kept.source_run_id = None;
                    }
                    _ => {}
                }
                serde_json::to_string(&row).expect("encode event row")
            })
            .collect();
        std::fs::write(&events_path, format!("{}\n", rewritten_events.join("\n")))
            .expect("rewrite events without producer");

        let (raw_before, history_before) = show_history_via_tool(&owner.pair.wire.owner, &task);
        let raw_requeue = raw_before
            .iter()
            .rev()
            .find(|entry| entry["event"] == LANDING_REPAIR_REQUEUED_EVENT)
            .expect("raw requeue entry");
        assert!(
            raw_requeue["decision"].get("producing_run_id").is_none(),
            "missing producer must stay absent on landing_repair_requeued: {raw_requeue}"
        );
        let raw_kept = raw_before
            .iter()
            .rev()
            .find(|entry| entry["event"] == CLAIM_CANDIDATE_KEPT_EVENT)
            .expect("raw kept entry");
        assert!(
            raw_kept["decision"].get("source_run_id").is_none(),
            "missing producer must stay absent on claim_candidate_kept: {raw_kept}"
        );
        assert_eq!(
            correlate_landing_repairs(&history_before)[0].status,
            LandingRepairLinkStatus::Queued
        );

        // Resume the kept candidate on a claimed repair leaf: source_run_id must
        // stay absent (never `"an earlier claim"`) and the link stays incomplete.
        let repair_leaf = owner.handed_off_leaf(|checkout, resumed| {
            assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
            assert_eq!(resumed["repair"]["trigger"], "landing", "{resumed}");
            assert!(
                resumed["source_run_id"].is_null(),
                "missing producer stays null in resume output: {resumed}"
            );
            assert_eq!(std::fs::read_to_string(checkout.join(FILE)).unwrap(), FIRST);
            "Outcome: success\nRepaired candidate with missing producer."
        });
        let (raw_after, history_after) = show_history_via_tool(&owner.pair.wire.owner, &task);
        let raw_resume = raw_after
            .iter()
            .rev()
            .find(|entry| entry["event"] == CANDIDATE_RESUME_EVENT)
            .expect("raw resume entry");
        assert!(
            raw_resume["decision"].get("source_run_id").is_none(),
            "missing producer must stay absent on candidate_resume (never placeholder): {raw_resume}"
        );
        let resume = CandidateResumeDecision::from_entry(
            history_after
                .iter()
                .rev()
                .find(|entry| entry.event == CANDIDATE_RESUME_EVENT)
                .unwrap(),
        )
        .expect("typed candidate_resume");
        assert_eq!(resume.run_id.as_deref(), Some(repair_leaf.as_str()));
        assert_eq!(resume.source_run_id, None);
        assert_eq!(resume.source_head_sha, kept_sha);
        assert_eq!(
            resume.source_handoff_id.as_deref(),
            Some(requeued_handoff.as_str())
        );

        let links = correlate_landing_repairs(&history_after);
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].status,
            LandingRepairLinkStatus::IncompleteMissingProducer
        );
        assert_eq!(links[0].requeue.producing_run_id, None);
        assert_eq!(
            links[0].repair_run_id.as_deref(),
            Some(repair_leaf.as_str())
        );
        assert!(
            !links[0].is_complete_link(),
            "missing producer must never imply a completed link"
        );
    }
}

/// Actual pre-change serialized `events.jsonl` history entries (no `decision`
/// field on `claim_candidate_kept`, `landing_repair_requeued`, or
/// `candidate_resume`) remain readable through `orbit.task.show` without
/// inventing identifiers or fabricating links.
fn pre_change_serialized_history_fixture_reads_without_invented_identifiers() {
    let owner = OwnerLocal::new();
    let legacy_task = owner.pair.tasks[0].clone();
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(
            &owner.pair.wire.owner.base().global_root(),
        ),
    )
    .expect("task registry");
    let events_path = registry
        .find_task_binding(&legacy_task)
        .expect("binding query")
        .expect("task binding")
        .canonical_path
        .join(TASK_EVENTS_FILE_NAME);

    // Exact pre-change JSONL serialization written before typed decisions existed.
    let pre_change_jsonl = concat!(
        r#"{"schema_version":1,"event_id":"EV-0001","at":"2026-12-01T10:00:00Z","by":"human:daniel","type":"created","note":null,"to_status":"backlog"}"#,
        "\n",
        r#"{"schema_version":1,"event_id":"EV-0002","at":"2026-12-01T10:05:00Z","by":"hm_owner","type":"claim_candidate_kept","note":"kept candidate 1111111111111111111111111111111111111111 on orbit/legacy-fix, pull request #42; run jrun-20261201-1001-c1 on hm_owner; the task's next run continues it unless the task's spec changes or an operator discards it"}"#,
        "\n",
        r#"{"schema_version":1,"event_id":"EV-0003","at":"2026-12-01T10:05:00Z","by":"owner-landing","type":"landing_repair_requeued","note":"required check `CI / test` failed on pull request #42, classified `candidate`; the claim ends and the task returns to the backlog, where its next run repairs this candidate and publishes it again (landing repair 1 of 2)","from_status":"review","to_status":"backlog"}"#,
        "\n",
        r#"{"schema_version":1,"event_id":"EV-0004","at":"2026-12-01T10:10:00Z","by":"system","type":"candidate_resume","note":"resumed_repaired: run=jrun-20261201-1009-c2, claim=claim-legacy-1, machine=hm_owner, source_run=jrun-20261201-1001-c1, source_branch=orbit/legacy-fix, source_sha=1111111111111111111111111111111111111111; repair trigger: landing"}"#,
        "\n",
    );
    std::fs::write(&events_path, pre_change_jsonl).expect("write pre-change fixture");

    let (raw, history) = show_history_via_tool(&owner.pair.wire.owner, &legacy_task);
    assert_eq!(history.len(), 4, "{raw:#?}");
    assert_eq!(history[1].event, CLAIM_CANDIDATE_KEPT_EVENT);
    assert_eq!(history[2].event, LANDING_REPAIR_REQUEUED_EVENT);
    assert_eq!(history[3].event, CANDIDATE_RESUME_EVENT);
    for (entry, raw_entry) in history.iter().zip(raw.iter()) {
        assert_eq!(
            entry.decision, None,
            "pre-change entry must not invent a typed decision: {entry:?}"
        );
        assert!(
            raw_entry.get("decision").is_none(),
            "pre-change JSON history entry must omit decision: {raw_entry}"
        );
        assert!(
            LandingRepairEvidence::requeued_from_entry(entry).is_none()
                && ClaimCandidateKept::from_entry(entry).is_none()
                && CandidateResumeDecision::from_entry(entry).is_none(),
            "typed readers must not invent identifiers from legacy prose notes"
        );
    }
    assert!(
        history[1]
            .note
            .as_deref()
            .is_some_and(|note| note.contains("1111111111111111111111111111111111111111")),
        "legacy prose notes remain readable"
    );
    assert!(
        correlate_landing_repairs(&history).is_empty(),
        "legacy note-only history must not fabricate typed links"
    );
}

crate::scenario_table!(
    landing_repair_history_evidence_scenarios,
    owner_resume_redaction_and_workspace_checks,
    negative_cases_never_imply_completed_link,
    pre_change_serialized_history_fixture_reads_without_invented_identifiers,
    claimed_resume_recovers_after_transient_and_outcome_unknown_history_write_errors,
    claimed_resume_recovery_refuses_stale_authority_and_dirty_checkout,
    claimed_resume_recovers_when_attributes_cannot_normalize_checkout
);
