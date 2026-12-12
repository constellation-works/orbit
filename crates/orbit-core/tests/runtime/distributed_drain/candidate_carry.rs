//! [ORB-14338] A claimed leaf's committed candidate survives a release to
//! another host.
//!
//! Each host has its own repository and object store, sharing only a bare
//! `origin`. The first host commits a candidate and fails before its push;
//! its failure hook carries the candidate to a durable ref on `origin`, the
//! release names that ref, and a claim on the second host fetches and resumes
//! the same commit. When the carry fails, the owner keeps the candidate for
//! the host that has it and records why a claim elsewhere implements fresh.
//!
//! [ORB-14603] The owner's own run of a task whose claim failed continues
//! the candidate that claim kept, and never reads a local run that shares the
//! follower leaf's id.
//!
//! [ORB-14905] An owner-local run whose candidate a red base held carries it
//! to the same durable ref, and the task's next claim on another host resumes
//! it; when that push is refused the task is still held, and its typed record
//! says the candidate is host-local.
//!
//! [ORB-15308] A claim that pushed its candidate and opened a pull request,
//! then failed in its before-landing review, is blocked; returned to the
//! backlog, the task's next claim is handed that candidate with its pull
//! request and continues on the same branch, so it republishes through it.
//!
//! [ORB-15602] When that claim's before-landing reviewer committed a fix the
//! rejected review never pushed, the failure hook carries the reviewer-fixed
//! tip to the durable ref, and the next claim on another host resumes it.

use orbit_core::app::task;
use orbit_core::runtime::JobRuns;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::task::{CANDIDATE_RESUME_EVENT, TaskDecision, TaskStatus};
use orbit_types::workflow::{BaselineRedHold, CANDIDATE_HELD_EVENT};

use super::*;

const BRANCH: &str = "orbit/carried-candidate";

const ORIGIN_URL: &str = "https://github.com/owner/repository.git";

const SECOND: &str = "hm_second";

const CARRIED: &str = "fn work() { carried(); }\n";

/// The candidate an unrelated owner run under the follower leaf's id
/// preserved; resuming it would be reading the wrong machine's run.
const UNRELATED: &str = "0123456789abcdef0123456789abcdef01234567";

pub(super) fn engine_action(host: &OrbitRuntime, action: &str, input: &Value) -> Value {
    orbit_engine::execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(host.run()),
        action,
        &json!({}),
        input,
        false,
        &Default::default(),
        None,
    )
    .unwrap_or_else(|error| panic!("{action}: {error}"))
}

/// The owner's repository published to its bare `origin`; returns the base.
pub(super) fn owner_published(pair: &Pair) -> String {
    let repo = &pair.owner_repo;
    std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "base"]);
    git(repo, &["remote", "add", "origin", ORIGIN_URL]);
    publish_origin(repo);
    git(repo, &["rev-parse", "HEAD"]).trim().to_string()
}

/// `host`'s own clone of `origin`'s `main`, in its own object store.
pub(super) fn host_checkout(pair: &Pair, host: &Pair) -> PathBuf {
    let repo = host.follower_repo.clone();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["remote", "add", "origin", ORIGIN_URL]);
    git(
        &repo,
        &[
            "config",
            &format!("url.{}.insteadOf", bare(pair).display()),
            ORIGIN_URL,
        ],
    );
    git(&repo, &["fetch", "-q", "origin", "main"]);
    git(&repo, &["reset", "-q", "--hard", "origin/main"]);
    repo
}

pub(super) fn bare(pair: &Pair) -> PathBuf {
    pair.owner_repo.with_file_name("origin.git")
}

pub(super) fn has_commit(repo: &Path, sha: &str) -> bool {
    crate::git_test_support::command()
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
        .status()
        .unwrap()
        .success()
}

/// Host A's claimed leaf commits a candidate on its branch in `repo` and stops before
/// its push: its pipeline state holds the worktree, commit and prepared
/// branch, and its failure hook runs over that state the way the engine runs
/// a job's `failure_activity`, its output checkpointed on the run. Returns
/// the drain, the leaf, the candidate commit and the hook's output.
fn committed_then_failed(pair: &Pair, repo: &Path, base: &str) -> (String, String, String, Value) {
    committed_then_stopped(pair, repo, base, false)
}

/// [`committed_then_failed`], or with `at_review` a leaf that synchronized
/// its candidate and stopped in its before-PR review: a candidate failure,
/// which the owner settles by blocking the task.
fn committed_then_stopped(
    pair: &Pair,
    repo: &Path,
    base: &str,
    at_review: bool,
) -> (String, String, String, Value) {
    let task = pair.tasks[0].clone();
    git(repo, &["checkout", "-q", "-b", BRANCH]);
    std::fs::write(repo.join("src/f0.rs"), CARRIED).unwrap();
    git(repo, &["commit", "-q", "-am", "candidate"]);
    let head = git(repo, &["rev-parse", "HEAD"]).trim().to_string();

    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), task);
    let mut steps = json!({
        "worktree": {"workspace_path": repo, "head_ref": BRANCH, "base_sha": base},
        "commit": {"commit_sha": head},
        "prepare_branch": {"head": BRANCH, "head_sha": head, "base": "main", "base_sha": base},
    });
    let (failed_step, error) = if at_review {
        steps["sync_base"] =
            json!({"head": BRANCH, "head_sha": head, "base": "main", "base_sha": base});
        steps["review_gate_admit"] = json!({"admitted": true});
        (
            "review_gate_settle",
            "the before-PR review timed out with a partial report",
        )
    } else {
        (
            "sync_base",
            "[validation_environment] required validation 'make ci-fast' could not run: cargo \
             is missing",
        )
    };
    let mut state = orbit_core::app::run::read_run_state(pair.follower.stored(), &leaf)
        .unwrap()
        .unwrap();
    for (step, output) in steps.as_object().unwrap() {
        state.pipeline[step] = output.clone();
    }
    let carry = engine_action(
        &pair.follower,
        "claim_candidate_carry",
        &json!({
            "failed_step_id": failed_step,
            "activity_name": "git_rebase",
            "error_code": "execution_failed",
            "error_message": error,
            "job_input": {"task_ids": [task]},
            "pipeline": steps,
            "run_id": leaf,
        }),
    );
    state.record_failure_activity(
        "claim_candidate_carry".into(),
        failed_step.into(),
        carry.clone(),
    );
    orbit_core::app::run::write_run_state(pair.follower.stored(), &leaf, &state).unwrap();
    pair.leaf_fails_with(&leaf, error);
    pair.pass_over(&drain, json!({"window_expired": true}));
    (drain, leaf, head, carry)
}

