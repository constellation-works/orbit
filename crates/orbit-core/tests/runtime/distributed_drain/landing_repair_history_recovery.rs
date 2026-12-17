//! Recovery of claimed `candidate_resume` after transient or outcome-unknown
//! owner history write errors.

use orbit_common::{ClaimRefusalKind, RemoteToolCode};
use orbit_types::task::{
    CANDIDATE_RESUME_EVENT, CandidateResumeDecision, CandidateResumeOutcome,
    CandidateResumeTrigger, LandingRepairLinkStatus, TaskHistoryEntry, correlate_landing_repairs,
};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::show_history_via_tool;
use crate::distributed_drain::landing_repair::*;
use crate::distributed_drain::*;

#[derive(Clone, Copy)]
enum ResumeWriteFault {
    TransientLockBusy,
    LostReplyAfterCommit,
}

/// Owner coordinator that injects a single deterministic fault on the
/// `candidate_resume` owner history write (`_worker_update.candidate_resume`).
struct FaultyResumeOwner {
    inner: ToSelf,
    fault: Mutex<Option<ResumeWriteFault>>,
    resume_writes: AtomicUsize,
}

impl FaultyResumeOwner {
    fn new(owner: Run, fault: Option<ResumeWriteFault>) -> Arc<Self> {
        Arc::new(Self {
            inner: ToSelf(owner),
            fault: Mutex::new(fault),
            resume_writes: AtomicUsize::new(0),
        })
    }

    fn resume_write_count(&self) -> usize {
        self.resume_writes.load(Ordering::SeqCst)
    }
}

impl OwnerCoordinator for FaultyResumeOwner {
    fn call(
        &self,
        name: &str,
        input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let is_resume_write = name == "orbit.task.update"
            && input.pointer("/_worker_update/candidate_resume").is_some();
        if is_resume_write {
            self.resume_writes.fetch_add(1, Ordering::SeqCst);
            let next_fault = self.fault.lock().unwrap().take();
            match next_fault {
                Some(ResumeWriteFault::TransientLockBusy) => {
                    return Err(OrbitError::RemoteTool {
                        code: RemoteToolCode::LockBusy,
                        message: "owner store lock busy during candidate_resume".into(),
                        payload: json!({"code": "lock_busy"}),
                    });
                }
                Some(ResumeWriteFault::LostReplyAfterCommit) => {
                    let _committed = self.inner.call(name, input, session)?;
                    return Err(OrbitError::UnreachableDestination(
                        "owner reply lost after candidate_resume commit".into(),
                    ));
                }
                None => {}
            }
        }
        self.inner.call(name, input, session)
    }
}

fn bound_with_coordinator(
    owner: &OwnerLocal,
    leaf: &str,
    coordinator: Arc<dyn OwnerCoordinator>,
) -> Run {
    let invocation = owner
        .bound(leaf)
        .claim_owner()
        .expect("worker binding")
        .binding()
        .clone();
    orbit_core::runtime::with_worker_invocation(
        owner.pair.follower.clone(),
        invocation,
        coordinator,
    )
    .unwrap()
}

fn try_engine_action(host: &Run, action: &str, input: &Value) -> Result<Value, OrbitError> {
    orbit_engine::execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(host),
        action,
        &json!({}),
        input,
        false,
        &Default::default(),
        None,
    )
}

fn setup_claimed_resume_input(
    owner: &OwnerLocal,
    leaf: &str,
    host: &Run,
) -> (Value, Value, PathBuf) {
    let input = owner.leaf_input(leaf);
    let worktree = engine_action(
        host,
        "worktree_setup",
        &json!({
            "job_run_id": leaf,
            "run_id": leaf,
            "task_ids": input["task_ids"],
            "base": input["base_branch"],
            "base_sync": input["base_sync"],
            "landing_mode": input["landing_mode"],
        }),
    );
    let resume_input = json!({
        "job_run_id": worktree["job_run_id"],
        "task_ids": input["task_ids"],
        "workspace_path": worktree["workspace_path"],
        "base_sha": worktree["base_sha"],
        "candidate": input["resume_candidate"],
        "claimed": true,
        "claim_repair": input["claim_repair"],
    });
    let checkout = PathBuf::from(worktree["workspace_path"].as_str().unwrap());
    (worktree, resume_input, checkout)
}

