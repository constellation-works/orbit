//! Real clean-base claim execution and owner settlement, without a provider PR.
//!
//! Scenario bodies only; the shared clean-leaf fixture, stand-in commands
//! and handoff helpers live in `support` (ORB-17794).

mod support;
mod task_artifacts;

use orbit_core::adapter::tool_execution::run_tool;
use orbit_core::app::task;
use orbit_core::test_support::{
    EngineHost, deliver_recorded_pull_settlements, pending_pull_settlements,
};
use orbit_engine::{HostEnvironment, ReviewGate, RunLifecycle};
use orbit_types::workflow::KNOWN_RED_VALIDATION_EVENT;

use super::claimed_review::ToOwner;
use super::*;

pub(crate) use support::*;

/// Blobs a change corrupted, with the bytes to put back.
type Restore = Vec<(PathBuf, Vec<u8>)>;

type Change = fn(&CleanLeaf, &mut TaskHandoff, &mut Restore);

/// One hostile change after the leaf's handoff: whether its task is a tagged
/// review, the refusal the owner must name (any, when empty) and the change. A
/// change pushes a corrupted blob's bytes to restore once the refusal is asserted.
struct Hostile {
    case: &'static str,
    tagged: bool,
    names: &'static str,
    change: Change,
}

/// A clean-base NoDiff handoff replays the gate the implementer's sandbox
/// deferred, even when only `review.baseline_commands` names it, and attaches
/// its log beside the required command's. Before, only the required commands
/// ran and the deferral was silently dropped [ORB-15287].
#[derive(Clone, Copy, Debug)]
enum BaselineReplay {
    Deferred,
    NoDeferral,
    StillDeferred,
    NoTests,
}

impl CleanLeaf {
    fn owner(&self) -> &Run {
        &self.pair.wire.owner
    }

    /// The owner's stored copy of one artifact of this leaf's task.
    fn owner_artifact(&self, path: &str) -> TaskArtifact {
        task::get_task_artifact(self.owner().stored(), &self.task, path)
            .unwrap()
            .unwrap()
    }

    fn owner_json(&self, path: &str) -> Value {
        serde_json::from_slice(&self.owner_artifact(path).content).unwrap()
    }

    /// The owner's task history entries of one event.
    fn history_events(&self, event: &str) -> Vec<Value> {
        let task = self.pair.owner_task(&self.task);
        let events = task["history"].as_array().unwrap();
        events
            .iter()
            .filter(|e| e["event"] == event)
            .cloned()
            .collect()
    }

    fn assert_not_accepted(&self, handoff: &TaskHandoff, case: &str) {
        let accepted = orbit_core::app::review::accepted_task_handoff(
            self.owner().stored(),
            &handoff.claim_id,
        );
        assert!(
            accepted.is_err(),
            "{case}: the handoff must not be journaled as accepted"
        );
    }

    /// A refused settlement leaves the task in progress, unaccepted and unblocked.
    fn assert_unsettled(&self, handoff: &TaskHandoff, case: &str) {
        self.assert_status("in-progress");
        self.assert_not_accepted(handoff, case);
        self.assert_no_blocked();
    }

    /// Edit the pinned NoDiff checkpoint and re-pin its digest on the handoff.
    fn rewrite_checkpoint(&self, handoff: &mut TaskHandoff, edit: impl FnOnce(&mut Value)) {
        let evidence = no_diff_evidence(handoff);
        let mut checkpoint = self.owner_json(&evidence.path);
        edit(&mut checkpoint);
        self.attach(&evidence.path, checkpoint.clone());
        evidence.sha256 = sha256_hex(serde_json::to_vec(&checkpoint).unwrap());
    }

    /// The owner's accepted validation logs for a handoff, parsed.
    fn owner_logs(&self, handoff: &TaskHandoff) -> Vec<HandoffValidationLog> {
        let logs = handoff.validation.iter();
        logs.map(|log| serde_json::from_slice(&self.owner_artifact(&log.path).content).unwrap())
            .collect()
    }
}

fn assert_settles_to_review(fixture: &CleanLeaf, handoff: &TaskHandoff, case: &str) {
    let settled = fixture
        .settle(handoff)
        .unwrap_or_else(|error| panic!("{case}: owner refused handoff: {error}"));
    assert_eq!(settled["status"], "review", "{case}: {settled}");
}

/// The error a refused call returns, after checking that it names `needle`.
#[track_caller]
fn refused<T: std::fmt::Debug>(
    result: Result<T, OrbitError>,
    needle: &str,
    case: &str,
) -> OrbitError {
    let error = result.expect_err(case);
    assert!(error.to_string().contains(needle), "{case}: {error}");
    error
}

