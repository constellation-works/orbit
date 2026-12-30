//! An owner that accepts a claimed leaf's before-PR review records its
//! certificate, so its after-landing review excludes the reviewed tree
//! [ORB-13895].
//!
//! The claim is admitted on the owner's commit boundary directly, as a
//! gate-running leaf's pull is; `claimed_review` drives the leaf's gate
//! itself [ORB-13908]. [`ReviewedHandoff`] is that accepted handoff, shared
//! with `rebased_landing`.

use orbit_automation::review::{combined_task_meaning_digest, task_meaning_digest};
use orbit_core::app::task;
use orbit_store::contract::{
    AdmissionIdentity, AdmissionLookup, AdmissionOrdering, AdmissionRequest,
    AdmissionReviewContract, AdmissionRunContext, AdmissionShipContract, ClaimEvidence,
    ExecutionLocation, HandoffReviewObservation,
};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_store::{AdmissionCall, TaskCoordination};
use orbit_types::identity::lower_hex;
use orbit_types::task::TaskArtifact;
use orbit_types::workflow::AutoTaskDefinition;
use orbit_types::workflow::automation::AutomationState;
use orbit_types::workflow::handoff::{HandoffArtifactRef, HandoffReviewEvidence};
use orbit_types::workflow::{
    CommitIdentity, REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, ReviewBudget, ReviewCertificate,
    ReviewConsumption, ReviewValidation, ReviewVerdict, ReviewerIdentity, ValidationOutcome,
    ValidationRole,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use super::*;
use crate::admission_test_support::{
    admission_request, admission_review_contract, admission_ship_contract,
};

const REPOSITORY: &str = "owner/repository";

const CONSUMER: &str = "landed-review";

pub(super) fn revision(repo: &Path, spec: &str) -> SourceRevision {
    SourceRevision {
        commit: git(repo, &["rev-parse", spec]).trim().to_string(),
        tree: git(repo, &["rev-parse", &format!("{spec}^{{tree}}")])
            .trim()
            .to_string(),
    }
}

fn commit_identity(revision: &SourceRevision, subject: &str) -> CommitIdentity {
    CommitIdentity {
        commit: revision.commit.clone(),
        tree: revision.tree.clone(),
        author: "Orbit Test".into(),
        committer: "Orbit Test".into(),
        subject: subject.into(),
    }
}

/// A follower's reviewed candidate — an implementation commit and the
/// reviewer's fix commit on the owner's base — is accepted under a
/// before-PR claim. The owner's review store then holds the certificate the
/// handoff pinned, and once the pull request squash-merges onto the reviewed
/// base, the owner's after-landing consumer excludes that delivery instead of
/// queueing it for review.
#[test]
fn an_accepted_before_pr_handoff_covers_its_landing() {
    if !isolated(
        module_path!(),
        "an_accepted_before_pr_handoff_covers_its_landing",
    ) {
        return;
    }
    let reviewed = ReviewedHandoff::accept(ReviewTiming::BeforePr);
    assert_eq!(
        reviewed
            .owner
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| snapshot.review().certificate(
                &reviewed.owner.base().workspace_id().unwrap(),
                "follower-attempt"
            ))
            .unwrap(),
        Some(reviewed.certificate.clone()),
        "the owner's review store holds the follower's certificate"
    );

    // The reviewed pull request squash-merges onto the reviewed base.
    let landed = reviewed.squash_merge(42, &reviewed.candidate.commit);
    let state = reviewed.observe();
    // Only an exclusion retires a landing without examining it: the
    // certificate covers the squash tree, so the cursor passes it with no
    // review debt and no review job.
    assert_eq!(state.covered.commit, landed, "{state:#?}");
    assert_eq!(state.covered.tree, reviewed.candidate.tree, "{state:#?}");
    assert!(state.pending_commits.is_empty(), "{state:#?}");
    assert!(state.pending.is_empty(), "{state:#?}");
    assert!(state.active.is_none(), "{state:#?}");
}

/// An owner with a `landed_code_review_v1` consumer on `main` that has
/// accepted a follower's reviewed handoff for `orbit/<task>`: the reviewer
/// fixed the implementation on the baseline, and the certificate the leaf
/// sent is recorded in the owner's review store.
pub(super) struct ReviewedHandoff {
    _root: TempDir,
    pub(super) owner: Run,
    pub(super) repo: PathBuf,
    definition: AutoTaskDefinition,
    pub(super) branch: String,
    pub(super) candidate: SourceRevision,
    pub(super) certificate: ReviewCertificate,
}

