//! Desktop completion of a follower's delivery on the owner [ORB-14175].
//!
//! The follower's leaf runs and hands off pull request #42; the owner holds
//! the claim and the accepted handoff but never the leaf's run, which lives in
//! the follower's job store. Completion reads the owner-held evidence for that
//! exact host and run, takes the pull request's identity from the handoff (the
//! legacy task may carry no PR reference), and reads it from the provider by number.
//!
//! A pull request that merged at a head other than the handed-off candidate
//! completes only on an accepted review reconciliation of exactly that head.
//! The operator's public `orbit.task.reconcile_review` submission admits a
//! run of the shipped reconciliation job: it runs the owner's required
//! commands at the merged head, a read-only reviewer on the configured crew
//! inspects it, and the desktop consumer reads the settled record.
//!
//! An authenticated terminal release also proves the exact foreign execution
//! stopped, including a held red base; operator recovery alone does not.

use orbit_core::app::review::ExpectedCandidate;
use orbit_core::app::task;
use orbit_engine::HostEnvironment;
use orbit_engine::RunLifecycle;
use orbit_store::contract::ClaimSettlementKind;
use orbit_types::desktop::{
    DesktopCriterionOutcome, DesktopReviewDecision, DesktopReviewVerdict, DesktopTaskOperation,
    DesktopTaskRequest, DesktopTaskSnapshot,
};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    BaselineRedHold, ExecutorSandboxKind, REVIEW_RECONCILIATION_JOB, ReviewReconciliation,
};

use super::*;

const PR_URL: &str = "https://github.com/owner/repository/pull/42";

const RECONCILE: &str = "orbit.task.reconcile_review";

/// A follower delivery the owner accepted as pull request #42, whose owner
/// checkout holds the head that pull request merged at: one commit on the
/// handed-off branch, landed on the landing branch as `merge` (a merge
/// commit unless the fixture squashes it). The owner requires `commands`,
/// reviews on its `sol` crew, and has the shipped reconciliation job seeded.
struct Delivery {
    // Declared before `pair` so its Drop releases, reaps and observer-settles
    // every substitute before the pair's TempDir root is removed, on success,
    // refusal and unwind paths alike.
    _workers: crate::worker_fixture::OwnedWorkers,
    pair: Pair,
    owner: OrbitRuntime,
    repo: PathBuf,
    task: String,
    leaf: String,
    landing: String,
    claim_id: String,
    handoff_id: String,
    head: String,
    merge: String,
}

impl Delivery {
    fn handed_off(commands: &[&str]) -> Self {
        Self::landed(commands, Landing::Merge, None)
    }

    /// The delivery landed as `landing`; `pre_merge` is one file a commit on
    /// the landing branch adds after the head branched and before it lands.
    fn landed(commands: &[&str], landing_kind: Landing, pre_merge: Option<(&str, &str)>) -> Self {
        provider_answers_only_pr_42();
        let config = owner_config(commands, "sol", &["sol"]);
        let pair = Pair::with_owner_config(&config, &[None]);
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        let task = pair.claimed_task(&leaf);
        pair.leaf_hands_off(&leaf);
        let settled = pair.pass(&drain);
        assert!(settled["error"].is_null(), "{settled}");
        assert_eq!(pair.owner_status(&task), "review");
        let claim =
            orbit_core::app::review::distributed_claim_console(&pair.wire.owner).unwrap()["claims"]
                [0]
            .clone();
        std::fs::write(
            home().join("pr-branch"),
            claim["handoff"]["candidate"]["source_branch"]
                .as_str()
                .unwrap(),
        )
        .unwrap();

        let landing = claim["handoff"]["candidate"]["landing_branch"]
            .as_str()
            .unwrap()
            .to_string();

        let repo = pair.owner_repo.clone();
        std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
        git(&repo, &["init", "-q", "-b", &landing]);
        git(&repo, &["add", ".gitignore", "src"]);
        git(&repo, &["commit", "-q", "-m", "Base"]);
        let branch = format!("orbit/{task}");
        git(&repo, &["checkout", "-q", "-b", &branch]);
        std::fs::write(repo.join("src/f0.rs"), "fn work() { fixed_by_hand() }\n").unwrap();
        git(
            &repo,
            &["commit", "-q", "-am", "Fix the handed-off change by hand"],
        );
        let head = rev(&repo, "HEAD");
        git(&repo, &["checkout", "-q", &landing]);
        if let Some((path, content)) = pre_merge {
            std::fs::write(repo.join(path), content).unwrap();
            git(&repo, &["add", path]);
            git(
                &repo,
                &[
                    "commit",
                    "-q",
                    "-m",
                    "Fix the landing branch before #42 lands",
                ],
            );
        }
        match landing_kind {
            Landing::Merge => git(
                &repo,
                &[
                    "merge",
                    "-q",
                    "--no-ff",
                    "-m",
                    "Merge pull request #42",
                    &branch,
                ],
            ),
            Landing::Squash => {
                git(&repo, &["merge", "-q", "--squash", &branch]);
                git(
                    &repo,
                    &["commit", "-q", "-m", "Pull request #42 (squashed)"],
                )
            }
        };
        let merge = rev(&repo, "HEAD");

        orbit_core::bootstrap::init::init_workspace_at_root(
            &pair.wire.owner.global_root(),
            orbit_core::bootstrap::init::InitOptions {
                global_only: true,
                refresh_defaults: true,
                ..Default::default()
            },
        )
        .expect("seed the shipped reconciliation job and activities");
        let owner = calm_host(orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots(
                &pair.wire.owner.global_root(),
                &repo.join(".orbit"),
            )
            .unwrap(),
            Some(OWNER.into()),
        ));
        // The real dispatcher runs the reviewer on the configured crew; only
        // the provider's answer is fixed: the report in `review.json`, naming
        // the reconciliation its prompt carries.
        let provider = pair._root.path().join("codex");
        std::fs::write(
            &provider,
            format!(
                "#!/bin/sh\nrid=$({{ printf '%s\\n' \"$*\"; cat; }} | grep -o 'rrc-[0-9a-f]\\{{20\\}}' | head -n 1)\n\
                 sed \"s/@RID@/$rid/\" '{}'\n",
                pair._root.path().join("review.json").display()
            ),
        )
        .unwrap();
        executable(&provider);
        follower_cli(&owner, "codex", "sh");
        let mut executor = owner.get_executor_def("codex").unwrap().unwrap();
        executor.command = Some(provider.to_string_lossy().to_string());
        executor.sandbox = Some(ExecutorSandboxKind::Off);
        owner.upsert_executor_def(&executor).unwrap();
        // Each submitted run executes in-process through `Self::execute`.
        // The substitute child test stands in for the detached worker until
        // then, so the supervisor
        // never sees a worker that exited before its run started. The owned
        // fixture records each substitute's (run, pid) handshake; the guard
        // in `Self` releases and reaps it before the fixture root is removed.
        let started = pair._root.path().join("started-{run_id}");
        let mut workers = crate::worker_fixture::install_owned_workers(&started, repo.clone());
        workers.retain_workspace(pair._root.clone());
        let claim_id = claim["claim_id"].as_str().unwrap().to_string();
        let handoff_id = claim["handoff"]["handoff_id"].as_str().unwrap().to_string();