fn add_regression_culprit(fixture: &CleanLeaf, title: &str, description: &str) -> String {
    run_tool(
        &fixture.pair.wire.owner,
        "orbit.task.add",
        json!({
            "title": title, "description": description,
            "complexity": "low", "model": "codex",
            "workspace": fixture.pair.owner_repo.to_string_lossy(),
        }),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn unfiled_findings(fixture: &CleanLeaf) -> Value {
    let attached = run_tool(
        &fixture.pair.wire.owner,
        "orbit.task.artifact.get",
        json!({"id": fixture.task, "path": "unfiled-findings.json"}),
    )
    .expect("the handoff attaches the unfiled findings");
    serde_json::from_str(attached["content"].as_str().unwrap()).unwrap()
}

fn clean_leaf_for_tag(tagged: bool) -> CleanLeaf {
    if tagged {
        CleanLeaf::review_only("done")
    } else {
        CleanLeaf::new(false, "done")
    }
}

/// The pinned NoDiff checkpoint of a handoff.
fn no_diff_evidence(handoff: &mut TaskHandoff) -> &mut HandoffArtifactRef {
    let HandoffDelivery::NoDiff { evidence } = &mut handoff.candidate.delivery else {
        panic!("NoDiff")
    };
    evidence
}

/// A passing-shaped validation log bound to the handoff's claim and run.
fn validation_log_for(
    handoff: &TaskHandoff,
    command: String,
    exit_code: i32,
    output: &str,
) -> HandoffValidationLog {
    HandoffValidationLog {
        schema_version: 1,
        workspace_id: handoff.workspace_id.clone(),
        task_id: handoff.task_id.clone(),
        claim_id: handoff.claim_id.clone(),
        machine_id: handoff.machine_id.clone(),
        run_id: handoff.run_id.clone(),
        candidate: handoff.candidate.clone(),
        tested_head: handoff.candidate.candidate.commit.clone(),
        command,
        exit_code,
        output: output.into(),
        known_red: None,
        flaky: None,
    }
}

/// Settle a handoff through the owner's public settle tool as the follower.
fn settle_as_follower(owner: &Run, handoff: &TaskHandoff, leaf: &str) -> Result<Value, OrbitError> {
    EngineHost::new(owner).run_tool_with_context(
        "orbit.drain.claim.settle",
        json!({
            "claim_id": handoff.claim_id, "run_id": leaf,
            "settlement": ClaimMutation::AcceptHandoff(handoff.clone()),
        }),
        ToolContext {
            session_context: ToolSessionContext {
                caller_machine_id: Some(FOLLOWER.into()),
                process_machine_id: Some(OWNER.into()),
                transport: Some(McpTransport::SshMcp),
                effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                ..ToolSessionContext::default()
            },
            ..ToolContext::default()
        },
    )
}

fn verified_no_diff_and_already_satisfied_base_complete_without_a_pr() {
    for (already_landed, job) in [
        (false, "task_claimed_pr_pipeline"),
        (true, "task_claimed_pr_pipeline"),
        (false, "task_claimed_local_pipeline"),
    ] {
        let unrelated = if job == "task_claimed_pr_pipeline" {
            CleanLeaf::large_unrelated_evidence()
        } else {
            Vec::new()
        };
        let fixture = CleanLeaf::with_evidence(already_landed, "done", &unrelated);
        if !unrelated.is_empty() {
            fixture.assert_bulk_evidence_exceeds_ceiling();
        }
        let handoff = fixture.run_clean_pipeline(job);
        fixture.assert_named_reads_and_retained_evidence(&unrelated);
        fixture.settle_review(&handoff);
        let landed = fixture.land(&handoff);
        assert_eq!(landed["evidence"]["external_merge"], false, "{landed}");
        fixture.assert_status("done");
        assert_eq!(
            git(&fixture.pair.owner_repo, &["rev-parse", "main"]).trim(),
            fixture.base
        );
        fixture.assert_no_blocked();
        let replay = fixture.settle(&handoff).unwrap();
        assert_eq!(
            replay["status"], "review",
            "journal replays acceptance without repeating completion"
        );
        fixture.assert_status("done");
    }
}

/// The full-code-review chore shape: a `no-diff-expected` task the follower
/// claims, whose leaf files findings on the owner through the claimed-owner
/// broker and hands off `NoDiff`, with no PR [ORB-14474].
fn a_follower_claims_no_diff_expected_work_files_findings_and_completes_without_a_pr() {
    let fixture = CleanLeaf::tagged("done");
    let owner_task = fixture.pair.owner_task(&fixture.task);
    assert!(
        owner_task["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tag| tag == orbit_types::task::NO_DIFF_EXPECTED_TAG),
        "{owner_task:#}"
    );

    let filed = run_tool(
        &fixture.bound,
        "orbit.task.add",
        json!({
            "title": "Finding from the review chore",
            "description": "Found while reviewing the crate.",
            "complexity": "low", "model": "codex",
            "relations": [{"type": "spawned_from", "target": fixture.task}],
        }),
    )
    .expect("a claimed no-diff leaf files a finding on the owner");
    let id = filed["id"].as_str().expect("the new task's id");
    let prefix = |id: &str| id.split('-').next().unwrap().to_string();
    assert_eq!(prefix(id), prefix(&fixture.task), "owner prefix: {filed}");
    let stored = fixture.pair.owner_task(id);
    assert_eq!(stored["id"], id, "the owner holds the filed task: {stored}");

    let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
    fixture
        .settle(&handoff)
        .expect("owner independently verifies the report");
    fixture.land(&handoff);
    fixture.assert_status("done");
    fixture.assert_no_blocked();
}

/// [ORB-15962] A claimed review's coverage, put through the worker's own
/// artifact route, is stamped by the owner with the claim, follower and bound
/// run it authenticated. After the no-diff landing settles that claim and its
/// mutation receipts are gone, the owner still accepts exactly those bytes
/// for the frozen batch naming the task, though its store has no record of
/// the follower's run. A witness naming any other claim, machine or run, a
/// late put from the landed claim, and bytes the witness does not cover are
/// all refused. Before, the claimed route stored no witness, so the batch
/// stayed owed as `unauthorized_submitter`.
#[test]
fn claimed_coverage_is_authenticated_by_the_owners_claim_journal_after_landing() {
    use orbit_types::workflow::automation::{
        COVERAGE_ARTIFACT, ClaimedSubmission, EVIDENCE_AUTHORITY_ARTIFACT, EvidenceSubmission,
        ExaminationCheck, evidence_template,
    };

    if !isolated(
        module_path!(),
        "claimed_coverage_is_authenticated_by_the_owners_claim_journal_after_landing",
    ) {
        return;
    }
    let fixture = CleanLeaf::review_only("done");
    let owner = fixture.owner();
    let attempt = reviewed_batch(&fixture);
    let mut coverage = evidence_template(&attempt);
    coverage.examination_complete = true;
    coverage.checks = vec![ExaminationCheck {
        subject: "src/reviewed.rs".into(),
        method: "read the delivery diff".into(),
        observation: "adds one empty function".into(),
    }];
    coverage.delivery_examinations[0].examined_paths = vec!["src/reviewed.rs".into()];
    coverage.delivery_examinations[0].rationale =
        "The delivery adds an empty function that nothing calls yet.".into();
    fixture.attach(COVERAGE_ARTIFACT, serde_json::to_value(&coverage).unwrap());
    let refused_witness = EngineHost::new(&fixture.bound)
        .attach_claim_validation_log(EVIDENCE_AUTHORITY_ARTIFACT, b"{}".to_vec());
    refused(
        refused_witness,
        "reserved",
        "a worker cannot write the owner's witness",
    );

    let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
    fixture.settle(&handoff).expect("the owner accepts it");
    fixture.land(&handoff);
    fixture.assert_status("done");
    admit(owner, &attempt);

    let bytes = fixture.owner_artifact(COVERAGE_ARTIFACT).content;
    let witness_bytes = fixture.owner_artifact(EVIDENCE_AUTHORITY_ARTIFACT).content;
    let witness: EvidenceSubmission = serde_json::from_slice(&witness_bytes).unwrap();
    assert_eq!(
        witness,
        EvidenceSubmission {
            action_id: fixture.task.clone(),
            evidence_digest: sha256_hex(&bytes),
            run_id: fixture.leaf.clone(),
            claim: Some(ClaimedSubmission {
                claim_id: handoff.claim_id.clone(),
                machine_id: FOLLOWER.into(),
            }),
        }
    );

    // Settlement prunes a landed claim's receipts after a week; the proof
    // must not need them, nor the follower's run, which this store lacks.
    let workspace = owner.base().workspace_id().unwrap();
    let pruned = owner
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            Ok(tx
                .connection()
                .execute(
                    "DELETE FROM task_coordination_rows WHERE workspace_id = ?1 AND kind = ?2",
                    [workspace.as_str(), "distributed-claim-mutation-v1"],
                )
                .unwrap())
        })
        .unwrap();
    assert!(pruned > 0, "the claim's mutation receipts existed");
    assert!(orbit_core::app::run::show_job_run(owner, &fixture.leaf).is_err());
    let accepted_coverage =
        || RunLifecycle::accepted_automation_coverage(&EngineHost::new(owner), &fixture.task);
    assert_eq!(accepted_coverage().unwrap(), Some(coverage.clone()));

    let witness_path = find_file(
        &owner.base().paths().global_dir,
        EVIDENCE_AUTHORITY_ARTIFACT,
    )
    .or_else(|| find_file(&owner.base().paths().orbit_dir, EVIDENCE_AUTHORITY_ARTIFACT))
    .expect("the witness file");
    let foreign = |edit: fn(&mut EvidenceSubmission)| {
        let mut forged = witness.clone();
        edit(&mut forged);
        forged
    };
    for (case, forged) in [
        (
            "foreign claim",
            foreign(|w| w.claim.as_mut().unwrap().claim_id = "claim-elsewhere".into()),
        ),
        (
            "foreign machine",
            foreign(|w| w.claim.as_mut().unwrap().machine_id = OWNER.into()),
        ),
        ("stale run", foreign(|w| w.run_id = "jrun-earlier".into())),
        ("unclaimed follower run", foreign(|w| w.claim = None)),
    ] {
        std::fs::write(&witness_path, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert_eq!(accepted_coverage().unwrap(), None, "{case}");
    }
    std::fs::write(&witness_path, &witness_bytes).unwrap();
    assert_eq!(accepted_coverage().unwrap(), Some(coverage.clone()));

    // The landed claim takes no further put, and bytes the owner writes
    // itself carry no claimed witness.
    let mut replaced = coverage.clone();
    replaced.findings = vec!["ORB-1".into()];
    let late = EngineHost::new(&fixture.bound)
        .attach_claim_validation_log(COVERAGE_ARTIFACT, serde_json::to_vec(&replaced).unwrap());
    refused(
        late,
        "stale_claim",
        "a landed claim refuses its worker's put",
    );
    task::update_task_as_human(
        owner,
        &fixture.task,
        orbit_core::app::task::TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact {
                path: COVERAGE_ARTIFACT.into(),
                media_type: "application/json".into(),
                content: serde_json::to_vec(&replaced).unwrap(),
                created_by: None,
            }],
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
    assert_eq!(accepted_coverage().unwrap(), None, "tampered bytes");
}

/// [ORB-15764] A claimed `no-diff-expected` review compiles nothing, as the
/// owner's own pipelines skip `validate` for the tag: its leaf runs no
/// required command and replays no deferred gate on its clean base, and hands
/// off `NoDiff` with no validation logs. The owner accepts, approves and lands
/// that handoff without running them either. The required command here fails
/// whenever it runs, and both it and the gate count every run.
#[test]
fn a_claimed_no_diff_expected_skip_runs_no_validation_and_the_owner_lands_it() {
    use orbit_core::app::review::ExpectedCandidate;

    if !isolated(
        module_path!(),
        "a_claimed_no_diff_expected_skip_runs_no_validation_and_the_owner_lands_it",
    ) {
        return;
    }
    for (job, step, completion) in [
        ("task_claimed_pr_pipeline", "validate_no_diff", "done"),
        ("task_claimed_local_pipeline", "validate", "done"),
        ("task_claimed_pr_pipeline", "validate_no_diff", "review"),
    ] {
        let check = RedCheck::new();
        let unrelated = if completion == "done" && job == "task_claimed_pr_pipeline" {
            CleanLeaf::large_unrelated_evidence()
        } else {
            Vec::new()
        };
        let mut fixture = CleanLeaf::tagged_requiring(completion, &check, &unrelated);
        if !unrelated.is_empty() {
            fixture.assert_bulk_evidence_exceeds_ceiling();
        }
        fixture.hand_off_deferral();
        fixture.attach_coverage();
        let outcome = fixture.execute_clean_pipeline(job).unwrap();
        assert!(outcome.success, "{job}: {outcome:#?}");
        // The same matrix also pins the original ORB-14791 clean-review route.
        fixture.assert_named_reads_and_retained_evidence(&unrelated);
        let committed = &outcome.pipeline["commit"];
        assert_eq!(committed["decision"], "skipped_no_diff_expected", "{job}");
        assert_eq!(committed["base_sha"], fixture.base, "{job}");
        for skipped in ["prepare_branch", "sync_base", "review", "push", "pr_open"] {
            assert!(
                outcome.pipeline.get(skipped).is_none(),
                "{job}: {outcome:#?}"
            );
        }
        let validated = &outcome.pipeline[step];
        assert_eq!(
            validated["decision"], "skipped_no_diff_expected",
            "{job}: {validated:#}"
        );
        assert_eq!(validated["validation"], json!([]), "{job}");
        let ClaimMutation::AcceptHandoff(handoff) =
            fixture.pair.admission(&fixture.leaf).settlement.unwrap()
        else {
            panic!("{job}: typed handoff required")
        };
        assert!(
            matches!(handoff.candidate.delivery, HandoffDelivery::NoDiff { .. }),
            "{job}"
        );
        assert!(handoff.validation.is_empty(), "{job}: {handoff:?}");
        assert!(
            handoff
                .execution_summary
                .contains("no-diff-expected and changed nothing"),
            "{job}: {}",
            handoff.execution_summary
        );

        assert_settles_to_review(&fixture, &handoff, job);
        assert_eq!(fixture.pair.owner_status(&fixture.task), "review", "{job}");
        let artifacts = fixture
            .owner_artifacts()
            .into_iter()
            .map(|artifact| artifact.path)
            .collect::<Vec<_>>();
        assert!(
            artifacts
                .iter()
                .any(|path| path == "automation-coverage.json"),
            "{job}: coverage reaches the owner: {artifacts:?}"
        );
        assert!(
            !artifacts
                .iter()
                .any(|path| path == "already-landed.json" || path == "no-diff.json"),
            "{job}: a review writes no clean-tree report: {artifacts:?}"
        );
        let accepted = fixture.accepted(&handoff);
        if completion == "review" {
            let starts = orbit_core::app::review::landing_start_requests(fixture.owner().stored());
            assert!(starts.unwrap().is_empty(), "{job}");
            orbit_core::app::review::approve_handoff_as_operator(
                fixture.owner(),
                &accepted.handoff_id,
                &ExpectedCandidate {
                    candidate_commit: fixture.base.clone(),
                    base_commit: fixture.base.clone(),
                },
                "operator",
                "approve-no-diff-expected",
            )
            .expect("the operator approves a tagged skip without logs");
        }
        let landed = fixture.land(&handoff);
        assert_eq!(landed["evidence"]["delivery"], "no_diff", "{landed}");
        assert_eq!(
            landed["evidence"]["external_merge"], false,
            "{job}: {landed}"
        );
        assert_eq!(fixture.pair.owner_status(&fixture.task), "done", "{job}");
        assert_eq!(check.runs(), 0, "{job}: no host ran the required command");
        assert_eq!(
            fixture.gate.as_ref().unwrap().runs(),
            0,
            "{job}: no host replayed the deferred gate"
        );
        fixture.assert_no_blocked();
    }
}

/// [ORB-15764] A claim admitted before the owner upgraded can settle after it.
/// Its older leaf still pinned a log per required command for the tagged
/// skip; the upgraded owner accepts that handoff, and still checks each log
/// it carries, so one pinned for another run is refused.
fn an_owner_accepts_a_tagged_skip_that_still_carries_logs_and_checks_them() {
    for forged in [false, true] {
        let check = RedCheck::new();
        let fixture = CleanLeaf::tagged_requiring("done", &check, &[]);
        let mut handoff = fixture.prepare_handoff();
        assert!(handoff.validation.is_empty(), "{handoff:?}");
        let mut log = validation_log_for(&handoff, check.command(), 0, "test suite::broken ... ok");
        if forged {
            log.run_id = "another-run".into();
        }
        let path = format!("validation/{}/0.json", handoff.claim_id);
        let content = serde_json::to_vec(&log).unwrap();
        EngineHost::new(&fixture.bound)
            .attach_claim_validation_log(&path, content.clone())
            .unwrap();
        handoff.validation.push(HandoffArtifactRef {
            path,
            sha256: sha256_hex(&content),
        });
        let settled = fixture.settle(&handoff);
        if forged {
            let needle = "validation must pass for the exact claim/run/candidate/base";
            refused(settled, needle, "a log for another run is refused");
            fixture.assert_status("in-progress");
        } else {
            let settled = settled.expect("the owner accepts the older leaf's logs");
            assert_eq!(settled["status"], "review", "{settled}");
        }
        assert_eq!(check.runs(), 0, "forged={forged}");
        fixture.assert_no_blocked();
    }
}

/// A claimed tagged task hands off `NoDiff` and has no PR route for a change,
/// so a pending diff or a commit of its own is refused by name, before the
/// index is touched [ORB-14791].
fn a_claimed_no_diff_expected_task_that_changed_the_worktree_is_refused() {
    for committed in [false, true] {
        let fixture = CleanLeaf::review_only("done");
        let follower = &fixture.pair.follower_repo;
        std::fs::write(follower.join("src/f0.rs"), "fn reviewed() {}\n").unwrap();
        if committed {
            git(follower, &["commit", "-q", "-am", "Review edits code"]);
        }
        let result = engine_action(&fixture.bound, "git_commit", &fixture.input);
        let error = result.expect_err("changed claim must hold");
        assert!(
            matches!(
                error,
                OrbitError::DeliveryRefused {
                    refusal: orbit_types::workflow::DeliveryRefusal::NoDiffExpectedChanged,
                    ..
                }
            ),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("no-diff-expected") && message.contains("remove the tag"),
            "{message}"
        );
        assert_eq!(
            std::fs::read_to_string(follower.join("src/f0.rs")).unwrap(),
            "fn reviewed() {}\n"
        );
        assert!(
            git(follower, &["diff", "--cached", "--name-only"]).is_empty(),
            "the refusal stages nothing"
        );
        if !committed {
            assert_eq!(git(follower, &["rev-parse", "HEAD"]).trim(), fixture.base);
        }
        fixture.assert_status("in-progress");
        fixture.assert_no_blocked();
    }
}

/// A follower's claimed `delivery-code-review` files each finding on the
/// owner with `regression_from` the task that introduced it, which the owner
/// checks is one of its own tasks, and the owner records the claim and run
/// that filed it. A finding the owner still refuses reaches it as the review
/// task's `unfiled-findings.json`, which the handoff attaches [ORB-14792].
fn a_claimed_delivery_review_files_regression_findings_and_hands_off_the_rest() {
    let mut fixture = CleanLeaf::delivery_review("done");
    let owner = fixture.owner().clone();
    let culprit = add_regression_culprit(
        &fixture,
        "The delivery that introduced the defect",
        "Landed in the reviewed batch.",
    );
    let relations = |culprit: &str| {
        json!([{"type": "spawned_from", "target": fixture.task},
               {"type": "regression_from", "target": culprit}])
    };
    let file = |culprit: &str| {
        run_tool(
            &fixture.bound,
            "orbit.task.add",
            json!({
                "title": "Finding from the delivery review",
                "description": "The culprit delivery broke the invariant.",
                "complexity": "low", "type": "bug", "model": "codex",
                "tags": ["delivery-code-review"], "relations": relations(culprit),
            }),
        )
    };

    let filed = file(&culprit).expect("a claimed review files a regression finding");
    let id = filed["id"].as_str().expect("the finding's id");
    assert_eq!(
        fixture.pair.owner_task(id)["relations"],
        relations(&culprit)
    );
    let binding = fixture
        .bound
        .claim_owner()
        .map(|owner| owner.binding())
        .unwrap()
        .clone();
    assert!(
        task::get_task_comments(owner.stored(), id)
            .unwrap()
            .iter()
            .any(|comment| comment.message.contains(&binding.claim_id)
                && comment.message.contains(&fixture.leaf)),
        "the finding records the claim and run that filed it"
    );

    let before = task::list_tasks(owner.stored()).unwrap().len();
    let prefix = culprit.split('-').next().unwrap();
    let missing = file(&format!("{prefix}-999999")).unwrap_err().to_string();
    assert!(
        missing.contains("not a task in the claimed task's workspace"),
        "a culprit outside the owner's workspace is refused: {missing}"
    );
    assert_eq!(task::list_tasks(owner.stored()).unwrap().len(), before);

    let unfiled = json!([{
        "title": "A finding the owner refused",
        "description": "The owner refused it during the run.",
        "relations": relations(&culprit),
    }]);
    fixture.input["implementation"]["unfiled_findings"] = unfiled.clone();
    let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
    let record = unfiled_findings(&fixture);
    assert_eq!(record["findings"], unfiled, "{record}");
    assert_eq!(record["claim_id"], binding.claim_id);
    assert_eq!(record["run_id"], fixture.leaf);
    assert!(
        handoff.execution_summary.contains("unfiled-findings.json"),
        "the owner's summary points at the attachment: {}",
        handoff.execution_summary
    );
    fixture
        .settle(&handoff)
        .expect("the owner accepts the review's handoff");
}

/// A candidate that was published with plain-string `unfiled_findings` (the
/// implement step now refuses them before delivery) still hands off: each
/// string becomes a finding object that keeps its full text, the entry and
/// the owner's summary say it was normalized, and object entries pass through
/// untouched. A malformed entry that is not a string stays refused, and so
/// does a malformed field other than the findings [ORB-14927].
fn a_published_candidates_string_findings_are_normalized_at_handoff() {
    let mut fixture = CleanLeaf::delivery_review("done");
    let long = format!("{} and on", "A very long first sentence".repeat(8));
    let object = json!({
        "title": "Already structured",
        "description": "Kept as returned.",
        "relations": [{"type": "spawned_from", "target": fixture.task}],
    });
    fixture.input["implementation"]["unfiled_findings"] = json!([
        "The owner refused this. It needs a follow-up on the retry path.",
        object,
        long,
    ]);
    let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
    let record = unfiled_findings(&fixture);
    let findings = record["findings"].as_array().unwrap();
    assert_eq!(findings.len(), 3, "{record}");
    assert_eq!(findings[0]["title"], "The owner refused this.");
    assert_eq!(
        findings[0]["description"],
        "The owner refused this. It needs a follow-up on the retry path.",
        "the full text survives"
    );
    assert_eq!(findings[0]["normalized_from"], "string");
    assert_eq!(findings[1], object, "an object entry is kept verbatim");
    assert_eq!(findings[2]["description"], long);
    assert!(findings[2]["title"].as_str().unwrap().len() <= 120);
    assert_eq!(record["normalized_string_entries"], 2);
    assert!(
        handoff.execution_summary.contains("normalized_from"),
        "the owner's summary records the repair: {}",
        handoff.execution_summary
    );
    fixture
        .settle(&handoff)
        .expect("the owner accepts the normalized handoff");

    for value in [json!([42]), json!(["   "]), json!("not an array")] {
        let mut fixture = CleanLeaf::delivery_review("done");
        fixture.input["implementation"]["unfiled_findings"] = value.clone();
        let handed_off = fixture
            .execute_clean_pipeline("task_claimed_pr_pipeline")
            .is_ok_and(|outcome| outcome.success);
        assert!(!handed_off, "{value} is still refused at handoff");
        fixture.assert_no_handoff();
    }
}

/// A claimed implementer that attributes its task's regression returns the
/// culprit as `regression_from`, since it cannot write the task's relations.
/// The shipped claimed pipeline's handoff carries it, and the owner records
/// the relation when it accepts the handoff, so no operator has to add it
/// before landing. A handoff naming a culprit the owner cannot resolve is
/// refused and records nothing [F2026-10-453]. The ORB-24605 sequence for a
/// claimed already-landed leaf then lands without `already_landed_unverified`
/// once the owner has recorded that relation [ORB-24696].
fn a_claimed_regression_culprit_is_recorded_at_handoff_and_an_already_landed_one_lands() {
    for (already_landed, completion) in [(false, "review"), (true, "done")] {
        let mut fixture = CleanLeaf::new(already_landed, completion);
        let culprit = add_regression_culprit(
            &fixture,
            "The delivery that broke CI",
            "Landed the failing change.",
        );
        fixture.input["implementation"]["regression_from"] = json!([culprit]);
        let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
        let case = format!("already_landed={already_landed}");
        assert_eq!(handoff.regression_from, vec![culprit.clone()], "{case}");
        assert!(
            handoff.execution_summary.contains(&culprit),
            "{case}: the summary names the attributed culprit: {}",
            handoff.execution_summary
        );
        let relations = || fixture.pair.owner_task(&fixture.task)["relations"].clone();

        if !already_landed {
            let prefix = culprit.split('-').next().unwrap();
            let mut unknown = handoff.clone();
            unknown.regression_from = vec![format!("{prefix}-999999")];
            let result = fixture.settle(&unknown);
            refused(result, "regression_from attribution was refused", &case);
            assert_eq!(relations(), json!([]), "{case}");
        }

        fixture.settle_review(&handoff);
        assert_eq!(
            relations(),
            json!([{"type": "regression_from", "target": culprit}]),
            "{case}: the owner records the culprit without an operator write"
        );
        if already_landed {
            let landed = fixture.land(&handoff);
            assert_eq!(landed["evidence"]["external_merge"], false, "{landed}");
            fixture.assert_status("done");
            fixture.assert_no_blocked();
        }
    }
}

fn no_diff_retains_owner_completion_authority() {
    let fixture = CleanLeaf::new(false, "review");
    let handoff = fixture.prepare_handoff();
    fixture.settle(&handoff).unwrap();
    fixture.assert_status("review");
    let starts = orbit_core::app::review::landing_start_requests(fixture.owner().stored());
    assert!(starts.unwrap().is_empty());
    fixture.assert_no_blocked();
}

const fn hostile(case: &'static str, tagged: bool, names: &'static str, change: Change) -> Hostile {
    Hostile {
        case,
        tagged,
        names,
        change,
    }
}

/// A claim-host log of `run_id` over the passing required command.
fn attach_log(fixture: &CleanLeaf, run_id: &str, output: &str) {
    let log = json!({
        "run_id": run_id, "tested_head": fixture.base, "command": CHECK,
        "exit_code": 0, "output": output,
    });
    fixture.attach("implementation-validation.json", log);
}

/// Put 1 MiB + 1 byte through the worker's artifact route and read it back inline.
fn put_oversize(fixture: &CleanLeaf, path: &str) -> Vec<u8> {
    let content = vec![b' '; 1_048_577];
    let host = EngineHost::new(&fixture.bound);
    host.attach_claim_validation_log(path, content.clone())
        .unwrap();
    // Exercise the executor's named inline read too, before owner settlement.
    let read = task::get_task_artifact(fixture.bound.stored(), &fixture.task, path);
    refused(read, "inline read limit", path);
    content
}

fn owner_refuses_changed_no_diff_evidence_base_or_missing_required_checks_without_blocking() {
    let cases = [
        hostile(
            "report",
            false,
            "NoDiff verifier report changed",
            |f, h, _| {
                f.attach(
                    &no_diff_evidence(h).path,
                    json!({"decision": "verified_no_diff"}),
                );
            },
        ),
        hostile("log", false, "", |f, _, _| {
            attach_log(f, &f.leaf, "changed after checkpoint")
        }),
        // An advance is accepted [ORB-15074]; a base the owner's history no
        // longer contains is not, and the refusal names it.
        hostile(
            "rewritten_base",
            false,
            "is not contained in the owner's base",
            |f, _, _| {
                let repo = &f.pair.owner_repo;
                std::fs::write(repo.join("src/f0.rs"), "fn rewritten() {}\n").unwrap();
                git(
                    repo,
                    &["commit", "-q", "-a", "--amend", "-m", "Base rewritten"],
                );
                git(
                    repo,
                    &["push", "-q", "-f", "origin", "HEAD:refs/heads/main"],
                );
            },
        ),
        hostile("required_check", false, "", |_, h, _| h.validation.clear()),
        hostile(
            "missing_log",
            false,
            "missing task artifact missing-validation.json",
            |f, _, _| {
                let mut report = f.owner_json("no-diff.json");
                report["validation"][0]["log_artifact"] = json!("missing-validation.json");
                f.attach("no-diff.json", report);
            },
        ),
        hostile("oversize_log", false, "inline read limit", |f, _, _| {
            put_oversize(f, "implementation-validation.json");
        }),
        hostile(
            "wrong_log_run",
            false,
            "validation log must capture the exact run",
            |f, _, _| {
                attach_log(f, "another-run", "");
            },
        ),
        hostile(
            "missing_checkpoint",
            true,
            "NoDiff verifier report is missing",
            |_, h, _| {
                no_diff_evidence(h).path = "no-diff-handoff/missing.json".into();
            },
        ),
        hostile("wrong_task", true, "this task/run", |f, h, _| {
            f.rewrite_checkpoint(h, |c| c["task_id"] = json!("another-binding"));
        }),
        hostile("wrong_run", true, "this task/run", |f, h, _| {
            f.rewrite_checkpoint(h, |c| c["job_run_id"] = json!("another-binding"));
        }),
        hostile("checkpoint_base", true, "checkpoint's base", |f, h, _| {
            f.rewrite_checkpoint(h, |c| c["base_sha"] = json!("another-binding"));
        }),
        hostile("removed_tag", true, "no-diff-expected", |f, _, _| {
            let global = &f.owner().base().paths().global_dir;
            let path = find_file(global, "task.yaml")
                .or_else(|| find_file(&f.owner().base().paths().orbit_dir, "task.yaml"))
                .unwrap();
            let mut envelope: orbit_types::task::TaskEnvelopeV2 =
                serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(envelope.id, f.task);
            // Hostile persisted state: ordinary active-claim updates cannot
            // remove tags, but the handoff must still recheck their live value.
            envelope.tags.clear();
            std::fs::write(path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
        }),
        hostile(
            "oversize_checkpoint",
            true,
            "inline read limit",
            |f, h, _| {
                let evidence = no_diff_evidence(h);
                evidence.sha256 = sha256_hex(put_oversize(f, &evidence.path));
            },
        ),
        hostile(
            "truncated_checkpoint",
            true,
            "size mismatch",
            |f, h, restore| {
                let path = &no_diff_evidence(h).path;
                let manifest =
                    task::get_task_artifact_manifest(f.owner().stored(), &f.task).unwrap();
                let file = manifest.iter().find(|file| &file.path == path).unwrap();
                // Resolve the selected manifest blob in the disposable owner store.
                let name = Path::new(&file.blob).file_name().unwrap().to_str().unwrap();
                let paths = f.owner().base().paths();
                let blob = find_file(&paths.global_dir, name)
                    .or_else(|| find_file(&paths.orbit_dir, name))
                    .unwrap();
                restore.push((blob.clone(), std::fs::read(&blob).unwrap()));
                std::fs::write(blob, b"{").unwrap();
            },
        ),
        hostile("foreign_path", true, "artifact path", |_, h, _| {
            no_diff_evidence(h).path = "../checkpoint.json".into();
        }),
        // The tag is the only authority a review's skip carries, and the owner's
        // copy of the task holds it: a skip checkpoint pinned for an untagged task
        // is refused at settlement [ORB-14791].
        hostile("untagged_skip", false, "no-diff-expected", |f, h, _| {
            let skip = json!({
                "phase": "commit", "decision": "skipped_no_diff_expected", "committed": false,
                "skipped_no_diff_expected": true, "task_id": f.task,
                "job_run_id": f.leaf, "base_sha": f.base,
            });
            let path = "no-diff-handoff/forged-skip.json";
            f.attach(path, skip.clone());
            let sha256 = sha256_hex(serde_json::to_vec(&skip).unwrap());
            let evidence = HandoffArtifactRef {
                path: path.into(),
                sha256,
            };
            h.candidate.delivery = HandoffDelivery::NoDiff { evidence };
        }),
    ];
    for Hostile {
        case,
        tagged,
        names,
        change,
    } in cases
    {
        let fixture = clean_leaf_for_tag(tagged);
        let mut handoff = fixture.prepare_handoff();
        let mut restore = Vec::new();
        change(&fixture, &mut handoff, &mut restore);
        let error = fixture.settle(&handoff).expect_err(case);
        assert!(
            matches!(
                error,
                OrbitError::PolicyDenied(_)
                    | OrbitError::InvalidInput(_)
                    | OrbitError::Execution(_)
                    | OrbitError::Store(_)
                    | OrbitError::TaskBundleCorrupt { .. }
            ),
            "{case}: {error}"
        );
        assert!(error.to_string().contains(names), "{case}: {error}");
        // Restore exactly the hostile fixture bytes to inspect unchanged
        // lifecycle state; the corruption refusal itself was asserted above.
        for (path, content) in restore {
            std::fs::write(path, content).unwrap();
        }
        fixture.assert_unsettled(&handoff, case);
    }
}

fn claimed_no_diff_requires_a_verifier_checkpoint_and_passing_logs() {
    let fixture = CleanLeaf::new(false, "done");
    let mut input = fixture.input.clone();
    input["skipped_no_diff_expected"] = json!(true);
    let result = engine_action(&fixture.bound, "claim_validate", &input);
    refused(result, "skip flag or tag alone", "skip flag");
    let mut escaped = fixture.input.clone();
    escaped["implementation"]["no_diff_artifacts"][0]["source_path"] = json!("src/f0.rs");
    let result = engine_action(&fixture.bound, "git_commit", &escaped);
    refused(
        result,
        "outside workspace_root",
        "scratch import cannot read other checkout files",
    );
    std::fs::write(
        fixture
            .pair
            .follower_repo
            .join(".orbit/tmp/implementation-validation.json"),
        serde_json::to_vec(&json!({
            "run_id": fixture.leaf, "tested_head": fixture.base, "command": CHECK,
            "exit_code": 1, "output": "failed",
        }))
        .unwrap(),
    )
    .unwrap();
    let result = engine_action(&fixture.bound, "git_commit", &fixture.input);
    refused(result, "validation log", "failed log");
    fixture.assert_status("in-progress");
    let read = |task: &str, path: &str| task::get_task_artifact(fixture.bound.stored(), task, path);
    for path in ["../no-diff.json", "/no-diff.json"] {
        refused(read(&fixture.task, path), "artifact path", path);
    }
    refused(
        read("ORB-99999", "no-diff.json"),
        "worker task binding mismatch",
        "foreign task",
    );
    fixture.evidence_reads.lock().unwrap().clear();
    *fixture.lose_evidence_read.lock().unwrap() = true;
    let error = read(&fixture.task, "no-diff.json").unwrap_err();
    assert!(
        matches!(error, OrbitError::OutcomeUnknown { .. }),
        "{error}"
    );
    assert_eq!(
        fixture.evidence_reads.lock().unwrap().len(),
        1,
        "an unknown artifact read is neither retried nor replaced by bulk or missing evidence"
    );
    assert!(read(&fixture.task, "no-diff.json").unwrap().is_some());
    let mut binding = fixture
        .bound
        .claim_owner()
        .map(|owner| owner.binding())
        .unwrap()
        .clone();
    binding.claim_id = "another-claim".into();
    let result = ToOwner(fixture.owner().clone()).call(
        "orbit.task.artifact.get",
        json!({"id": fixture.task, "path": "no-diff.json", "_worker_read": "artifact"}),
        ToolSessionContext {
            worker_invocation: Some(binding),
            worker_host_call: true,
            ..Default::default()
        },
    );
    refused(result, "stale_claim", "foreign claim");
    fixture.assert_no_blocked();
}

/// The QA-sweep shape that blocked on a follower: a claimed no-diff chore whose
/// `origin/<base>` advances after its run synchronized. `claim_validate` judges
/// the base the run synchronized onto, the handoff records that base rather
/// than the new tip, and the owner accepts and completes it with no operator
/// action, even when the base advances again before landing [ORB-15074].
fn a_claimed_no_diff_chore_completes_after_its_base_advances() {
    for tagged in [false, true] {
        let fixture = clean_leaf_for_tag(tagged);
        if tagged {
            fixture.attach_coverage();
        }
        let tip = fixture.advance_base(1);
        assert_ne!(tip, fixture.base);

        // The shipped pipeline's `validate_no_diff` step is `claim_validate`.
        let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
        assert_eq!(
            handoff.candidate.base.commit, fixture.base,
            "tagged={tagged}"
        );
        assert_eq!(handoff.candidate.candidate, handoff.candidate.base);
        assert_ne!(handoff.candidate.base.commit, tip);
        let settled = fixture
            .settle(&handoff)
            .expect("owner accepts the synchronized base its base still contains");
        assert_eq!(settled["status"], "review", "tagged={tagged}: {settled}");

        let landing_tip = fixture.advance_base(2);
        let landed = fixture.land(&handoff);
        assert_eq!(landed["evidence"]["delivery"], "no_diff", "{landed}");
        fixture.assert_status("done");
        assert_eq!(
            git(&fixture.pair.owner_repo, &["rev-parse", "main"]).trim(),
            landing_tip,
            "a NoDiff landing moves no branch"
        );
        fixture.assert_no_blocked();
    }
}

/// The same advanced base does not excuse a change: a NoDiff leaf whose
/// worktree carries an uncommitted tracked change or an extra commit after its
/// commit verifier ran is refused at `claim_validate`, naming the change, and
/// the task is not blocked [ORB-15074].
fn a_claimed_no_diff_chore_that_changed_its_worktree_is_refused_by_name() {
    for (tagged, committed, action) in [false, true].into_iter().flat_map(|tagged| {
        [false, true].into_iter().flat_map(move |committed| {
            ["claim_validate", "claim_handoff"]
                .into_iter()
                .map(move |action| (tagged, committed, action))
        })
    }) {
        let fixture = clean_leaf_for_tag(tagged);
        let mut input = fixture.validate_input();
        if action == "claim_handoff" {
            let validated = fixture.action("claim_validate", &input);
            for field in ["candidate", "validation", "no_diff_evidence"] {
                input[field] = validated[field].clone();
            }
        }
        fixture.advance_base(1);
        let follower = &fixture.pair.follower_repo;
        std::fs::write(follower.join("src/f0.rs"), "fn reviewed() {}\n").unwrap();
        if committed {
            git(follower, &["commit", "-q", "-am", "Chore edits code"]);
        }
        let error = engine_action(&fixture.bound, action, &input).unwrap_err();
        let named = match (action, committed) {
            ("claim_handoff", true) => "carries commits beyond base",
            ("claim_handoff", false) => "worktree is not clean",
            (_, true) => "Chore edits code",
            (_, false) => "src/f0.rs",
        };
        assert!(
            matches!(
                error,
                OrbitError::PolicyDenied(_) | OrbitError::Execution(_)
            ) && error.to_string().contains(named),
            "{action}: tagged={tagged} committed={committed}: {error}"
        );
        fixture.assert_status("in-progress");
        fixture.assert_no_handoff();
        fixture.assert_no_blocked();
    }
}

fn check_baseline_gate_replay(case: BaselineReplay) {
    use BaselineReplay::*;
    for job in NO_DIFF_ROUTES {
        let mut fixture = CleanLeaf::gated("done");
        let success = matches!(case, Deferred | NoDeferral);
        if success {
            fixture.attach_coverage();
        }
        if !matches!(case, NoDeferral) {
            fixture.hand_off_deferral();
        }
        match case {
            StillDeferred => fixture.gate.as_ref().unwrap().defers(),
            NoTests => fixture.gate.as_ref().unwrap().executes(0),
            _ => {}
        }
        if success {
            let handoff = fixture.run_clean_pipeline(job);
            let gate = fixture.gate.as_ref().unwrap();
            let deferred = matches!(case, Deferred);
            assert_eq!(gate.runs(), usize::from(deferred), "{job}: {case:?}");
            let mut commands = vec![CHECK.to_string()];
            if deferred {
                commands.push(gate.command());
                assert!(
                    matches!(handoff.candidate.delivery, HandoffDelivery::NoDiff { .. }),
                    "{job}: {case:?}: the clean-base checkpoint is preserved"
                );
            }
            assert_eq!(
                fixture.owner_validated_commands(&handoff),
                commands,
                "{job}: {case:?}"
            );
            assert_settles_to_review(&fixture, &handoff, &format!("{job}: {case:?}"));
            fixture.assert_no_blocked();
        } else {
            let refusal = fixture.refused_pipeline(job);
            let environment_failure =
                orbit_types::workflow::is_validation_environment_failure(None, Some(&refusal));
            if matches!(case, StillDeferred) {
                assert!(environment_failure, "{job}: {case:?}: {refusal}");
            } else {
                assert!(
                    !environment_failure && refusal.contains("replayed nothing"),
                    "{job}: {case:?}: a policy denial, not an environment failure: {refusal}"
                );
            }
            assert_eq!(fixture.gate.as_ref().unwrap().runs(), 1, "{job}: {case:?}");
        }
    }
}

fn a_claimed_no_diff_handoff_replays_a_baseline_only_deferred_gate() {
    check_baseline_gate_replay(BaselineReplay::Deferred);
}

fn a_claimed_no_diff_replay_that_still_defers_is_refused() {
    check_baseline_gate_replay(BaselineReplay::StillDeferred);
}

fn a_claimed_no_diff_replay_that_ran_no_tests_is_refused() {
    check_baseline_gate_replay(BaselineReplay::NoTests);
}

/// With nothing handed off, the baseline-only gate stays unrun.
fn a_claimed_no_diff_handoff_without_a_deferral_replays_nothing() {
    check_baseline_gate_replay(BaselineReplay::NoDeferral);
}

/// [ORB-15622] A replica whose `review.baseline_commands` lacks a gate the
/// owner lists accepts its implementer's Seatbelt or Bubblewrap deferral of
/// that gate, because the leaf holds the owner's gates its claim captured, and
/// `claim_validate` replays it. Before, the replica's own empty list refused
/// every such deferral and the leaf ended held.
fn a_replica_lacking_the_owners_baseline_gate_accepts_and_replays_its_deferral() {
    for (job, seatbelt) in NO_DIFF_ROUTES.into_iter().zip([true, false]) {
        let mut fixture = CleanLeaf::gated_on("done", GateOn::OwnerOnly);
        let gate = fixture.gate.as_ref().unwrap().command();
        let replica = EngineHost::new(&fixture.pair.follower);
        assert!(
            HostEnvironment::review_baseline_commands(&replica).is_empty(),
            "{job}: the replica's own configuration names no baseline gate"
        );
        let gates = HostEnvironment::validation_gates(&EngineHost::new(&fixture.bound));
        assert_eq!(
            gates.source,
            orbit_types::workflow::ValidationGateSource::OwnerContract,
            "{job}"
        );
        assert_eq!(gates.gates.baseline_commands, vec![gate.clone()], "{job}");
        let record = fixture.deferral(seatbelt);
        check_deferral(&record, &gates, &fixture.base)
            .unwrap_or_else(|refusal| panic!("{job} seatbelt={seatbelt}: {refusal}"));
        fixture.input["implementation"]["deferred_sandbox_validation"] = record;
        fixture.attach_coverage();
        let handoff = fixture.run_clean_pipeline(job);
        assert_eq!(
            fixture.gate.as_ref().unwrap().runs(),
            1,
            "{job}: replayed once"
        );
        assert_eq!(
            fixture.owner_validated_commands(&handoff),
            vec![CHECK.to_string(), gate],
            "{job}"
        );
        assert_settles_to_review(&fixture, &handoff, job);
    }
}

/// [ORB-15622] The inverse drift: a gate only the replica lists is not one
/// of the owner's, so a deferral of it is refused, and the refusal names the
/// gate list it checked and that it came from the claim's admission contract.
fn a_deferral_of_a_replica_only_gate_is_refused_naming_the_owners_gates() {
    let checked = format!(
        "the gates checked are [`{CHECK}`] from the owner's gates captured in this claim's \
         admission contract"
    );
    for job in NO_DIFF_ROUTES {
        let mut fixture = CleanLeaf::gated_on("done", GateOn::FollowerOnly);
        let gates = HostEnvironment::validation_gates(&EngineHost::new(&fixture.bound));
        let refusal = check_deferral(&fixture.deferral(false), &gates, &fixture.base).unwrap_err();
        assert!(refusal.contains(&checked), "{job}: {refusal}");
        fixture.hand_off_deferral();
        // The policy denial is raised before any command runs, so unlike a
        // replay that ran, it leaves no validation log to point at.
        let refused = fixture.refusal_of(job);
        assert!(refused.contains(&checked), "{job}: {refused}");
        fixture.assert_no_handoff();
        let artifacts = fixture.owner_artifacts();
        assert!(
            artifacts
                .iter()
                .all(|artifact| !artifact.path.starts_with("validation/")),
            "{job}: nothing ran, so nothing is logged"
        );
        fixture.assert_no_blocked();
        assert_eq!(fixture.gate.as_ref().unwrap().runs(), 0, "{job}");
    }
}

/// [ORB-15427] A claimed clean-base leaf whose required command fails only
/// with tests its base fails too hands off a known-red log instead of
/// releasing the claim, and the owner takes none of it on the leaf's word:
/// settling the handoff runs the command on the base on the owner itself.
/// When that run fails the same test, the handoff is accepted and the
/// owner's task history names the test. When it passes, the owner releases
/// the claim instead [ORB-15566], with nothing recorded as known red.
/// [ORB-16432] A macOS leaf's report is not contradicted by a Linux owner: the
/// hosts are different validation environments, so the owner does not run the
/// base, accepts the failures and keeps the leaf's delivery for this attempt.
#[test]
fn a_claimed_known_red_log_is_accepted_only_on_the_owners_own_base_run() {
    use orbit_types::task::HostOs;

    if !isolated(
        module_path!(),
        "a_claimed_known_red_log_is_accepted_only_on_the_owners_own_base_run",
    ) {
        return;
    }
    for (case, owner_base_passes, cross_os) in [
        ("owner base red", false, false),
        ("owner base passes", true, false),
        ("macos leaf, linux owner", true, true),
    ] {
        let red = RedCheck::new();
        let fixture = if cross_os {
            CleanLeaf::red_on(&red, Some(HostOs::Linux), Some(HostOs::Macos))
        } else {
            CleanLeaf::red(&red)
        };
        if cross_os {
            let admitted = fixture.pair.admission(&fixture.leaf);
            assert_eq!(admitted.request.os, Some(HostOs::Macos));
        }
        fixture.attach_coverage();
        let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
        if !cross_os {
            let logs = fixture.owner_logs(&handoff);
            assert_eq!(logs.len(), 1, "{logs:?}");
            assert_eq!(logs[0].command, red.command());
            assert_eq!(logs[0].exit_code, 3, "the log keeps the exit status");
            let report = logs[0]
                .known_red
                .as_ref()
                .expect("the leaf reports known red");
            assert_eq!(report.base_sha, fixture.base);
            let failures = BTreeSet::from([RedCheck::FAILURE.to_string()]);
            assert_eq!(report.failures, failures);
        }

        let leaf_runs = red.runs();
        if owner_base_passes {
            red.pass();
        }
        let settled = fixture.settle(&handoff);
        assert_eq!(
            red.runs() > leaf_runs,
            !cross_os,
            "{case}: the owner runs its own base unless the leaf's OS differs"
        );
        let events = fixture.history_events(KNOWN_RED_VALIDATION_EVENT);
        if owner_base_passes && !cross_os {
            let error = settled.expect_err(case).to_string();
            assert!(
                error.contains("known_red_contradicted")
                    && error.contains(&format!("base {} passes it", fixture.base)),
                "{case}: {error}"
            );
            fixture.assert_status("backlog");
            assert!(events.is_empty(), "{case}: {events:?}");
            fixture.assert_not_accepted(&handoff, case);
            fixture.assert_no_blocked();
            continue;
        }
        let settled = settled.unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!(settled["status"], "review", "{case}: {settled}");
        assert_eq!(events.len(), 1, "{case}: {events:?}");
        let known = known_red_decision(&events[0]);
        assert_eq!(known.command, red.command());
        assert_eq!(known.base_sha, fixture.base);
        assert_eq!(
            known.failures.identities,
            vec![RedCheck::FAILURE.to_string()]
        );
        if cross_os {
            let claim = fixture.pair.owner_claim(&handoff.claim_id);
            assert_eq!(claim["claim"]["phase"], "handed_off", "{claim}");
            let accepted = fixture.accepted(&handoff);
            assert_eq!(
                accepted.handoff.candidate.delivery, handoff.candidate.delivery,
                "the leaf's delivery stays this attempt"
            );
            let note = events[0]["note"].as_str().unwrap();
            assert!(
                note.contains("macos") && note.contains("linux"),
                "the acceptance names the OS mismatch: {note}"
            );
            let task = fixture.pair.owner_task(&fixture.task);
            assert_ne!(task["status"], "backlog");
            assert!(
                task["history"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|event| event["event"] != "claim_released"
                        && !event["note"]
                            .as_str()
                            .unwrap_or_default()
                            .contains("known_red_contradicted")),
                "{task}"
            );
        }
        fixture.assert_no_blocked();
    }
}

/// A published candidate may descend from the follower's reported base even
/// when that base is off the owner's admitted branch. Cross-OS settlement must
/// refuse that report before accepting the handoff or running any command.
#[test]
#[cfg(unix)]
fn a_cross_os_known_red_report_from_off_the_owners_branch_is_refused() {
    use orbit_types::task::HostOs;
    use orbit_types::workflow::handoff::HandoffKnownRed;
    use std::os::unix::fs::PermissionsExt;

    if !isolated(
        module_path!(),
        "a_cross_os_known_red_report_from_off_the_owners_branch_is_refused",
    ) {
        return;
    }
    let red = RedCheck::new();
    let config = format!(
        "[workflow]\nrequired_validation_commands = [\"{}\"]\n",
        red.command()
    );
    let mut pair = Pair::with_owner_host(&config, "", &[None], |owner| {
        orbit_core::runtime::with_host_os(owner, Some(HostOs::Linux))
    });
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Macos));
    let task = &pair.tasks[0];
    let owner_base = prepare_clean_owner(&pair, task);
    let drain = pair.run_drain();
    let leaf = pair.launched_leaf(&drain, 1, std::process::id());
    let admission = pair.admission(&leaf);
    assert_eq!(admission.request.os, Some(HostOs::Macos));
    assert_eq!(admission.request.ship.base_branch, "main");
    prepare_clean_follower(&pair, task, &owner_base);
    let repo = &pair.follower_repo;
    git(
        repo,
        &["commit", "-q", "--allow-empty", "-m", "Foreign base"],
    );
    let foreign_base = super::before_pr::revision(repo, "HEAD");
    std::fs::write(repo.join("src/f0.rs"), "fn delivered() {}\n").unwrap();
    git(repo, &["commit", "-q", "-am", "Deliver on foreign base"]);
    let mut delivered = handoff(&admission);
    delivered.candidate.base = foreign_base;
    delivered.candidate.candidate = super::before_pr::revision(repo, "HEAD");
    git(repo, &["push", "-q", "origin", "HEAD"]);

    // Only the provider response is substituted. Settlement reads the real
    // published objects, checks their ancestry and judges the pinned log.
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    std::fs::create_dir_all(home.join("bin")).unwrap();
    let gh = home.join("bin/gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncat <<'JSON'\n{}\nJSON\n",
            json!({
                "number": 42, "state": "OPEN", "mergedAt": null,
                "headRefName": delivered.candidate.source_branch,
                "headRefOid": delivered.candidate.candidate.commit,
                "baseRefName": "main", "mergeStateStatus": "CLEAN",
                "url": "https://github.com/owner/repository/pull/42",
            })
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    // The fixture's URL redirect gives the published bare origin its own
    // repository identity; carry the identity the public observer reads.
    delivered.candidate = orbit_engine::observe_published_candidate(
        &EngineHost::new(&pair.wire.owner),
        &pair.owner_repo,
        &delivered.candidate,
    )
    .unwrap();
    let mut log = validation_log_for(
        &delivered,
        red.command(),
        3,
        "test suite::broken ... FAILED",
    );
    log.known_red = Some(HandoffKnownRed {
        base_sha: delivered.candidate.base.commit.clone(),
        selection: None,
        failures: BTreeSet::from([RedCheck::FAILURE.to_string()]),
    });
    let artifact = TaskArtifact {
        path: "validation/foreign-base.json".into(),
        content: serde_json::to_vec(&log).unwrap(),
        media_type: "application/json".into(),
        created_by: None,
    };
    delivered.validation.push(HandoffArtifactRef {
        path: artifact.path.clone(),
        sha256: sha256_hex(&artifact.content),
    });
    let context = ClaimInvocation::trusted_worker(
        task.clone(),
        delivered.claim_id.clone(),
        FOLLOWER.into(),
        Some(ClaimRun {
            machine_id: FOLLOWER.into(),
            run_id: leaf.clone(),
        }),
    );
    task::mutate_execution_claim(
        pair.wire.owner.host(),
        Some(&context),
        "foreign-base-log",
        &ClaimMutation::Evidence(ClaimEvidence {
            artifacts: vec![artifact],
            ..Default::default()
        }),
    )
    .unwrap();
    let error = settle_as_follower(&pair.wire.owner, &delivered, &leaf)
        .expect_err("an off-branch base must not authorize cross-OS known red")
        .to_string();
    assert!(
        error.contains("known_red_unverified") && error.contains("not in the history"),
        "{error}"
    );
    assert_eq!(red.runs(), 0, "an off-branch report runs no owner command");
    assert_eq!(pair.owner_status(task), "in-progress");
    let accepted = orbit_core::app::review::accepted_task_handoff(
        pair.wire.owner.stored(),
        &delivered.claim_id,
    );
    assert!(accepted.is_err());
    let history = pair.owner_task(task)["history"].clone();
    assert!(
        history
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["event"] != KNOWN_RED_VALIDATION_EVENT)
    );
}

/// [ORB-15566] A known-red handoff the owner's own base run contradicts can
/// never be accepted, so the owner ends the claim rather than refusing the
/// settlement while holding it: the base passing the reported test, or
/// failing without it, releases the claim as a `transient` failure naming
/// the owner's verdict, and the task returns to the backlog to be pulled
/// again. The follower reconciles the refusal against the ended claim and
/// closes its pending settlement obsolete, freeing its slot. An inconclusive
/// owner check (here, a tool the base run lacks) still refuses while the
/// owner holds the claim, and the follower retries it after its backoff.
fn a_known_red_handoff_the_owners_base_run_contradicts_ends_the_claim() {
    let cases = [
        (
            "passes",
            "echo 'test suite::broken ... ok'\nexit 0",
            Some("passes it"),
        ),
        (
            "fails without it",
            "echo 'test suite::broken ... ok'\necho 'test suite::other ... FAILED'\nexit 3",
            Some("does not fail `test suite::broken`"),
        ),
        (
            "lacks a tool",
            "echo 'sh: 1: frobnicate: not found' >&2\nexit 127",
            None,
        ),
    ];
    for (case, base, contradiction) in cases {
        let red = RedCheck::new();
        let fixture = CleanLeaf::red(&red);
        fixture.attach_coverage();
        let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
        let pair = &fixture.pair;
        assert_eq!(
            pair.admission(&fixture.leaf).phase,
            LocalPullPhase::Settling,
            "{case}: the handoff waits for delivery"
        );
        let leaf_runs = red.runs();
        red.runs_as(base);
        let follower = || {
            let claim = orbit_core::unit::distributed::pull_leaf_claim(
                pair.follower.stored(),
                &fixture.leaf,
            );
            claim.unwrap().unwrap()
        };
        let pending = || {
            pending_pull_settlements(pair.follower.stored())
                .unwrap()
                .count
        };
        let settle_calls = || pair.wire.calls("orbit.drain.claim.settle").len();

        deliver_recorded_pull_settlements(&pair.follower);
        assert_eq!(settle_calls(), 1, "{case}");
        assert_eq!(
            red.runs(),
            leaf_runs + 1,
            "{case}: the owner ran the base itself"
        );
        let claim = pair.owner_claim(&handoff.claim_id);
        fixture.assert_not_accepted(
            &handoff,
            &format!("{case}: the leaf's log is never accepted"),
        );
        let Some(verdict) = contradiction else {
            assert_eq!(claim["claim"]["phase"], "running", "{case}: {claim:#}");
            assert_eq!(pair.owner_status(&fixture.task), "in-progress", "{case}");
            assert_eq!(follower().settlement_phase, "settling", "{case}");
            let refused = follower().settlement_refusal.expect("a recorded refusal");
            assert!(
                refused.reason.contains("known_red_unverified")
                    && refused.reason.contains("lacked a tool"),
                "{case}: {refused:?}"
            );
            assert_eq!(pending(), 1);

            // The follower delivers the same settlement again once its
            // backoff elapses, and the owner answers the same.
            pair.elapse_settlement_backoff(&fixture.leaf);
            deliver_recorded_pull_settlements(&pair.follower);
            assert_eq!(settle_calls(), 2, "{case}");
            let follower = follower();
            assert_eq!(follower.settlement_phase, "settling", "{case}");
            assert_eq!(
                follower.settlement_refusal.map(|refused| refused.refusals),
                Some(2),
                "{case}"
            );
            assert_eq!(pair.owner_status(&fixture.task), "in-progress", "{case}");
            continue;
        };
        assert_eq!(claim["claim"]["phase"], "revoked", "{case}: {claim:#}");
        let task = pair.owner_task(&fixture.task);
        assert_eq!(task["status"], "backlog", "{case}: {task:#}");
        let released = fixture.history_events("claim_released");
        let note = released
            .last()
            .and_then(|event| event["note"].as_str())
            .unwrap_or_default();
        assert!(
            note.contains("known_red_contradicted")
                && note.contains(&format!("base {} {verdict}", fixture.base)),
            "{case}: the owner's verdict is the release reason: {task:#}"
        );
        let follower = follower();
        assert_eq!(follower.settlement_phase, "settled", "{case}");
        let refusal = follower.refusal.expect("closed as obsolete");
        assert!(
            refusal.contains("known_red_contradicted") && refusal.contains("already ended"),
            "{case}: {refusal}"
        );
        assert_eq!(pending(), 0, "{case}: the slot is free");
        fixture.assert_no_blocked();
    }
}

/// A base run that cannot finish within settlement's budget is cut once,
/// then retries reuse its durable inconclusive outcome, including on a newly
/// opened owner session. Partial failed-test output never admits a handoff.
///
/// The budget is a generous ceiling for reaching the base, which host load can
/// stretch. The cut comes from the supervisor's clock once the stalled base
/// reports it is running, so no wall time is waited out [ORB-16402].
#[test]
#[cfg(unix)]
fn a_slow_known_red_base_run_converges_to_one_cut_over_settle_retries() {
    use orbit_common::test_env::{SupervisorSeam, with_supervision_clock, with_supervisor_seam};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Instant;

    if !isolated(
        module_path!(),
        "a_slow_known_red_base_run_converges_to_one_cut_over_settle_retries",
    ) {
        return;
    }
    let red = RedCheck::new();
    let fixture = CleanLeaf::red(&red);
    fixture.attach_coverage();
    let handoff = fixture.run_clean_pipeline("task_claimed_pr_pipeline");
    let leaf_runs = red.runs();

    // No timing race or load: the base prints the claimed failure and reports
    // readiness, then blocks on a FIFO with no writer until the supervisor cuts
    // its process group. The cut happens when the supervisor's clock passes the
    // attempt's limit, which this test advances only at that readiness point.
    let budget = Duration::from_secs(600);
    let fifo = red._dir.path().join("wait");
    let ready = red._dir.path().join("ready");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(
        &red.script,
        format!(
            "echo ran >> '{}'\necho 'test suite::broken ... FAILED'\ntouch '{}'\nread ignored < '{}'\nexit 3\n",
            red.runs.display(),
            ready.display(),
            fifo.display(),
        ),
    )
    .unwrap();
    let offset = Rc::new(Cell::new(Duration::ZERO));
    let (clock_offset, wait_offset) = (Rc::clone(&offset), Rc::clone(&offset));
    let seam = SupervisorSeam {
        wait: Some(Box::new(move |child| {
            if ready.exists() {
                std::fs::remove_file(&ready).unwrap();
                // Advancing the clock here takes effect on the supervisor's
                // next deadline check, which follows this poll.
                wait_offset.set(budget);
                return Ok(None);
            }
            child.try_wait()
        })),
        ..SupervisorSeam::default()
    };
    let settle = |owner: &Run| {
        let settled = settle_as_follower(owner, &handoff, &fixture.leaf);
        settled
            .expect_err("a cut base never confirms known red")
            .to_string()
    };
    let owner = orbit_core::runtime::with_claim_known_red_budget(fixture.owner().clone(), budget);
    let error = with_supervision_clock(
        move || Instant::now() + clock_offset.get(),
        || with_supervisor_seam(seam, || settle(&owner)),
    );
    assert!(
        error.contains("known_red_unverified") && error.contains("comparison deadline"),
        "{error}"
    );
    assert_eq!(
        offset.get(),
        budget,
        "the stalled base reached readiness before its deadline cut"
    );
    assert_eq!(
        red.runs(),
        leaf_runs + 1,
        "the owner starts just one base run"
    );

    // A command now able to complete still must not restart on settlement
    // retry. Reopening the runtime rules out a process-local refusal cache.
    std::fs::write(
        &red.script,
        format!(
            "echo ran >> '{}'\necho 'test suite::broken ... ok'\nexit 0\n",
            red.runs.display(),
        ),
    )
    .unwrap();
    for _ in 0..2 {
        let reopened = orbit_core::runtime::with_claim_known_red_budget(
            orbit_core::runtime::with_automation_machine_identity(
                orbit_core::composition::from_roots(
                    &owner.base().paths().global_dir,
                    &owner.base().paths().orbit_dir,
                )
                .unwrap(),
                Some(OWNER.to_string()),
            ),
            budget,
        );
        assert_eq!(settle(&reopened), error);
        assert_eq!(red.runs(), leaf_runs + 1, "settle retries reuse the cut");
    }
    fixture.assert_status("in-progress");
    fixture.assert_not_accepted(&handoff, "cut base run");
    assert!(
        fixture
            .history_events(KNOWN_RED_VALIDATION_EVENT)
            .is_empty()
    );
    fixture.assert_no_blocked();
}

/// [ORB-15747] A claimed leaf that finds its base already resolves the task,
/// shown only by a test that skips inside the agent sandbox, names that test
/// as its already-resolved outcome. Its claim host replays it on the base
/// outside the agent sandbox, the passing log joins the handoff beside the
/// required command's, and the owner completes the task without a PR.
/// Before, an empty diff gave the affected-test gate nothing to run, and the
/// task blocked until an operator ran the test by hand.
#[cfg(unix)]
fn a_claimed_already_resolved_base_replays_its_named_tests_and_completes_without_a_pr() {
    for job in NO_DIFF_ROUTES {
        let replay = Replay::new();
        let fixture = CleanLeaf::resolved_without_report(&replay, &[Replay::SELECTOR]);
        let mut handoff = fixture.run_clean_pipeline(job);
        assert_eq!(
            replay.runs(),
            vec![format!(
                "test -p orbit-cli --test process {} -- --nocapture",
                Replay::TEST
            )],
            "{job}: the named test replays once, through the host's grammar"
        );
        assert_eq!(handoff.candidate.candidate, handoff.candidate.base, "{job}");
        assert_eq!(handoff.candidate.base.commit, fixture.base, "{job}");
        assert!(
            fixture
                .owner_artifacts()
                .iter()
                .all(|artifact| artifact.path != "no-diff.json"),
            "{job}: this fixture has no artifact-backed report"
        );
        let checkpoint = fixture.owner_json(&no_diff_evidence(&mut handoff).path);
        assert_eq!(checkpoint["decision"], "verified_already_resolved", "{job}");
        assert_eq!(checkpoint["task_id"], fixture.task, "{job}");
        assert_eq!(checkpoint["job_run_id"], fixture.leaf, "{job}");
        assert_eq!(checkpoint["base_sha"], fixture.base, "{job}");
        assert_eq!(
            checkpoint["already_resolved_evidence"]["selectors"],
            json!([Replay::SELECTOR]),
            "{job}"
        );
        assert_eq!(
            fixture.owner_validated_commands(&handoff),
            vec![CHECK.to_string(), Replay::host_command()],
            "{job}: the replay is recorded beside the required command"
        );
        let log = &fixture.owner_logs(&handoff)[1];
        assert_eq!(log.tested_head, fixture.base, "{job}");
        assert!(
            log.output.contains("test result: ok. 1 passed"),
            "{job}: {log:?}"
        );

        assert_settles_to_review(&fixture, &handoff, job);
        fixture.land(&handoff);
        assert_eq!(fixture.pair.owner_status(&fixture.task), "done", "{job}");
        fixture.assert_no_blocked();
    }
}

/// An overlapping required command and native replay retain separate evidence,
/// for both report-free and report-backed clean handoffs.
#[cfg(unix)]
fn overlapping_required_command_and_replay_settle_with_separate_valid_evidence() {
    for report in [false, true] {
        for job in NO_DIFF_ROUTES {
            let case = format!("{job} (report={report})");
            let replay = Replay::new();
            let mut fixture = CleanLeaf::build_requiring(
                false,
                "done",
                &[],
                report.into(),
                None,
                &Replay::host_command(),
                FixtureHosts {
                    follower_config: &replay.config(),
                    owner_os: None,
                    follower_os: None,
                },
            );
            fixture.input["implementation"]["already_resolved"] =
                json!({"selectors": [Replay::SELECTOR]});
            let mut handoff = fixture.run_clean_pipeline(job);
            assert_eq!(
                fixture.owner_validated_commands(&handoff),
                vec![Replay::host_command(), Replay::host_command()],
                "{case}"
            );
            assert_ne!(handoff.validation[0].path, handoff.validation[1].path);
            assert_eq!(replay.runs().len(), 2);

            let reference = handoff.validation[1].clone();
            let original = fixture.owner_json(&reference.path);
            // A variant of the replay's log, attached and pinned by its own digest.
            let pin = |suffix: &str, edit: &dyn Fn(&mut Value)| {
                let (path, mut value) = (format!("{}.{suffix}", reference.path), original.clone());
                edit(&mut value);
                fixture.attach(&path, value.clone());
                HandoffArtifactRef {
                    path,
                    sha256: sha256_hex(serde_json::to_vec(&value).unwrap()),
                }
            };
            let variant = |edit: &dyn Fn(&mut TaskHandoff)| {
                let mut variant = handoff.clone();
                edit(&mut variant);
                variant
            };
            let hostile = [
                (
                    "required check alone is not replay evidence",
                    variant(&|h| drop(h.validation.pop())),
                    None,
                ),
                (
                    "one artifact cannot stand in for both runs",
                    variant(&|h| h.validation[1] = h.validation[0].clone()),
                    None,
                ),
                (
                    "replay must match the claim run",
                    variant(&|h| {
                        h.validation[1] = pin("wrong-run", &|v| v["run_id"] = json!("another-run"))
                    }),
                    None,
                ),
                (
                    "unrelated duplicate commands must remain refused",
                    variant(&|h| {
                        for index in 0..2 {
                            let extra = pin(&format!("unrelated-{index}"), &|v| {
                                v["command"] = json!(CHECK)
                            });
                            h.validation.push(extra);
                        }
                    }),
                    Some("validation command duplicated"),
                ),
                (
                    "more than two logs for an overlapping command must be refused",
                    variant(&|h| {
                        let path = format!("{}.third-overlap", reference.path);
                        fixture.attach(&path, original.clone());
                        h.validation.push(HandoffArtifactRef {
                            path,
                            sha256: reference.sha256.clone(),
                        });
                    }),
                    None,
                ),
            ];
            for (what, hostile, needle) in hostile {
                let error = fixture.settle(&hostile).expect_err(what);
                assert!(
                    error.to_string().contains(needle.unwrap_or("")),
                    "{case}: {what}: {error}"
                );
            }

            if report {
                assert!(
                    fixture
                        .owner_artifacts()
                        .iter()
                        .any(|artifact| artifact.path == "no-diff.json"),
                    "{case}: report-backed overlap retains no-diff.json"
                );
                let checkpoint = fixture.owner_json(&no_diff_evidence(&mut handoff).path);
                assert_eq!(checkpoint["decision"], "verified_no_diff", "{case}");
                assert_eq!(
                    checkpoint["already_resolved_evidence"]["selectors"],
                    json!([Replay::SELECTOR]),
                    "{case}"
                );
            }

            assert_settles_to_review(&fixture, &handoff, job);
            fixture.land(&handoff);
            fixture.assert_status("done");
        }
    }
}

/// Missing replay evidence cannot settle, even when other required checks pass.
#[cfg(unix)]
fn a_report_free_already_resolved_checkpoint_requires_its_replay_log() {
    for empty_required in [false, true] {
        let replay = Replay::new();
        let fixture = if empty_required {
            CleanLeaf::resolved_without_required_commands(&replay, &[Replay::SELECTOR])
        } else {
            CleanLeaf::resolved_without_report(&replay, &[Replay::SELECTOR])
        };
        let handoff = fixture.prepare_handoff();
        let mut missing = handoff.clone();
        let logs = fixture.owner_logs(&handoff);
        let mut kept = logs.iter().map(|log| log.command != Replay::host_command());
        missing.validation.retain(|_| kept.next().unwrap());
        let result = fixture.settle(&missing);
        let needle = "already-resolved selector replay validation missing or failed";
        refused(result, needle, "missing replay");
        fixture.assert_unsettled(&handoff, "missing replay");
        assert_settles_to_review(&fixture, &handoff, "passing replay");
        fixture.land(&handoff);
        fixture.assert_status("done");
    }
}

/// The owner still binds report-free already-resolved checkpoints to the
/// claimed task and run and accepts only verifier decisions it understands.
#[cfg(unix)]
fn a_report_free_already_resolved_checkpoint_keeps_owner_identity_guards() {
    for (field, value) in [
        ("task_id", "another-task"),
        ("job_run_id", "another-run"),
        ("decision", "verified_already_resolved_v2"),
    ] {
        let replay = Replay::new();
        let fixture = CleanLeaf::resolved_without_report(&replay, &[Replay::SELECTOR]);
        let mut handoff = fixture.prepare_handoff();
        fixture.rewrite_checkpoint(&mut handoff, |checkpoint| checkpoint[field] = json!(value));
        let result = fixture.settle(&handoff);
        let needle = "NoDiff requires this task/run's verified clean-tree checkpoint";
        refused(result, needle, field);
        fixture.assert_unsettled(&handoff, field);
    }
}

/// [ORB-15747] A named test that still fails natively fails the step with
/// its output, before any handoff, and the leaf's settlement blocks the task
/// on the owner with that output; the full log is on the owner's task.
#[cfg(unix)]
fn a_failing_already_resolved_replay_blocks_the_task_with_its_output() {
    let replay = Replay::new();
    replay.fails();
    let fixture = CleanLeaf::resolved(&replay, &[Replay::SELECTOR]);
    let input = fixture.validate_input();
    let error = engine_action(&fixture.bound, "claim_validate", &input).unwrap_err();
    let message = error.to_string();
    assert!(
        matches!(error, OrbitError::Execution(_))
            && message.contains("test_failed")
            && message.contains("interrupt was not reported"),
        "{message}"
    );
    assert_eq!(replay.runs().len(), 1);
    fixture.assert_no_handoff();
    let artifacts = fixture.owner_artifacts();
    let failed = artifacts
        .iter()
        .find(|artifact| artifact.path.ends_with("/already-resolved-0.failed.json"))
        .expect("the failed replay's log is on the owner's task");
    assert!(message.contains(&failed.path), "{message}");
    let log: Value = serde_json::from_slice(&failed.content).unwrap();
    assert_eq!(log["exit_code"], 101, "{log}");
    assert_eq!(log["tested_head"], fixture.base.as_str(), "{log}");
    assert!(
        log["output"]
            .as_str()
            .is_some_and(|output| output.contains("interrupt was not reported")),
        "{log}"
    );

    // The leaf ends on that step's failure, and its settlement blocks the task.
    fixture.pair.leaf_fails_with(&fixture.leaf, &message);
    let pass = fixture
        .pair
        .pass_over(&fixture.drain, json!({"window_expired": true}));
    assert_eq!(
        fixture.pair.owner_status(&fixture.task),
        "blocked",
        "{pass}"
    );
    let task = fixture.pair.owner_task(&fixture.task).to_string();
    assert!(
        task.contains("test result: FAILED. 0 passed; 1 failed"),
        "the owner's task names the failing output: {task}"
    );
}

/// [ORB-15747] An already-resolved outcome that would prove nothing is
/// refused rather than settled: no selectors, a selector outside the `cargo
/// test` grammar (refused before anything runs), a replay that runs no test
/// or skips its path, and a declaration on a candidate that changes its base.
#[test]
#[cfg(unix)]
fn an_already_resolved_claim_that_runs_no_named_test_is_refused() {
    if !isolated(
        module_path!(),
        "an_already_resolved_claim_that_runs_no_named_test_is_refused",
    ) {
        return;
    }
    let policy_denied = |result: Result<Value, OrbitError>, refusal: &str, case: &str| {
        let error = result.expect_err(case);
        assert!(
            matches!(error, OrbitError::PolicyDenied(_)) && error.to_string().contains(refusal),
            "{case}: {error}"
        );
    };
    let excessive = (0..=orbit_types::workflow::handoff::AlreadyResolved::MAX_SELECTORS)
        .map(|index| format!("cargo test -p orbit-cli --test process case_{index}"))
        .collect::<Vec<_>>();
    for (selectors, refusal) in [
        (excessive.iter().map(String::as_str).collect(), "at most"),
        (vec![], "names no test selectors"),
        (vec!["make ci-test-affected"], "command_not_allowed"),
        (
            vec!["cargo test -p orbit-cli --test process x;touch ran"],
            "shell_metacharacter",
        ),
        (vec![Replay::SELECTOR, Replay::SELECTOR], "twice"),
    ] {
        let replay = Replay::new();
        let fixture = CleanLeaf::resolved(&replay, &selectors);
        let result = engine_action(&fixture.bound, "claim_validate", &fixture.validate_input());
        policy_denied(result, refusal, &format!("{selectors:?}"));
        assert!(replay.runs().is_empty(), "{selectors:?}: nothing replays");
        let artifacts = fixture.owner_artifacts();
        assert!(
            artifacts
                .iter()
                .all(|artifact| !artifact.path.starts_with("validation/")),
            "{selectors:?}: refused before any command runs"
        );
        fixture.assert_no_handoff();
    }

    for (behave, refusal) in [
        (Replay::passes as fn(&Replay, u64), "no_tests_ran"),
        (|replay: &Replay, _| replay.skips(), "self_skipped"),
    ] {
        let replay = Replay::new();
        behave(&replay, 0);
        let fixture = CleanLeaf::resolved(&replay, &[Replay::SELECTOR]);
        let result = engine_action(&fixture.bound, "claim_validate", &fixture.validate_input());
        policy_denied(result, refusal, refusal);
        assert_eq!(replay.runs().len(), 1, "{refusal}");
        fixture.assert_no_handoff();
    }

    // Off the NoDiff route, the candidate changed its base.
    let replay = Replay::new();
    let fixture = CleanLeaf::resolved(&replay, &[Replay::SELECTOR]);
    let result = engine_action(&fixture.bound, "claim_validate", &fixture.input);
    policy_denied(result, "changes it", "changed base");
    assert!(replay.runs().is_empty());
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    verified_no_diff_and_already_satisfied_base_complete_without_a_pr_scenarios,
    verified_no_diff_and_already_satisfied_base_complete_without_a_pr,
    a_follower_claims_no_diff_expected_work_files_findings_and_completes_without_a_pr
);

crate::scenario_table!(
    a_claimed_no_diff_expected_review_without_a_report_settles_like_the_owner_scenarios,
    an_owner_accepts_a_tagged_skip_that_still_carries_logs_and_checks_them,
    a_claimed_no_diff_expected_task_that_changed_the_worktree_is_refused
);

crate::scenario_table!(
    a_claimed_delivery_review_files_regression_findings_scenarios,
    a_claimed_delivery_review_files_regression_findings_and_hands_off_the_rest,
    a_published_candidates_string_findings_are_normalized_at_handoff
);

crate::scenario_table!(
    no_diff_retains_owner_completion_authority_scenarios,
    no_diff_retains_owner_completion_authority,
    a_claimed_regression_culprit_is_recorded_at_handoff_and_an_already_landed_one_lands,
    owner_refuses_changed_no_diff_evidence_base_or_missing_required_checks_without_blocking,
    claimed_no_diff_requires_a_verifier_checkpoint_and_passing_logs
);

crate::scenario_table!(
    a_claimed_no_diff_chore_completes_after_its_base_advances_scenarios,
    a_claimed_no_diff_chore_completes_after_its_base_advances,
    a_claimed_no_diff_chore_that_changed_its_worktree_is_refused_by_name
);

crate::scenario_table!(
    a_claimed_no_diff_handoff_replays_a_baseline_only_deferred_gate_scenarios,
    a_claimed_no_diff_handoff_replays_a_baseline_only_deferred_gate,
    a_claimed_no_diff_replay_that_still_defers_is_refused,
    a_claimed_no_diff_replay_that_ran_no_tests_is_refused
);

crate::scenario_table!(
    a_claimed_no_diff_handoff_without_a_deferral_replays_nothing_scenarios,
    a_claimed_no_diff_handoff_without_a_deferral_replays_nothing,
    a_replica_lacking_the_owners_baseline_gate_accepts_and_replays_its_deferral
);

crate::scenario_table!(
    a_deferral_of_a_replica_only_gate_is_refused_naming_the_owners_gates_scenarios,
    a_deferral_of_a_replica_only_gate_is_refused_naming_the_owners_gates,
    a_known_red_handoff_the_owners_base_run_contradicts_ends_the_claim
);

#[cfg(unix)]
crate::scenario_table!(
    a_claimed_already_resolved_base_replays_its_named_tests_and_completes_without_a_pr_scenarios,
    a_claimed_already_resolved_base_replays_its_named_tests_and_completes_without_a_pr,
    overlapping_required_command_and_replay_settle_with_separate_valid_evidence,
    a_report_free_already_resolved_checkpoint_keeps_owner_identity_guards,
    a_report_free_already_resolved_checkpoint_requires_its_replay_log,
    a_failing_already_resolved_replay_blocks_the_task_with_its_output
);
