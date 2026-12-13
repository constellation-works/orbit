//! A claimed leaf runs the before-PR review its claim captured [ORB-13908].
//!
//! The follower's drain admits a task from an owner with `review.before_pr`
//! on. The leaf's gate steps then run on the follower under the claim's
//! worker binding, exactly as the claimed pipeline dispatches them; the
//! reviewer agent is stood in for by its worktree fix and the report it
//! persists through the same binding. Every task write the gate makes crosses
//! that binding to the owner's task, and the owner judges the handoff's
//! review evidence against its own copies.

use orbit_core::app::task;
use orbit_engine::Dispatch;
use orbit_store::contract::{HandoffReviewObservation, ReviewInvocationRecord};
use orbit_types::task::TaskStatus;
use orbit_types::tool::WorkerInvocation;
use orbit_types::workflow::handoff::HandoffReviewEvidence;
use orbit_types::workflow::{
    FindingDisposition, REVIEW_ADMISSION_KEY, REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT,
    REVIEW_MANIFEST_ARTIFACT, REVIEW_REPORT_ARTIFACT, REVIEW_REPORT_HISTORY_ARTIFACT,
    ReviewAdmission, ReviewEvidenceHold, ReviewEvidenceKind, ReviewEvidenceRequirement,
    ReviewFinding, ReviewReport, ReviewReportHistory, ReviewValidation, ReviewVerdict,
    ReviewerInvocationEvent, ValidationOutcome, ValidationRole,
};
// Used only by the Linux-gated CodeQL hold test below.
#[cfg(target_os = "linux")]
use orbit_types::workflow::REVIEW_EVIDENCE_HOLD_ARTIFACT;

use super::*;

/// A crew every runtime's default registry resolves.
pub(super) const REVIEW_CREW: &str = "sol";

const REPOSITORY: &str = "owner/repository";

pub(super) fn before_pr_owner(crew: &str) -> String {
    format!("[review]\nbefore_pr = true\n\n[operation]\nreview_crew = \"{crew}\"\n")
}

/// Hands a bound leaf's coordination calls to the owner in process, under
/// the follower's SSH session, as the owner's MCP server receives them.
pub(super) struct ToOwner(pub(super) Run);

impl OwnerCoordinator for ToOwner {
    fn call(
        &self,
        name: &str,
        mut input: Value,
        mut session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let binding = session.worker_invocation.clone().expect("worker binding");
        input["workspace"] = json!(binding.owner_workspace_id);
        session.workspace = Some(binding.owner_workspace_id);
        session.caller_machine_id = Some(FOLLOWER.to_string());
        session.transport = Some(McpTransport::SshMcp);
        session.effective_capabilities = BTreeSet::from([McpCapability::Agent]);
        orbit_core::adapter::tool_execution::execute_owner_coordination(
            &self.0, name, input, session,
        )
    }
}

/// A claimed leaf on the follower, admitted from a before-PR owner and bound,
/// with its implementation committed in the follower's checkout.
pub(super) struct ReviewedLeaf {
    pub(super) pair: Pair,
    pub(super) drain: String,
    pub(super) leaf: String,
    pub(super) task: String,
    /// The follower runtime bound to the leaf's claim, as its worker runs.
    pub(super) bound: Run,
    pub(super) base: SourceRevision,
    pub(super) gate_input: Value,
}

impl ReviewedLeaf {
    pub(super) fn admit() -> Self {
        Self::admit_with_follower_config("")
    }

    /// [`Self::admit`] with `follower_config` as the follower's workspace
    /// `config.toml`.
    pub(super) fn admit_with_follower_config(follower_config: &str) -> Self {
        Self::admit_with_configs("", follower_config)
    }

    /// [`Self::admit_with_follower_config`] with `owner_config` appended to
    /// the before-PR owner's workspace `config.toml`.
    pub(super) fn admit_with_configs(owner_config: &str, follower_config: &str) -> Self {
        Self::admit_from(
            &format!("{}{owner_config}", before_pr_owner(REVIEW_CREW)),
            follower_config,
        )
    }

    /// A leaf admitted from an owner with `review.before_landing` on
    /// [ORB-14849].
    pub(super) fn admit_before_landing() -> Self {
        Self::admit_from(
            &format!(
                "[review]\nbefore_landing = true\n\n[operation]\nreview_crew = \"{REVIEW_CREW}\"\n"
            ),
            "",
        )
    }

    /// A leaf admitted from an owner whose workspace `config.toml` is
    /// `owner_config`.
    pub(super) fn admit_from(owner_config: &str, follower_config: &str) -> Self {
        Self::admit_launched(owner_config, follower_config, |pair, drain| {
            pair.launched_leaf(drain, 1, std::process::id())
        })
    }

    /// [`Self::admit`] whose leaf runs under a real worker process in its
    /// own group, so cancelling the leaf stops it [ORB-15314].
    pub(super) fn admit_with_worker() -> (Self, Worker) {
        let mut worker = None;
        let leaf = Self::admit_launched(&before_pr_owner(REVIEW_CREW), "", |pair, drain| {
            let (leaf, launched) = pair.running_leaf_with_worker(drain, 1);
            worker = Some(launched);
            leaf
        });
        (leaf, worker.expect("the leaf's worker"))
    }

    pub(super) fn admit_launched(
        owner_config: &str,
        follower_config: &str,
        launch: impl FnOnce(&Pair, &str) -> String,
    ) -> Self {
        let pair = Pair::with_configs(owner_config, follower_config, &[None]);
        let drain = pair.run_drain();
        let leaf = launch(&pair, &drain);
        let task = pair.claimed_task(&leaf);

        let repo = pair.follower_repo.clone();
        std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/f0.rs"), "fn work() {}\n").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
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
        git(&repo, &["config", "credential.interactive", "never"]);
        let base = revision(&repo, "HEAD");
        git(&repo, &["checkout", "-q", "-b", &format!("orbit/{task}")]);
        std::fs::write(repo.join("src/f0.rs"), "fn work() { todo!() }\n").unwrap();
        git(&repo, &["commit", "-q", "-am", "Implement"]);

        let record = pair.admission(&leaf);
        let claim = record.receipt.as_ref().unwrap().claim.clone().unwrap();
        let bound = orbit_core::runtime::with_worker_invocation(
            pair.follower.clone(),
            WorkerInvocation {
                owner_machine_id: OWNER.into(),
                owner_workspace_id: record.destination.owner_workspace_id.clone(),
                owner_destination: record.destination.selector.clone(),
                task_id: claim.task_id.clone(),
                claim_id: claim.claim_id.clone(),
                execution: claim.executed_on.clone(),
                bound_run_id: leaf.clone(),
            },
            Arc::new(ToOwner(pair.wire.owner.clone())),
        )
        .unwrap();
        // What `task_claimed_pr_pipeline` passes both gate steps, with the
        // run the dispatcher injects.
        let gate_input = json!({
            "run_id": leaf,
            "job_run_id": leaf,
            "completed_task_ids": [task],
            "workspace_path": repo,
            "base": "main",
            "base_sync": "local",
            "mode": "pr",
            "skipped_no_diff_expected": false,
        });
        Self {
            pair,
            drain,
            leaf,
            task,
            bound,
            base,
            gate_input,
        }
    }