        Self {
            _workers: workers,
            pair,
            owner,
            repo,
            task,
            leaf,
            landing,
            claim_id,
            handoff_id,
            head,
            merge,
        }
    }

    /// The operator's recovery: the owner's landing stopped, the PR was
    /// merged by hand, the handoff revoked and the claim recovered, and the
    /// task returned to review.
    fn recover(&self) {
        let expected = ExpectedCandidate {
            candidate_commit: "a".repeat(40),
            base_commit: "c".repeat(40),
        };
        orbit_core::app::review::revoke_handoff_as_operator(
            self.owner.host(),
            &self.handoff_id,
            &expected,
            "operator",
            "merged by hand",
            "operator-revoke",
            "revoke",
        )
        .expect("revoke");
        orbit_core::app::review::recover_claim_as_operator(
            &self.owner,
            &self.claim_id,
            "handed_off",
            TaskStatus::Blocked,
            "operator",
            "landing stopped on a conflict; merged by hand",
            ("operator-recover", "recover"),
        )
        .expect("recover");
        back_to_review(&self.owner, &self.task, None);
    }

    /// Retain the observed protocol-7 shape for a stopped legacy handoff.
    /// The accepted handoff is schema 1 with before-PR review disabled and
    /// the captured validation commands; its admission has no review
    /// snapshot. Rewriting only the isolated fixture's old caller schema
    /// exercises the current public read path without re-admitting the claim.
    fn retain_protocol7_handoff(&self, command: &str) {
        let workspace_id = self.owner.workspace_id().unwrap();
        let database = self.owner.global_root().join("orbit.db");
        let connection = rusqlite::Connection::open(database).unwrap();
        let accepted_raw: String = connection
            .query_row(
                "SELECT payload_json FROM task_coordination_rows WHERE workspace_id=?1 AND kind=?2 AND row_id=?3",
                rusqlite::params![workspace_id, "distributed-handoff-v1", self.claim_id],
                |row| row.get(0),
            )
            .unwrap();
        let accepted: Value = serde_json::from_str(&accepted_raw).unwrap();
        assert_eq!(accepted["handoff"]["schema_version"], 1);
        assert_eq!(accepted["handoff"]["review"]["policy"], "none");
        assert_eq!(accepted["handoff"]["review"]["disposition"], "not_required");
        assert_eq!(accepted["required_commands"], json!([command]));

        let rows = {
            let mut statement = connection
                .prepare(
                    "SELECT row_id, payload_json FROM task_coordination_rows WHERE workspace_id=?1 AND kind=?2",
                )
                .unwrap();
            statement
                .query_map(
                    rusqlite::params![workspace_id, "distributed-admission-receipt-v1"],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let (row_id, payload) = rows
            .into_iter()
            .find(|(_, payload)| {
                serde_json::from_str::<Value>(payload)
                    .is_ok_and(|stored| stored["receipt"]["claim"]["claim_id"] == self.claim_id)
            })
            .expect("the retained admission receipt for this claim");
        let mut stored: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(stored["state"], "full");
        assert_eq!(
            stored["receipt"]["request"]["caller_schema"],
            orbit_store::contract::DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA
        );
        assert_eq!(stored["receipt"]["request"]["ship"]["before_pr"], false);
        assert!(stored["receipt"]["request"]["ship"].get("review").is_none());
        stored["receipt"]["request"]["caller_schema"] = json!(7);
        stored["receipt"]["request"]["caller_before_pr"] = json!(false);
        let payload = serde_json::to_string(&stored).unwrap();
        connection
            .execute(
                "UPDATE task_coordination_rows SET payload_json=?1 WHERE workspace_id=?2 AND kind=?3 AND row_id=?4",
                rusqlite::params![payload, workspace_id, "distributed-admission-receipt-v1", row_id],
            )
            .unwrap();
    }

    /// The provider reports PR #42 merged at the delivery's head.
    fn merged(&self) {
        pull_request_is("MERGED", &self.head, &self.landing, Some(&self.merge));
    }

    /// The reviewer's next answer: a report with `verdict` and `findings`.
    fn reviewer_reports(&self, verdict: &str, findings: Value) {
        let envelope = json!({
            "schemaVersion": 1,
            "status": "success",
            "result": {"report": {
                "schema_version": 1,
                "attempt_id": "@RID@",
                "verdict": verdict,
                "summary": "The merged head was reviewed against the task.",
                "findings": findings,
            }},
            "error": null,
        });
        std::fs::write(
            self.pair._root.path().join("review.json"),
            format!("{envelope}\n"),
        )
        .unwrap();
    }

    /// Call the reconciliation tool as an operator session.
    fn reconcile(&self, input: Value) -> Result<Value, OrbitError> {
        self.reconcile_on(&self.owner, input)
    }

    fn submit(&self, key: &str) -> Value {
        self.reconcile(json!({"action": "submit", "request_key": key}))
            .expect("operator submission")
    }

    /// The owner after an operator edits its configuration: a fresh runtime
    /// over the same roots reads the new file.
    fn reconfigured(&self, config: &str) -> OrbitRuntime {
        std::fs::write(self.repo.join(".orbit/config.toml"), config).unwrap();
        calm_host(orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots(
                &self.pair.wire.owner.global_root(),
                &self.repo.join(".orbit"),
            )
            .unwrap(),
            Some(OWNER.into()),
        ))
    }

    /// Call the reconciliation tool as an operator session of `owner`.
    fn reconcile_on(&self, owner: &OrbitRuntime, input: Value) -> Result<Value, OrbitError> {
        let mut input = input;
        input["id"] = json!(self.task);
        orbit_core::test_support::EngineHost::new(owner).run_tool_with_context(
            RECONCILE,
            input,
            ToolContext {
                session_context: session(McpCapability::Operator),
                ..ToolContext::default()
            },
        )
    }

    /// Execute a submitted run the way its detached worker would, then let
    /// its substitute exit.
    fn execute(&self, run_id: &str) {
        self.execute_on(&self.owner, run_id);
    }

    fn execute_on(&self, owner: &OrbitRuntime, run_id: &str) {
        let _ = orbit_core::app::run::execute_pipeline_run_worker(owner, run_id);
        std::fs::write(self.pair._root.path().join(format!("started-{run_id}")), "").unwrap();
    }

    /// Execute an admitted run, then read its reconciliation.
    fn run(&self, submitted: &Value) -> Value {
        self.execute(submitted["run_id"].as_str().expect("an admitted run"));
        self.status(submitted["reconciliation_id"].as_str().unwrap())
    }

    fn status(&self, reconciliation: &str) -> Value {
        let status = self
            .reconcile(json!({"action": "status", "reconciliation_id": reconciliation}))
            .expect("status");
        status["reconciliations"][0].clone()
    }

    fn snapshot(&self, capability: McpCapability) -> orbit_types::desktop::DesktopTaskSnapshot {
        task::desktop_task_snapshot(&self.owner, &self.task, &session(capability)).unwrap()
    }

    fn completion_refusal(&self) -> String {
        let snapshot = self.snapshot(McpCapability::Operator);
        assert!(!snapshot.actions.complete.enabled, "{:?}", snapshot.actions);
        snapshot.actions.complete.reason.unwrap_or_default()
    }

    fn completes(&self) -> bool {
        self.snapshot(McpCapability::Operator)
            .actions
            .complete
            .enabled
    }

    /// The operator's baseline disposition of `command` on `reconciliation`.
    fn dispose(
        &self,
        reconciliation: &str,
        command: &str,
        remediation: &str,
    ) -> Result<Value, OrbitError> {
        self.reconcile(json!({
            "action": "accept_baseline",
            "reconciliation_id": reconciliation,
            "command": command,
            "remediation_commit": remediation,
            "reason": "the landing branch already failed this check",
        }))
    }

    /// Land one commit on the landing branch writing `content` to `path`.
    fn land(&self, path: &str, content: &str, message: &str) -> String {
        std::fs::write(self.repo.join(path), content).unwrap();
        git(&self.repo, &["add", path]);
        git(&self.repo, &["commit", "-q", "-m", message]);
        rev(&self.repo, "HEAD")
    }

    fn stored(&self, reconciliation: &str) -> ReviewReconciliation {
        self.owner
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| {
                snapshot
                    .review()
                    .reconciliation(&self.owner.workspace_id().unwrap(), reconciliation)
            })
            .unwrap()
            .expect("retained reconciliation")
    }

    /// Rewrite the stored record into the shape a schema-3 owner persisted:
    /// no landed commit in the binding or the disposition evidence, with the
    /// binding digest that owner computed. The store's own update path
    /// refuses this, so the fixture writes the row directly.
    fn retain_as_legacy(&self, reconciliation: &str) -> ReviewReconciliation {
        let mut record = self.stored(reconciliation);
        record.schema_version = 3;
        record.binding.pull_request.landed = None;
        for disposition in &mut record.dispositions {
            disposition.landed_commit = None;
        }
        for check in &mut record.remediation_checks {
            check.landed_commit = None;
        }
        record.binding_digest = sha256_hex(serde_json::to_vec(&record.binding).unwrap());
        let refused = self
            .owner
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                orbit_core::test_support::review_ledger::update_reconciliation(
                    tx,
                    &self.owner.workspace_id().unwrap(),
                    &record,
                )
            })
            .expect_err("the store never rewrites a binding or schema");
        assert!(refused.to_string().contains("immutable"), "{refused}");
        let database = self.owner.global_root().join("orbit.db");
        let changed = rusqlite::Connection::open(database)
            .unwrap()
            .execute(
                "UPDATE review_reconciliations SET record_json=?1 WHERE workspace_id=?2 AND reconciliation_id=?3",
                rusqlite::params![
                    serde_json::to_string(&record).unwrap(),
                    self.owner.workspace_id().unwrap(),
                    reconciliation
                ],
            )
            .unwrap();
        assert_eq!(changed, 1, "the review store lives in the global database");
        self.stored(reconciliation)
    }
}

#[test]
fn a_follower_handoff_records_its_pull_request_once() {
    if !isolated(
        module_path!(),
        "a_follower_handoff_records_its_pull_request_once",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let delivered = handoff(&pair.admission(&leaf));
    pair.leaf_hands_off(&leaf);
    let settled = pair.pass(&drain);
    assert!(settled["error"].is_null(), "{settled}");
    let expected = json!([{"system": "github-pr", "id": "42", "url": PR_URL}]);
    assert_eq!(
        pair.owner_task(&delivered.task_id)["external_refs"],
        expected
    );
    pair.wire.accept(delivered.clone()).unwrap();
    assert_eq!(
        pair.owner_task(&delivered.task_id)["external_refs"],
        expected
    );
}

/// Model an older owner's isolated task bundle, before handoff acceptance
/// recorded PR refs. Keep unrelated references for the repair to preserve.
pub(super) fn retain_legacy_missing_pr_ref(owner: &OrbitRuntime, task: &str) {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    let registry = TaskRegistryStore::open(&task_registry_path(&owner.global_root())).unwrap();
    let path = registry
        .canonical_task_bundle_path(&owner.workspace_id().unwrap(), task)
        .unwrap()
        .join("task.yaml");
    let mut envelope: orbit_types::task::TaskEnvelopeV2 =
        serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    envelope
        .external_refs
        .retain(|reference| reference.system != "github-pr");
    std::fs::write(path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
}

#[test]
fn an_owner_repairs_a_legacy_missing_handoff_pr_ref_once() {
    if !isolated(
        module_path!(),
        "an_owner_repairs_a_legacy_missing_handoff_pr_ref_once",
    ) {
        return;
    }
    let pair = Pair::new(1);
    let owner = &pair.wire.owner;
    let task = &pair.tasks[0];
    let unrelated = orbit_types::task::ExternalRef::try_new(
        "issue".into(),
        "123".into(),
        Some("https://example.com/issues/123".into()),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(owner)
        .apply_task_automation_update(
            task,
            orbit_engine::TaskAutomationUpdate {
                external_refs: vec![unrelated.clone()],
                ..Default::default()
            },
        )
        .unwrap();
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    pair.leaf_hands_off(&leaf);
    let settled = pair.pass(&drain);
    assert!(settled["error"].is_null(), "{settled}");
    retain_legacy_missing_pr_ref(owner, task);
    let claims = task::inspect_execution_claims(owner.stored()).unwrap();
    let requests = orbit_core::app::review::landing_start_requests(owner.stored()).unwrap();
    assert_eq!(
        orbit_core::app::review::repair_missing_handoff_pr_refs(owner).unwrap(),
        vec![task.clone()]
    );
    assert_eq!(
        task::get_task(owner.stored(), task).unwrap().external_refs,
        vec![
            unrelated,
            orbit_types::task::ExternalRef::github_pr_with_url("42", Some(PR_URL)).unwrap()
        ]
    );
    assert_eq!(
        task::get_task(owner.stored(), task).unwrap().status,
        TaskStatus::Review
    );
    assert!(
        orbit_core::app::review::repair_missing_handoff_pr_refs(owner)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        task::inspect_execution_claims(owner.stored()).unwrap(),
        claims
    );
    assert_eq!(
        orbit_core::app::review::landing_start_requests(owner.stored()).unwrap(),
        requests
    );
    assert_eq!(
        task::get_task_history(owner.stored(), task)
            .unwrap()
            .iter()
            .filter(|entry| entry.event == "pull_request_ref_repaired")
            .count(),
        1
    );
}

fn session(capability: McpCapability) -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: BTreeSet::from([capability]),
        ..ToolSessionContext::default()
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap())
}

fn executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A stand-in `gh` that answers only the exact view of pull request #42, from
/// `$HOME/pr.json`. A listing, or any other pull request, fails, and so does
/// every read while `$HOME/pr.fail` holds a provider error.
fn provider_answers_only_pr_42() {
    std::fs::create_dir_all(home().join("bin")).unwrap();
    let gh = home().join("bin/gh");
    std::fs::write(
        &gh,
        "#!/bin/sh\n[ \"$1 $2 $3\" = \"pr view 42\" ] || { echo \"unexpected: gh $*\" >&2; exit 1; }\n\
         if [ -f \"$HOME/pr.fail\" ]; then cat \"$HOME/pr.fail\" >&2; exit 1; fi\n\
         exec cat \"$HOME/pr.json\"\n",
    )
    .unwrap();
    executable(&gh);
}

/// The provider's current answer for pull request #42.
fn pull_request_is(state: &str, head: &str, base: &str, merge_commit: Option<&str>) {
    std::fs::write(
        home().join("pr.json"),
        json!({
            "number": 42,
            "state": state,
            "mergedAt": if state == "MERGED" { json!("2026-10-05T06:50:00Z") } else { Value::Null },
            "headRefName": std::fs::read_to_string(home().join("pr-branch"))
                .unwrap_or_else(|_| "orbit/fixture".into()),
            "headRefOid": head,
            "baseRefName": base,
            "mergeCommit": merge_commit.map(|oid| json!({"oid": oid})),
            "url": PR_URL,
            "statusCheckRollup": [],
        })
        .to_string(),
    )
    .unwrap();
}

fn verdict(task: &Value, head: &str, run: &str) -> DesktopReviewVerdict {
    let criteria = task["acceptance_criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|criterion| DesktopCriterionOutcome {
            criterion: criterion.as_str().unwrap().into(),
            met: true,
            evidence: vec![PR_URL.into()],
        })
        .collect();
    DesktopReviewVerdict {
        decision: DesktopReviewDecision::Accept,
        rationale: "The merged pull request delivers the criteria.".into(),
        criteria,
        evidence: vec!["execution_summary".into(), PR_URL.into()],
        expected_run_id: Some(run.into()),
        expected_head: Some(head.into()),
    }
}