fn run_shipped_resume_step(
    owner: &OwnerLocal,
    leaf: &str,
    job_name: &str,
    host: &Run,
    worktree: Value,
) -> Result<orbit_engine::JobOutcome, orbit_engine::DispatchError> {
    use orbit_engine::activity_job::{V2ActivityCatalog, load_activity_asset, load_job_asset};
    use orbit_engine::{
        V2AuditWriter, execute_job_with_resume, resolve_job_catalog_refs_for_execution,
    };

    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut catalog = V2ActivityCatalog::new();
    for entry in std::fs::read_dir(assets.join("activities")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "yaml") {
            let asset = load_activity_asset(&std::fs::read_to_string(path).unwrap()).unwrap();
            catalog.insert(asset.name, asset.spec);
        }
    }
    let mut job = load_job_asset(
        &std::fs::read_to_string(assets.join("jobs").join(format!("{job_name}.yaml"))).unwrap(),
    )
    .unwrap()
    .spec;
    // Keep only the shipped `worktree` and `resume_candidate` steps.
    job.steps.truncate(2);
    job.steering_gate = None;
    job.final_recovery_activity = None;
    job.failure_activity = None;
    assert_eq!(job.steps[1].id, "resume_candidate");
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    let input = owner.leaf_input(leaf);
    let mut resume = PipelineState::new(leaf.into(), job_name.into(), input.clone());
    resume.record_step(0, JobRunState::Success, Some(worktree), None);
    let audit = V2AuditWriter::with_disk_sinks(
        &owner
            .pair
            .owner_repo
            .join(".orbit/tmp/pipeline-audit")
            .join(leaf),
        host.stored().stores().host_store().clone(),
        host.base().workspace_id().unwrap(),
        leaf,
        "claimed-resume-recovery-fixture",
        Some(&owner.pair.owner_repo),
    )
    .unwrap();
    execute_job_with_resume(
        &job,
        input,
        leaf,
        audit,
        &orbit_core::test_support::EngineHost::new(host),
        Some(&resume),
    )
}

fn resume_events_for_run(
    history: &[TaskHistoryEntry],
    run_id: &str,
) -> Vec<CandidateResumeDecision> {
    history
        .iter()
        .filter(|entry| entry.event == CANDIDATE_RESUME_EVENT)
        .filter_map(CandidateResumeDecision::from_entry)
        .filter(|decision| decision.run_id.as_deref() == Some(run_id))
        .cloned()
        .collect()
}