    pub(super) fn admit_review(&mut self) -> Value {
        let admission = orbit_core::test_support::EngineHost::new(&self.bound)
            .run_deterministic(
                "review_gate_admit",
                &json!({}),
                &self.gate_input,
                ToolContext::default(),
            )
            .expect("review admitted");
        self.gate_input["admission"] = admission.clone();
        admission
    }

    /// The reviewer's work: its fix in the worktree, when it made one, and
    /// its report, persisted through the leaf's binding as the reviewer's
    /// tool call is.
    pub(super) fn reviewer_reports(&self, attempt_id: &str, verdict: ReviewVerdict, fix: bool) {
        if fix {
            std::fs::write(
                self.pair.follower_repo.join("src/f0.rs"),
                "fn work() {}\n// reviewed\n",
            )
            .unwrap();
        }
        let report = ReviewReport {
            external_evidence: Vec::new(),
            schema_version: REVIEW_CONTRACT_VERSION,
            attempt_id: attempt_id.into(),
            verdict,
            summary: "Checked the change against the criteria.".into(),
            findings: vec![ReviewFinding {
                id: "F1".into(),
                severity: "medium".into(),
                summary: "The stub panics".into(),
                paths: vec!["src/f0.rs".into()],
                disposition: if fix {
                    FindingDisposition::Repaired
                } else {
                    FindingDisposition::Open
                },
                change: fix.then(|| "Replaced the stub".into()),
            }],
            validation: vec![ReviewValidation {
                id: Some("V1".into()),
                command: "make ci-fast".into(),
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
            retired_validation: Vec::new(),
            escalation: (verdict == ReviewVerdict::Reject)
                .then(|| "decide whether the stub may ship".into()),
        };
        self.put_report(&report);
    }

    /// The reviewer's report, persisted through the leaf's binding as the
    /// reviewer's tool call is.
    pub(super) fn put_report(&self, report: &ReviewReport) {
        let source = self
            .pair
            .follower_repo
            .join(".orbit/tmp")
            .join(REVIEW_REPORT_ARTIFACT);
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, serde_json::to_vec(report).unwrap()).unwrap();
        orbit_core::adapter::tool_execution::run_tool(
            &self.bound,
            "orbit.task.artifact.put",
            json!({
                "id": self.task,
                "model": "codex",
                "path": REVIEW_REPORT_ARTIFACT,
                "source_path": source,
            }),
        )
        .expect("the reviewer's report reaches the owner");
    }

    /// The handoff `claim_handoff` builds from the settled `evidence` for
    /// the candidate `head`, judged by the owner with its own observation.
    pub(super) fn owner_accepts(
        &self,
        evidence: HandoffReviewEvidence,
        head: &SourceRevision,
    ) -> Result<(), OrbitError> {
        self.owner_accepts_review(
            HandoffReview {
                selective_receipt: None,
                policy: ReviewTiming::BeforePr,
                disposition: HandoffReviewDisposition::BeforePr(Box::new(evidence)),
            },
            head,
        )
    }

    /// [`Self::owner_accepts`] with the handoff carrying `review` as is.
    pub(super) fn owner_accepts_review(
        &self,
        review: HandoffReview,
        head: &SourceRevision,
    ) -> Result<(), OrbitError> {
        self.owner_accepts_review_with_light(review, head, Vec::new())
    }

    pub(super) fn owner_accepts_review_with_light(
        &self,
        review: HandoffReview,
        head: &SourceRevision,
        light_delivery: Vec<orbit_types::task::LightDeliveryDecision>,
    ) -> Result<(), OrbitError> {
        let record = self.pair.admission(&self.leaf);
        let mut handoff = handoff(&record);
        handoff.candidate.repository = REPOSITORY.into();
        handoff.candidate.candidate = head.clone();
        handoff.candidate.base = self.base.clone();
        handoff.review = review;
        let (_, worker) = self.claim();
        let observation = HandoffObservation {
            footprint_widening: vec![],
            candidate: handoff.candidate.clone(),
            required_commands: vec![],
            owner_completion_authority: None,
            review: Some(HandoffReviewObservation {
                reviewed_base_sha: self.base.commit.clone(),
                reviewed_base_is_ancestor: true,
                repository: REPOSITORY.into(),
            }),
            known_red: vec![],
            light_delivery,
        };
        orbit_core::app::review::accept_task_handoff(
            &self.pair.wire.owner,
            &worker,
            "handoff",
            handoff,
            observation,
        )
        .map(|_| ())
    }

    /// A reviewer on a host that cannot run `command` reports everything
    /// else checked and names a Linux CodeQL run of it as the evidence owed.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn reviewer_holds_for(&self, attempt_id: &str, command: &str) {
        let report = ReviewReport {
            external_evidence: vec![ReviewEvidenceRequirement {
                kind: ReviewEvidenceKind::CodeQl,
                name: "Rust CodeQL (Linux)".into(),
                command: command.into(),
                artifact: "evidence/codeql-rust-linux.json".into(),
                os: None,
                hosted_check: None,
            }],
            schema_version: REVIEW_CONTRACT_VERSION,
            attempt_id: attempt_id.into(),
            verdict: ReviewVerdict::Incomplete,
            summary: "Checked the change; the Linux CodeQL run is owed.".into(),
            findings: Vec::new(),
            validation: [
                ("V1", "make ci-fast", ValidationOutcome::Passed),
                ("V2", command, ValidationOutcome::NotRun),
            ]
            .into_iter()
            .map(|(id, command, outcome)| ReviewValidation {
                id: Some(id.into()),
                command: command.into(),
                outcome,
                role: ValidationRole::Required,
                note: None,
                check: None,
                control: None,
                sources: Vec::new(),
                mutation_target: Vec::new(),
                repaired_blob: Default::default(),
                deferred: Vec::new(),
                baseline: None,
            })
            .collect(),
            retired_validation: Vec::new(),
            escalation: Some("a Linux CodeQL run is owed".into()),
        };
        self.put_report(&report);
    }