fn review(
    id: &str,
    revision: &str,
    verdict: DesktopReviewVerdict,
    request: &str,
) -> DesktopTaskRequest {
    DesktopTaskRequest {
        request_id: request.into(),
        operation: DesktopTaskOperation::Review {
            id: id.into(),
            expected_revision: revision.into(),
            verdict,
            complete: true,
        },
    }
}

/// The ordinary transitions an operator takes from `blocked` back to review.
fn back_to_review(owner: &OrbitRuntime, task: &str, summary: Option<&str>) {
    orbit_core::adapter::tool_execution::run_tool(
        owner,
        "orbit.task.update",
        json!({"id": task, "status": "in-progress", "model": "codex"}),
    )
    .expect("resume");
    let mut update = json!({"id": task, "status": "review", "model": "codex"});
    if let Some(summary) = summary {
        update["execution_summary"] = json!(summary);
    }
    orbit_core::adapter::tool_execution::run_tool(owner, "orbit.task.update", update)
        .expect("back to review");
}

/// A `contains` assertion that names the failing `case` and shows the text.
fn assert_contains(haystack: &str, needle: &str, case: &str) {
    assert!(
        haystack.contains(needle),
        "{case}: expected {haystack:?} to contain {needle:?}"
    );
}

/// A recovered delivery whose merged head carries `verdict`/`findings` from
/// the reviewer: the shared prefix of the scenarios that reconcile a
/// handed-off command list.
fn recovered_delivery(commands: &[&str], verdict: &str, findings: Value) -> Delivery {
    let delivery = Delivery::handed_off(commands);
    delivery.recover();
    delivery.merged();
    delivery.reviewer_reports(verdict, findings);
    delivery
}

/// Submit `key` and run it to settlement, asserting `outcome`. Returns the
/// submission and the settled reconciliation; `case` names the scenario.
fn submit_and_settle(delivery: &Delivery, key: &str, outcome: &str, case: &str) -> (Value, Value) {
    let submitted = delivery.submit(key);
    let settled = delivery.run(&submitted);
    assert_eq!(settled["outcome"], outcome, "{case}: {settled:#}");
    (submitted, settled)
}

/// Completion stays refused. `case` names the scenario.
fn assert_cannot_complete(delivery: &Delivery, case: &str) {
    let snapshot = delivery.snapshot(McpCapability::Operator);
    assert!(!snapshot.actions.complete.enabled, "{case}: {snapshot:?}");
}

/// Completion stays refused with `reason`. `case` names the scenario.
fn assert_completion_refusal(snapshot: &DesktopTaskSnapshot, needle: &str, case: &str) {
    assert!(
        !snapshot.actions.complete.enabled,
        "{case}: completion is unexpectedly enabled: {snapshot:?}"
    );
    assert_contains(
        snapshot
            .actions
            .complete
            .reason
            .as_deref()
            .unwrap_or_default(),
        needle,
        case,
    );
}