/// A one-shot transient or outcome-unknown owner history write failure after
/// applying a kept candidate or automatic landing repair recovers on re-entry
/// (and via shipped claimed pipeline retry) without failing on its own dirty
/// checkout, preserves the applied edits/conflict markers and repair outcome,
/// and records the proven resume exactly once.
pub(super) fn claimed_resume_recovers_after_transient_and_outcome_unknown_history_write_errors() {
    // 1. Kept candidate (`claimed_resume`) + transient owner write error: direct re-entry.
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
            orbit_engine::HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / test` failed, classified `candidate`",
                "transient-recovery-sentinel",
            ),
        );

        let leaf = owner.pair.running_leaf(&owner.drain, 1);
        let faulty = FaultyResumeOwner::new(
            owner.pair.wire.owner.clone(),
            Some(ResumeWriteFault::TransientLockBusy),
        );
        let host = bound_with_coordinator(&owner, &leaf, faulty.clone());
        let (_, resume_input, checkout) = setup_claimed_resume_input(&owner, &leaf, &host);

        let err = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect_err("one-shot lock busy fails the first attempt");
        assert!(err.is_lock_busy(), "expected lock busy error, got: {err}");
        assert_eq!(
            std::fs::read_to_string(checkout.join(FILE)).unwrap(),
            FIRST,
            "applied edits must stay preserved in the dirty checkout"
        );
        let (_, history_mid) = show_history_via_tool(&owner.pair.wire.owner, &task);
        assert!(
            resume_events_for_run(&history_mid, &leaf).is_empty(),
            "transient error before commit writes no history entry"
        );

        let recovered = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect("re-entering candidate_resume recovers on its own dirty checkout");
        assert_eq!(recovered["outcome"], "resumed_repaired", "{recovered}");
        assert_eq!(recovered["repair"]["trigger"], "landing", "{recovered}");
        assert_eq!(recovered["source_sha"], kept_sha.as_str(), "{recovered}");
        assert_eq!(
            std::fs::read_to_string(checkout.join(FILE)).unwrap(),
            FIRST,
            "recovery preserves the applied candidate work"
        );
        assert_eq!(faulty.resume_write_count(), 2);

        let (_, history_after) = show_history_via_tool(&owner.pair.wire.owner, &task);
        let events = resume_events_for_run(&history_after, &leaf);
        assert_eq!(events.len(), 1, "proven resume recorded once: {events:?}");
        assert_eq!(events[0].outcome, CandidateResumeOutcome::ResumedRepaired);
        assert_eq!(
            events[0].repair_trigger,
            Some(CandidateResumeTrigger::Landing)
        );
        assert_eq!(events[0].source_head_sha, kept_sha);
        assert_eq!(
            events[0].source_handoff_id.as_deref(),
            Some(requeued_handoff.as_str())
        );
        let links = correlate_landing_repairs(&history_after);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].status, LandingRepairLinkStatus::Linked);
        assert_eq!(links[0].repair_run_id.as_deref(), Some(leaf.as_str()));
    }

    // 2. Automatic landing repair (`claim_repair_resume` with conflict markers)
    //    + outcome-unknown (lost reply after owner commit): recovery replays
    //    the receipt so the resume is recorded once and preserves the conflict.
    {
        let owner = OwnerLocal::new();
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let first_claim = owner.claim_of(&first);
        let first_candidate = owner.accepted_candidate(&first_claim);
        owner.base_moves(MOVED);
        let _ = owner.land(&task).expect_err("main moved past candidate");
        assert_eq!(owner.claim_phase(&first_claim), "repair_pending");

        let repair_leaf = owner.pair.running_leaf(&owner.drain, 1);
        let faulty = FaultyResumeOwner::new(
            owner.pair.wire.owner.clone(),
            Some(ResumeWriteFault::LostReplyAfterCommit),
        );
        let host = bound_with_coordinator(&owner, &repair_leaf, faulty.clone());
        let (_, resume_input, checkout) = setup_claimed_resume_input(&owner, &repair_leaf, &host);

        let err = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect_err("lost reply after owner commit fails the first attempt");
        assert!(
            matches!(err, OrbitError::UnreachableDestination(_)),
            "expected outcome-unknown transport error, got: {err}"
        );
        let conflicted_before = std::fs::read_to_string(checkout.join(FILE)).unwrap();
        assert!(
            conflicted_before.contains("<<<<<<<")
                && conflicted_before.contains("first();")
                && conflicted_before.contains("base();"),
            "conflict markers must remain preserved: {conflicted_before}"
        );
        let (_, history_mid) = show_history_via_tool(&owner.pair.wire.owner, &task);
        assert_eq!(
            resume_events_for_run(&history_mid, &repair_leaf).len(),
            1,
            "owner already committed the resume before the reply was lost"
        );

        let recovered = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect("re-entering claim_repair_resume recovers after lost reply");
        assert_eq!(recovered["outcome"], "resumed_repaired", "{recovered}");
        assert_eq!(recovered["repair"]["trigger"], "conflict", "{recovered}");
        assert_eq!(recovered["repair"]["conflicting_paths"], json!([FILE]));
        assert_eq!(recovered["source_sha"], first_candidate.as_str());
        assert_eq!(
            std::fs::read_to_string(checkout.join(FILE)).unwrap(),
            conflicted_before,
            "recovery preserves the exact conflict checkout"
        );
        assert_eq!(faulty.resume_write_count(), 2);

        let (_, history_after) = show_history_via_tool(&owner.pair.wire.owner, &task);
        let events = resume_events_for_run(&history_after, &repair_leaf);
        assert_eq!(
            events.len(),
            1,
            "lost-reply replay must not duplicate candidate_resume history: {events:?}"
        );
        assert_eq!(events[0].outcome, CandidateResumeOutcome::ResumedRepaired);
        assert_eq!(
            events[0].repair_trigger,
            Some(CandidateResumeTrigger::Conflict)
        );
        assert!(events[0].landing_repair);
        assert_eq!(events[0].source_head_sha, first_candidate);
    }

    // 3. Both shipped claimed pipelines (`task_claimed_local_pipeline` and
    //    `task_claimed_pr_pipeline`) recover automatically via `resume_candidate`
    //    step retry on transient and outcome-unknown owner write failures.
    for (job_name, fault) in [
        (LOCAL_LEAF_JOB, ResumeWriteFault::TransientLockBusy),
        (LEAF_JOB, ResumeWriteFault::LostReplyAfterCommit),
    ] {
        let owner = OwnerLocal::new();
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let _ = owner.stop_landing(
            &task,
            orbit_engine::HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / test` failed, classified `candidate`",
                "pipeline-retry-sentinel",
            ),
        );

        let leaf = owner.pair.running_leaf(&owner.drain, 1);
        let faulty = FaultyResumeOwner::new(owner.pair.wire.owner.clone(), Some(fault));
        let host = bound_with_coordinator(&owner, &leaf, faulty.clone());
        let (worktree, _, checkout) = setup_claimed_resume_input(&owner, &leaf, &host);

        let outcome = run_shipped_resume_step(&owner, &leaf, job_name, &host, worktree)
            .unwrap_or_else(|error| panic!("{job_name} retries resume_candidate: {error:?}"));
        assert!(outcome.success, "{job_name}: {outcome:#?}");
        assert_eq!(faulty.resume_write_count(), 2, "{job_name}");
        assert_eq!(std::fs::read_to_string(checkout.join(FILE)).unwrap(), FIRST);
        let resumed = &outcome.pipeline["resume_candidate"];
        assert_eq!(
            resumed["outcome"], "resumed_repaired",
            "{job_name}: {resumed}"
        );
        assert_eq!(
            resumed["repair"]["trigger"], "landing",
            "{job_name}: {resumed}"
        );
        let (_, history_after) = show_history_via_tool(&owner.pair.wire.owner, &task);
        assert_eq!(
            resume_events_for_run(&history_after, &leaf).len(),
            1,
            "{job_name}: proven resume recorded once"
        );
    }
}