/// The release the owner recorded for `leaf`'s claim.
fn released_candidate(pair: &Pair, leaf: &str) -> Value {
    settled_candidate(pair, leaf, "Release")
}

/// The candidate `leaf`'s claim settlement of `kind` (`Release` or `Fail`)
/// named for the owner to keep.
pub(super) fn settled_candidate(pair: &Pair, leaf: &str, kind: &str) -> Value {
    let claim_id = pair
        .admission(leaf)
        .receipt
        .and_then(|receipt| receipt.claim)
        .expect("claim")
        .claim_id;
    pair.wire
        .calls("orbit.drain.claim.settle")
        .into_iter()
        .rev()
        .find(|settle| settle["claim_id"] == claim_id.as_str())
        .map(|settle| settle["settlement"][kind]["failure"]["candidate"].clone())
        .expect("the leaf's settlement was delivered")
}

pub(super) fn claim_candidate(
    pair: &Pair,
    leaf: &str,
) -> Option<orbit_store::contract::ClaimCandidateRef> {
    pair.admission(leaf)
        .receipt
        .and_then(|receipt| receipt.task)
        .and_then(|task| task.resume_candidate)
}

/// A candidate committed on one host and released before its push is carried
/// to a durable ref on `origin`, and the task's next claim on a host with its
/// own object store resumes that same commit instead of implementing anew.
fn a_carried_candidate_resumes_on_another_host() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    let first = host_checkout(&pair, &pair);
    let (_, leaf, head, carry) = committed_then_failed(&pair, &first, &base);

    let reference = format!("refs/orbit/candidates/{task}/{leaf}");
    assert_eq!(carry["carry"], "durable", "{carry}");
    assert_eq!(carry["durable_ref"], reference.as_str(), "{carry}");
    assert_eq!(
        git(&bare(&pair), &["rev-parse", &reference]).trim(),
        head,
        "origin holds the candidate at its durable ref"
    );
    assert_eq!(pair.owner_status(&task), "blocked");
    returned_to_backlog(&pair, &task);
    let released = released_candidate(&pair, &leaf);
    assert_eq!(released["durable_ref"], reference.as_str(), "{released}");
    assert_eq!(released["head_sha"], head.as_str(), "{released}");
    assert!(
        comments_of(&pair.owner_task(&task)).contains(&reference),
        "the release evidence names the durable ref: {}",
        pair.owner_task(&task)
    );

    let second = pair.another_host(SECOND);
    let repo = host_checkout(&pair, &second);
    assert!(
        !has_commit(&repo, &head),
        "the second host's object store starts without the candidate"
    );
    let drain = second.run_drain();
    let next = second.running_leaf(&drain, 1);
    assert_eq!(second.claimed_task(&next), task, "the task is pulled again");
    let offered = claim_candidate(&second, &next).expect("the claim carries the candidate");
    assert_eq!(offered.durable_ref.as_deref(), Some(reference.as_str()));
    let input = second
        .follower_jobs
        .get_job_run(&next)
        .unwrap()
        .and_then(|run| run.input)
        .expect("leaf input");
    assert_eq!(
        input["resume_candidate"]["durable_ref"],
        reference.as_str(),
        "{input}"
    );

    let resumed = engine_action(
        &second.follower,
        "candidate_resume",
        &json!({
            "job_run_id": next,
            "task_ids": [task],
            "workspace_path": repo,
            "base_sha": base,
            "candidate": input["resume_candidate"],
            "claimed": true,
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["repair"]["trigger"], "continuation", "{resumed}");
    assert_eq!(resumed["source_sha"], head.as_str(), "{resumed}");
    assert_eq!(resumed["source_run_id"], leaf.as_str(), "{resumed}");
    assert!(has_commit(&repo, &head), "the candidate was fetched");
    assert_eq!(
        std::fs::read_to_string(repo.join("src/f0.rs")).unwrap(),
        CARRIED,
        "the candidate's change is applied for the implementer to continue"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]).trim(), base);
}

/// When the candidate cannot be pushed to a durable ref, a claim on another
/// host implements fresh and the owner's task history says why, typed; the
/// host that holds the candidate is still offered it.
fn an_uncarried_candidate_is_fresh_elsewhere_with_a_typed_reason() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    // Host A can fetch from `origin` but its pushes go nowhere.
    let first = host_checkout(&pair, &pair);
    let unreachable = pair.follower_repo.with_file_name("unreachable.git");
    git(
        &first,
        &[
            "config",
            "remote.origin.pushurl",
            unreachable.to_str().unwrap(),
        ],
    );
    let (_, leaf, head, carry) = committed_then_failed(&pair, &first, &base);

    assert_eq!(carry["carry"], "failed", "{carry}");
    assert!(
        carry["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "{carry}"
    );
    returned_to_backlog(&pair, &task);
    let released = released_candidate(&pair, &leaf);
    assert_eq!(released["head_sha"], head.as_str(), "{released}");
    assert!(released.get("durable_ref").is_none(), "{released}");
    assert!(
        released["carry_failure"].as_str().is_some(),
        "the release says why the candidate stayed on its host: {released}"
    );

    let second = pair.another_host(SECOND);
    let drain = second.run_drain();
    let next = second.running_leaf(&drain, 1);
    assert_eq!(second.claimed_task(&next), task);
    assert!(
        claim_candidate(&second, &next).is_none(),
        "another host cannot fetch the candidate, so it implements fresh"
    );
    let history = task::get_task_history(pair.wire.owner.stored(), &task).unwrap();
    let fresh = history
        .iter()
        .rev()
        .find(|entry| entry.event == CANDIDATE_RESUME_EVENT)
        .expect("the owner records why the claim implements fresh");
    let note = fresh.note.as_deref().unwrap_or_default();
    assert_eq!(fresh.by, SECOND);
    assert!(note.starts_with("fresh: "), "{note}");
    assert!(note.contains("reason=not_durable"), "{note}");
    assert!(note.contains(&head), "{note}");

    // The second host's leaf ends without a candidate; the first host, whose
    // object store holds it, is offered it again.
    second.leaf_fails_with(&next, "[transient_failure] the network dropped");
    second.pass_over(&drain, json!({"window_expired": true}));
    let retry_drain = pair.run_drain();
    let retry = pair.running_leaf(&retry_drain, 1);
    assert_eq!(pair.claimed_task(&retry), task);
    let offered = claim_candidate(&pair, &retry).expect("the holding host resumes it");
    assert_eq!(offered.head_sha, head);
}