/// The single desktop mutation every completion leaves behind. `case` names
/// the scenario.
fn assert_single_desktop_mutation(completed: &Value, case: &str) {
    assert_eq!(
        completed["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["event"] == "desktop_mutation")
            .count(),
        1,
        "{case}: {completed:#}"
    );
}

/// Complete as the operator on the reconciled head evidence, then replay the
/// lost response. `request_id` names the write and `case` the scenario.
fn complete_on_reconciliation(delivery: &Delivery, request_id: &str, case: &str) {
    let snapshot = delivery.snapshot(McpCapability::Operator);
    assert!(snapshot.actions.complete.enabled, "{case}: {snapshot:?}");
    let shown = delivery.pair.owner_task(&delivery.task);
    let request = review(
        &delivery.task,
        &snapshot.revision,
        verdict(&shown, &delivery.head, &delivery.leaf),
        request_id,
    );
    let operator = session(McpCapability::Operator);
    let done = task::desktop_task_write(&delivery.owner, request.clone(), None, None, &operator)
        .unwrap_or_else(|err| panic!("{case}: evidence-bound completion: {err}"));
    assert!(!done.replayed, "{case}");
    assert_eq!(done.snapshot.task.status, TaskStatus::Done, "{case}");
    let replay = task::desktop_task_write(&delivery.owner, request, None, None, &operator)
        .unwrap_or_else(|err| panic!("{case}: lost-response replay: {err}"));
    assert!(replay.replayed, "{case}");
    assert_eq!(replay.snapshot.task.status, TaskStatus::Done, "{case}");
}

/// Write `content` as `name` under `$HOME/bin`, make it executable, and
/// return its path: the shared shape of the required-command fixtures.
fn bin_script(name: &str, content: &str) -> String {
    std::fs::create_dir_all(home().join("bin")).unwrap();
    let path = home().join(format!("bin/{name}"));
    std::fs::write(&path, content).unwrap();
    executable(&path);
    path.to_string_lossy().into_owned()
}

fn rev(repo: &Path, spec: &str) -> String {
    git(repo, &["rev-parse", spec]).trim().to_string()
}

/// How pull request #42 lands on the landing branch.
#[derive(Clone, Copy)]
enum Landing {
    /// A merge commit whose second parent is the head.
    Merge,
    /// One squash commit that keeps none of the head's history.
    Squash,
}

/// Owner configuration requiring `commands`, reviewing on `review_crew`, with
/// each of `crews` defined on the stand-in provider.
fn owner_config(commands: &[&str], review_crew: &str, crews: &[&str]) -> String {
    owner_config_full(
        commands,
        crews,
        &format!("[operation]\nreview_crew = \"{review_crew}\"\n"),
        None,
    )
}

/// Owner configuration using the canonical review-crew pool setting.
fn owner_config_with_review_pool(
    commands: &[&str],
    review_pool: &[&str],
    crews: &[&str],
    disabled_crew: Option<&str>,
) -> String {
    owner_config_full(
        commands,
        crews,
        &format!(
            "[workflow.purpose_crews]\nreview = {}\n",
            serde_json::to_string(review_pool).unwrap()
        ),
        disabled_crew,
    )
}

fn owner_config_full(
    commands: &[&str],
    crews: &[&str],
    review_section: &str,
    disabled_crew: Option<&str>,
) -> String {
    let mut config = format!(
        "[workflow]\ndefault_crew = \"{}\"\nrequired_validation_commands = {}\n\n{review_section}",
        crews[0],
        serde_json::to_string(commands).unwrap()
    );
    for crew in crews {
        config.push_str(&format!(
            "\n[crews.{crew}]\nprovider = \"codex\"\nmodel = \"fixture-{crew}\"\n"
        ));
        if disabled_crew == Some(*crew) {
            config.push_str("enabled = false\n");
        }
    }
    config
}

/// A timed wait can report still-running, then lose the CPU until after both
/// the child's exit and the deadline. That stale poll must not turn a completed
/// provider read into an operator submission failure.
#[test]
fn a_completed_pr_read_survives_a_delayed_waiter() {
    use orbit_common::test_env::{SupervisorSeam, with_supervision_clock, with_supervisor_seam};
    use std::cell::Cell;
    use std::io::Write;
    use std::rc::Rc;
    use std::time::Instant;

    if !isolated(
        module_path!(),
        "a_completed_pr_read_survives_a_delayed_waiter",
    ) {
        return;
    }
    let delivery = recovered_delivery(&["test -f src/f0.rs"], "accept", json!([]));
    // Mark the child whose wait we delay, so this regression cannot silently
    // inject into an unrelated Git or process-identity probe instead.
    let gh = home().join("bin/gh");
    std::fs::write(
        &gh,
        "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"$HOME/gh.pid\"\nexec cat \"$HOME/pr.json\"\n",
    )
    .unwrap();
    executable(&gh);
    let elapsed = Rc::new(Cell::new(Duration::ZERO));
    let clock_elapsed = Rc::clone(&elapsed);
    let wait_elapsed = Rc::clone(&elapsed);
    let injected = Rc::new(Cell::new(false));
    let wait_injected = Rc::clone(&injected);
    let seam = SupervisorSeam {
        wait: Some(Box::new(move |child| {
            let status = child.wait()?;
            let provider_pid = std::fs::read_to_string(home().join("gh.pid"))
                .ok()
                .and_then(|pid| pid.trim().parse::<u32>().ok());
            if provider_pid == Some(child.id()) && !wait_injected.replace(true) {
                // Force the ordering without load or sleeps: the poll was
                // empty, the child exits, and only then the waiter resumes.
                assert!(status.success(), "the no-op provider exited: {status}");
                wait_elapsed.set(Duration::from_secs(16));
                writeln!(
                    std::io::stderr(),
                    "delayed PR waiter: child exited zero; returning stale None after 16s of supervision time"
                )
                .expect("report the injected waiter delay");
                return Ok(None);
            }
            Ok(Some(status))
        })),
        ..Default::default()
    };
    let submitted = with_supervision_clock(
        move || Instant::now() + clock_elapsed.get(),
        || with_supervisor_seam(seam, || delivery.submit("delayed")),
    );
    assert!(injected.get(), "the provider wait must be exercised");
    let settled = delivery.run(&submitted);
    assert_eq!(settled["outcome"], "accepted", "delayed: {settled:#}");
}

/// The recovered Mac delivery that motivated this: the follower handed off
/// PR #42, the owner's landing stopped, an operator fixed and merged the PR
/// by hand, revoked the handoff and recovered the claim. The changed merged
/// head completes only after the operator's reconciliation validated and
/// reviewed exactly that head; the original run's identity never changes.
fn a_recovered_follower_delivery_completes_through_a_reconciled_merged_head() {
    let delivery = Delivery::handed_off(&["test -f src/f0.rs"]);
    let owner = &delivery.owner;
    let task = &delivery.task;
    let leaf = &delivery.leaf;
    let candidate = "a".repeat(40);
    pull_request_is("MERGED", &candidate, &delivery.landing, None);

    // While the handoff holds its claim, the snapshot names the supported way
    // forward, and no reconciliation can bind the live claim.
    assert_contains(
        &delivery.completion_refusal(),
        "revoke the handoff and recover the claim",
        "recovered",
    );
    delivery.merged();
    let live = delivery
        .reconcile(json!({"action": "submit", "request_key": "live"}))
        .expect_err("a live claim cannot be reconciled");
    assert!(live.to_string().contains("recover the claim"), "{live}");

    delivery.recover();
    let shown = delivery.pair.owner_task(task);
    assert_eq!(shown["job_run_id"], leaf.as_str(), "{shown:#}");
    assert_eq!(
        shown["job_run_machine"]["machine_id"], FOLLOWER,
        "{shown:#}"
    );
    retain_legacy_missing_pr_ref(owner, task);
    assert_eq!(delivery.pair.owner_task(task)["external_refs"], json!([]));

    // A legacy owner's task may have no PR reference. Even with history
    // alone, the exact accepted handoff selects #42.
    let without_history = delivery.snapshot(McpCapability::Operator).reviewed_head;
    orbit_core::test_support::EngineHost::new(owner)
        .apply_task_automation_update(
            task,
            orbit_engine::TaskAutomationUpdate {
                external_refs: vec![orbit_types::task::ExternalRef {
                    system: "github-pr".into(),
                    id: "7".into(),
                    url: Some("https://github.com/owner/repository/pull/7".into()),
                }],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        delivery.snapshot(McpCapability::Operator).reviewed_head,
        without_history
    );
    orbit_core::test_support::EngineHost::new(owner)
        .apply_task_automation_update(
            task,
            orbit_engine::TaskAutomationUpdate {
                external_refs: vec![orbit_types::task::ExternalRef {
                    system: "github-pr".into(),
                    id: "42".into(),
                    url: Some(PR_URL.into()),
                }],
                ..Default::default()
            },
        )
        .unwrap();

    let provider = std::fs::read(home().join("pr.json")).unwrap();
    for branch in [json!("other-branch"), Value::Null] {
        let mut wrong: Value = serde_json::from_slice(&provider).unwrap();
        wrong["headRefName"] = branch;
        std::fs::write(home().join("pr.json"), wrong.to_string()).unwrap();
        assert!(
            delivery
                .snapshot(McpCapability::Operator)
                .reviewed_head
                .is_none(),
            "a provider branch mismatch cannot identify the accepted foreign delivery"
        );
    }
    std::fs::write(home().join("pr.json"), provider).unwrap();

    // An open pull request neither completes nor reconciles, and the head is
    // read by number: the stand-in provider refuses any listing.
    pull_request_is("OPEN", &candidate, &delivery.landing, None);
    let open = delivery.snapshot(McpCapability::Operator);
    assert_eq!(
        open.reviewed_head.as_deref(),
        Some(candidate.as_str()),
        "recovered: {open:?}"
    );
    assert!(open.actions.review.enabled, "{:?}", open.actions.review);
    assert_contains(
        &delivery.completion_refusal(),
        "has not merged",
        "recovered",
    );
    let unmerged = delivery
        .reconcile(json!({"action": "submit", "request_key": "open"}))
        .expect_err("an open pull request cannot be reconciled");
    assert_contains(&unmerged.to_string(), "has not merged", "recovered");

    // A provider failure names its cause.
    std::fs::write(home().join("pr.fail"), "HTTP 502: upstream unavailable").unwrap();
    let unreadable = delivery.completion_refusal();
    assert_contains(
        &unreadable,
        "could not be read from the provider",
        "recovered",
    );
    assert_contains(&unreadable, "HTTP 502", "recovered");
    std::fs::remove_file(home().join("pr.fail")).unwrap();

    // A head changed after the handoff inherits none of its candidate's
    // evidence, in the snapshot and in the write alike, and the refusal
    // names the operator's reconciliation.
    delivery.merged();
    pull_request_is("MERGED", &delivery.head, &delivery.landing, None);
    let missing_merge = delivery
        .reconcile(json!({"action": "inspect"}))
        .expect("inspect incomplete provider evidence");
    assert_eq!(missing_merge["eligible"], false, "{missing_merge:#}");
    assert_contains(
        missing_merge["refusal"].as_str().unwrap_or_default(),
        "without its merge commit",
        "recovered",
    );
    delivery.merged();
    let changed = delivery.snapshot(McpCapability::Operator);
    assert_eq!(
        changed.reviewed_head.as_deref(),
        Some(delivery.head.as_str()),
        "recovered: {changed:?}"
    );
    let refusal = delivery.completion_refusal();
    assert_contains(&refusal, "do not carry to a changed head", "recovered");
    assert_contains(
        &refusal,
        &format!("orbit task reconcile-review submit {task}"),
        "recovered",
    );
    let operator = session(McpCapability::Operator);
    let refused = task::desktop_task_write(
        owner,
        review(
            task,
            &changed.revision,
            verdict(&shown, &delivery.head, leaf),
            "stale-head",
        ),
        None,
        None,
        &operator,
    )
    .expect_err("a changed head cannot complete on the candidate's evidence");
    assert_contains(
        &refused.to_string(),
        "do not carry to a changed head",
        "recovered",
    );

    // Agents can neither produce the evidence nor complete.
    let agent = session(McpCapability::Agent);
    let denied = orbit_core::test_support::EngineHost::new(owner)
        .run_tool_with_context(
            RECONCILE,
            json!({"action": "submit", "id": task, "request_key": "agent"}),
            ToolContext {
                session_context: agent.clone(),
                ..ToolContext::default()
            },
        )
        .expect_err("an agent cannot reconcile its own delivery");
    assert!(
        matches!(denied, OrbitError::CapabilityDenied(_)),
        "recovered: the refusal is a capability denial, not another failure: {denied:?}"
    );
    assert_contains(
        &denied.to_string(),
        "requires the `operator` capability",
        "recovered",
    );
    assert!(
        !delivery
            .snapshot(McpCapability::Agent)
            .actions
            .complete
            .enabled,
        "recovered"
    );

    // The operator inspects, then submits: the run validates and reviews the
    // exact merged head and settles the record.
    let inspected = delivery
        .reconcile(json!({"action": "inspect"}))
        .expect("inspect");
    assert_eq!(inspected["eligible"], true, "recovered: {inspected:#}");
    assert_eq!(
        inspected["binding"]["pull_request"]["merged_head"]["commit"],
        delivery.head.as_str(),
        "recovered: {inspected:#}"
    );
    assert_eq!(
        inspected["required_commands"],
        json!(["test -f src/f0.rs"]),
        "recovered: {inspected:#}"
    );
    delivery.reviewer_reports("accept", json!([]));
    let submitted = delivery.submit("final-head");
    assert_eq!(submitted["replayed"], false, "recovered: {submitted:#}");
    let reconciliation = submitted["reconciliation_id"].as_str().unwrap().to_string();
    let replay = delivery.submit("final-head");
    assert_eq!(replay["replayed"], true, "recovered: {replay:#}");
    assert_eq!(replay["run_id"], submitted["run_id"], "recovered");

    let settled = delivery.run(&submitted);
    assert_eq!(settled["outcome"], "accepted", "recovered: {settled:#}");
    let record = &settled["record"];
    let execution = &record["binding"]["execution"];
    assert_eq!(execution["run_id"], leaf.as_str(), "recovered");
    assert_eq!(execution["machine_id"], FOLLOWER, "recovered");
    assert_eq!(execution["candidate_commit"], candidate.as_str());
    let validation = &record["validation"];
    assert_eq!(validation["complete"], true, "recovered: {record:#}");
    assert_eq!(validation["run_id"], submitted["run_id"], "recovered");
    assert_eq!(
        validation["commands"][0]["head"]["commit"],
        delivery.head.as_str(),
        "recovered: {record:#}"
    );
    assert_eq!(record["review"]["verdict"], "accept", "{record:#}");
    assert_eq!(record["review"]["crew"], "sol", "recovered: {record:#}");
    assert!(record["follow_up_task_id"].is_null(), "recovered");
    let after = delivery.submit("final-head");
    assert_eq!(after["replayed"], true, "recovered");
    assert_eq!(after["record"]["attempts"].as_array().unwrap().len(), 1);

    // The accepted reconciliation lets the operator, and only the operator,
    // complete.
    let reconciled = delivery.snapshot(McpCapability::Operator);
    assert!(
        reconciled.actions.complete.enabled,
        "recovered: {:?}",
        reconciled.actions.complete
    );
    assert!(
        task::desktop_task_write(
            owner,
            review(
                task,
                &reconciled.revision,
                verdict(&shown, &delivery.head, leaf),
                "agent"
            ),
            None,
            None,
            &agent,
        )
        .is_err(),
        "an agent session cannot complete"
    );
    complete_on_reconciliation(&delivery, "complete", "recovered");

    // Provenance and the retained records stay truthful.
    let completed = delivery.pair.owner_task(task);
    assert_eq!(completed["job_run_id"], leaf.as_str(), "recovered");
    assert_eq!(completed["job_run_machine"]["machine_id"], FOLLOWER);
    let audit = comments_of(&completed);
    assert_contains(
        &audit,
        &format!("execution_machine={FOLLOWER}"),
        "recovered",
    );
    assert_contains(&audit, &format!("pull_request={PR_URL}"), "recovered");
    assert_contains(&audit, &reconciliation, "recovered");
    assert_single_desktop_mutation(&completed, "recovered");
    let retained = orbit_core::app::review::distributed_claim_console(owner).unwrap();
    assert_eq!(retained["claims"][0]["phase"], "revoked", "recovered");
    assert_eq!(
        retained["claims"][0]["handoff"]["handoff_id"].as_str(),
        Some(delivery.handoff_id.as_str()),
        "recovered"
    );
    // The merged pull request is never rewritten.
    assert_eq!(rev(&delivery.repo, &delivery.landing), delivery.merge);
}

/// A reviewer's open finding refuses the merged head and becomes one
/// follow-up task; the merged pull request stays as it landed.
fn a_rejected_merged_head_files_a_follow_up_and_cannot_complete() {
    let delivery = recovered_delivery(
        &["test -f src/f0.rs"],
        "reject",
        json!([{
            "id": "F1",
            "severity": "high",
            "summary": "The hand fix drops the handed-off change's error handling.",
            "paths": ["src/f0.rs"],
            "disposition": "open",
        }]),
    );
    let (_submitted, settled) = submit_and_settle(&delivery, "reject", "refused", "rejected");
    let follow_up = settled["record"]["follow_up_task_id"]
        .as_str()
        .expect("a follow-up task")
        .to_string();
    let filed = delivery.pair.owner_task(&follow_up);
    assert_contains(
        filed["description"].as_str().unwrap_or_default(),
        "drops the handed-off change's error handling",
        "rejected",
    );
    assert_contains(&delivery.completion_refusal(), "was refused", "rejected");

    // A refused reconciliation settles; resubmitting its key replays it.
    let replay = delivery.submit("reject");
    assert_eq!(replay["replayed"], true, "rejected");
    assert_eq!(replay["record"]["follow_up_task_id"], follow_up.as_str());
    assert_eq!(rev(&delivery.repo, &delivery.landing), delivery.merge);
    assert_eq!(delivery.pair.owner_status(&delivery.task), "review");
}

/// A required command that also fails at the base waits for an operator's
/// evidence-bound disposition naming a landed remediation; validation stays
/// incomplete even after the disposition lets the task complete.
fn a_baseline_failure_completes_only_on_an_operator_disposition() {
    let command = bin_script("verify.sh", "#!/bin/sh\ntest -f NOTICE\n");
    let delivery = Delivery::handed_off(&[&command]);
    delivery.retain_protocol7_handoff(&command);
    delivery.recover();
    delivery.merged();
    let inspected = delivery
        .reconcile(json!({"action": "inspect"}))
        .expect("the retained protocol-7 handoff is readable through public inspect");
    assert_eq!(inspected["eligible"], true, "baseline: {inspected:#}");
    delivery.reviewer_reports("accept", json!([]));
    let (_submitted, settled) =
        submit_and_settle(&delivery, "baseline", "awaiting_disposition", "baseline");
    let reconciliation = settled["reconciliation_id"].as_str().unwrap().to_string();
    let recorded = &settled["record"]["validation"];
    assert_eq!(recorded["complete"], false, "baseline");
    assert_eq!(recorded["commands"][0]["head"]["passed"], false, "baseline");
    assert_eq!(recorded["commands"][0]["baseline"]["passed"], false);
    assert_eq!(
        recorded["commands"][0]["command"], "~/bin/verify.sh",
        "public reconciliation reports redact the private HOME path"
    );
    let head_log = orbit_core::adapter::tool_execution::run_tool(
        &delivery.owner,
        "orbit.task.artifact.get",
        json!({
            "id": delivery.task,
            "path": recorded["commands"][0]["head"]["log"]["path"],
        }),
    )
    .expect("read the redacted reconciliation validation report");
    let head_log = head_log["content"]
        .as_str()
        .expect("text validation report");
    assert!(!head_log.contains(home().to_string_lossy().as_ref()));
    assert_contains(head_log, "~/bin/verify.sh", "baseline");
    assert_contains(
        &delivery.completion_refusal(),
        "orbit task reconcile-review accept-baseline",
        "baseline",
    );

    let reason_secret = format!("ghp_{}", "A".repeat(36));
    let dispose = |remediation: &str| {
        delivery.reconcile(json!({
            "action": "accept_baseline",
            "reconciliation_id": reconciliation,
            "command": command.as_str(),
            "remediation_commit": remediation,
            "reason": format!("NOTICE was missing on the landing branch; token={reason_secret}"),
        }))
    };
    // The merged head itself remediates nothing.
    let head = dispose(&delivery.head).expect_err("the head is not a remediation");
    assert!(
        matches!(head, OrbitError::InvalidInput(_)),
        "baseline: the refusal is a rejected input, not another failure: {head:?}"
    );
    for needle in [
        "is already part of the merged head",
        "cannot explain a failure of that head",
    ] {
        assert_contains(&head.to_string(), needle, "baseline");
    }
    assert_eq!(
        delivery.status(&reconciliation)["outcome"],
        "awaiting_disposition",
        "baseline: the refused head-as-remediation leaves the disposition open"
    );

    let unrelated = delivery.land("unrelated.txt", "unrelated\n", "Unrelated landing change");
    let failed_remediation = dispose(&unrelated)
        .expect_err("a landed commit that does not fix the check cannot justify disposition");
    assert_contains(
        &failed_remediation.to_string(),
        "did not pass at remediation",
        "baseline",
    );
    let failed_check = delivery.status(&reconciliation);
    assert_eq!(failed_check["outcome"], "awaiting_disposition", "baseline");
    assert_eq!(failed_check["record"]["validation"]["complete"], false);
    assert_eq!(
        failed_check["record"]["remediation_checks"][0]["run"]["passed"], false,
        "baseline"
    );
    assert_cannot_complete(&delivery, "baseline");

    let remediation = delivery.land("NOTICE", "notice\n", "Add NOTICE");
    let fake_secret = format!("ghp_{}", "B".repeat(36));
    let invalid_selector = format!("{command} --token={fake_secret}");
    let refusal = delivery
        .reconcile(json!({
            "action": "accept_baseline",
            "reconciliation_id": reconciliation,
            "command": invalid_selector,
            "remediation_commit": remediation,
            "reason": "unknown selector",
        }))
        .expect_err("an unrecognized command selector cannot widen the disposition");
    let refusal = refusal.to_string();
    assert_contains(&refusal, "is not a baseline failure", "baseline");
    assert!(!refusal.contains(home().to_string_lossy().as_ref()));
    assert!(!refusal.contains(&fake_secret), "baseline: {refusal}");
    let still_waiting = delivery.status(&reconciliation);
    assert_eq!(still_waiting["outcome"], "awaiting_disposition", "baseline");
    assert_eq!(still_waiting["record"]["validation"]["complete"], false);

    // Owners previously persisted Option<String> here. Feed those bytes into
    // the store and public reconciliation tool, including unknown strings:
    // only candidate failures at both revisions permit a disposition.
    let database = delivery.owner.global_root().join("orbit.db");
    let connection = rusqlite::Connection::open(database).unwrap();
    let original_json: String = connection
        .query_row(
            "SELECT record_json FROM review_reconciliations WHERE workspace_id=?1 AND reconciliation_id=?2",
            rusqlite::params![delivery.owner.workspace_id().unwrap(), reconciliation],
            |row| row.get(0),
        )
        .unwrap();
    for side in ["head", "baseline"] {
        for kind in [
            Some(json!("candidate")),
            Some(json!("environment")),
            Some(json!("future_failure")),
            Some(json!("")),
            Some(Value::Null),
            None,
        ] {
            let mut historical: Value = serde_json::from_str(&original_json).unwrap();
            let command_run = historical["validation"]["commands"][0][side]
                .as_object_mut()
                .unwrap();
            match &kind {
                Some(value) => {
                    command_run.insert("failure_kind".into(), value.clone());
                }
                None => {
                    command_run.remove("failure_kind");
                }
            }
            let changed = connection.execute(
                "UPDATE review_reconciliations SET record_json=?1 WHERE workspace_id=?2 AND reconciliation_id=?3",
                rusqlite::params![serde_json::to_string(&historical).unwrap(), delivery.owner.workspace_id().unwrap(), reconciliation],
            ).unwrap();
            assert_eq!(changed, 1);
            let status = delivery.status(&reconciliation);
            let projected = &status["record"]["validation"]["commands"][0][side];
            if let Some(value) = kind.as_ref().filter(|value| !value.is_null()) {
                assert_eq!(&projected["failure_kind"], value, "{side}: {kind:?}");
            } else {
                assert!(projected.get("failure_kind").is_none(), "{side}: {kind:?}");
            }
            let candidate = kind == Some(json!("candidate"));
            let stored = delivery.stored(&reconciliation);
            assert_eq!(
                stored.validation.unwrap().commands[0].reproduced_on_base(),
                candidate,
                "baseline-historical: {side}: {kind:?}"
            );
            if !candidate {
                let refusal = dispose(&remediation)
                    .expect_err("non-candidate historical failures cannot authorize a disposition");
                assert_contains(
                    &refusal.to_string(),
                    "no recorded failure reproduced at the base",
                    &format!("baseline-{side}-{kind:?}"),
                );
                assert!(
                    delivery.stored(&reconciliation).dispositions.is_empty(),
                    "baseline-historical: {side}: {kind:?}"
                );
            }
        }
    }
    connection.execute(
        "UPDATE review_reconciliations SET record_json=?1 WHERE workspace_id=?2 AND reconciliation_id=?3",
        rusqlite::params![original_json, delivery.owner.workspace_id().unwrap(), reconciliation],
    ).unwrap();

    let disposed = dispose(&remediation).expect("disposition");
    assert_eq!(
        disposed["outcome"], "accepted_with_disposition",
        "baseline: {disposed:#}"
    );
    assert_eq!(
        inspected["contract"]["accepted_commands"],
        json!(["~/bin/verify.sh"]),
        "public reconciliation reports redact the private HOME path"
    );
    assert_eq!(disposed["record"]["validation"]["complete"], false);
    let disposition = &disposed["record"]["dispositions"][0];
    assert_eq!(disposition["command"], "~/bin/verify.sh", "baseline");
    assert!(!disposition["reason"].as_str().unwrap().contains("ghp_"));
    assert_contains(
        disposition["reason"].as_str().unwrap(),
        "[REDACTED_SECRET]",
        "baseline",
    );
    assert_eq!(disposition["remediation_commit"], remediation.as_str());
    assert_eq!(disposition["head_commit"], delivery.head.as_str());
    assert!(disposition["remediation_check"]["sha256"].is_string());
    assert_eq!(
        disposed["record"]["remediation_checks"][1]["run"]["passed"], true,
        "baseline"
    );
    let again = dispose(&remediation).expect("an identical disposition replays");
    assert_eq!(again["record"]["dispositions"].as_array().unwrap().len(), 1);

    let stored = delivery
        .owner
        .sqlite_store()
        .unwrap()
        .read()
        .and_then(|snapshot| {
            snapshot
                .review()
                .reconciliation(&delivery.owner.workspace_id().unwrap(), &reconciliation)
        })
        .unwrap()
        .expect("retained reconciliation");
    assert_eq!(stored.contract.required_commands, vec![command.clone()]);
    assert_eq!(stored.dispositions[0].command, command, "baseline");
    let task_comments = comments_of(&delivery.pair.owner_task(&delivery.task));
    assert!(
        !task_comments.contains(home().to_string_lossy().as_ref()),
        "baseline: {task_comments}"
    );
    assert!(!task_comments.contains(&reason_secret), "{task_comments}");
    assert_contains(&task_comments, "[REDACTED_SECRET]", "baseline");

    let audit_events = orbit_core::app::audit::list_audit_events(
        delivery.owner.stored(),
        None,
        Some(RECONCILE.into()),
        None,
        None,
        100,
    )
    .unwrap();
    assert!(
        audit_events
            .iter()
            .any(|event| event.command == "artifact_redaction"),
        "the redacted reconciliation response should emit its audit record"
    );
    for event in &audit_events {
        let audit_text = [
            event.arguments_json.as_deref(),
            event.error_message.as_deref(),
            event.stdout_truncated.as_deref(),
            event.stderr_truncated.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
        assert!(
            !audit_text.contains(home().to_string_lossy().as_ref()),
            "reconciliation audit content echoed the private HOME path: {event:#?}"
        );
        assert!(
            !audit_text.contains("ghp_"),
            "reconciliation audit content echoed credential-like text: {event:#?}"
        );
    }

    // The ordinary desktop write completes on the disposition, and a lost
    // response replays rather than completing twice.
    complete_on_reconciliation(&delivery, "complete-disposed", "baseline");

    // The original run's identity is unchanged, and the failure stays a
    // failure: the disposition is recorded beside it, never instead of it.
    let completed = delivery.pair.owner_task(&delivery.task);
    assert_eq!(completed["job_run_id"], delivery.leaf.as_str(), "baseline");
    assert_eq!(completed["job_run_machine"]["machine_id"], FOLLOWER);
    assert_single_desktop_mutation(&completed, "baseline");
    let retained = delivery.status(&reconciliation);
    assert_eq!(retained["outcome"], "accepted_with_disposition", "baseline");
    let validation = &retained["record"]["validation"];
    assert_eq!(validation["complete"], false, "baseline: {retained:#}");
    assert_eq!(validation["commands"][0]["head"]["passed"], false);
    assert_eq!(validation["commands"][0]["baseline"]["passed"], false);
    assert_eq!(
        retained["record"]["dispositions"][0]["failure_log_sha256"],
        validation["commands"][0]["head"]["log"]["sha256"],
        "baseline"
    );

    // No ordinary review certificate was invented for the merged head.
    let merged = &retained["record"]["binding"]["pull_request"];
    let store = delivery.owner.sqlite_store().unwrap();
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.review().certificates_for_tree(
                merged["repository"].as_str().unwrap(),
                merged["merged_head"]["tree"].as_str().unwrap(),
                10,
            ))
            .unwrap()
            .is_empty(),
        "a disposition must not mint a passed review certificate"
    );
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot
                .review()
                .certificate(&delivery.owner.workspace_id().unwrap(), &reconciliation))
            .unwrap()
            .is_none(),
        "baseline"
    );
}