    /// The leaf's worker ends held, as the executor ends a run whose gate
    /// settled into an evidence hold.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn leaf_holds(&self, hold: &ReviewEvidenceHold) {
        let jobs = &self.pair.follower_jobs;
        let step = if self.gate_input["before_landing"] == true {
            "landing_review_gate_settle"
        } else {
            "review_gate_settle"
        };
        let mut state =
            orbit_core::app::run::read_run_state(self.pair.follower.stored(), &self.leaf)
                .unwrap()
                .unwrap_or_else(|| {
                    PipelineState::new(self.leaf.clone(), LEAF_JOB.to_string(), json!({}))
                });
        state.pipeline[step] = json!({"gate": "awaiting_evidence", "evidence_hold": hold});
        orbit_core::app::run::write_run_state(self.pair.follower.stored(), &self.leaf, &state)
            .unwrap();
        let now = Utc::now();
        jobs.complete_job_run_step(
            &self.leaf,
            &JobRunStepParams {
                lock_wait_ms: None,
                step_index: 0,
                target_type: JobTargetType::Activity,
                target_id: step.into(),
                started_at: now,
                finished_at: now,
                duration_ms: None,
                exit_code: None,
                agent_response_json: None,
                state: JobRunState::Held,
                error_code: None,
                error_message: None,
            },
        )
        .unwrap();
        jobs.finalize_job_run(&self.leaf, JobRunState::Held, now, None)
            .unwrap();
    }

    pub(super) fn settle(&self) -> Result<Value, String> {
        orbit_core::test_support::EngineHost::new(&self.bound)
            .run_deterministic(
                "review_gate_settle",
                &json!({}),
                &self.gate_input,
                ToolContext::default(),
            )
            .map_err(|error| error.to_string())
    }

    /// The claim the leaf is bound to, and the follower's invocation of it.
    pub(super) fn claim(&self) -> (String, ClaimInvocation) {
        let claim = self
            .pair
            .admission(&self.leaf)
            .receipt
            .unwrap()
            .claim
            .unwrap();
        let worker = ClaimInvocation::trusted_worker(
            claim.task_id.clone(),
            claim.claim_id.clone(),
            FOLLOWER.into(),
            Some(ClaimRun {
                machine_id: FOLLOWER.into(),
                run_id: self.leaf.clone(),
            }),
        );
        (claim.claim_id, worker)
    }

    /// The reviewer's manifest read, through the leaf's binding as its tool
    /// call is.
    pub(super) fn read_manifest(&self) -> Result<Value, String> {
        orbit_core::adapter::tool_execution::run_tool(
            &self.bound,
            "orbit.task.artifact.get",
            json!({"id": self.task, "path": REVIEW_MANIFEST_ARTIFACT}),
        )
        .map_err(|error| error.to_string())
    }

    /// The reviewer, started in the leaf and not yet finished, as the
    /// follower's review ledger records it.
    fn reviewer_running(&self, attempt_id: &str, lineage_key: &str) {
        self.bound
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                orbit_core::test_support::review_ledger::record_invocation(
                    tx,
                    &self.pair.follower.base().workspace_id().unwrap(),
                    &ReviewInvocationRecord {
                        lineage_key,
                        attempt_id,
                        run_id: &self.leaf,
                        event: ReviewerInvocationEvent::Started,
                        now: Utc::now(),
                    },
                )
            })
            .unwrap();
    }

    /// Let the owner's reservation for the leaf's claim run out: its window
    /// is moved, in the owner's own store, to one that closed a minute ago,
    /// and the owner's console, read at the real clock, then reports it
    /// expired while the claim stays live.
    fn elapse_reservation(&self) -> Value {
        let owner = &self.pair.wire.owner;
        let (claim_id, _) = self.claim();
        let console = |owner: &Run| {
            orbit_core::app::review::distributed_claim_console(owner).unwrap()["claims"]
                .as_array()
                .unwrap()
                .iter()
                .find(|claim| claim["claim_id"] == claim_id.as_str())
                .cloned()
                .unwrap()
        };
        let current = console(owner);
        let reservation_id = current["reservation"]["id"].as_str().unwrap();
        let window = current["reservation"]["expires_at"].as_str().unwrap();
        let expires_at = Utc::now() - chrono::Duration::minutes(1);
        let shift = chrono::DateTime::parse_from_rfc3339(window)
            .unwrap()
            .signed_duration_since(expires_at);
        let expired = expires_at.to_rfc3339();
        let workspace_id = owner.base().workspace_id().unwrap();
        let connection =
            rusqlite::Connection::open(owner.base().global_root().join("orbit.db")).unwrap();
        let created: String = connection
            .query_row(
                "SELECT created_at FROM task_reservations WHERE reservation_id=?1",
                rusqlite::params![reservation_id],
                |row| row.get(0),
            )
            .unwrap();
        let created =
            (chrono::DateTime::parse_from_rfc3339(&created).unwrap() - shift).to_rfc3339();
        let moved = connection
            .execute(
                "UPDATE task_reservations SET created_at=?1, expires_at=?2 WHERE reservation_id=?3",
                rusqlite::params![created, expired, reservation_id],
            )
            .unwrap();
        assert_eq!(moved, 1, "the claim's reservation row");
        // The claim and its admission keep their own copy of the window.
        let copies = connection
            .execute(
                "UPDATE task_coordination_rows SET payload_json=replace(payload_json, ?1, ?2)
                 WHERE workspace_id=?3 AND instr(payload_json, ?1) > 0",
                rusqlite::params![window, expired, workspace_id],
            )
            .unwrap();
        assert!(copies >= 1, "the claim records its reservation window");
        let elapsed = console(owner);
        assert_eq!(elapsed["reservation"]["expires_at"], expired.as_str());
        assert_eq!(elapsed["reservation"]["expired"], true, "{elapsed}");
        elapsed
    }

    /// Every artifact on the owner's task, by path, and whether the owner
    /// recorded a certificate for `attempt_id`.
    fn owner_evidence(&self, attempt_id: &str) -> (Vec<(String, Vec<u8>)>, bool) {
        let owner = &self.pair.wire.owner;
        let artifacts = task::get_task_artifacts(owner.stored(), &self.task)
            .unwrap()
            .into_iter()
            .map(|artifact| (artifact.path, artifact.content))
            .collect();
        let certificate = owner
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| {
                snapshot
                    .review()
                    .certificate(&owner.base().workspace_id().unwrap(), attempt_id)
            })
            .unwrap()
            .is_some();
        (artifacts, certificate)
    }

    pub(super) fn owner_artifact(&self, path: &str) -> Option<Vec<u8>> {
        task::get_task_artifact(self.pair.wire.owner.stored(), &self.task, path)
            .unwrap()
            .map(|artifact| artifact.content)
    }
}

pub(super) fn revision(repo: &Path, spec: &str) -> SourceRevision {
    SourceRevision {
        commit: git(repo, &["rev-parse", spec]).trim().to_string(),
        tree: git(repo, &["rev-parse", &format!("{spec}^{{tree}}")])
            .trim()
            .to_string(),
    }
}