/// Recovery refuses stale claim authority (even after a lost reply whose
/// receipt already exists on the owner), refuses mismatched task/run/workspace
/// bindings without retrying in the shipped pipeline, and still fails closed
/// on an unrelated dirty modification to the checkout.
pub(super) fn claimed_resume_recovery_refuses_stale_authority_and_dirty_checkout() {
    // 1. Stale claim after a lost reply: receipt replay must still refuse
    //    once the claim is no longer active/running, and the shipped step must
    //    fail fast without retrying.
    {
        let owner = OwnerLocal::new();
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let _ = owner.stop_landing(
            &task,
            orbit_engine::HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / test` failed, classified `candidate`",
                "stale-after-lost-reply",
            ),
        );

        let leaf = owner.pair.running_leaf(&owner.drain, 1);
        let repair_claim = owner.claim_of(&leaf);
        let faulty = FaultyResumeOwner::new(
            owner.pair.wire.owner.clone(),
            Some(ResumeWriteFault::LostReplyAfterCommit),
        );
        let host = bound_with_coordinator(&owner, &leaf, faulty.clone());
        let (worktree, resume_input, _) = setup_claimed_resume_input(&owner, &leaf, &host);

        let _ = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect_err("lost reply after commit fails attempt 1");
        assert_eq!(faulty.resume_write_count(), 1);

        // Settle/release the claim on the owner so it is now stale.
        let settlement = ClaimMutation::Release(ClaimEvidence {
            summary: Some("claim released before resume retry".into()),
            ..ClaimEvidence::default()
        });
        owner
            .pair
            .wire
            .call(
                "",
                "orbit.drain.claim.settle",
                json!({"claim_id": repair_claim, "run_id": leaf, "settlement": settlement}),
            )
            .expect("release claim on owner");

        let stale = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect_err("stale claim must remain refused on lost-reply receipt replay");
        assert_eq!(
            stale.claim_refusal(),
            Some(ClaimRefusalKind::StaleClaim),
            "expected stale_claim refusal, got: {stale:?}"
        );
        assert_eq!(faulty.resume_write_count(), 2);

        // Shipped pipeline step must treat stale_claim as non-retryable (1 call).
        let step_err = run_shipped_resume_step(&owner, &leaf, LOCAL_LEAF_JOB, &host, worktree)
            .expect_err("shipped pipeline must refuse stale claim");
        assert!(
            step_err.is_non_retryable(),
            "stale claim authority error must not retry: {step_err:?}"
        );
        assert_eq!(
            faulty.resume_write_count(),
            3,
            "shipped step must fail fast in one attempt rather than retrying stale_claim"
        );
    }

    // 2. Mismatched claim authority (task_id, run_id, owner_workspace_id) stays refused.
    {
        let owner = OwnerLocal::new();
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let _ = owner.stop_landing(
            &task,
            orbit_engine::HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / test` failed, classified `candidate`",
                "mismatched-authority",
            ),
        );

        let leaf = owner.pair.running_leaf(&owner.drain, 1);
        let faulty = FaultyResumeOwner::new(
            owner.pair.wire.owner.clone(),
            Some(ResumeWriteFault::TransientLockBusy),
        );
        let host = bound_with_coordinator(&owner, &leaf, faulty.clone());
        let (_, resume_input, _) = setup_claimed_resume_input(&owner, &leaf, &host);

        let _ = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect_err("transient failure leaves pending record");

        let base_binding = host
            .claim_owner()
            .expect("worker binding")
            .binding()
            .clone();

        let mut wrong_task_binding = base_binding.clone();
        wrong_task_binding.task_id = "ORB-OTHER".to_string();
        let wrong_task_host = owner.bound_as(wrong_task_binding);
        let err = try_engine_action(&wrong_task_host, "candidate_resume", &resume_input)
            .expect_err("mismatched task binding must be refused");
        assert!(
            matches!(err, OrbitError::PolicyDenied(_))
                && err.to_string().contains("worker task binding mismatch"),
            "unexpected error for wrong task binding: {err}"
        );

        let mut wrong_run_binding = base_binding.clone();
        wrong_run_binding.bound_run_id = "jrun-other".to_string();
        let wrong_run_host = owner.bound_as(wrong_run_binding);
        let err = try_engine_action(&wrong_run_host, "candidate_resume", &resume_input)
            .expect_err("mismatched run binding must be refused");
        assert!(
            matches!(err, OrbitError::PolicyDenied(_))
                && err.to_string().contains("worker run binding mismatch"),
            "unexpected error for wrong run binding: {err}"
        );

        let mut wrong_ws_binding = base_binding;
        wrong_ws_binding.owner_workspace_id = "ws_other_workspace".to_string();
        let wrong_ws_host = owner.bound_as(wrong_ws_binding);
        let err = try_engine_action(&wrong_ws_host, "candidate_resume", &resume_input)
            .expect_err("mismatched owner workspace must be refused");
        assert!(
            matches!(err, OrbitError::PolicyDenied(_))
                && err
                    .to_string()
                    .contains("worker owner destination mismatch"),
            "unexpected error for wrong workspace binding: {err}"
        );
    }

    // 3. Unrelated dirty edit after apply breaks pending verification and
    //    still triggers the clean-checkout refusal.
    {
        let owner = OwnerLocal::new();
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let _ = owner.stop_landing(
            &task,
            orbit_engine::HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / test` failed, classified `candidate`",
                "unrelated-dirty-edit",
            ),
        );

        let leaf = owner.pair.running_leaf(&owner.drain, 1);
        let faulty = FaultyResumeOwner::new(
            owner.pair.wire.owner.clone(),
            Some(ResumeWriteFault::TransientLockBusy),
        );
        let host = bound_with_coordinator(&owner, &leaf, faulty.clone());
        let (_, resume_input, checkout) = setup_claimed_resume_input(&owner, &leaf, &host);

        let _ = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect_err("transient failure leaves pending record");
        // Mutate the checkout outside candidate_resume before retrying.
        std::fs::write(checkout.join(FILE), format!("{FIRST}// unrelated edit\n")).unwrap();

        let err = try_engine_action(&host, "candidate_resume", &resume_input)
            .expect_err("externally modified dirty checkout must remain refused");
        assert!(
            err.to_string().contains("is not a clean checkout of base"),
            "expected clean-checkout refusal on unrelated edit, got: {err}"
        );
    }
}

/// A newly applied encoding attribute must not prevent recording and replaying
/// the claimed resume, and an unrelated edit must still prevent reuse.
pub(super) fn claimed_resume_recovers_when_attributes_cannot_normalize_checkout() {
    for dirty in [false, true] {
        let owner = OwnerLocal::new();
        std::fs::write(owner.pair.owner_repo.join("legacy.txt"), b"odd").unwrap();
        git(&owner.pair.owner_repo, &["add", "legacy.txt"]);
        git(&owner.pair.owner_repo, &["commit", "-qm", "legacy base"]);
        let first = owner.handed_off_leaf(|checkout, _| {
            std::fs::write(checkout.join(FILE), FIRST).unwrap();
            std::fs::write(
                checkout.join(".gitattributes"),
                "legacy.txt working-tree-encoding=UTF-16LE\n",
            )
            .unwrap();
            "Outcome: success\nImplemented the first change."
        });
        let task = owner.pair.claimed_task(&first);
        let _ = owner.stop_landing(
            &task,
            orbit_engine::HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(
                "required check `CI / test` failed, classified `candidate`",
                "encoding-recovery",
            ),
        );
        let leaf = owner.pair.running_leaf(&owner.drain, 1);
        let faulty = FaultyResumeOwner::new(
            owner.pair.wire.owner.clone(),
            Some(ResumeWriteFault::LostReplyAfterCommit),
        );
        let host = bound_with_coordinator(&owner, &leaf, faulty.clone());
        let (_, input, checkout) = setup_claimed_resume_input(&owner, &leaf, &host);
        let error = try_engine_action(&host, "candidate_resume", &input)
            .expect_err("lost reply after owner commit");
        assert!(
            matches!(error, OrbitError::UnreachableDestination(_)),
            "{error:?}"
        );
        // Reproduce the old pending snapshot independently of the real index.
        let index_dir = tempfile::tempdir().unwrap();
        let scratch_index = index_dir.path().join("index");
        let read_tree = std::process::Command::new("git")
            .current_dir(&checkout)
            .env("GIT_INDEX_FILE", &scratch_index)
            .args(["read-tree", "HEAD"])
            .output()
            .unwrap();
        assert!(read_tree.status.success());
        let add = std::process::Command::new("git")
            .current_dir(&checkout)
            .env("GIT_INDEX_FILE", &scratch_index)
            .args(["add", "--all", "--", "."])
            .output()
            .unwrap();
        assert!(!add.status.success(), "scratch normalization should fail");
        assert!(String::from_utf8_lossy(&add.stderr).contains("failed to encode"));
        assert_eq!(std::fs::read(checkout.join("legacy.txt")).unwrap(), b"odd");
        assert_eq!(std::fs::read_to_string(checkout.join(FILE)).unwrap(), FIRST);
        if dirty {
            // Keep the same porcelain status while changing applied bytes.
            std::fs::write(checkout.join(FILE), format!("{FIRST}// user edit\n")).unwrap();
            let error = try_engine_action(&host, "candidate_resume", &input)
                .expect_err("unrelated edit must refuse reuse");
            assert!(
                error.to_string().contains("not a clean checkout"),
                "{error:?}"
            );
        } else {
            let output =
                try_engine_action(&host, "candidate_resume", &input).expect("recover lost reply");
            assert_eq!(output["implement"], true);
            assert_eq!(output["outcome"], "resumed_repaired");
            assert_eq!(output["repair"]["trigger"], "landing");
            assert_eq!(faulty.resume_write_count(), 2);
        }
        let (_, history) = show_history_via_tool(&owner.pair.wire.owner, &task);
        assert_eq!(resume_events_for_run(&history, &leaf).len(), 1);
    }
}