/// A baseline remediation must contain the delivery that landed. A fix that
/// landed on the landing branch before the pull request merged passes the
/// same required command on its own, while the merged code still fails it
/// for a reason the delivery introduced; the disposition refuses it before
/// running anything, and accepts a remediation landed on top of the merge.
fn a_baseline_remediation_must_contain_the_landed_delivery() {
    // Test A: the landing branch lacks NOTICE. Test B: the delivery's hand
    // fix is a regression. One required command runs both.
    let command = bin_script(
        "suite.sh",
        "#!/bin/sh\ntest -f NOTICE || exit 1\n! grep -q fixed_by_hand src/f0.rs\n",
    );
    let command_path = home().join("bin/suite.sh");
    let delivery = Delivery::landed(&[&command], Landing::Merge, Some(("NOTICE", "notice\n")));
    delivery.recover();
    delivery.merged();
    delivery.reviewer_reports("accept", json!([]));
    let (submitted, settled) =
        submit_and_settle(&delivery, "masked", "awaiting_disposition", "remediation");
    let reconciliation = submitted["reconciliation_id"].as_str().unwrap().to_string();
    let record = &settled["record"];
    assert_eq!(record["schema_version"], 4, "remediation");
    assert_eq!(
        record["binding"]["pull_request"]["landed"]["commit"],
        delivery.merge.as_str(),
        "the provider's merge commit is bound into the reconciliation"
    );
    let original = record["validation"].clone();
    let original_stored = delivery.stored(&reconciliation).validation;
    assert_eq!(original["complete"], false, "remediation");
    assert_eq!(original["commands"][0]["head"]["passed"], false);
    assert_eq!(original["commands"][0]["baseline"]["passed"], false);

    // The landing-branch fix landed before the merge: it is on the landing
    // branch, not in the head, and the required command passes there alone.
    let pre_merge = rev(&delivery.repo, &format!("{}^1", delivery.merge));
    let alone = delivery.pair._root.path().join("pre-merge");
    git(
        &delivery.repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            alone.to_str().unwrap(),
            &pre_merge,
        ],
    );
    let passes_alone = std::process::Command::new(&command_path)
        .current_dir(&alone)
        .status()
        .unwrap();
    git(
        &delivery.repo,
        &["worktree", "remove", "--force", alone.to_str().unwrap()],
    );
    assert!(
        passes_alone.success(),
        "the pre-merge fix passes on its own"
    );

    let refused = delivery
        .dispose(&reconciliation, &command, &pre_merge)
        .expect_err("a remediation without the landed delivery cannot dispose");
    assert!(
        matches!(refused, OrbitError::InvalidInput(_)),
        "{refused:?}"
    );
    let refused = refused.to_string();
    assert_contains(
        &refused,
        &format!("does not contain commit {}", delivery.merge),
        "remediation",
    );
    assert_contains(&refused, "land the fix on", "remediation");
    let untouched = delivery.stored(&reconciliation);
    assert!(
        untouched.remediation_checks.is_empty(),
        "the command never ran at the pre-merge fix"
    );
    assert!(untouched.dispositions.is_empty(), "remediation");
    assert_eq!(untouched.validation, original_stored, "remediation");
    assert!(!delivery.completes(), "remediation");

    // A remediation landed on top of the merge fixes test B as well.
    let remediation = delivery.land(
        "src/f0.rs",
        "fn work() { repaired() }\n",
        "Repair the hand fix",
    );

    // An infrastructure failure while preparing the remediation run keeps its
    // error class, and its message carries neither the private HOME nor a
    // credential.
    let hooks = home().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let token = format!("ghp_{}", "C".repeat(36));
    std::fs::write(
        hooks.join("post-checkout"),
        format!(
            "#!/bin/sh\necho \"cannot populate {}/cache with token {token}\" >&2\nexit 7\n",
            home().display()
        ),
    )
    .unwrap();
    executable(&hooks.join("post-checkout"));
    git(
        &delivery.repo,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    let failed = delivery
        .dispose(&reconciliation, &command, &remediation)
        .expect_err("the remediation checkout cannot be prepared");
    git(&delivery.repo, &["config", "--unset", "core.hooksPath"]);
    assert!(
        matches!(failed, OrbitError::Execution(_)),
        "an infrastructure failure is not an input refusal: {failed:?}"
    );
    let failed = failed.to_string();
    assert_contains(&failed, "cannot populate ~/cache", "remediation");
    assert!(
        !failed.contains(home().to_string_lossy().as_ref()),
        "remediation: {failed}"
    );
    assert!(!failed.contains(&token), "remediation: {failed}");
    let still_waiting = delivery.stored(&reconciliation);
    assert!(still_waiting.dispositions.is_empty(), "remediation");
    assert!(still_waiting.remediation_checks.is_empty(), "remediation");

    let disposed = delivery
        .dispose(&reconciliation, &command, &remediation)
        .expect("a remediation containing the landed delivery disposes");
    assert_eq!(
        disposed["outcome"], "accepted_with_disposition",
        "remediation: {disposed:#}"
    );
    let record = &disposed["record"];
    assert_eq!(record["validation"], original, "original failures stay");
    let disposition = &record["dispositions"][0];
    assert_eq!(disposition["remediation_commit"], remediation.as_str());
    assert_eq!(disposition["landed_commit"], delivery.merge.as_str());
    assert_eq!(
        disposition["failure_log_sha256"], original["commands"][0]["head"]["log"]["sha256"],
        "remediation"
    );
    assert_eq!(
        record["remediation_checks"][0]["landed_commit"],
        delivery.merge.as_str(),
        "remediation"
    );
    assert!(delivery.completes(), "remediation");
    let again = delivery
        .dispose(&reconciliation, &command, &remediation)
        .expect("an identical disposition replays");
    assert_eq!(again["replayed"], true, "remediation");
    assert_eq!(again["record"]["dispositions"].as_array().unwrap().len(), 1);

    // A record persisted before the landed commit was bound keeps its
    // evidence, never grants completion and is never disposed again; a new
    // request key reconciles the same head with the landed commit bound.
    let legacy = delivery.retain_as_legacy(&reconciliation);
    assert_eq!(legacy.dispositions.len(), 1, "remediation");
    assert_contains(
        &delivery.completion_refusal(),
        &reconciliation,
        "remediation",
    );
    assert_contains(
        &delivery.completion_refusal(),
        "submit a new request key",
        "remediation",
    );
    let legacy_refusal = delivery
        .dispose(&reconciliation, &command, &remediation)
        .expect_err("a legacy record cannot be disposed");
    assert!(
        matches!(legacy_refusal, OrbitError::InvalidInput(_)),
        "{legacy_refusal:?}"
    );
    assert_contains(
        &legacy_refusal.to_string(),
        "predates binding the pull request's landed commit",
        "remediation",
    );
    assert_eq!(delivery.stored(&reconciliation), legacy, "remediation");

    let fresh = delivery.submit("masked-landed");
    let fresh_id = fresh["reconciliation_id"].as_str().unwrap().to_string();
    assert_ne!(fresh_id, reconciliation, "remediation");
    let fresh_settled = delivery.run(&fresh);
    assert_eq!(
        fresh_settled["outcome"], "awaiting_disposition",
        "remediation: {fresh_settled:#}"
    );
    let fresh_disposed = delivery
        .dispose(&fresh_id, &command, &remediation)
        .expect("the fresh reconciliation disposes");
    assert_eq!(fresh_disposed["outcome"], "accepted_with_disposition");
    assert_eq!(fresh_disposed["record"]["validation"]["complete"], false);
    assert!(delivery.completes(), "remediation");
    assert_eq!(delivery.stored(&reconciliation), legacy, "remediation");
    let execution = &fresh_disposed["record"]["binding"]["execution"];
    assert_eq!(execution["run_id"], delivery.leaf.as_str(), "remediation");
    assert_eq!(execution["machine_id"], FOLLOWER, "remediation");
    assert_eq!(execution["claim_id"], delivery.claim_id.as_str());
    assert_eq!(execution["handoff_id"], delivery.handoff_id.as_str());
}