/// A follower pulls from an owner with `review.before_pr` on, and its claimed
/// leaf reviews under the claim's captured contract: the reviewer's fix
/// becomes the candidate's second commit, the manifest, report, certificate
/// and verdict comment land on the owner's task, the attempt ledger stays on
/// the follower, and the owner accepts the handoff carrying the settled
/// verdict and moves the task to `review`.
fn a_claimed_leaf_reviews_before_pr_and_the_owner_accepts_its_evidence() {
    let mut leaf = ReviewedLeaf::admit();
    let pair = &leaf.pair;
    let pulls = pair.wire.calls("orbit.task.pull");
    assert_eq!(pulls[0]["review_gate"], true, "{}", pulls[0]);
    assert_eq!(pulls[0]["ship"]["review"]["crew"], REVIEW_CREW);

    // The leaf runs the owner's captured review, not the follower's.
    let input = pair
        .follower_jobs
        .get_job_run(&leaf.leaf)
        .unwrap()
        .unwrap()
        .input
        .unwrap();
    let admission = ReviewAdmission::from_run_input(&input)
        .unwrap()
        .expect("the leaf carries the claim's review admission");
    assert!(admission.gates_pr());
    assert_eq!(admission.crew.as_deref(), Some(REVIEW_CREW));
    assert_eq!(
        admission.timing_source, "claim",
        "{}",
        input[REVIEW_ADMISSION_KEY]
    );

    let admitted = leaf.admit_review();
    assert_eq!(admitted["applies"], true, "{admitted}");
    assert_eq!(admitted["reviewer"]["crew"], REVIEW_CREW);
    let attempt_id = admitted["attempt_id"].as_str().unwrap().to_string();
    assert!(
        leaf.owner_artifact(REVIEW_MANIFEST_ARTIFACT).is_some(),
        "the manifest is on the owner's task"
    );

    leaf.reviewer_reports(&attempt_id, ReviewVerdict::AcceptWithFixes, true);
    let settled = leaf.settle().expect("an accepted review passes");
    assert_eq!(settled["gate"], "passed", "{settled}");
    assert_eq!(settled["reviewer_fixed"], true, "{settled}");
    let head = revision(&leaf.pair.follower_repo, "HEAD");
    assert_eq!(settled["reviewed_head_sha"], head.commit.as_str());
    assert_eq!(
        git(&leaf.pair.follower_repo, &["log", "-1", "--format=%s"]).trim(),
        format!(
            "chore: Checked the change against the criteria. [{}]",
            leaf.task
        ),
        "the reviewer's fix is the candidate's second commit"
    );

    let owner = &leaf.pair.wire.owner;
    let certificate = leaf
        .owner_artifact(REVIEW_GATE_ARTIFACT)
        .expect("the certificate is on the owner's task");
    assert!(
        comments_of(&leaf.pair.owner_task(&leaf.task)).contains(&attempt_id),
        "the verdict comment is on the owner's task"
    );
    let typed: orbit_types::workflow::ReviewCertificate =
        serde_json::from_slice(&certificate).unwrap();
    let history_rows = task::get_task_history(owner.stored(), &leaf.task).unwrap();
    let comments = task::get_task_comments(owner.stored(), &leaf.task).unwrap();
    let records = orbit_types::task::recorded_review_settlements(&history_rows, &comments);
    assert_eq!(records.len(), 1, "typed and display records count once");
    assert_eq!(
        records[0].1,
        orbit_types::task::RecordedReviewSettlement::from_certificate(
            &typed,
            orbit_types::task::ReviewSettlementGate::BeforePr,
        )
    );
    assert!(history_rows.iter().any(|entry| matches!(
        entry.decision,
        Some(orbit_types::task::TaskDecision::ReviewSettlement(_))
    )));
    assert_eq!(
        leaf.settle().unwrap(),
        settled,
        "claimed publication replays"
    );
    assert_eq!(
        task::get_task_history(owner.stored(), &leaf.task).unwrap(),
        history_rows
    );
    assert_eq!(
        task::get_task_comments(owner.stored(), &leaf.task).unwrap(),
        comments
    );
    let history = leaf
        .owner_artifact(REVIEW_REPORT_HISTORY_ARTIFACT)
        .expect("the report history is on the owner's task");
    assert_eq!(
        ReviewReportHistory::parse(&history)
            .unwrap()
            .for_attempt(&attempt_id)
            .count(),
        1,
        "the owner retained the reviewer's one report revision"
    );
    let ledger = leaf
        .bound
        .stored()
        .sqlite_store()
        .unwrap()
        .read()
        .and_then(|snapshot| {
            snapshot.review().ledger(
                &leaf.pair.follower.base().workspace_id().unwrap(),
                admitted["lineage_key"].as_str().unwrap(),
            )
        })
        .unwrap()
        .expect("the attempt ledger is on the follower");
    assert_eq!(ledger.attempts.len(), 1);

    let evidence: HandoffReviewEvidence =
        serde_json::from_value(settled["handoff_evidence"].clone()).expect("handoff evidence");
    assert_eq!(
        evidence.reviewer_commit.as_deref(),
        Some(head.commit.as_str())
    );
    assert_eq!(evidence.reviewer_run_id, leaf.leaf);
    assert_eq!(
        evidence.certificate.sha256,
        orbit_common::security::release::sha256_hex(&certificate)
    );

    leaf.owner_accepts(evidence, &head)
        .expect("the owner accepts the reviewed handoff");
    assert_eq!(leaf.pair.owner_status(&leaf.task), "review");
    assert!(
        owner
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| snapshot
                .review()
                .certificate(&owner.base().workspace_id().unwrap(), &attempt_id))
            .unwrap()
            .is_some(),
        "the owner records the follower's certificate"
    );
}

/// Reviewer-baseline known reds travel in the certificate. The leaf owns
/// no task row; accepting and replaying the handoff records the decision once.
#[test]
fn claimed_baseline_known_red_is_recorded_only_on_the_owner() {
    if !isolated(
        module_path!(),
        "claimed_baseline_known_red_is_recorded_only_on_the_owner",
    ) {
        return;
    }
    use orbit_types::task::TaskDecision;
    use orbit_types::workflow::{
        KNOWN_RED_VALIDATION_EVENT, ReviewBaselineClaim, ReviewCertificate,
    };

    let command = "sh -c 'echo test suite::broken ... FAILED; exit 1'";
    let mut leaf = ReviewedLeaf::admit_from(
        &format!(
            "[review]\nbefore_pr = true\nbaseline_commands = [{command:?}]\n\n[operation]\nreview_crew = \"{REVIEW_CREW}\"\n"
        ),
        "",
    );
    let admitted = leaf.admit_review();
    let attempt = admitted["attempt_id"].as_str().unwrap();
    leaf.reviewer_reports(attempt, ReviewVerdict::Accept, false);
    let mut report: ReviewReport =
        serde_json::from_slice(&leaf.owner_artifact(REVIEW_REPORT_ARTIFACT).unwrap()).unwrap();
    report.verdict = ReviewVerdict::Reject;
    report.findings.clear();
    report.escalation = Some("The base shares this failure".into());
    report.validation[0].command = command.into();
    report.validation[0].outcome = ValidationOutcome::Failed;
    report.validation[0].sources = vec!["unrelated.rs".into()];
    report.validation[0].baseline = Some(ReviewBaselineClaim {
        base_commit: leaf.base.commit.clone(),
        outcome: ValidationOutcome::Failed,
        failures: vec!["suite::broken".into()],
    });
    leaf.put_report(&report);
    let local_before = task::get_task(leaf.pair.follower.stored(), &leaf.task);
    assert!(local_before.is_err(), "the claimed task has no local row");
    let settled = leaf
        .settle()
        .expect("known red never writes the absent local task");
    assert_eq!(settled["gate"], "passed", "{settled}");
    assert_eq!(leaf.settle().unwrap(), settled, "leaf settlement replays");
    assert!(task::get_task(leaf.pair.follower.stored(), &leaf.task).is_err());
    let certificate: ReviewCertificate =
        serde_json::from_slice(&leaf.owner_artifact(REVIEW_GATE_ARTIFACT).unwrap()).unwrap();
    assert_eq!(certificate.known_red.len(), 1);
    let evidence: HandoffReviewEvidence =
        serde_json::from_value(settled["handoff_evidence"].clone()).unwrap();
    let head = revision(&leaf.pair.follower_repo, "HEAD");
    leaf.owner_accepts(evidence.clone(), &head).unwrap();
    leaf.owner_accepts(evidence, &head)
        .expect("owner acceptance replays");
    let history = task::get_task_history(leaf.pair.wire.owner.stored(), &leaf.task).unwrap();
    let decisions = history
        .iter()
        .filter(|entry| entry.event == KNOWN_RED_VALIDATION_EVENT)
        .map(|entry| entry.decision.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        decisions,
        vec![Some(TaskDecision::KnownRedValidation(
            certificate.known_red[0].validation.clone(),
        ))]
    );
    assert!(task::get_task(leaf.pair.follower.stored(), &leaf.task).is_err());
}