/// On-call returns a task its claim's failure blocked to the backlog, as the
/// documented procedure for a follower's review failure does.
fn returned_to_backlog(pair: &Pair, task: &str) {
    task::update_task_as_human(
        pair.wire.owner.run(),
        task,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        "human:on-call".into(),
    )
    .expect("back to the backlog");
}

fn owner_jobs(pair: &Pair) -> Arc<JobRuns> {
    orbit_core::runtime::JobRuns::shared(
        pair.wire.owner.sqlite_store().unwrap(),
        pair.wire.owner.workspace_id().unwrap(),
    )
}

/// An unrelated run in the owner's own store under `run_id` — the follower
/// leaf's id, which the owner minted for its own work too [ORB-13649] —
/// whose failure handoff preserved another candidate for `task`.
fn owner_run_named(pair: &Pair, run_id: &str, task: &str) {
    let owner = &pair.wire.owner;
    let local = owner_jobs(pair)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .unwrap()
        .run_id;
    let workspace_id = owner.workspace_id().unwrap();
    owner
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE job_runs SET run_id = ?1 WHERE workspace_id = ?2 AND run_id = ?3",
                    [run_id, workspace_id.as_str(), local.as_str()],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    let mut state = PipelineState::new(run_id.into(), "task_pr_pipeline".into(), json!({}));
    state.record_failure_activity(
        "pr_failure_handoff".into(),
        "review".into(),
        json!({
            "decision": "blocked_failure_pr",
            "task_id": task,
            "branch": "orbit/unrelated",
            "head_sha": UNRELATED,
            "task_spec_digest": task::get_task(owner.stored(), task).unwrap().spec_digest(),
        }),
    );
    orbit_core::app::run::write_run_state(owner.stored(), run_id, &state).unwrap();
}

/// The owner's own `task_pr_pipeline` run through worktree setup, which stamps
/// its binding even if the run stops before its candidate-resume step.
fn owner_local_setup(pair: &Pair, task: &str) -> (String, Value) {
    let owner = &pair.wire.owner;
    let run = owner_jobs(pair)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .unwrap()
        .run_id;
    let setup = engine_action(
        owner,
        "worktree_setup",
        &json!({
            "job_run_id": run,
            "run_id": run,
            "task_ids": [task],
            "base": "main",
            "base_sync": "local",
            "dependency_delivery": "ignore",
        }),
    );
    (run, setup)
}

fn owner_local_run(pair: &Pair, task: &str) -> (Value, Value) {
    let (run, setup) = owner_local_setup(pair, task);
    let resumed = engine_action(
        &pair.wire.owner,
        "candidate_resume",
        &json!({
            "job_run_id": run,
            "task_ids": [task],
            "workspace_path": setup["workspace_path"],
            "base_sha": setup["base_sha"],
            "prior_job_run_id": setup["prior_job_run_id"],
            "prior_foreign_run": setup["prior_foreign_run"],
        }),
    );
    (setup, resumed)
}