/// A squash landing keeps none of the head's history: the remediation must
/// contain the squash commit the provider reports, never the head. Provider
/// facts that change before or while the remediation runs refuse the
/// disposition, and completion binds the same landed commit.
fn a_squash_landing_disposes_on_a_remediation_containing_the_squash_commit() {
    // The command can swap the provider's answer while it runs.
    let swap = home().join("swap-provider");
    let swapped = home().join("pr.swapped.json");
    let command = bin_script(
        "notice.sh",
        &format!(
            "#!/bin/sh\nif [ -f '{swap}' ]; then cp '{swapped}' '{answer}'; fi\ntest -f NOTICE\n",
            swap = swap.display(),
            swapped = swapped.display(),
            answer = home().join("pr.json").display(),
        ),
    );
    let delivery = Delivery::landed(&[&command], Landing::Squash, None);
    let squash = delivery.merge.clone();
    assert_eq!(
        git(
            &delivery.repo,
            &["rev-list", "--parents", "-n", "1", &squash]
        )
        .split_whitespace()
        .count(),
        2,
        "a squash commit has one parent"
    );
    delivery.recover();
    delivery.merged();
    delivery.reviewer_reports("accept", json!([]));
    let (submitted, settled) =
        submit_and_settle(&delivery, "squash", "awaiting_disposition", "squash");
    let reconciliation = submitted["reconciliation_id"].as_str().unwrap().to_string();
    assert_eq!(
        settled["record"]["binding"]["pull_request"]["landed"]["commit"],
        squash.as_str(),
        "squash"
    );
    let original = settled["record"]["validation"].clone();

    let remediation = delivery.land("NOTICE", "notice\n", "Add NOTICE");
    let head_in_remediation = crate::git_test_support::command()
        .arg("-C")
        .arg(&delivery.repo)
        .args(["merge-base", "--is-ancestor", &delivery.head, &remediation])
        .status()
        .unwrap();
    assert!(
        !head_in_remediation.success(),
        "the squash remediation does not contain the pull request's head"
    );

    // The provider reports another landed commit before the run: refused
    // before the command runs.
    pull_request_is(
        "MERGED",
        &delivery.head,
        &delivery.landing,
        Some(&remediation),
    );
    let moved = delivery
        .dispose(&reconciliation, &command, &remediation)
        .expect_err("a changed landed commit refuses before running");
    assert_contains(&moved.to_string(), "delivery changed", "squash");
    assert!(
        delivery
            .stored(&reconciliation)
            .remediation_checks
            .is_empty(),
        "squash"
    );
    assert!(!delivery.completes(), "squash");

    // The provider's answer changes while the command runs: the check is kept
    // as evidence, but no disposition is recorded.
    std::fs::rename(home().join("pr.json"), &swapped).unwrap();
    delivery.merged();
    std::fs::write(&swap, "").unwrap();
    let during = delivery
        .dispose(&reconciliation, &command, &remediation)
        .expect_err("a landed commit that changed during the run refuses");
    assert_contains(&during.to_string(), "delivery changed", "squash");
    std::fs::remove_file(&swap).unwrap();
    let checked = delivery.stored(&reconciliation);
    assert_eq!(checked.remediation_checks.len(), 1, "squash");
    assert!(checked.remediation_checks[0].run.passed, "squash");
    assert_eq!(
        checked.remediation_checks[0].landed_commit.as_deref(),
        Some(squash.as_str()),
        "squash"
    );
    assert!(checked.dispositions.is_empty(), "squash");

    // With the provider's answer restored, the passing check is reused.
    delivery.merged();
    let disposed = delivery
        .dispose(&reconciliation, &command, &remediation)
        .expect("a remediation containing the squash commit disposes");
    assert_eq!(
        disposed["outcome"], "accepted_with_disposition",
        "squash: {disposed:#}"
    );
    let record = &disposed["record"];
    assert_eq!(record["validation"], original, "squash");
    assert_eq!(record["validation"]["complete"], false, "squash");
    assert_eq!(record["remediation_checks"].as_array().unwrap().len(), 1);
    assert_eq!(record["dispositions"][0]["landed_commit"], squash.as_str());
    assert!(delivery.completes(), "squash");

    // Completion binds the landed commit as the provider reports it now.
    pull_request_is(
        "MERGED",
        &delivery.head,
        &delivery.landing,
        Some(&remediation),
    );
    assert!(!delivery.completes(), "squash");
    delivery.merged();
    assert!(delivery.completes(), "squash");
}