/// A reviewer that rejects the candidate stops the leaf before it pushes,
/// as on the owner's own route: the findings are on the owner's task, and
/// the leaf's failure settlement blocks it there.
fn a_rejected_claimed_review_blocks_the_task_on_the_owner() {
    let mut leaf = ReviewedLeaf::admit();
    let admitted = leaf.admit_review();
    let attempt_id = admitted["attempt_id"].as_str().unwrap().to_string();
    leaf.reviewer_reports(&attempt_id, ReviewVerdict::Reject, false);

    let refused = leaf
        .settle()
        .expect_err("a rejected review never opens a PR");
    assert!(refused.contains("review_gate_blocked"), "{refused}");
    let task = leaf.pair.owner_task(&leaf.task);
    assert!(
        comments_of(&task).contains("The stub panics"),
        "the findings are on the owner's task: {task:#}"
    );

    leaf.pair.leaf_fails_with(&leaf.leaf, &refused);
    leaf.pair.pass(&leaf.drain);
    assert_eq!(leaf.pair.owner_status(&leaf.task), "blocked");
    assert_eq!(
        leaf.pair.owner_claim_for_leaf(&leaf.leaf)["claim"]["phase"],
        "failed"
    );
    // [ORB-21840] A rejected candidate is no designed wait: it still counts.
    let listed = serde_json::to_value(
        orbit_core::unit::distributed::leaf_settlements(leaf.pair.wire.owner.stored(), None, false)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(listed[0]["review_decision_pending"], false, "{listed}");
    assert_eq!(listed[0]["accounting"]["outcome"], "failure", "{listed}");
    assert_eq!(
        listed[0]["accounting"]["counts_as_failure"], true,
        "{listed}"
    );
}

/// A before-landing refusal awaits a recorded decision. Its settlement must
/// distinguish that hold while still blocking the owner's task.
fn a_claimed_landing_review_refusal_records_its_pending_decision() {
    use orbit_types::workflow::REVIEW_LANDING_DECISION_PENDING;

    for verdict in [ReviewVerdict::Reject, ReviewVerdict::Incomplete] {
        let mut leaf = ReviewedLeaf::admit_before_landing();
        leaf.gate_input["before_landing"] = json!(true);
        let admitted = leaf.admit_review();
        let attempt = admitted["attempt_id"].as_str().unwrap();
        leaf.reviewer_reports(attempt, verdict, false);
        let refused = leaf.settle().expect_err("the review refused landing");
        assert!(
            refused.contains(REVIEW_LANDING_DECISION_PENDING),
            "{refused}"
        );

        // The marker can trail more than the settlement's 1024-byte reason
        // limit. Classification must read the original step diagnostic.
        let refused = format!("{}: {refused}", "review context ".repeat(100));
        let job = orbit_engine::activity_job::load_job_asset(
            &std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("assets/jobs/task_claimed_pr_pipeline.yaml"),
            )
            .unwrap(),
        )
        .unwrap()
        .spec;
        let step_index = job
            .steps
            .iter()
            .position(|step| step.id == "landing_review_gate_settle")
            .unwrap();
        let now = Utc::now();
        leaf.pair
            .follower_jobs
            .complete_job_run_step(
                &leaf.leaf,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index,
                    target_type: JobTargetType::Activity,
                    target_id: "review_gate_settle".into(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: None,
                    exit_code: Some(1),
                    agent_response_json: None,
                    state: JobRunState::Failed,
                    error_code: None,
                    error_message: Some(refused),
                },
            )
            .unwrap();
        leaf.pair
            .follower_jobs
            .finalize_job_run(&leaf.leaf, JobRunState::Held, now, None)
            .unwrap();
        leaf.pair
            .pass_over(&leaf.drain, json!({"window_expired": true}));

        let claim = leaf.pair.owner_claim_for_leaf(&leaf.leaf);
        assert_eq!(claim["claim"]["phase"], "failed", "{claim}");
        assert_eq!(leaf.pair.owner_status(&leaf.task), "blocked");
        assert!(
            claim["release"].is_null(),
            "no release budget spent: {claim}"
        );
        assert_eq!(
            claim["settlement"]["review_decision_pending"], true,
            "{claim}"
        );
        let records = orbit_core::unit::distributed::leaf_settlements(
            leaf.pair.wire.owner.stored(),
            None,
            false,
        )
        .unwrap();
        let json = serde_json::to_value(&records).unwrap();
        assert_eq!(json[0]["kind"], "fail", "{json}");
        assert_eq!(json[0]["failure_class"], "candidate", "{json}");
        assert_eq!(json[0]["review_decision_pending"], true, "{json}");
        // [ORB-21840] Failure accounting reads the designed wait as a hold,
        // while the claim above still fails and the task stays blocked.
        assert_eq!(
            json[0]["accounting"],
            json!({
                "outcome": "review_decision_hold",
                "counts_as_failure": false,
                "reason": "before_landing_review_awaits_decision",
            }),
            "{json}"
        );
        assert!(
            !json[0]["reason"]
                .as_str()
                .unwrap()
                .contains(REVIEW_LANDING_DECISION_PENDING),
            "the typed flag survives truncation: {json}"
        );
    }
}