/// A stopped local attempt that kept nothing does not inherit an older claim's
/// candidate. Requeue must distinguish that route from the next claim's offer.
fn a_candidateless_local_attempt_reports_distinct_requeue_routes() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    let follower = host_checkout(&pair, &pair);
    let (_, leaf, head, carry) = committed_then_stopped(&pair, &follower, &base, true);
    assert_eq!(carry["carry"], "durable", "{carry}");
    task::requeue_task_as_operator(
        pair.wire.owner.run(),
        &task,
        "keep claim A",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .unwrap();

    // B stamps its owner-local binding, then stops before candidate_resume.
    let (local, _) = owner_local_setup(&pair, &task);
    assert_eq!(pair.owner_task(&task)["job_run_id"], local);
    owner_jobs(&pair)
        .finalize_job_run(&local, JobRunState::Cancelled, Utc::now(), None)
        .unwrap();
    orbit_core::test_support::EngineHost::new(pair.wire.owner.run())
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    let report = task::requeue_task_as_operator(
        pair.wire.owner.run(),
        &task,
        "local attempt stopped without a candidate",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .unwrap();

    // C actually starts fresh; its source must agree with the public report.
    let (setup, resumed) = owner_local_run(&pair, &task);
    assert_eq!(setup["prior_job_run_id"], local);
    assert_eq!(resumed["outcome"], "fresh", "{resumed}");
    assert_eq!(resumed["reason_code"], "no_candidate", "{resumed}");
    assert_eq!(report["resumes"]["owner_local"], false, "{report:#}");
    assert_eq!(report["resumes"]["source"], "claim", "{report:#}");
    assert_eq!(report["resumes"]["source_run_id"], leaf, "{report:#}");
    assert_eq!(report["resumes"]["machine_id"], FOLLOWER, "{report:#}");
    assert_eq!(report["resumes"]["head_sha"], head, "{report:#}");
    let next = report["next_step"].as_str().unwrap();
    assert!(
        next.contains("owner-local run implements fresh") && next.contains("claimed run continues"),
        "{report:#}"
    );
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    assert_ne!(
        std::fs::read_to_string(checkout.join("src/f0.rs")).unwrap(),
        CARRIED
    );

    // Stopping C still leaves A available to a subsequent claimed attempt.
    let current = pair.owner_task(&task)["job_run_id"]
        .as_str()
        .unwrap()
        .to_string();
    owner_jobs(&pair)
        .finalize_job_run(&current, JobRunState::Cancelled, Utc::now(), None)
        .unwrap();
    orbit_core::test_support::EngineHost::new(pair.wire.owner.run())
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    task::requeue_task_as_operator(
        pair.wire.owner.run(),
        &task,
        "use the claim route",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .unwrap();
    let drain = pair.run_drain();
    let next = pair.running_leaf(&drain, 1);
    let offered = claim_candidate(&pair, &next).expect("claim admission retains A");
    assert_eq!(offered.head_sha, head);
    assert_eq!(offered.source_run_id.as_deref(), Some(leaf.as_str()));
}

/// The note of the owner's latest `candidate_resume` event for `task`.
fn resume_note(pair: &Pair, task: &str) -> String {
    task::get_task_history(pair.wire.owner.stored(), task)
        .unwrap()
        .iter()
        .rev()
        .find(|entry| entry.event == CANDIDATE_RESUME_EVENT)
        .and_then(|entry| entry.note.clone())
        .expect("the owner-local run records its candidate resume")
}

/// [ORB-14603] A claim that committed a candidate and failed in review blocks
/// the task; returned to the backlog, the task's next run is the owner's own
/// `task_pr_pipeline`. That run continues the follower's candidate — same
/// source run, same commit — instead of implementing anew, and never reads
/// the unrelated owner run that shares the leaf's id.
fn an_owner_local_run_continues_a_failed_claims_candidate() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    let follower = host_checkout(&pair, &pair);
    let (_, leaf, head, carry) = committed_then_stopped(&pair, &follower, &base, true);
    assert_eq!(carry["carry"], "durable", "{carry}");
    assert_eq!(pair.owner_status(&task), "blocked", "a candidate failure");
    let shown = pair.owner_task(&task);
    assert_eq!(shown["job_run_id"], leaf.as_str(), "{shown}");
    assert_eq!(shown["job_run_machine"]["machine_id"], FOLLOWER, "{shown}");
    owner_run_named(&pair, &leaf, &task);
    returned_to_backlog(&pair, &task);

    let (setup, resumed) = owner_local_run(&pair, &task);
    assert!(setup["prior_job_run_id"].is_null(), "{setup}");
    assert_eq!(
        setup["prior_foreign_run"],
        json!({"run_id": leaf, "machine_id": FOLLOWER}),
        "{setup}"
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["implement"], true, "{resumed}");
    assert_eq!(resumed["repair"]["trigger"], "review", "{resumed}");
    assert_eq!(resumed["source_run_id"], leaf.as_str(), "{resumed}");
    assert_eq!(resumed["source_machine_id"], FOLLOWER, "{resumed}");
    assert_eq!(resumed["source_sha"], head.as_str(), "{resumed}");
    assert!(!resumed.to_string().contains(UNRELATED), "{resumed}");
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(checkout.join("src/f0.rs")).unwrap(),
        CARRIED,
        "the follower's change is applied for the implementer to continue"
    );
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]).trim(), base);

    let note = resume_note(&pair, &task);
    assert!(note.starts_with("resumed_repaired: "), "{note}");
    assert!(note.contains(&format!("machine={FOLLOWER}")), "{note}");
    assert!(note.contains(&format!("source_run={leaf}")), "{note}");
    assert!(note.contains(&format!("source_sha={head}")), "{note}");
    assert!(!note.contains(UNRELATED), "{note}");
}

/// [ORB-14603] A claim that failed before committing kept no candidate. The
/// owner's own run implements fresh, says the foreign machine's run kept
/// nothing, and does not resume what an unrelated owner run under the same
/// id preserved.
fn an_owner_local_run_never_reads_a_local_run_sharing_the_leafs_id() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    owner_published(&pair);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    pair.leaf_fails_with(&leaf, "the implementer gave up");
    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(pair.owner_status(&task), "blocked");
    owner_run_named(&pair, &leaf, &task);
    returned_to_backlog(&pair, &task);

    let (setup, resumed) = owner_local_run(&pair, &task);
    assert_eq!(
        setup["prior_foreign_run"]["machine_id"], FOLLOWER,
        "{setup}"
    );
    assert_eq!(resumed["outcome"], "fresh", "{resumed}");
    assert_eq!(resumed["reason_code"], "no_candidate", "{resumed}");
    let reason = resumed["reason"].as_str().unwrap_or_default();
    assert!(reason.contains(FOLLOWER), "{reason}");
    assert!(reason.contains(&leaf), "{reason}");
    assert!(resumed["source_sha"].is_null(), "{resumed}");
    assert!(!resumed.to_string().contains(UNRELATED), "{resumed}");
}

/// [ORB-14603] A kept candidate the owner cannot fetch — its follower could
/// not carry it to `origin` — is set aside by the owner's own run with a
/// typed reason in the task's history naming the claim and the machine that
/// holds it.
fn an_owner_local_run_records_why_it_sets_a_kept_candidate_aside() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    let follower = host_checkout(&pair, &pair);
    let unreachable = pair.follower_repo.with_file_name("unreachable.git");
    git(
        &follower,
        &[
            "config",
            "remote.origin.pushurl",
            unreachable.to_str().unwrap(),
        ],
    );
    let (_, leaf, head, carry) = committed_then_failed(&pair, &follower, &base);
    assert_eq!(carry["carry"], "failed", "{carry}");
    assert_eq!(pair.owner_status(&task), "blocked");
    returned_to_backlog(&pair, &task);

    let (_, resumed) = owner_local_run(&pair, &task);
    assert_eq!(resumed["outcome"], "fresh", "{resumed}");
    assert_eq!(resumed["implement"], true, "{resumed}");
    assert_eq!(resumed["reason_code"], "not_durable", "{resumed}");
    assert_eq!(resumed["source_machine_id"], FOLLOWER, "{resumed}");
    assert_eq!(resumed["source_sha"], head.as_str(), "{resumed}");
    let note = resume_note(&pair, &task);
    assert!(note.starts_with("fresh: "), "{note}");
    assert!(note.contains("claim=claim-"), "{note}");
    assert!(note.contains(&format!("machine={FOLLOWER}")), "{note}");
    assert!(note.contains(&format!("source_run={leaf}")), "{note}");
    assert!(note.contains("reason_code=not_durable"), "{note}");
}