/// A command that fails as code at the merged head but cannot be judged at
/// the base is not an attributable head-only regression or a baseline
/// disposition candidate.
fn a_baseline_environment_failure_is_not_misreported_as_head_only() {
    let command =
        "grep -q fixed_by_hand src/f0.rs && exit 1 || orbit-baseline-environment-probe-14175";
    let delivery = recovered_delivery(&[command], "accept", json!([]));
    let (_submitted, settled) = submit_and_settle(&delivery, "base-env", "refused", "base-env");

    assert_contains(
        settled["next_step"].as_str().unwrap_or_default(),
        "make the required check runnable at both revisions",
        "base-env",
    );
    let command_result = &settled["record"]["validation"]["commands"][0];
    assert_eq!(command_result["head"]["passed"], false, "base-env");
    assert_eq!(command_result["head"]["failure_kind"], "candidate");
    assert_eq!(command_result["baseline"]["passed"], false, "base-env");
    assert_eq!(command_result["baseline"]["failure_kind"], "environment");
    assert_eq!(settled["record"]["follow_up_task_id"], Value::Null);
    assert!(settled["record"]["dispositions"].is_null(), "base-env");
    assert_cannot_complete(&delivery, "base-env");
}

/// A canonical review pool refusal can be repaired through the operator tool.
fn a_canonical_review_pool_refusal_can_be_repaired_and_retried() {
    let required = "test -f src/f0.rs";
    let delivery = recovered_delivery(&[required], "accept", json!([]));

    let unavailable = delivery.reconfigured(&owner_config_with_review_pool(
        &[required],
        &["gone"],
        &["sol", "gone"],
        Some("gone"),
    ));
    let refused = delivery
        .reconcile_on(&unavailable, json!({"action": "inspect"}))
        .expect("operator can inspect an unavailable review crew");
    assert_eq!(refused["eligible"], false, "{refused:#}");
    assert!(
        refused["refusal"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "the unresolved configured crew must produce an observable refusal: {refused:#}"
    );

    let repaired = delivery.reconfigured(&owner_config_with_review_pool(
        &[required],
        &["sol"],
        &["sol"],
        None,
    ));
    let retry = delivery
        .reconcile_on(
            &repaired,
            json!({"action": "submit", "request_key": "canonical-review-retry"}),
        )
        .expect("operator can retry after repairing the canonical review pool");
    assert_eq!(
        retry["record"]["contract"]["review_crew"], "sol",
        "pool: {retry:#}"
    );
    let reconciliation = retry["reconciliation_id"].as_str().unwrap();
    delivery.execute_on(&repaired, retry["run_id"].as_str().unwrap());
    let settled = delivery
        .reconcile_on(
            &repaired,
            json!({"action": "status", "reconciliation_id": reconciliation}),
        )
        .unwrap()["reconciliations"][0]
        .clone();
    assert_eq!(settled["outcome"], "accepted", "pool: {settled:#}");
}

/// The validation commands and review crew are frozen when the operator
/// submits. A configuration edited before the run starts, or before a
/// resubmission, neither drops a requirement nor changes the reviewer; a
/// frozen crew that no longer resolves refuses with the new-request path.
fn a_reconciliation_runs_under_the_contract_frozen_at_submission() {
    let required = "test -f src/f0.rs";
    let delivery = recovered_delivery(&[required], "accept", json!([]));
    let submitted = delivery.submit("frozen");
    let contract = &submitted["record"]["contract"];
    assert_eq!(
        contract["required_commands"],
        json!([required]),
        "frozen: {contract:#}"
    );
    assert_eq!(contract["accepted_commands"], json!([required]), "frozen");
    assert_eq!(contract["commands_source"], "accepted_handoff", "frozen");
    assert_eq!(contract["review_crew"], "sol", "frozen");

    // After submission the owner requires a command this head fails and
    // reviews on another crew. The admitted run still validates and reviews
    // under the frozen contract.
    let edited = delivery.reconfigured(&owner_config(&["false"], "luna", &["sol", "luna"]));
    let replay = delivery
        .reconcile_on(
            &edited,
            json!({"action": "submit", "request_key": "frozen"}),
        )
        .expect("replay under an edited configuration");
    assert_eq!(replay["replayed"], true, "frozen: {replay:#}");
    assert_eq!(replay["record"]["contract"], *contract, "frozen");
    delivery.execute_on(&edited, submitted["run_id"].as_str().unwrap());
    let settled = delivery
        .reconcile_on(
            &edited,
            json!({"action": "status", "reconciliation_id": submitted["reconciliation_id"]}),
        )
        .unwrap()["reconciliations"][0]
        .clone();
    assert_eq!(settled["outcome"], "accepted", "frozen: {settled:#}");
    let record = &settled["record"];
    let commands: Vec<&str> = record["validation"]["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command["command"].as_str().unwrap())
        .collect();
    assert_eq!(commands, [required], "frozen: {record:#}");
    assert_eq!(record["review"]["crew"], "sol", "frozen: {record:#}");
    assert_eq!(record["contract"], *contract, "frozen");

    // Only a new request key adopts the edited review crew; the delivery's
    // own captured obligations stay whatever the configuration now says.
    let inspected = delivery
        .reconcile_on(&edited, json!({"action": "inspect"}))
        .unwrap();
    assert_eq!(
        inspected["contract"]["required_commands"],
        json!([required]),
        "frozen"
    );
    assert_eq!(inspected["contract"]["commands_source"], "accepted_handoff");
    assert_eq!(inspected["contract"]["review_crew"], "luna", "frozen");

    // A frozen crew the owner no longer defines fails the attempt instead of
    // substituting the current crew. Resubmitting the key says how to go on,
    // and once the crew is restored a new attempt runs under the same
    // contract.
    let crew_gone = delivery.submit("crew-gone");
    assert_eq!(crew_gone["record"]["contract"]["review_crew"], "sol");
    let without_sol = delivery.reconfigured(&owner_config(&[required], "luna", &["luna"]));
    delivery.execute_on(&without_sol, crew_gone["run_id"].as_str().unwrap());
    let reconciliation = crew_gone["reconciliation_id"].as_str().unwrap();
    let failed = delivery.status(reconciliation);
    assert!(failed["outcome"].is_null(), "frozen: {failed:#}");
    assert_eq!(failed["run_state"], "failed", "frozen: {failed:#}");
    assert!(failed["record"]["review"].is_null(), "frozen: {failed:#}");
    let blocked = delivery
        .reconcile_on(
            &without_sol,
            json!({"action": "submit", "request_key": "crew-gone"}),
        )
        .expect_err("the frozen crew is unavailable");
    assert_contains(
        &blocked.to_string(),
        "frozen when it was submitted",
        "frozen",
    );
    assert_contains(&blocked.to_string(), "new request key", "frozen");
    let restored = delivery.reconfigured(&owner_config(&["false"], "luna", &["sol", "luna"]));
    let retried = delivery
        .reconcile_on(
            &restored,
            json!({"action": "submit", "request_key": "crew-gone"}),
        )
        .expect("a new attempt once the crew is back");
    assert_eq!(retried["record"]["attempts"].as_array().unwrap().len(), 2);
    delivery.execute_on(&restored, retried["run_id"].as_str().unwrap());
    let settled = delivery
        .reconcile_on(
            &restored,
            json!({"action": "status", "reconciliation_id": reconciliation}),
        )
        .unwrap()["reconciliations"][0]
        .clone();
    assert_eq!(settled["outcome"], "accepted", "frozen: {settled:#}");
    assert_eq!(settled["record"]["review"]["crew"], "sol", "frozen");
    assert_eq!(
        settled["record"]["validation"]["commands"][0]["command"], required,
        "frozen"
    );
}

/// An accepted handoff always carries the owner's captured command list. An
/// explicitly empty one is a no-check acceptance, not a missing snapshot: the
/// reconciliation adopts the owner's configuration at submission as its own
/// contract, labelled so, and refuses when there is none to adopt.
fn an_explicit_no_check_acceptance_adopts_a_labelled_owner_contract() {
    let delivery = Delivery::handed_off(&[]);
    delivery.recover();
    delivery.merged();
    let unvalidatable = delivery.reconcile(json!({"action": "inspect"})).unwrap();
    assert_eq!(unvalidatable["eligible"], false, "{unvalidatable:#}");
    assert_contains(
        unvalidatable["refusal"].as_str().unwrap_or_default(),
        "required no validation command",
        "no-check",
    );
    let refused = delivery
        .reconcile(json!({"action": "submit", "request_key": "nothing"}))
        .expect_err("nothing to validate with");
    assert_contains(
        &refused.to_string(),
        "required_validation_commands",
        "no-check",
    );

    let required = "test -f src/f0.rs";
    let configured = delivery.reconfigured(&owner_config(&[required], "sol", &["sol"]));
    delivery.reviewer_reports("accept", json!([]));
    let submitted = delivery
        .reconcile_on(
            &configured,
            json!({"action": "submit", "request_key": "adopted"}),
        )
        .expect("operator submission");
    let contract = &submitted["record"]["contract"];
    assert_eq!(contract["accepted_commands"], json!([]), "{contract:#}");
    assert_eq!(contract["required_commands"], json!([required]), "no-check");
    assert_eq!(
        contract["commands_source"], "owner_configuration_at_submission",
        "no-check"
    );
    delivery.execute_on(&configured, submitted["run_id"].as_str().unwrap());
    let settled = delivery
        .reconcile_on(
            &configured,
            json!({"action": "status", "reconciliation_id": submitted["reconciliation_id"]}),
        )
        .unwrap()["reconciliations"][0]
        .clone();
    assert_eq!(settled["outcome"], "accepted", "no-check: {settled:#}");
    assert_eq!(settled["record"]["validation"]["complete"], true);
}

/// Evidence binds one observation: a head that changes after submission
/// refuses the run, and no run outside the governed submission can produce
/// a record.
fn a_reconciliation_refuses_a_changed_head_and_forged_runs() {
    let delivery = recovered_delivery(&["test -f src/f0.rs"], "accept", json!([]));
    let owner = &delivery.owner;

    // Ordinary submission cannot carry the reserved admission.
    let forged = orbit_core::app::run::submit_pipeline_run(
        owner,
        REVIEW_RECONCILIATION_JOB,
        json!({
            "task_id": delivery.task,
            "reconciliation_id": "rrc-forged",
            "review_reconciliation_admission": {
                "reconciliation_id": "rrc-forged",
                "attempt": 1,
                "authorized_by": "operator",
                "authorizer_provenance": "interactive",
                "authorized_at": "2026-10-05T06:50:00Z",
            },
        }),
        None,
        Some("operator"),
    )
    .expect_err("the admission key is reserved");
    assert_contains(
        &forged.to_string(),
        "review_reconciliation_admission",
        "moved-head",
    );

    let submitted = delivery.submit("moving-head");
    let reconciliation = submitted["reconciliation_id"].as_str().unwrap().to_string();

    // The pull request's head moves before the admitted run starts.
    git(
        &delivery.repo,
        &["checkout", "-q", &format!("orbit/{}", delivery.task)],
    );
    std::fs::write(delivery.repo.join("src/f0.rs"), "fn work() { again() }\n").unwrap();
    git(&delivery.repo, &["commit", "-q", "-am", "Another fix"]);
    let moved = rev(&delivery.repo, "HEAD");
    git(&delivery.repo, &["checkout", "-q", &delivery.landing]);
    pull_request_is("MERGED", &moved, &delivery.landing, Some(&delivery.merge));
    let settled = delivery.run(&submitted);
    assert_eq!(settled["outcome"], "refused", "moved-head: {settled:#}");
    assert!(settled["record"]["validation"].is_null(), "{settled:#}");

    // A run submitted without the admission cannot act on the record.
    let unadmitted = orbit_core::app::run::submit_pipeline_run(
        owner,
        REVIEW_RECONCILIATION_JOB,
        json!({"task_id": delivery.task, "reconciliation_id": reconciliation}),
        None,
        Some("operator"),
    )
    .expect("an ordinary run is submitted");
    delivery.execute(&unadmitted.run_id);
    let untouched = delivery.status(&reconciliation);
    assert_eq!(untouched["record"], settled["record"], "{untouched:#}");
    assert_contains(
        &delivery.completion_refusal(),
        "orbit task reconcile-review submit",
        "moved-head",
    );
}

/// A claim recovered while its leaf was still running proves nothing about
/// that run, and a run the owner happens to hold under the same id is a
/// different run: completion refuses instead of substituting it.
fn a_same_named_owner_run_never_stands_in_for_a_follower_run() {
    let pair = Pair::new(1);
    let owner = &pair.wire.owner;
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let operator = session(McpCapability::Operator);

    // A live claim fences the task, and its reason says how to recover it.
    let live = task::desktop_task_snapshot(owner, &task, &operator).unwrap();
    assert_completion_refusal(&live, "recover the claim", "same-run");

    let claim =
        orbit_core::app::review::distributed_claim_console(owner).unwrap()["claims"][0].clone();
    orbit_core::app::review::recover_claim_as_operator(
        owner,
        claim["claim_id"].as_str().unwrap(),
        "running",
        TaskStatus::Blocked,
        "operator",
        "the follower went away",
        ("operator-recover", "recover"),
    )
    .expect("recover");

    // The owner's own job store gains a successful run with the leaf's id.
    let jobs = orbit_core::runtime::JobRuns::shared(
        owner.sqlite_store().unwrap(),
        owner.workspace_id().unwrap(),
    );
    let local = jobs
        .insert_job_run(LEAF_JOB, 1, Utc::now(), None, None)
        .unwrap()
        .run_id;
    let store = owner.sqlite_store().unwrap();
    let workspace_id = owner.workspace_id().unwrap();
    store
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE job_runs SET run_id = ?1 WHERE workspace_id = ?2 AND run_id = ?3",
                    [leaf.as_str(), workspace_id.as_str(), local.as_str()],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    jobs.mark_job_run_running(&leaf, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
        .unwrap();
    assert_eq!(
        jobs.get_job_run(&leaf).unwrap().unwrap().state,
        JobRunState::Success
    );

    back_to_review(owner, &task, Some("Recovered."));
    let snapshot = task::desktop_task_snapshot(owner, &task, &operator).unwrap();
    assert_completion_refusal(&snapshot, "recovered before the run handed off", "same-run");
    let shown = pair.owner_task(&task);
    let mut no_pr = verdict(&shown, "", &leaf);
    no_pr.expected_head = None;
    no_pr.evidence = vec!["execution_summary".into()];
    for criterion in &mut no_pr.criteria {
        criterion.evidence = vec!["execution_summary".into()];
    }
    let refused = task::desktop_task_write(
        owner,
        review(&task, &snapshot.revision, no_pr, "substitute"),
        None,
        None,
        &operator,
    )
    .expect_err("the owner's same-named run is not the follower's");
    assert_contains(
        &refused.to_string(),
        "recovered before the run handed off",
        "same-run",
    );
    assert_eq!(pair.owner_status(&task), "review", "same-run");
}

/// A held leaf gives its claim back through the authenticated follower route.
/// Unlike operator recovery, that exact-bound terminal settlement proves the
/// execution stopped, without inventing a handoff or substituting a local run.
fn a_settled_follower_release_completes_on_current_review_evidence() {
    let pair = Pair::new(1);
    let owner = &pair.wire.owner;
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let operator = session(McpCapability::Operator);
    let admission = pair.admission(&leaf);
    let claim_id = admission.receipt.unwrap().claim.unwrap().claim_id;
    let hold = BaselineRedHold {
        base_ref: "main".into(),
        base_sha: "b".repeat(40),
        command: "make ci-lint".into(),
        run_id: leaf.clone(),
        selection: None,
        failures: Default::default(),
    };
    pair.advance(
        &leaf,
        LocalPullMutation::Settle(Box::new(ClaimMutation::Release(ClaimEvidence {
            summary: Some("The base failed its required check.".into()),
            baseline_red: Some(hold),
            ..Default::default()
        }))),
    );
    pair.follower_jobs
        .finalize_job_run(&leaf, JobRunState::Held, Utc::now(), None)
        .unwrap();
    let pass = pair.pass_over(&drain, json!({"window_expired": true}));
    assert!(pass["error"].is_null(), "release: {pass:#}");
    let claim = pair.owner_claim(&claim_id);
    assert_eq!(claim["claim"]["phase"], "revoked", "release: {claim:#}");
    assert_eq!(claim["bound_run"]["machine_id"], FOLLOWER, "release");
    assert_eq!(claim["bound_run"]["run_id"], leaf, "release");
    let settlements =
        orbit_core::unit::distributed::leaf_settlements(owner.stored(), None, false).unwrap();
    let settlement = &settlements[0];
    assert_eq!(settlement.kind, Some(ClaimSettlementKind::Release));
    assert_eq!(settlement.evidence, "baseline_red", "release");
    assert_eq!(settlement.last_event, "baseline_red_hold", "release");
    assert_eq!(settlement.leaf_run_id.as_deref(), Some(leaf.as_str()));
    assert_eq!(settlement.machine_id, FOLLOWER, "release");
    assert_eq!(pair.run_state(&leaf), JobRunState::Held, "release");
    let owner_jobs = orbit_core::runtime::JobRuns::shared(
        owner.sqlite_store().unwrap(),
        owner.workspace_id().unwrap(),
    );
    assert!(owner_jobs.get_job_run(&leaf).unwrap().is_none(), "release");

    back_to_review(
        owner,
        &task,
        Some("Independent review accepted the native repair."),
    );
    // A settlement on one host/run cannot substitute for another binding.
    // Build these hostile documents through the public store fixture surface;
    // production callers cannot rewrite the trusted execution location.
    use orbit_store::contract::TaskDocumentUpdateParams;
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    let documents = orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        TaskRegistryStore::open(&task_registry_path(&owner.global_root())).unwrap(),
        owner.workspace_id().unwrap(),
        owner.sqlite_store().unwrap(),
    )
    .unwrap()
    .task
    .document;
    let original = task::get_task(owner.stored(), &task).unwrap();
    let bind = |run, location| {
        // A location is immutable while its run remains linked. Each hostile
        // fixture binding is established anew, rather than rewriting one.
        documents
            .update_task_document(
                &task,
                TaskDocumentUpdateParams {
                    actor: "fixture".into(),
                    job_run_id: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
        documents
            .update_task_document(
                &task,
                TaskDocumentUpdateParams {
                    actor: "fixture".into(),
                    job_run_id: Some(run),
                    job_run_machine: Some(location),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    let mut wrong_host = original.job_run_machine.clone().unwrap();
    wrong_host.machine_id = "hm_other_follower".into();
    for (run, location, reason) in [
        (
            Some(leaf.clone()),
            Some(wrong_host),
            "holds no claim bound to that run",
        ),
        (
            Some("unbound-run".into()),
            original.job_run_machine.clone(),
            "holds no claim bound to that run",
        ),
        (Some(leaf.clone()), None, "linked review run is unavailable"),
    ] {
        bind(run, location);
        let refused = task::desktop_task_snapshot(owner, &task, &operator).unwrap();
        assert_completion_refusal(&refused, reason, "release");
    }
    bind(original.job_run_id, original.job_run_machine);
    let shown = pair.owner_task(&task);
    let snapshot = task::desktop_task_snapshot(owner, &task, &operator).unwrap();
    assert!(
        snapshot.actions.complete.enabled,
        "release: {:?}",
        snapshot.actions.complete
    );
    // Release evidence proves only stopped execution. It does not make a PR
    // reconciliation eligible without an accepted PR handoff.
    let reconciliation = orbit_core::test_support::EngineHost::new(owner)
        .run_tool_with_context(
            RECONCILE,
            json!({"id": task, "action": "inspect"}),
            ToolContext {
                session_context: operator.clone(),
                ..ToolContext::default()
            },
        )
        .unwrap();
    assert_eq!(reconciliation["eligible"], false, "{reconciliation:#}");

    let mut current = verdict(&shown, "", &leaf);
    current.expected_head = None;
    current.evidence = vec!["execution_summary".into()];
    for criterion in &mut current.criteria {
        criterion.evidence = vec!["execution_summary".into()];
    }
    for (request, changed, reason) in [
        (
            "stale-run",
            {
                let mut v = current.clone();
                v.expected_run_id = Some("other-run".into());
                v
            },
            "reviewed run binding changed",
        ),
        (
            "stale-head",
            {
                let mut v = current.clone();
                v.expected_head = Some("a".repeat(40));
                v
            },
            "linked PR head changed",
        ),
        (
            "missing-evidence",
            {
                let mut v = current.clone();
                v.evidence = vec!["missing-artifact".into()];
                v
            },
            "review evidence must reference current",
        ),
    ] {
        let refused = task::desktop_task_write(
            owner,
            review(&task, &snapshot.revision, changed, request),
            None,
            None,
            &operator,
        )
        .unwrap_err();
        assert_contains(&refused.to_string(), reason, "release");
        assert_eq!(pair.owner_status(&task), "review", "release");
    }
    assert!(
        task::desktop_task_write(
            owner,
            review(&task, &snapshot.revision, current.clone(), "agent-release"),
            None,
            None,
            &session(McpCapability::Agent)
        )
        .is_err(),
        "release: an agent session cannot complete"
    );
    let done = task::desktop_task_write(
        owner,
        review(&task, &snapshot.revision, current, "complete-release"),
        None,
        None,
        &operator,
    )
    .expect("the exact terminal release permits evidence-bound completion");
    assert_eq!(done.snapshot.task.status, TaskStatus::Done, "release");
    let completed = pair.owner_task(&task);
    assert_eq!(completed["job_run_id"], leaf, "release");
    assert_eq!(completed["job_run_machine"]["machine_id"], FOLLOWER);
    assert!(owner_jobs.get_job_run(&leaf).unwrap().is_none(), "release");
    assert_eq!(
        orbit_core::unit::distributed::leaf_settlements(owner.stored(), None, false).unwrap()[0]
            .kind,
        Some(ClaimSettlementKind::Release),
        "release"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_recovered_follower_delivery_completes_through_a_reconciled_merged_head_scenarios,
    a_recovered_follower_delivery_completes_through_a_reconciled_merged_head,
    a_rejected_merged_head_files_a_follow_up_and_cannot_complete,
    a_baseline_failure_completes_only_on_an_operator_disposition
);

crate::scenario_table!(
    a_baseline_remediation_must_contain_the_landed_delivery_scenarios,
    a_baseline_remediation_must_contain_the_landed_delivery,
    a_squash_landing_disposes_on_a_remediation_containing_the_squash_commit,
    a_baseline_environment_failure_is_not_misreported_as_head_only
);

crate::scenario_table!(
    a_reconciliation_runs_under_the_contract_frozen_at_submission_scenarios,
    a_canonical_review_pool_refusal_can_be_repaired_and_retried,
    a_reconciliation_runs_under_the_contract_frozen_at_submission,
    an_explicit_no_check_acceptance_adopts_a_labelled_owner_contract,
    a_reconciliation_refuses_a_changed_head_and_forged_runs,
    a_same_named_owner_run_never_stands_in_for_a_follower_run,
    a_settled_follower_release_completes_on_current_review_evidence
);