/// A claimed reviewer that cannot run the Linux CodeQL check holds the review
/// for it. The leaf publishes the held candidate to its branch on `origin`
/// and settles by releasing the claim with the hold, so the owner's task
/// stays in progress awaiting the evidence instead of blocking, and is not
/// pulled again. The Linux owner then runs the check at the held commit,
/// fetched from `origin`, and receipt queues the task for a fresh review.
#[cfg(target_os = "linux")]
#[test]
fn a_claimed_review_held_for_linux_codeql_is_fulfilled_by_the_owner() {
    if !isolated(
        module_path!(),
        "a_claimed_review_held_for_linux_codeql_is_fulfilled_by_the_owner",
    ) {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let command = "scripts/codeql-rust-local.sh --ram 16384 codeql/rust-queries:codeql-suites/rust-security-extended.qls";
    let mut leaf = ReviewedLeaf::admit();
    let root = leaf.pair._root.path().to_path_buf();
    let origin = root.join("origin.git");
    git(&root, &["init", "--bare", "-q", origin.to_str().unwrap()]);
    let follower_repo = leaf.pair.follower_repo.clone();
    git(
        &follower_repo,
        &["remote", "set-url", "origin", origin.to_str().unwrap()],
    );
    let script = follower_repo.join("scripts/codeql-rust-local.sh");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(
        &script,
        "#!/usr/bin/env bash\nset -euo pipefail\n\
         head=\"$(git rev-parse HEAD)\"\n\
         echo \"ORBIT_CODEQL_STUB_RUN: $head\"\n\
         run_dir=\"$(mktemp -d \"$ORBIT_SCRATCH_DIR/codeql-rust-local.XXXXXX\")\"\n\
         echo \"codeql-rust-local: run directory: $run_dir\" >&2\n\
         printf '{\"runs\":[{\"results\":[]}]}' >\"$run_dir/results.sarif\"\n\
         echo \"codeql-rust-local: analysis completed\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&follower_repo, &["add", "scripts"]);
    git(
        &follower_repo,
        &["commit", "-q", "-m", "Add the CodeQL entry point"],
    );

    let admitted = leaf.admit_review();
    let attempt_id = admitted["attempt_id"].as_str().unwrap().to_string();
    leaf.reviewer_holds_for(&attempt_id, command);
    leaf.settle()
        .expect_err("a held review opens no pull request");
    let hold: ReviewEvidenceHold = serde_json::from_slice(
        &leaf
            .owner_artifact(REVIEW_EVIDENCE_HOLD_ARTIFACT)
            .expect("the hold is on the owner's task"),
    )
    .unwrap();
    assert_eq!(hold.run_id, leaf.leaf);
    assert_eq!(
        git(
            &origin,
            &[
                "rev-parse",
                &format!("refs/heads/orbit-evidence/orbit/{}", leaf.task)
            ]
        )
        .trim(),
        hold.candidate.commit,
        "the held candidate is published for the owner to fetch"
    );

    leaf.leaf_holds(&hold);
    let pass = leaf.pair.pass(&leaf.drain);
    assert_eq!(pass["consecutive_failures"], 0, "{pass}");
    assert_eq!(
        pass["admitted"], 0,
        "the held task is not pulled back: {pass}"
    );
    let settles = leaf.pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    assert_eq!(
        settles[0]["settlement"]["Release"]["evidence_hold"]["attempt_id"],
        hold.attempt_id.as_str(),
        "{settles:?}"
    );
    assert_eq!(leaf.pair.owner_status(&leaf.task), "in-progress");
    let owner = &leaf.pair.wire.owner;
    let latest = task::get_task_history(owner.stored(), &leaf.task)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.to_status.is_some() || entry.event.starts_with("review_"))
        .unwrap();
    assert_eq!(latest.event, "review_awaiting_evidence");
    // [ORB-21840] The named evidence hold keeps its own accounting outcome.
    let listed = serde_json::to_value(
        orbit_core::unit::distributed::leaf_settlements(owner.stored(), None, false).unwrap(),
    )
    .unwrap();
    assert_eq!(
        listed[0]["accounting"],
        json!({"outcome": "evidence_hold", "counts_as_failure": false, "reason": "evidence_hold"}),
        "{listed}"
    );

    // The owner: a Linux checkout whose `origin` is the one the leaf pushed to.
    let owner_repo = leaf.pair.owner_repo.clone();
    git(&owner_repo, &["init", "-q", "-b", "main"]);
    git(
        &owner_repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    let resources = owner.base().paths().global_dir.join("resources");
    std::fs::create_dir_all(resources.join("activities")).unwrap();
    std::fs::create_dir_all(resources.join("jobs")).unwrap();
    std::fs::write(
        resources.join("activities/fulfil_review_evidence.yaml"),
        include_str!("../../../assets/activities/fulfil_review_evidence.yaml"),
    )
    .unwrap();
    // Lower only the default disk gate; the owner still requires a working
    // Bubblewrap namespace before it runs the candidate's stub script.
    std::fs::write(
        resources.join("jobs/review_evidence_fulfilment_pipeline.yaml"),
        include_str!("../../../assets/jobs/review_evidence_fulfilment_pipeline.yaml")
            .replace("min_free_mib: 30720", "min_free_mib: 1"),
    )
    .unwrap();
    let released = root.join("released");
    crate::worker_fixture::install(&released, "created");
    let tick =
        orbit_core::app::review::run_review_evidence_fulfilment_tick(owner, Utc::now()).unwrap();
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "a_claimed_review_held_for_linux_codeql_is_fulfilled_by_the_owner",
            &format!(
                "owner CodeQL fulfilment of a claimed hold: {}",
                probe.detail
            ),
        );
        assert!(tick.dispatched.is_empty(), "{tick:?}");
        assert!(
            tick.skipped
                .as_deref()
                .is_some_and(|reason| reason.contains("Bubblewrap")),
            "the owner defers until Bubblewrap namespaces work: {tick:?}"
        );
        assert_eq!(leaf.pair.owner_status(&leaf.task), "in-progress");
        assert_eq!(
            task::get_task_history(leaf.pair.wire.owner.stored(), &leaf.task)
                .unwrap()
                .last()
                .unwrap()
                .event,
            "review_awaiting_evidence"
        );
        return;
    }
    assert_eq!(tick.dispatched.len(), 1, "{tick:?}");
    let executed = orbit_core::app::run::execute_pipeline_run_worker(owner, &tick.dispatched[0].1);
    std::fs::write(&released, "").unwrap();
    executed.unwrap();

    let evidence = hold
        .requirements
        .first()
        .expect("the held CodeQL requirement");
    let log_path = format!(
        "{}.log.json",
        evidence
            .artifact
            .strip_suffix(".json")
            .expect("the evidence artifact is JSON")
    );
    let log = task::get_task_artifact(owner.stored(), &leaf.task, &log_path)
        .unwrap()
        .expect("the owner's run log is attached");
    let log: serde_json::Value = serde_json::from_slice(&log.content).unwrap();
    assert_eq!(log["tested_head"], hold.candidate.commit);
    assert!(
        log["stdout"].as_str().is_some_and(|stdout| stdout
            .lines()
            .any(|line| { line == format!("ORBIT_CODEQL_STUB_RUN: {}", hold.candidate.commit) })),
        "the owner ran the check once at the fetched held commit: {log}"
    );
    assert_eq!(leaf.pair.owner_status(&leaf.task), "backlog");
    assert_eq!(
        task::get_task_history(owner.stored(), &leaf.task)
            .unwrap()
            .last()
            .unwrap()
            .event,
        "review_evidence_received"
    );
}