/// The owner's own `task_pr_pipeline` run of `task` commits a candidate in its
/// worktree, then its required validation fails on base `base` exactly as on
/// the candidate, and the run's failure handoff holds the task. Returns the
/// run, the candidate commit and the handoff's output.
fn owner_run_held_on_red_base(pair: &Pair, task: &str, base: &str) -> (String, String, Value) {
    let owner = &pair.wire.owner;
    let run = owner_jobs(pair)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), None, None)
        .unwrap()
        .run_id;
    let setup = engine_action(
        owner,
        "worktree_setup",
        &json!({
            "job_run_id": run,
            "run_id": run,
            "task_ids": [task],
            "base": "main",
            "base_sync": "local",
            "dependency_delivery": "ignore",
        }),
    );
    orbit_core::test_support::EngineHost::new(owner.run())
        .apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(run.clone()),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("the run admits the task");
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    std::fs::write(checkout.join("src/f0.rs"), CARRIED).unwrap();
    git(&checkout, &["commit", "-q", "-am", "candidate"]);
    let head = git(&checkout, &["rev-parse", "HEAD"]).trim().to_string();
    let hold = BaselineRedHold {
        base_ref: "main".into(),
        base_sha: base.into(),
        command: "make ci-fast".into(),
        run_id: run.clone(),
        selection: None,
        failures: Default::default(),
    };
    let handoff = engine_action(
        owner,
        "pr_failure_handoff",
        &json!({
            "failed_step_id": "validate",
            "error_code": "baseline_red",
            "error_message": hold.text("make ci-fast fails on the base exactly as here"),
            "run_id": run,
            "job_input": {"task_ids": [task]},
            "pipeline": {"worktree": {"job_run_id": run, "workspace_path": checkout}},
        }),
    );
    assert_eq!(handoff["decision"], "held_baseline_red", "{handoff}");
    assert_eq!(handoff["head_sha"], head.as_str(), "{handoff}");
    assert_eq!(pair.owner_status(task), "backlog", "the task is held");
    let history = task::get_task_history(owner.stored(), task).unwrap();
    let entry = history
        .iter()
        .rev()
        .find(|entry| entry.event == CANDIDATE_HELD_EVENT)
        .expect("the hold records where the candidate is");
    let Some(TaskDecision::CandidateHeld(held)) = &entry.decision else {
        panic!("the held candidate is a typed decision: {entry:?}");
    };
    assert_eq!(held.head_sha, head);
    assert_eq!(held.run_id, run);
    assert_eq!(
        entry.note,
        Some(held.text()),
        "the note is unchanged beside the decision"
    );
    let comments = task::get_task_comments(owner.stored(), task).unwrap();
    let comment = comments
        .iter()
        .find(|comment| {
            comment
                .message
                .starts_with("Validation failed because the base")
        })
        .expect("the hold comment points to the run");
    assert_eq!(comment.message.lines().count(), 1);
    assert!(
        comment
            .message
            .contains(&format!("orbit run show {run} --json"))
    );
    (run, head, handoff)
}

/// An operator returns the held task to the backlog, which supersedes the
/// red-base hold so admission hands the task out again.
fn hold_superseded(pair: &Pair, task: &str) {
    for status in [TaskStatus::Blocked, TaskStatus::Backlog] {
        task::update_task_as_human(
            pair.wire.owner.run(),
            task,
            orbit_core::app::task::TaskUpdateParams {
                status: Some(status),
                ..Default::default()
            },
            "human:on-call".into(),
        )
        .expect("operator status change");
    }
}

/// [ORB-14905] An owner-local run held on a red base pushes its candidate to
/// a durable ref on `origin`, and the task's next claim — on a host with its
/// own object store — resumes that commit instead of implementing anew.
fn a_red_base_hold_carries_its_candidate_to_another_hosts_claim() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    let (run, head, handoff) = owner_run_held_on_red_base(&pair, &task, &base);

    let reference = format!("refs/orbit/candidates/{task}/{run}");
    assert_eq!(handoff["carry"], "durable", "{handoff}");
    assert_eq!(handoff["durable_ref"], reference.as_str(), "{handoff}");
    assert!(handoff.get("carry_failure").is_none(), "{handoff}");
    assert_eq!(
        git(&bare(&pair), &["rev-parse", &reference]).trim(),
        head,
        "origin holds the held candidate at its durable ref"
    );
    hold_superseded(&pair, &task);

    let second = pair.another_host(SECOND);
    let repo = host_checkout(&pair, &second);
    assert!(
        !has_commit(&repo, &head),
        "the second host's object store starts without the candidate"
    );
    let drain = second.run_drain();
    let next = second.running_leaf(&drain, 1);
    assert_eq!(second.claimed_task(&next), task, "the task is pulled again");
    let offered = claim_candidate(&second, &next).expect("the claim carries the held candidate");
    assert_eq!(offered.head_sha, head);
    assert_eq!(offered.durable_ref.as_deref(), Some(reference.as_str()));
    assert_eq!(offered.source_run_id.as_deref(), Some(run.as_str()));
    let input = second
        .follower_jobs
        .get_job_run(&next)
        .unwrap()
        .and_then(|run| run.input)
        .expect("leaf input");

    let resumed = engine_action(
        &second.follower,
        "candidate_resume",
        &json!({
            "job_run_id": next,
            "task_ids": [task],
            "workspace_path": repo,
            "base_sha": base,
            "candidate": input["resume_candidate"],
            "claimed": true,
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["repair"]["trigger"], "continuation", "{resumed}");
    assert_eq!(resumed["source_sha"], head.as_str(), "{resumed}");
    assert_eq!(resumed["source_run_id"], run.as_str(), "{resumed}");
    assert!(has_commit(&repo, &head), "the candidate was fetched");
    assert_eq!(
        std::fs::read_to_string(repo.join("src/f0.rs")).unwrap(),
        CARRIED,
        "the held change is applied for the implementer to continue"
    );
}

/// [ORB-14905] When `origin` refuses the held candidate's push, the task is
/// still held. The hold's output has `carry: failed`, the push diagnostic as
/// `carry_failure` and no `durable_ref`, and the hold's comment is the one line
/// naming the run. Another host's claim implements fresh, and the owner's
/// history records that with a `not_durable` reason.
fn a_red_base_hold_whose_push_is_refused_stays_host_local() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    // The owner can fetch from `origin`, but its pushes go nowhere.
    let unreachable = pair.owner_repo.with_file_name("unreachable.git");
    git(
        &pair.owner_repo,
        &[
            "config",
            "remote.origin.pushurl",
            unreachable.to_str().unwrap(),
        ],
    );
    let (run, head, handoff) = owner_run_held_on_red_base(&pair, &task, &base);

    assert_eq!(handoff["carry"], "failed", "{handoff}");
    assert!(handoff.get("durable_ref").is_none(), "{handoff}");
    let failure = handoff["carry_failure"].as_str().unwrap_or_default();
    assert!(!failure.is_empty(), "the push diagnostic: {handoff}");
    let reference = format!("refs/orbit/candidates/{task}/{run}");
    assert!(
        crate::git_test_support::command()
            .arg("-C")
            .arg(bare(&pair))
            .args(["rev-parse", "--verify", "--quiet", &reference])
            .output()
            .unwrap()
            .stdout
            .is_empty(),
        "nothing reached origin"
    );
    hold_superseded(&pair, &task);

    let second = pair.another_host(SECOND);
    let drain = second.run_drain();
    let next = second.running_leaf(&drain, 1);
    assert_eq!(second.claimed_task(&next), task);
    assert!(
        claim_candidate(&second, &next).is_none(),
        "another host cannot fetch the held candidate, so it implements fresh"
    );
    let history = task::get_task_history(pair.wire.owner.stored(), &task).unwrap();
    let fresh = history
        .iter()
        .rev()
        .find(|entry| entry.event == CANDIDATE_RESUME_EVENT)
        .expect("the owner records why the claim implements fresh");
    let note = fresh.note.as_deref().unwrap_or_default();
    assert!(note.starts_with("fresh: "), "{note}");
    assert!(note.contains("reason=not_durable"), "{note}");
    assert!(note.contains(&head), "{note}");
}