impl ReviewedHandoff {
    pub(super) fn accept(timing: ReviewTiming) -> Self {
        Self::accept_with_commands(timing, Vec::new())
    }

    pub(super) fn accept_with_commands(timing: ReviewTiming, commands: Vec<String>) -> Self {
        Self::accept_after(timing, commands, |_, _| {})
    }

    /// `while_running` acts on the owner's task under the running claim, after
    /// the leaf's certificate is recorded and before the handoff.
    fn accept_after(
        timing: ReviewTiming,
        commands: Vec<String>,
        while_running: impl FnOnce(&Run, &str),
    ) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        if !commands.is_empty() {
            let orbit = root.path().join(OWNER).join("repo/.orbit");
            std::fs::create_dir_all(&orbit).unwrap();
            std::fs::write(
                orbit.join("config.toml"),
                format!(
                    "[workflow]\nrequired_validation_commands = {}\n",
                    serde_json::to_string(&commands).unwrap()
                ),
            )
            .unwrap();
        }
        let (owner, repo) = open_runtime(root.path(), OWNER);
        let task_id = backlog_task(&owner, &repo, "src/work.rs", None);

        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
        if !commands.is_empty() {
            std::fs::create_dir_all(repo.join(".github/workflows")).unwrap();
            std::fs::write(repo.join(".github/workflows/ci.yml"),"name: CI\non: [pull_request]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo test\n").unwrap();
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "baseline"]);
        git(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                &format!("https://github.com/{REPOSITORY}.git"),
            ],
        );
        install_pull_lookup();
        orbit_core::adapter::tool_execution::run_tool(
            &owner,
            "orbit.auto_task.add",
            json!({
                "name": CONSUMER,
                "schedule": {"deliveries_landed": {
                    "branch": "main",
                    "owner_machine": OWNER,
                    "threshold": 1,
                    "max_wait_minutes": 60,
                    "coverage": "landed_code_review_v1",
                    "max_items": 20,
                    "retries": 0,
                }},
                "template": {"title": "Review landed deliveries"},
            }),
        )
        .expect("consumer");
        orbit_core::app::auto_task::auto_task_toggle(&owner, CONSUMER, true).unwrap();
        let definition = orbit_core::app::auto_task::auto_task_show(owner.base(), CONSUMER)
            .unwrap()
            .unwrap();
        publish_origin(&repo);
        evaluate_landing(&owner, &definition);

        let base = revision(&repo, "HEAD");
        let branch = format!("orbit/{task_id}");
        git(&repo, &["checkout", "-q", "-b", &branch]);
        std::fs::write(repo.join("src/work.rs"), "fn work() { todo!() }\n").unwrap();
        git(&repo, &["commit", "-q", "-am", "Implement"]);
        let implementation = revision(&repo, "HEAD");
        std::fs::write(repo.join("src/work.rs"), "fn work() {}\n// reviewed\n").unwrap();
        git(&repo, &["commit", "-q", "-am", "Reviewer fixes"]);
        let candidate = revision(&repo, "HEAD");
        git(&repo, &["checkout", "-q", "main"]);

        // The claim a gate-running leaf's pull admits under the owner's
        // captured review contract.
        let ship = AdmissionShipContract {
            before_pr: timing == ReviewTiming::BeforePr,
            before_landing: timing == ReviewTiming::BeforeLanding,
            review: Some(AdmissionReviewContract {
                crew: Some("reviewer".into()),
                required_validation_commands: Some(commands.clone()),
                ..admission_review_contract()
            }),
            ..admission_ship_contract()
        };
        let boundary = TaskCoordination::open(
            owner.stored().sqlite_store().unwrap(),
            TaskRegistryStore::open(&task_registry_path(&owner.base().global_root())).unwrap(),
            owner.base().workspace_id().unwrap(),
        )
        .unwrap();
        let request = AdmissionRequest {
            review_gate: true,
            // The owner admits only its own version, passed to `admit_task` below.
            caller_version: "test".into(),
            ..admission_request(
                "reviewed-pull".into(),
                AdmissionRunContext {
                    run_id: "drain".into(),
                    job_name: "workspace_pull_pipeline".into(),
                    machine_name: None,
                },
                ship.clone(),
            )
        };
        let AdmissionLookup::Found { receipt, .. } = boundary
            .admit_task(AdmissionCall {
                identity: &AdmissionIdentity::trusted_remote(ExecutionLocation {
                    machine_id: FOLLOWER.into(),
                    machine_name: None,
                }),
                request: &request,
                ordering: &AdmissionOrdering::default(),
                owner_version: "test",
                repo_root: &repo,
                orbit_dir: &repo.join(".orbit"),
                admission_holds: &BTreeMap::new(),
                held: &BTreeMap::new(),
                validation_hold: &|_, _, _| Ok(None),
                effective_task: None,
                guidance_capture: None,
            })
            .expect("admit")
        else {
            panic!("no receipt");
        };
        let claim = receipt.claim.expect("claim");
        assert_eq!(claim.task_id, task_id);
        let run = ClaimRun {
            machine_id: FOLLOWER.into(),
            run_id: "leaf".into(),
        };
        task::mutate_execution_claim(
            owner.host(),
            Some(&ClaimInvocation::trusted_worker(
                task_id.clone(),
                claim.claim_id.clone(),
                FOLLOWER.into(),
                None,
            )),
            "bind",
            &ClaimMutation::Bind {
                run: run.clone(),
                ship,
            },
        )
        .expect("bind");
        let worker = ClaimInvocation::trusted_worker(
            task_id.clone(),
            claim.claim_id.clone(),
            FOLLOWER.into(),
            Some(run),
        );

        // The leaf's gate issued this certificate and sent it as claim evidence.
        let task = task::get_task(owner.stored(), &task_id).unwrap();
        let mut certificate = ReviewCertificate {
            schema_version: REVIEW_CONTRACT_VERSION,
            attempt_id: "follower-attempt".into(),
            lineage_key: "follower-lineage".into(),
            task_ids: vec![task_id.clone()],
            task_meaning_digest: combined_task_meaning_digest(&[(
                task_id.clone(),
                task_meaning_digest(&task).unwrap(),
            )])
            .unwrap(),
            repository: REPOSITORY.into(),
            base: base.clone(),
            reviewed_candidate: implementation.clone(),
            final_candidate: candidate.clone(),
            implementation_commits: vec![commit_identity(&implementation, "Implement")],
            repair_commits: vec![commit_identity(&candidate, "Reviewer fixes")],
            verdict: ReviewVerdict::AcceptWithFixes,
            assurance: ReviewVerdict::AcceptWithFixes.assurance(),
            findings: vec![],
            validation: vec![ReviewValidation {
                id: None,
                command: "cargo test".into(),
                outcome: ValidationOutcome::Passed,
                role: ValidationRole::Required,
                note: None,
                check: None,
                control: None,
                sources: Vec::new(),
                mutation_target: Vec::new(),
                repaired_blob: Default::default(),
                deferred: Vec::new(),
                baseline: None,
            }],
            required_validation_commands: Some(commands.clone()),
            baseline_commands: Vec::new(),
            validation_complete: true,
            reviewer: ReviewerIdentity {
                crew: "reviewer".into(),
                provider: "provider".into(),
                model: "model".into(),
                reasoning_effort: None,
                implementer_model: None,
                same_model_as_implementer: false,
            },
            consumed: ReviewConsumption::default(),
            budget: ReviewBudget::default(),
            escalation: None,
            retained_obligations: vec![],
            retired_validation: vec![],
            validation_scope: vec![],
            selectors_widened: vec![],
            evidence_carried: None,
            baseline_red: Vec::new(),
            host_overrides: Vec::new(),
            known_red: Vec::new(),
            host_evidence: Vec::new(),
            issued_at: Utc::now(),
            owed_evidence: Vec::new(),
            owner_owed_evidence: Vec::new(),
            host_validation: Vec::new(),
            resumed_hold_attempt: None,
        };
        if !commands.is_empty() {
            certificate.validation = commands
                .iter()
                .map(|command| ReviewValidation {
                    command: command.clone(),
                    ..certificate.validation[0].clone()
                })
                .collect();
        }
        let content = serde_json::to_vec(&certificate).unwrap();
        let reference = HandoffArtifactRef {
            path: REVIEW_GATE_ARTIFACT.into(),
            sha256: lower_hex(Sha256::digest(&content)),
        };
        task::mutate_execution_claim(
            owner.host(),
            Some(&worker),
            "review-certificate",
            &ClaimMutation::Evidence(ClaimEvidence {
                artifacts: vec![TaskArtifact {
                    path: reference.path.clone(),
                    content,
                    media_type: "application/json".into(),
                    created_by: None,
                }],
                ..ClaimEvidence::default()
            }),
        )
        .expect("certificate evidence");

        let evidence = Box::new(HandoffReviewEvidence {
            attempt_id: certificate.attempt_id.clone(),
            verdict: certificate.verdict,
            reviewed_head_sha: candidate.commit.clone(),
            reviewed_base_sha: base.commit.clone(),
            reviewer_commit: Some(candidate.commit.clone()),
            reviewer_crew: "reviewer".into(),
            reviewer_run_id: "leaf".into(),
            certificate: reference,
            artifacts: vec![],
            host_evidence: vec![],
        });
        let disposition = match timing {
            ReviewTiming::BeforeLanding => HandoffReviewDisposition::BeforeLanding(evidence),
            _ => HandoffReviewDisposition::BeforePr(evidence),
        };
        let mut handoff = TaskHandoff {
            schema_version: 1,
            workspace_id: owner.base().workspace_id().unwrap(),
            task_id: task_id.clone(),
            claim_id: claim.claim_id.clone(),
            machine_id: FOLLOWER.into(),
            run_id: "leaf".into(),
            candidate: HandoffCandidate {
                repository: REPOSITORY.into(),
                source_branch: branch.clone(),
                base_branch: "main".into(),
                landing_branch: "main".into(),
                candidate: candidate.clone(),
                base: base.clone(),
                delivery: HandoffDelivery::PullRequest { number: 42 },
            },
            review: HandoffReview {
                selective_receipt: None,
                policy: timing,
                disposition,
            },
            execution_summary: "Outcome: success".into(),
            validation: vec![],
            footprint_widening: vec![],
            owed_criteria: vec![],
            unmet_criteria: Some(vec![]),
            regression_from: vec![],
            visual: None,
        };
        if !commands.is_empty() {
            git(&repo, &["checkout", "-q", &branch]);
            for (index, command) in commands.iter().enumerate() {
                let output = std::process::Command::new("sh")
                    .args(["-c", command])
                    .current_dir(&repo)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "fixture native validation runs on the original candidate"
                );
                let log = orbit_types::workflow::handoff::HandoffValidationLog {
                    schema_version: 1,
                    workspace_id: owner.base().workspace_id().unwrap(),
                    task_id: task_id.clone(),
                    claim_id: claim.claim_id.clone(),
                    machine_id: FOLLOWER.into(),
                    run_id: "leaf".into(),
                    candidate: handoff.candidate.clone(),
                    tested_head: candidate.commit.clone(),
                    command: command.clone(),
                    exit_code: 0,
                    output: String::from_utf8_lossy(&output.stdout).into_owned(),
                    known_red: None,
                    flaky: None,
                };
                let content = serde_json::to_vec(&log).unwrap();
                let reference = HandoffArtifactRef {
                    path: format!("validation/native-gate-{index}.json"),
                    sha256: lower_hex(Sha256::digest(&content)),
                };
                task::mutate_execution_claim(
                    owner.host(),
                    Some(&worker),
                    &format!("native-gate-{index}"),
                    &ClaimMutation::Evidence(ClaimEvidence {
                        artifacts: vec![TaskArtifact {
                            path: reference.path.clone(),
                            content,
                            media_type: "application/json".into(),
                            created_by: None,
                        }],
                        ..Default::default()
                    }),
                )
                .unwrap();
                handoff.validation.push(reference);
            }
            git(&repo, &["checkout", "-q", "main"]);
        }
        while_running(&owner, &task_id);
        // The provider read and Git observation the settle tool makes, standing
        // in for a published pull request no test here has.
        let observation = HandoffObservation {
            footprint_widening: vec![],
            candidate: handoff.candidate.clone(),
            required_commands: commands,
            owner_completion_authority: None,
            review: Some(HandoffReviewObservation {
                reviewed_base_sha: base.commit.clone(),
                reviewed_base_is_ancestor: true,
                repository: REPOSITORY.into(),
            }),
            known_red: vec![],
            light_delivery: Vec::new(),
        };
        orbit_core::app::review::accept_task_handoff(
            &owner,
            &worker,
            "handoff",
            handoff,
            observation,
        )
        .expect("reviewed handoff accepted");
        assert_eq!(
            task::get_task(owner.stored(), &task_id)
                .unwrap()
                .status
                .to_string(),
            "review"
        );

        Self {
            _root: root,
            owner,
            repo,
            definition,
            branch,
            candidate,
            certificate,
        }
    }

    /// Squash-merge the task branch onto `main` as pull request `number`,
    /// whose head the provider reports as `head`. Returns the landed commit.
    pub(super) fn squash_merge(&self, number: u64, head: &str) -> String {
        git(&self.repo, &["merge", "-q", "--squash", &self.branch]);
        git(
            &self.repo,
            &["commit", "-q", "-m", &format!("Squash-merge #{number}")],
        );
        self.merged_pull_request(number, head)
    }

    /// Record `main`'s head as the merge commit of pull request `number`,
    /// whose head the provider reports as `head`. Returns that commit.
    pub(super) fn merged_pull_request(&self, number: u64, head: &str) -> String {
        let landed = git(&self.repo, &["rev-parse", "HEAD"]).trim().to_string();
        let pulls = PathBuf::from(std::env::var("HOME").unwrap()).join("pulls");
        std::fs::create_dir_all(&pulls).unwrap();
        std::fs::write(
            pulls.join(format!("{landed}.json")),
            json!([{
                "number": number,
                "html_url": format!("https://github.com/{REPOSITORY}/pull/{number}"),
                "merge_commit_sha": landed,
                "merged_at": "2026-10-04T00:00:00Z",
                "head": {"sha": head},
                "base": {"ref": "main", "repo": {"full_name": REPOSITORY}},
            }])
            .to_string(),
        )
        .unwrap();
        landed
    }

    /// Publish `main` and run one pass of the after-landing consumer.
    pub(super) fn observe(&self) -> AutomationState {
        publish_origin(&self.repo);
        let diagnostic = evaluate_landing(&self.owner, &self.definition);
        diagnostic
            .state
            .clone()
            .unwrap_or_else(|| panic!("no consumer state: {diagnostic:#?}"))
    }
}