/// A follower that cannot resolve the owner's captured review crew requests
/// no claim: its pass stops at the probe with the reason. The owner defines
/// the crew, since its own load refuses a review crew it does not
/// [ORB-15195].
fn a_follower_without_the_review_crew_claims_nothing() {
    let pair = Pair::with_owner_config(
        &format!(
            "{}\n[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\n\
             model = \"gpt-sol\"\n\n[crews.ghost]\nprovider = \"codex\"\nmodel = \"gpt-ghost\"\n",
            before_pr_owner("ghost")
        ),
        &[None],
    );
    let drain = pair.run_drain();
    let pass = pair.pass(&drain);
    let refusal = pass["refusal"].as_str().unwrap_or_default();
    assert!(
        refusal.contains("before_pr_reviewer_unavailable") && refusal.contains("ghost"),
        "{pass}"
    );
    assert!(pair.wire.calls("orbit.task.pull").is_empty(), "{pass}");
    assert_eq!(pair.owner_status(&pair.tasks[0]), "backlog");
}

/// [ORB-14221] The owner answers a claimed reviewer's manifest read only while
/// the claim could still take that worker's report: once the owner released,
/// failed or revoked the claim, or a later pull superseded it, the read and
/// the report are refused as `stale_claim` and nothing on the owner changes,
/// though the follower's ledger still records the reviewer running. An
/// elapsed reservation alone ends nothing: the live claim still reads and
/// writes until the owner recovers it. The leaf's binding reaches the owner
/// exactly as its run's broker forwards a bridged call.
fn a_claimed_reviewers_manifest_read_needs_the_owners_active_claim() {
    type Settle = fn(&ReviewedLeaf);
    let release: Settle = |leaf| {
        let (_, worker) = leaf.claim();
        task::mutate_execution_claim(
            leaf.pair.wire.owner.host(),
            Some(&worker),
            "release",
            &ClaimMutation::Release(ClaimEvidence {
                summary: Some("The executor gave the claim back.".into()),
                ..ClaimEvidence::default()
            }),
        )
        .expect("the executor releases its claim");
    };
    let fail: Settle = |leaf| {
        let (_, worker) = leaf.claim();
        task::mutate_execution_claim(
            leaf.pair.wire.owner.host(),
            Some(&worker),
            "fail",
            &ClaimMutation::Fail(ClaimEvidence {
                summary: Some("The leaf failed.".into()),
                ..ClaimEvidence::default()
            }),
        )
        .expect("the executor fails its claim");
    };
    let revoke: Settle = |leaf| {
        let (claim_id, _) = leaf.claim();
        orbit_core::app::review::recover_claim_as_operator(
            &leaf.pair.wire.owner,
            &claim_id,
            "running",
            TaskStatus::Backlog,
            "operator",
            "The operator took the claim back.",
            ("operator-recover", "recover"),
        )
        .expect("the operator revokes the claim");
    };
    let recover_expired: Settle = |leaf| {
        let (claim_id, _) = leaf.claim();
        orbit_core::app::review::recover_claim_as_operator(
            &leaf.pair.wire.owner,
            &claim_id,
            "running",
            TaskStatus::Backlog,
            "operator",
            "The claim outlived its reservation.",
            ("operator-recover", "recover"),
        )
        .expect("the operator recovers the expired claim");
    };
    for (case, settle) in [
        ("released", release),
        ("failed", fail),
        ("revoked", revoke),
        ("expired", recover_expired),
    ] {
        let mut leaf = ReviewedLeaf::admit();
        let admitted = leaf.admit_review();
        let attempt_id = admitted["attempt_id"].as_str().unwrap().to_string();
        let lineage_key = admitted["lineage_key"].as_str().unwrap().to_string();
        leaf.reviewer_running(&attempt_id, &lineage_key);
        let pinned = leaf.owner_artifact(REVIEW_MANIFEST_ARTIFACT).unwrap();
        let read = leaf.read_manifest().expect("the active claim reads");
        assert_eq!(
            read["content"].as_str().map(str::as_bytes),
            Some(pinned.as_slice()),
            "{case}: {read}"
        );

        let source = leaf.pair.follower_repo.join(".orbit/tmp/report.json");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(
            &source,
            serde_json::to_vec(&json!({
                "schema_version": REVIEW_CONTRACT_VERSION, "attempt_id": attempt_id,
                "verdict": "incomplete", "summary": "Fixture report.", "findings": [],
                "validation": [], "escalation": "fixture only",
            }))
            .unwrap(),
        )
        .unwrap();
        let put = json!({
            "id": leaf.task, "path": REVIEW_REPORT_ARTIFACT, "source_path": source,
        });
        orbit_core::adapter::tool_execution::run_tool(
            &leaf.bound,
            "orbit.task.artifact.put",
            put.clone(),
        )
        .expect("the active claim writes its report");
        orbit_core::adapter::tool_execution::run_tool(
            &leaf.bound,
            "orbit.task.artifact.put",
            put.clone(),
        )
        .expect("the active claim can reconcile its report replay");

        if case == "expired" {
            // The reservation window has really closed, yet the owner never
            // ended the claim: it is still live, its footprint still
            // protected, and the reviewer, inside its own deadline, still
            // reads and reconciles its report.
            let elapsed = leaf.elapse_reservation();
            assert_eq!(elapsed["phase"], "running", "{elapsed}");
            assert_eq!(elapsed["footprint_protected"], true, "{elapsed}");
            let read = leaf
                .read_manifest()
                .expect("an elapsed reservation leaves the claim reading");
            assert_eq!(
                read["content"].as_str().map(str::as_bytes),
                Some(pinned.as_slice()),
                "{read}"
            );
            orbit_core::adapter::tool_execution::run_tool(
                &leaf.bound,
                "orbit.task.artifact.put",
                put.clone(),
            )
            .expect("an elapsed reservation leaves the claim writing");
        }

        settle(&leaf);
        let before = leaf.owner_evidence(&attempt_id);
        let refused = leaf
            .read_manifest()
            .expect_err("a settled claim reads nothing");
        assert!(refused.contains("stale_claim"), "{case}: {refused}");
        let put = orbit_core::adapter::tool_execution::run_tool(
            &leaf.bound,
            "orbit.task.artifact.put",
            put,
        )
        .expect_err("a settled claim writes nothing")
        .to_string();
        assert!(put.contains("stale_claim"), "{case}: {put}");
        assert_eq!(
            leaf.owner_evidence(&attempt_id),
            before,
            "{case}: the refusals change nothing on the owner"
        );
        assert!(!before.1, "{case}: no certificate");
        let ledger = leaf
            .bound
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| {
                snapshot.review().ledger(
                    &leaf.pair.follower.base().workspace_id().unwrap(),
                    &lineage_key,
                )
            })
            .unwrap()
            .unwrap();
        assert!(
            ledger.attempts[0]
                .reviewer_running
                .as_ref()
                .is_some_and(|running| running.run_id == leaf.leaf && Utc::now() < running.deadline),
            "{case}: the follower still records the reviewer running"
        );

        if matches!(case, "revoked" | "expired") {
            // The task went back to the backlog and a later pull claims it
            // again: the new claim's leaf reads, the superseded one does not.
            let next = leaf.pair.queued_leaf(&leaf.drain, 2);
            let record = leaf.pair.admission(&next);
            let claim = record.receipt.as_ref().unwrap().claim.clone().unwrap();
            assert_eq!(claim.task_id, leaf.task, "the same task is claimed again");
            let current = orbit_core::runtime::with_worker_invocation(
                leaf.pair.follower.clone(),
                WorkerInvocation {
                    owner_machine_id: OWNER.into(),
                    owner_workspace_id: record.destination.owner_workspace_id.clone(),
                    owner_destination: record.destination.selector.clone(),
                    task_id: claim.task_id.clone(),
                    claim_id: claim.claim_id.clone(),
                    execution: claim.executed_on.clone(),
                    bound_run_id: next.clone(),
                },
                Arc::new(ToOwner(leaf.pair.wire.owner.clone())),
            )
            .unwrap();
            orbit_core::adapter::tool_execution::run_tool(
                &current,
                "orbit.task.artifact.get",
                json!({"id": leaf.task, "path": REVIEW_MANIFEST_ARTIFACT}),
            )
            .expect("the current claim reads");
            let superseded = leaf
                .read_manifest()
                .expect_err("a superseded claim reads nothing");
            assert!(superseded.contains("stale_claim"), "{superseded}");
        }
    }
}