/// [ORB-15308] The claim pushed its candidate, opened #41 and failed in its
/// before-landing review: a candidate failure, so the owner blocks the task
/// and records the candidate on it [ORB-16770]. On-call requeues it, which
/// reports the candidate it resumes; the next claim on the same host is
/// handed the kept candidate with its pull request, and its resume takes
/// over the published branch from the earlier claim's retained checkout, so
/// the leaf's push and `pr_open` go through #41 rather than a second PR.
fn a_requeued_claim_continues_its_published_branch_and_pull_request() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    let first = host_checkout(&pair, &pair);
    let branch = format!("orbit/{task}-aaaaaaaa");
    git(&first, &["checkout", "-q", "-b", &branch]);
    std::fs::write(first.join("src/f0.rs"), CARRIED).unwrap();
    git(&first, &["commit", "-q", "-am", "candidate"]);
    git(&first, &["push", "-q", "origin", &branch]);
    let head = git(&first, &["rev-parse", "HEAD"]).trim().to_string();

    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), task);
    let steps = json!({
        "worktree": {"workspace_path": first, "head_ref": branch, "base_sha": base},
        "commit": {"commit_sha": head},
        "prepare_branch": {"head": branch, "head_sha": head, "base": "main", "base_sha": base},
        "sync_base": {"head": branch, "head_sha": head, "base": "main", "base_sha": base},
        "review_gate_admit": {"applies": false},
        "review_gate_settle": {"applies": false},
        "validate": {"decision": "passed"},
        "push": {"branch": branch, "local_sha": head},
        "pr_open": {"pr_number": "41"},
        "landing_review_gate_admit": {"admitted": true},
    });
    let carry = landing_review_failed(
        &pair,
        &leaf,
        &steps,
        "the before-landing review timed out with a partial report",
    );
    assert_eq!(carry["carry"], "published", "{carry}");
    assert_eq!(carry["head_sha"], head.as_str(), "{carry}");
    assert!(
        git(&bare(&pair), &["for-each-ref", "refs/orbit/candidates/"])
            .trim()
            .is_empty(),
        "a leaf whose local tip is its pushed head pushes nothing more"
    );
    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(pair.owner_status(&task), "blocked", "a candidate failure");
    let kept = settled_candidate(&pair, &leaf, "Fail");
    assert_eq!(kept["published"], true, "{kept}");
    assert_eq!(kept["pull_request"], "41", "{kept}");
    assert_eq!(
        kept["failed_step_id"], "landing_review_gate_settle",
        "{kept}"
    );
    // [ORB-16770] The owner's task records the kept candidate, and the
    // owner's requeue reports that its next run continues it.
    let recorded = task::get_task_history(pair.wire.owner.stored(), &task)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == orbit_types::task::CLAIM_CANDIDATE_KEPT_EVENT)
        .and_then(|entry| entry.note)
        .expect("the settlement records the kept candidate on the task");
    assert!(
        recorded.contains(&head) && recorded.contains(&branch) && recorded.contains("#41"),
        "the record names the commit, its branch and pull request: {recorded}"
    );
    let requeued = task::requeue_task_as_operator(
        pair.wire.owner.run(),
        &task,
        "keep the reviewed candidate",
        task::OperatorRequeueDisposition::Resume,
        None,
    )
    .expect("the owner requeues the blocked task");
    let resumes = &requeued["resumes"];
    assert_eq!(resumes["source"], "claim", "{requeued:#}");
    assert_eq!(resumes["head_sha"], head.as_str(), "{requeued:#}");
    assert_eq!(resumes["branch"], branch.as_str(), "{requeued:#}");
    assert_eq!(resumes["pull_request"], "41", "{requeued:#}");
    assert_eq!(resumes["host_local"], false, "{requeued:#}");
    assert_eq!(pair.owner_status(&task), "backlog");
    let drain = pair.run_drain();
    let next = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&next), task, "the task is pulled again");
    let offered = claim_candidate(&pair, &next).expect("the requeue keeps the candidate");
    assert_eq!(
        (offered.branch.as_str(), offered.head_sha.as_str()),
        (branch.as_str(), head.as_str())
    );
    assert!(offered.published);
    assert_eq!(offered.pull_request.as_deref(), Some("41"));
    let input = pair
        .follower_jobs
        .get_job_run(&next)
        .unwrap()
        .and_then(|run| run.input)
        .expect("leaf input");

    // The next leaf's worktree, on a branch named for its own run, beside
    // the earlier claim's checkout that still holds the published branch.
    let checkout = first.with_file_name("next-claim");
    let ours = format!("orbit/{task}-bbbbbbbb");
    git(
        &first,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &ours,
            checkout.to_str().unwrap(),
            &base,
        ],
    );
    let resumed = engine_action(
        &pair.follower,
        "candidate_resume",
        &json!({
            "job_run_id": next,
            "task_ids": [task],
            "workspace_path": checkout,
            "base_sha": base,
            "candidate": input["resume_candidate"],
            "claimed": true,
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["source_sha"], head.as_str(), "{resumed}");
    assert_eq!(resumed["prior_pull_request"], "41", "{resumed}");
    assert_eq!(resumed["reused_branch"], branch.as_str(), "{resumed}");
    assert_eq!(resumed["reused_head_sha"], head.as_str(), "{resumed}");
    assert_eq!(
        git(&checkout, &["symbolic-ref", "--short", "HEAD"]).trim(),
        branch,
        "the leaf continues on the published branch"
    );
    assert_eq!(
        std::fs::read_to_string(checkout.join("src/f0.rs")).unwrap(),
        CARRIED,
        "the candidate is applied for the implementer to continue"
    );
    assert_eq!(
        git(&first, &["rev-parse", "HEAD"]).trim(),
        head,
        "the earlier checkout keeps its commit on a branch renamed aside"
    );
}

/// `leaf`, whose pipeline state holds `steps`, fails at its before-landing
/// review settlement with `error`, after its failure hook ran over that
/// state the way the engine runs a job's `failure_activity`. Returns the
/// hook's output, checkpointed on the run.
fn landing_review_failed(pair: &Pair, leaf: &str, steps: &Value, error: &str) -> Value {
    landing_review_stopped(pair, leaf, steps, error, JobRunState::Failed)
}

fn landing_review_stopped(
    pair: &Pair,
    leaf: &str,
    steps: &Value,
    error: &str,
    terminal: JobRunState,
) -> Value {
    let task = pair.claimed_task(leaf);
    let mut state = orbit_core::app::run::read_run_state(pair.follower.stored(), leaf)
        .unwrap()
        .unwrap();
    for (step, output) in steps.as_object().unwrap() {
        state.pipeline[step] = output.clone();
    }
    let carry = engine_action(
        &pair.follower,
        "claim_candidate_carry",
        &json!({
            "failed_step_id": "landing_review_gate_settle",
            "activity_name": "review_gate_settle",
            "error_code": "execution_failed",
            "error_message": error,
            "job_input": {"task_ids": [task]},
            "pipeline": steps,
            "run_id": leaf,
        }),
    );
    state.record_failure_activity(
        "claim_candidate_carry".into(),
        "landing_review_gate_settle".into(),
        carry.clone(),
    );
    orbit_core::app::run::write_run_state(pair.follower.stored(), leaf, &state).unwrap();
    let now = Utc::now();
    pair.follower_jobs
        .complete_job_run_step(
            leaf,
            &JobRunStepParams {
                lock_wait_ms: None,
                step_index: 0,
                target_type: JobTargetType::Activity,
                target_id: "landing_review_gate_settle".into(),
                started_at: now,
                finished_at: now,
                duration_ms: None,
                exit_code: Some(1),
                agent_response_json: None,
                state: terminal,
                error_code: Some("review_gate_blocked".into()),
                error_message: Some(error.into()),
            },
        )
        .unwrap();
    pair.follower_jobs
        .finalize_job_run(leaf, terminal, now, None)
        .unwrap();
    carry
}

/// [ORB-15602] The claim pushed its candidate and opened #41; its
/// before-landing reviewer committed a fix in the leaf's worktree and the
/// review was rejected, so the fix was never pushed. The failure hook
/// carries the reviewer-fixed tip to the durable ref, the owner keeps that
/// tip, and the task's next claim on a host whose object store never had the
/// fix resumes it, fix included.
fn a_rejected_landing_reviews_unpushed_fix_survives_to_another_host() {
    landing_review_fix_resumes(true, JobRunState::Failed);
}

/// A carry push failure must keep the reviewer's local tip for this host's
/// next claim, rather than silently offering the older published head.
fn a_rejected_landing_reviews_uncarried_fix_resumes_on_its_host() {
    landing_review_fix_resumes(false, JobRunState::Failed);
}

/// A held leaf without a named external-evidence hold still settles its
/// carried candidate; the reviewer-fixed tip must survive that terminal
/// state just as it survives a failed review.
fn a_held_landing_reviews_unpushed_fix_survives_to_another_host() {
    landing_review_fix_resumes(true, JobRunState::Held);
}

fn landing_review_fix_resumes(carry_available: bool, terminal: JobRunState) {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let base = owner_published(&pair);
    let first = host_checkout(&pair, &pair);
    let branch = format!("orbit/{task}-aaaaaaaa");
    git(&first, &["checkout", "-q", "-b", &branch]);
    std::fs::write(first.join("src/f0.rs"), CARRIED).unwrap();
    git(&first, &["commit", "-q", "-am", "candidate"]);
    git(&first, &["push", "-q", "origin", &branch]);
    let published = git(&first, &["rev-parse", "HEAD"]).trim().to_string();
    let reviewed = "fn work() { carried(); reviewed(); }\n";
    std::fs::write(first.join("src/f0.rs"), reviewed).unwrap();
    git(&first, &["commit", "-q", "-am", "reviewer fix"]);
    let fixed = git(&first, &["rev-parse", "HEAD"]).trim().to_string();
    if !carry_available {
        let unreachable = first.with_file_name("unreachable.git");
        git(
            &first,
            &[
                "config",
                "remote.origin.pushurl",
                unreachable.to_str().unwrap(),
            ],
        );
    }

    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), task);
    let steps = json!({
        "worktree": {"workspace_path": first, "head_ref": branch, "base_sha": base},
        "commit": {"commit_sha": published},
        "prepare_branch": {"head": branch, "head_sha": published, "base": "main", "base_sha": base},
        "sync_base": {"head": branch, "head_sha": published, "base": "main", "base_sha": base},
        "review_gate_admit": {"applies": false},
        "review_gate_settle": {"applies": false},
        "validate": {"decision": "passed"},
        "push": {"branch": branch, "local_sha": published},
        "pr_open": {"pr_number": "41"},
        "landing_review_gate_admit": {"admitted": true},
    });
    let carry = landing_review_stopped(
        &pair,
        &leaf,
        &steps,
        "review_gate_blocked: verdict reject",
        terminal,
    );
    assert_eq!(
        pair.follower_jobs
            .get_job_run(&leaf)
            .unwrap()
            .unwrap()
            .state,
        terminal
    );
    let reference = format!("refs/orbit/candidates/{task}/{leaf}");
    assert_eq!(
        carry["carry"],
        if carry_available { "durable" } else { "failed" },
        "{carry}"
    );
    assert_eq!(carry["head_sha"], fixed.as_str(), "{carry}");
    assert_eq!(carry["published_sha"], published.as_str(), "{carry}");
    if carry_available {
        assert_eq!(carry["durable_ref"], reference.as_str(), "{carry}");
        assert_eq!(
            git(&bare(&pair), &["rev-parse", &reference]).trim(),
            fixed,
            "origin holds the reviewer-fixed tip at the durable ref"
        );
    } else {
        assert!(carry.get("durable_ref").is_none(), "{carry}");
        assert!(carry["reason"].as_str().is_some(), "{carry}");
    }
    assert_eq!(
        git(
            &bare(&pair),
            &["rev-parse", &format!("refs/heads/{branch}")]
        )
        .trim(),
        published,
        "the pull request's branch is left at its published head"
    );

    pair.pass_over(&drain, json!({"window_expired": true}));
    assert_eq!(pair.owner_status(&task), "blocked", "a candidate failure");
    let kept = settled_candidate(&pair, &leaf, "Fail");
    assert_eq!(kept["head_sha"], fixed.as_str(), "{kept}");
    assert_eq!(kept["pull_request"], "41", "{kept}");
    assert!(kept.get("published").is_none(), "{kept}");
    if !carry_available {
        assert!(kept.get("durable_ref").is_none(), "{kept}");
        assert!(kept["carry_failure"].as_str().is_some(), "{kept}");
        returned_to_backlog(&pair, &task);
        git(&first, &["checkout", "-q", "main"]);
        let drain = pair.run_drain();
        let next = pair.running_leaf(&drain, 1);
        assert_eq!(pair.claimed_task(&next), task);
        let offered = claim_candidate(&pair, &next).expect("the holding host resumes the fix");
        assert_eq!(offered.head_sha, fixed);
        let input = pair
            .follower_jobs
            .get_job_run(&next)
            .unwrap()
            .unwrap()
            .input
            .unwrap();
        let resumed = engine_action(
            &pair.follower,
            "candidate_resume",
            &json!({
                "job_run_id": next,
                "task_ids": [task],
                "workspace_path": first,
                "base_sha": base,
                "candidate": input["resume_candidate"],
                "claimed": true,
            }),
        );
        assert_eq!(resumed["source_sha"], fixed.as_str(), "{resumed}");
        assert_eq!(
            std::fs::read_to_string(first.join("src/f0.rs")).unwrap(),
            reviewed
        );
        return;
    }
    assert_eq!(kept["durable_ref"], reference.as_str(), "{kept}");

    returned_to_backlog(&pair, &task);
    let second = pair.another_host(SECOND);
    let repo = host_checkout(&pair, &second);
    assert!(!has_commit(&repo, &fixed));
    let drain = second.run_drain();
    let next = second.running_leaf(&drain, 1);
    assert_eq!(second.claimed_task(&next), task, "the task is pulled again");
    let offered = claim_candidate(&second, &next).expect("the claim carries the candidate");
    assert_eq!(offered.head_sha, fixed);
    assert_eq!(offered.durable_ref.as_deref(), Some(reference.as_str()));
    let input = second
        .follower_jobs
        .get_job_run(&next)
        .unwrap()
        .and_then(|run| run.input)
        .expect("leaf input");
    let resumed = engine_action(
        &second.follower,
        "candidate_resume",
        &json!({
            "job_run_id": next,
            "task_ids": [task],
            "workspace_path": repo,
            "base_sha": base,
            "candidate": input["resume_candidate"],
            "claimed": true,
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["source_sha"], fixed.as_str(), "{resumed}");
    assert_eq!(resumed["prior_pull_request"], "41", "{resumed}");
    assert!(
        resumed["branch_reuse_refused"].is_string(),
        "the unpushed tip is not the PR branch's head, so the leaf supersedes #41: {resumed}"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("src/f0.rs")).unwrap(),
        reviewed,
        "the reviewer's fix is applied for the next claim to continue"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_carried_candidate_resumes_on_another_host_scenarios,
    a_carried_candidate_resumes_on_another_host,
    an_uncarried_candidate_is_fresh_elsewhere_with_a_typed_reason,
    an_owner_local_run_continues_a_failed_claims_candidate,
    an_owner_local_run_never_reads_a_local_run_sharing_the_leafs_id,
    an_owner_local_run_records_why_it_sets_a_kept_candidate_aside,
    a_red_base_hold_carries_its_candidate_to_another_hosts_claim,
    a_red_base_hold_whose_push_is_refused_stays_host_local,
    a_requeued_claim_continues_its_published_branch_and_pull_request,
    a_candidateless_local_attempt_reports_distinct_requeue_routes
);

crate::scenario_table!(
    a_rejected_landing_reviews_unpushed_fix_survives_to_another_host_scenarios,
    a_rejected_landing_reviews_unpushed_fix_survives_to_another_host,
    a_rejected_landing_reviews_uncarried_fix_resumes_on_its_host,
    a_held_landing_reviews_unpushed_fix_survives_to_another_host
);