/// A `gh` on `PATH` that answers a commit's pull-request lookup from
/// `$HOME/pulls/<sha>.json`, and with no pull request otherwise.
fn install_pull_lookup() {
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    std::fs::create_dir_all(home.join("bin")).unwrap();
    let gh = home.join("bin/gh");
    std::fs::write(
        &gh,
        "#!/bin/sh\n\
         sha=$(printf '%s' \"$2\" | sed -n 's#.*/commits/\\([0-9a-f]*\\)/pulls.*#\\1#p')\n\
         if [ -n \"$sha\" ] && [ -f \"$HOME/pulls/$sha.json\" ]; then\n\
         \texec cat \"$HOME/pulls/$sha.json\"\n\
         fi\n\
         echo '[]'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A hold set under the running claim and released under the handed-off one
/// changes nothing the claim, its handoff or its review is judged by: the
/// owner accepts the candidate as reviewed, and the certificate still covers
/// the landing.
#[test]
fn a_hold_leaves_the_claim_and_its_reviewed_handoff_as_they_are() {
    if !isolated(
        module_path!(),
        "a_hold_leaves_the_claim_and_its_reviewed_handoff_as_they_are",
    ) {
        return;
    }
    let unchanged = |owner: &Run, task: &str, change: fn(&Run, &str)| {
        let before = coordination_rows(owner);
        change(owner, task);
        assert_eq!(coordination_rows(owner), before);
    };
    let mut held_task = String::new();
    let reviewed = ReviewedHandoff::accept_after(ReviewTiming::BeforePr, vec![], |owner, task| {
        unchanged(owner, task, crate::task_hold_fixture::set);
        unchanged(owner, task, crate::task_hold_fixture::release);
        unchanged(owner, task, crate::task_hold_fixture::set);
        held_task = task.to_string();
    });
    let owner = &reviewed.owner;
    let task = task::get_task(owner.stored(), &held_task).unwrap();
    assert!(task.hold.is_some(), "the handoff keeps the hold");
    unchanged(owner, &held_task, crate::task_hold_fixture::release);

    let landed = reviewed.squash_merge(42, &reviewed.candidate.commit);
    let state = reviewed.observe();
    assert_eq!(state.covered.commit, landed, "{state:#?}");
    assert!(state.pending.is_empty(), "{state:#?}");
}

/// Every coordination row the owner holds: claims, receipts, reservations,
/// handoffs and landing attempts.
fn coordination_rows(owner: &Run) -> Vec<(String, String, String)> {
    let database = rusqlite::Connection::open(owner.base().global_root().join("orbit.db")).unwrap();
    let mut rows = database
        .prepare(
            "SELECT kind, row_id, payload_json FROM task_coordination_rows
             WHERE workspace_id = ?1 ORDER BY kind, row_id",
        )
        .unwrap();
    rows.query_map([owner.base().workspace_id().unwrap()], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}