/// An identical recover-claim request whose reply was lost replays the
/// recorded recovery after it has moved the claim to `revoked`; reusing the
/// same request key with a different phase or recovery input, and a fresh
/// request prepared against the old phase, are both refused.
fn a_recovered_claim_replays_the_same_recovery_request() {
    let mut leaf = ReviewedLeaf::admit();
    leaf.admit_review();
    let (claim_id, _) = leaf.claim();
    let owner = &leaf.pair.wire.owner;
    let recover = |expected_phase: &str,
                   status: TaskStatus,
                   reason: &str,
                   request_id: &str|
     -> Result<Value, OrbitError> {
        orbit_core::app::review::recover_claim_as_operator(
            owner,
            &claim_id,
            expected_phase,
            status,
            "operator",
            reason,
            ("operator-recover", request_id),
        )
    };
    let first = recover(
        "running",
        TaskStatus::Backlog,
        "The operator took the claim back.",
        "recover-replay",
    )
    .expect("the operator recovers the running claim");
    assert_eq!(first["phase"], "revoked", "{first}");
    assert_eq!(first["task_status"], "backlog", "{first}");

    let replay = recover(
        "running",
        TaskStatus::Backlog,
        "The operator took the claim back.",
        "recover-replay",
    )
    .expect("the identical request replays after the claim became revoked");
    assert_eq!(replay, first, "the replay returns the original recovery");

    let changed_phase = recover(
        "claimed",
        TaskStatus::Backlog,
        "The operator took the claim back.",
        "recover-replay",
    )
    .expect_err("the same key with a different phase is refused");
    assert!(
        changed_phase.to_string().contains("mutation_mismatch"),
        "{changed_phase}"
    );
    let changed_input = recover(
        "running",
        TaskStatus::Blocked,
        "The operator took the claim back.",
        "recover-replay",
    )
    .expect_err("the same key with a different recovery input is refused");
    assert!(
        changed_input.to_string().contains("mutation_mismatch"),
        "{changed_input}"
    );

    let stale = recover(
        "running",
        TaskStatus::Backlog,
        "The operator took the claim back.",
        "recover-fresh",
    )
    .expect_err("a fresh request against the old phase is refused");
    assert!(stale.to_string().contains("stale_claim"), "{stale}");
    assert_eq!(leaf.pair.owner_status(&leaf.task), "backlog");

    // A receipt recorded before the phase joined the recovery input still
    // replays: rewrite the stored recovery receipt to that shape and the
    // identical request returns the original recovery again.
    let workspace_id = owner.base().workspace_id().unwrap();
    let connection =
        rusqlite::Connection::open(owner.base().global_root().join("orbit.db")).unwrap();
    let mut statement = connection
        .prepare(
            "SELECT row_id, payload_json FROM task_coordination_rows \
             WHERE workspace_id=?1 AND kind='distributed-claim-mutation-v1'",
        )
        .unwrap();
    let rows = statement
        .query_map(rusqlite::params![workspace_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    drop(statement);
    let mut rewritten = 0;
    for (row_id, payload) in rows {
        let mut receipt: Value = serde_json::from_str(&payload).unwrap();
        let Some(input) = receipt["input"].as_str().map(str::to_string) else {
            continue;
        };
        let Ok(mut input) = serde_json::from_str::<Value>(&input) else {
            continue;
        };
        let Some(recover) = input
            .as_array_mut()
            .and_then(|tuple| tuple.last_mut())
            .and_then(|mutation| mutation.get_mut("Recover"))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        recover.remove("expected_phase");
        receipt["input"] = Value::String(serde_json::to_string(&input).unwrap());
        let updated = connection
            .execute(
                "UPDATE task_coordination_rows SET payload_json=?1 \
                 WHERE workspace_id=?2 AND row_id=?3",
                rusqlite::params![
                    serde_json::to_string(&receipt).unwrap(),
                    workspace_id,
                    row_id
                ],
            )
            .unwrap();
        rewritten += updated;
    }
    assert_eq!(rewritten, 1, "the one recovery receipt is rewritten");
    let legacy_replay = recover(
        "running",
        TaskStatus::Backlog,
        "The operator took the claim back.",
        "recover-replay",
    )
    .expect("a pre-fix recovery receipt replays the identical request");
    assert_eq!(legacy_replay, first);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_claimed_leaf_reviews_before_pr_and_the_owner_accepts_its_evidence_scenarios,
    a_claimed_leaf_reviews_before_pr_and_the_owner_accepts_its_evidence,
    a_rejected_claimed_review_blocks_the_task_on_the_owner,
    a_claimed_landing_review_refusal_records_its_pending_decision,
    a_follower_without_the_review_crew_claims_nothing,
    a_claimed_reviewers_manifest_read_needs_the_owners_active_claim,
    a_recovered_claim_replays_the_same_recovery_request
);
