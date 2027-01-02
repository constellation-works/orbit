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

use orbit_common::test_env::{SupervisorSeam, with_supervision_clock, with_supervisor_seam};
use orbit_core::adapter::tool_execution;
use orbit_core::app::review::ExpectedCandidate;
use orbit_core::app::{audit, review, run, task};
use orbit_core::bootstrap::init::{InitOptions, init_workspace_at_root};
use orbit_core::composition::from_roots;
use orbit_core::runtime::{JobRuns, with_automation_machine_identity};
use orbit_core::test_support::{EngineHost, review_ledger};
use orbit_core::unit::distributed;
use orbit_engine::{HostEnvironment, RunLifecycle, TaskAutomationUpdate};
use orbit_store::CoordinatedWorkspaceBackends;
use orbit_store::contract::{
    ClaimSettlementKind, DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA, TaskDocumentUpdateParams,
};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::desktop::{
    DesktopCriterionOutcome, DesktopReviewDecision, DesktopReviewVerdict, DesktopTaskOperation,
    DesktopTaskRequest, DesktopTaskSnapshot, DesktopTaskWriteResult,
};
use orbit_types::task::{ExternalRef, TaskEnvelopeV2, TaskStatus};
use orbit_types::workflow::{
    BaselineRedHold, ExecutorSandboxKind, REVIEW_RECONCILIATION_JOB, ReviewReconciliation,
};
use rusqlite::{Connection, params};
use std::cell::Cell;
use std::io::Write;
use std::rc::Rc;
use std::time::Instant;

use super::*;

const PR_URL: &str = "https://github.com/owner/repository/pull/42";

const RECONCILE: &str = "orbit.task.reconcile_review";

/// How pull request #42 lands on the landing branch.
#[derive(Clone, Copy)]
enum Landing {
    /// A merge commit whose second parent is the head.
    Merge,
    /// One squash commit that keeps none of the head's history.
    Squash,
}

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
    owner: Run,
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
        let cfg = owner_config(commands, "sol", &["sol"]);
        let (pair, leaf, task) = handed_off_pair_with(Some(&cfg), |_, _| {});
        assert_eq!(pair.owner_status(&task), "review");
        let claim =
            review::distributed_claim_console(&pair.wire.owner).unwrap()["claims"][0].clone();
        let cand = &claim["handoff"]["candidate"];
        std::fs::write(
            home().join("pr-branch"),
            cand["source_branch"].as_str().unwrap(),
        )
        .unwrap();
        let landing = cand["landing_branch"].as_str().unwrap().to_string();

        let repo = pair.owner_repo.clone();
        std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
        git(&repo, &["init", "-q", "-b", &landing]);
        git(&repo, &["add", ".gitignore", "src"]);
        git(&repo, &["commit", "-q", "-m", "Base"]);
        let branch = format!("orbit/{task}");
        git(&repo, &["checkout", "-q", "-b", &branch]);
        commit_file(
            &repo,
            "src/f0.rs",
            "fn work() { fixed_by_hand() }\n",
            "Fix handed-off",
        );
        let head = rev(&repo, "HEAD");
        git(&repo, &["checkout", "-q", &landing]);
        if let Some((path, content)) = pre_merge {
            commit_file(&repo, path, content, "Fix landing branch before #42");
        }
        match landing_kind {
            Landing::Merge => {
                git(
                    &repo,
                    &["merge", "-q", "--no-ff", "-m", "Merge PR #42", &branch],
                );
            }
            Landing::Squash => {
                git(&repo, &["merge", "-q", "--squash", &branch]);
                git(
                    &repo,
                    &["commit", "-q", "-m", "Pull request #42 (squashed)"],
                );
            }
        }
        let merge = rev(&repo, "HEAD");

        let opts = InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        };
        init_workspace_at_root(
            &orbit_common::Env::capture(),
            &pair.wire.owner.base().global_root(),
            opts,
        )
        .expect("seed shipped job");
        let owner = open_owner(&pair.wire.owner.base().global_root(), &repo);
        // The real dispatcher runs the reviewer on the configured crew; only
        // the provider's answer is fixed: the report in `review.json`, naming
        // the reconciliation its prompt carries.
        let provider = pair._root.path().join("codex");
        let rev_path = pair._root.path().join("review.json");
        let pat = "rrc-[0-9a-f]\\{20\\}";
        let cmd = format!(
            "#!/bin/sh\nrid=$({{ printf '%s\\n' \"$*\"; cat; }} | grep -o '{pat}' | head -n 1)\nsed \"s/@RID@/$rid/\" '{}'\n",
            rev_path.display()
        );
        std::fs::write(&provider, cmd).unwrap();
        executable(&provider);
        follower_cli(&owner, "codex", "sh");
        let mut exec = owner.stored().get_executor_def("codex").unwrap().unwrap();
        exec.command = Some(provider.to_string_lossy().to_string());
        exec.sandbox = Some(ExecutorSandboxKind::Off);
        owner.stored().upsert_executor_def(&exec).unwrap();
        // Each submitted run executes in-process through `Self::execute`.
        // The substitute child test stands in for the detached worker until
        // then, so the supervisor never sees a worker that exited before its
        // run started. The owned fixture records each substitute's (run, pid)
        // handshake; the guard in `Self` releases and reaps it before the
        // fixture root is removed.
        let started = pair._root.path().join("started-{run_id}");
        let mut workers = crate::worker_fixture::install_owned_workers(&started, repo.clone());
        workers.retain_workspace(pair._root.clone());
        let claim_id = claim["claim_id"].as_str().unwrap().into();
        let handoff_id = claim["handoff"]["handoff_id"].as_str().unwrap().into();
        Delivery {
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
        let exp = ExpectedCandidate {
            candidate_commit: "a".repeat(40),
            base_commit: "c".repeat(40),
        };
        let (host, hid, cid) = (self.owner.host(), &self.handoff_id, &self.claim_id);
        review::revoke_handoff_as_operator(
            host,
            hid,
            &exp,
            "operator",
            "merged by hand",
            "operator-revoke",
            "revoke",
        )
        .expect("revoke");
        recover_claim(
            &self.owner,
            cid,
            "handed_off",
            "landing stopped on a conflict; merged by hand",
        );
        back_to_review(&self.owner, &self.task, None);
    }

    /// Retain the observed protocol-7 shape for a stopped legacy handoff.
    /// The accepted handoff is schema 1 with before-PR review disabled and
    /// the captured validation commands; its admission has no review
    /// snapshot. Rewriting only the isolated fixture's old caller schema
    /// exercises the current public read path without re-admitting the claim.
    fn retain_protocol7_handoff(&self, command: &str) {
        let (ws, conn) = (self.ws(), self.db());
        let q1 = concat!(
            "SELECT payload_json FROM task_coordination_rows ",
            "WHERE workspace_id=?1 AND kind=?2 AND row_id=?3",
        );
        let raw: String = conn
            .query_row(
                q1,
                params![ws, "distributed-handoff-v1", self.claim_id],
                |row| row.get(0),
            )
            .unwrap();
        let acc: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(acc["handoff"]["schema_version"], 1);
        assert_eq!(acc["handoff"]["review"]["policy"], "none");
        assert_eq!(acc["handoff"]["review"]["disposition"], "not_required");
        assert_eq!(acc["required_commands"], json!([command]));

        let q2 = concat!(
            "SELECT row_id, payload_json FROM task_coordination_rows ",
            "WHERE workspace_id=?1 AND kind=?2",
        );
        let mut stmt = conn.prepare(q2).unwrap();
        let kind = "distributed-admission-receipt-v1";
        let (row_id, payload) = stmt
            .query_map(params![ws, kind], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .find(|(_, json_str)| {
                serde_json::from_str::<Value>(json_str)
                    .is_ok_and(|val| val["receipt"]["claim"]["claim_id"] == self.claim_id)
            })
            .expect("the retained admission receipt for this claim");
        let mut stored: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(stored["state"], "full");
        assert_eq!(
            stored["receipt"]["request"]["caller_schema"],
            DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA
        );
        assert_eq!(stored["receipt"]["request"]["ship"]["before_pr"], false);
        assert!(stored["receipt"]["request"]["ship"].get("review").is_none());
        stored["receipt"]["request"]["caller_schema"] = json!(7);
        stored["receipt"]["request"]["caller_before_pr"] = json!(false);
        let q3 = concat!(
            "UPDATE task_coordination_rows SET payload_json=?1 ",
            "WHERE workspace_id=?2 AND kind=?3 AND row_id=?4",
        );
        conn.execute(q3, params![stored.to_string(), ws, kind, row_id])
            .unwrap();
    }

    /// The provider reports PR #42 merged at the delivery's head.
    fn merged(&self) {
        pull_request_is("MERGED", &self.head, &self.landing, Some(&self.merge));
    }

    /// The reviewer's next answer: a report with `verdict` and `findings`.
    fn reviewer_reports(&self, verdict: &str, findings: Value) {
        let env = json!({
            "schemaVersion": 1, "status": "success", "error": null,
            "result": {"report": {
                "schema_version": 1, "attempt_id": "@RID@", "verdict": verdict,
                "summary": "The merged head was reviewed against the task.", "findings": findings,
            }},
        });
        std::fs::write(
            self.pair._root.path().join("review.json"),
            format!("{env}\n"),
        )
        .unwrap();
    }

    fn ws(&self) -> String {
        self.owner.base().workspace_id().unwrap()
    }

    fn owner_task(&self) -> Value {
        self.pair.owner_task(&self.task)
    }

    fn reconcile(&self, input: Value) -> Result<Value, OrbitError> {
        self.reconcile_on(&self.owner, input)
    }

    fn reconcile_on(&self, owner: &Run, input: Value) -> Result<Value, OrbitError> {
        reconcile_as(owner, &self.task, McpCapability::Operator, input)
    }

    fn inspect(&self) -> Value {
        self.reconcile(json!({"action": "inspect"}))
            .expect("inspect")
    }

    fn submit(&self, key: &str) -> Value {
        self.submit_on(&self.owner, key)
    }

    fn submit_on(&self, owner: &Run, key: &str) -> Value {
        self.reconcile_on(owner, json!({"action": "submit", "request_key": key}))
            .expect("operator submission")
    }

    fn submit_err(&self, owner: &Run, key: &str, needle: &str, case: &str) -> OrbitError {
        let res = self.reconcile_on(owner, json!({"action": "submit", "request_key": key}));
        assert_err_contains(res, needle, case)
    }

    /// The owner after an operator edits its configuration: a fresh runtime
    /// over the same roots reads the new file.
    fn reconfigured(&self, config: &str) -> Run {
        std::fs::write(self.repo.join(".orbit/config.toml"), config).unwrap();
        open_owner(&self.pair.wire.owner.base().global_root(), &self.repo)
    }

    /// Execute a submitted run the way its detached worker would, then let
    /// its substitute exit.
    fn execute_on(&self, owner: &Run, run_id: &str) {
        let _ = run::execute_pipeline_run_worker(owner, run_id);
        std::fs::write(self.pair._root.path().join(format!("started-{run_id}")), "").unwrap();
    }

    fn run(&self, submitted: &Value) -> Value {
        self.run_on(&self.owner, submitted)
    }

    fn run_on(&self, owner: &Run, submitted: &Value) -> Value {
        self.execute_on(
            owner,
            submitted["run_id"].as_str().expect("an admitted run"),
        );
        let input =
            json!({"action": "status", "reconciliation_id": submitted["reconciliation_id"]});
        self.reconcile_on(owner, input).expect("status")["reconciliations"][0].clone()
    }

    fn settle(&self, key: &str, outcome: &str, case: &str) -> (Value, Value) {
        let sub = self.submit(key);
        let settled = self.run(&sub);
        assert_outcome(&settled, outcome, case);
        (sub, settled)
    }

    fn status(&self, rec_id: &str) -> Value {
        let input = json!({"action": "status", "reconciliation_id": rec_id});
        self.reconcile(input).expect("status")["reconciliations"][0].clone()
    }

    fn snapshot(&self, capability: McpCapability) -> DesktopTaskSnapshot {
        task::desktop_task_snapshot(&self.owner, &self.task, &session(capability)).unwrap()
    }

    fn op_snapshot(&self) -> DesktopTaskSnapshot {
        self.snapshot(McpCapability::Operator)
    }

    fn refuses_completion(&self, needle: &str, case: &str) {
        assert_completion_refusal(&self.op_snapshot(), needle, case);
    }

    fn completes(&self) -> bool {
        self.op_snapshot().actions.complete.enabled
    }

    fn dispose(&self, rec_id: &str, cmd: &str, rem: &str) -> Result<Value, OrbitError> {
        self.dispose_with(
            rec_id,
            cmd,
            rem,
            "the landing branch already failed this check",
        )
    }

    fn dispose_with(
        &self,
        rec: &str,
        cmd: &str,
        rem: &str,
        why: &str,
    ) -> Result<Value, OrbitError> {
        let input = json!({
            "action": "accept_baseline",
            "reconciliation_id": rec,
            "command": cmd,
            "remediation_commit": rem,
            "reason": why,
        });
        self.reconcile(input)
    }

    fn dispose_err(&self, rec: &str, cmd: &str, rem: &str, needle: &str, case: &str) -> OrbitError {
        assert_err_contains(self.dispose(rec, cmd, rem), needle, case)
    }

    fn assert_disposed(&self, res: &Value, orig: &Value, rem: &str, idx: usize, case: &str) {
        assert_outcome(res, "accepted_with_disposition", case);
        let rec = &res["record"];
        assert_eq!(rec["validation"], *orig, "{case}");
        assert_eq!(rec["validation"]["complete"], false, "{case}");
        let disp = &rec["dispositions"][0];
        assert_eq!(disp["remediation_commit"], rem, "{case}");
        assert_eq!(disp["landed_commit"], self.merge.as_str(), "{case}");
        assert_eq!(
            disp["failure_log_sha256"], orig["commands"][0]["head"]["log"]["sha256"],
            "{case}"
        );
        let check = &rec["remediation_checks"][idx];
        assert_eq!(check["run"]["passed"], true, "{case}");
        assert_eq!(check["landed_commit"], self.merge.as_str(), "{case}");
        assert!(self.completes(), "{case}");
    }

    /// Land one commit on the landing branch writing `content` to `path`.
    fn land(&self, path: &str, content: &str, message: &str) -> String {
        commit_file(&self.repo, path, content, message);
        rev(&self.repo, "HEAD")
    }

    fn db(&self) -> Connection {
        Connection::open(self.owner.base().global_root().join("orbit.db")).unwrap()
    }

    fn stored(&self, rec_id: &str) -> ReviewReconciliation {
        let (ws, store) = (self.ws(), self.owner.stored().sqlite_store().unwrap());
        store
            .read()
            .and_then(|snap| snap.review().reconciliation(&ws, rec_id))
            .unwrap()
            .expect("retained reconciliation")
    }

    fn reconciliation_row(&self, rec_id: &str) -> String {
        let sql = concat!(
            "SELECT record_json FROM review_reconciliations ",
            "WHERE workspace_id=?1 AND reconciliation_id=?2",
        );
        self.db()
            .query_row(sql, params![self.ws(), rec_id], |row| row.get(0))
            .unwrap()
    }

    fn set_reconciliation_row(&self, rec_id: &str, json: &str) {
        let sql = concat!(
            "UPDATE review_reconciliations SET record_json=?1 ",
            "WHERE workspace_id=?2 AND reconciliation_id=?3",
        );
        let changed = self
            .db()
            .execute(sql, params![json, self.ws(), rec_id])
            .unwrap();
        assert_eq!(changed, 1, "the review store lives in the global database");
    }

    /// Rewrite the stored record into the shape a schema-3 owner persisted:
    /// no landed commit in the binding or the disposition evidence, with the
    /// binding digest that owner computed. The store's own update path
    /// refuses this, so the fixture writes the row directly.
    fn retain_as_legacy(&self, rec_id: &str) -> ReviewReconciliation {
        let mut record = self.stored(rec_id);
        record.schema_version = 3;
        record.binding.pull_request.landed = None;
        for disposition in &mut record.dispositions {
            disposition.landed_commit = None;
        }
        for check in &mut record.remediation_checks {
            check.landed_commit = None;
        }
        record.binding_digest = sha256_hex(serde_json::to_vec(&record.binding).unwrap());
        let (ws, store) = (self.ws(), self.owner.stored().sqlite_store().unwrap());
        let refused = store
            .write(|tx| review_ledger::update_reconciliation(tx, &ws, &record))
            .expect_err("the store never rewrites a binding or schema");
        assert!(refused.to_string().contains("immutable"), "{refused}");
        self.set_reconciliation_row(rec_id, &serde_json::to_string(&record).unwrap());
        self.stored(rec_id)
    }

    fn assert_execution_binding(&self, record: &Value, case: &str) {
        let exec = &record["binding"]["execution"];
        assert_eq!(exec["run_id"], self.leaf.as_str(), "{case}");
        assert_eq!(exec["machine_id"], FOLLOWER, "{case}");
    }
}

/// Model an older owner's isolated task bundle, before handoff acceptance
/// recorded PR refs. Keep unrelated references for the repair to preserve.
pub(super) fn retain_legacy_missing_pr_ref(owner: &Run, task: &str) {
    let reg = TaskRegistryStore::open(&task_registry_path(&owner.base().global_root())).unwrap();
    let ws = owner.base().workspace_id().unwrap();
    let path = reg
        .canonical_task_bundle_path(&ws, task)
        .unwrap()
        .join("task.yaml");
    let mut env: TaskEnvelopeV2 = serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    env.external_refs.retain(|item| item.system != "github-pr");
    std::fs::write(path, serde_yaml::to_string(&env).unwrap()).unwrap();
}

fn running_leaf_pair_with(
    cfg: Option<&str>,
    before: impl FnOnce(&Pair, &str),
) -> (Pair, String, String, String) {
    let pair = cfg.map_or_else(
        || Pair::new(1),
        |toml| Pair::with_owner_config(toml, &[None]),
    );
    before(&pair, &pair.tasks[0]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    (pair, drain, leaf, task)
}

fn running_leaf_pair(cfg: Option<&str>) -> (Pair, String, String, String) {
    running_leaf_pair_with(cfg, |_, _| {})
}

fn handed_off_pair_with(
    cfg: Option<&str>,
    before: impl FnOnce(&Pair, &str),
) -> (Pair, String, String) {
    let (pair, drain, leaf, task) = running_leaf_pair_with(cfg, before);
    pair.leaf_hands_off(&leaf);
    let settled = pair.pass(&drain);
    assert!(settled["error"].is_null(), "{settled}");
    (pair, leaf, task)
}

fn open_owner(global_root: &Path, repo: &Path) -> Run {
    let rt = from_roots(global_root, &repo.join(".orbit")).unwrap();
    calm_host(with_automation_machine_identity(rt, Some(OWNER.into())))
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

/// Write `content` as `name` under `$HOME/bin`, make it executable, and
/// return its path: the shared shape of the required-command fixtures.
fn bin_script(name: &str, content: &str) -> String {
    std::fs::create_dir_all(home().join("bin")).unwrap();
    let path = home().join(format!("bin/{name}"));
    std::fs::write(&path, content).unwrap();
    executable(&path);
    path.to_string_lossy().into_owned()
}

/// A stand-in `gh` that answers only the exact view of pull request #42, from
/// `$HOME/pr.json`. A listing, or any other pull request, fails, and so does
/// every read while `$HOME/pr.fail` holds a provider error.
fn provider_answers_only_pr_42() {
    let script = concat!(
        "#!/bin/sh\n",
        "[ \"$1 $2 $3\" = \"pr view 42\" ] || { echo \"unexpected: gh $*\" >&2; exit 1; }\n",
        "if [ -f \"$HOME/pr.fail\" ]; then cat \"$HOME/pr.fail\" >&2; exit 1; fi\n",
        "exec cat \"$HOME/pr.json\"\n",
    );
    bin_script("gh", script);
}

/// The provider's current answer for pull request #42.
fn pull_request_is(state: &str, head: &str, base: &str, merge_commit: Option<&str>) {
    let branch = std::fs::read_to_string(home().join("pr-branch"))
        .unwrap_or_else(|_| "orbit/fixture".into());
    let body = json!({
        "number": 42, "state": state, "headRefName": branch, "headRefOid": head,
        "baseRefName": base, "url": PR_URL, "statusCheckRollup": [],
        "mergedAt": if state == "MERGED" { json!("2026-10-05T06:50:00Z") } else { Value::Null },
        "mergeCommit": merge_commit.map(|oid| json!({"oid": oid})),
    });
    std::fs::write(home().join("pr.json"), body.to_string()).unwrap();
}

fn commit_file(repo: &Path, path: &str, content: &str, message: &str) {
    std::fs::write(repo.join(path), content).unwrap();
    git(repo, &["add", path]);
    git(repo, &["commit", "-q", "-m", message]);
}

fn rev(repo: &Path, spec: &str) -> String {
    git(repo, &["rev-parse", spec]).trim().to_string()
}

fn set_external_refs(owner: &Run, task: &str, external_refs: Vec<ExternalRef>) {
    let update = TaskAutomationUpdate {
        external_refs,
        ..Default::default()
    };
    EngineHost::new(owner)
        .apply_task_automation_update(task, update)
        .unwrap();
}

fn recover_claim(owner: &Run, claim_id: &str, phase: &str, reason: &str) {
    let blk = TaskStatus::Blocked;
    review::recover_claim_as_operator(
        owner,
        claim_id,
        phase,
        blk,
        "operator",
        reason,
        ("operator-recover", "recover"),
    )
    .expect("recover");
}

fn reconcile_as(
    owner: &Run,
    task: &str,
    cap: McpCapability,
    mut input: Value,
) -> Result<Value, OrbitError> {
    input["id"] = json!(task);
    let ctx = ToolContext {
        session_context: session(cap),
        ..ToolContext::default()
    };
    EngineHost::new(owner).run_tool_with_context(RECONCILE, input, ctx)
}

fn submit_reconcile_run(
    owner: &Run,
    input: Value,
) -> Result<run::PipelineInvokeResult, OrbitError> {
    run::submit_pipeline_run(
        owner,
        REVIEW_RECONCILIATION_JOB,
        input,
        None,
        Some("operator"),
    )
}

fn verdict(task: &Value, head: &str, run: &str) -> DesktopReviewVerdict {
    let criteria = task["acceptance_criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|crit| DesktopCriterionOutcome {
            criterion: crit.as_str().unwrap().into(),
            met: true,
            evidence: vec![PR_URL.into()],
        });
    DesktopReviewVerdict {
        decision: DesktopReviewDecision::Accept,
        rationale: "The merged pull request delivers the criteria.".into(),
        criteria: criteria.collect(),
        evidence: vec!["execution_summary".into(), PR_URL.into()],
        expected_run_id: Some(run.into()),
        expected_head: Some(head.into()),
    }
}

fn no_pr_verdict(task: &Value, run: &str) -> DesktopReviewVerdict {
    let mut current = verdict(task, "", run);
    current.expected_head = None;
    current.evidence = vec!["execution_summary".into()];
    for crit in &mut current.criteria {
        crit.evidence = vec!["execution_summary".into()];
    }
    current
}

fn review_req(id: &str, rev: &str, vrd: DesktopReviewVerdict, req: &str) -> DesktopTaskRequest {
    let op = DesktopTaskOperation::Review {
        id: id.into(),
        expected_revision: rev.into(),
        verdict: vrd,
        complete: true,
    };
    DesktopTaskRequest {
        request_id: req.into(),
        operation: op,
    }
}

fn write_op(
    owner: &Run,
    req: DesktopTaskRequest,
    cap: McpCapability,
) -> Result<DesktopTaskWriteResult, OrbitError> {
    task::desktop_task_write(owner, req, None, None, &session(cap))
}

/// The ordinary transitions an operator takes from `blocked` back to review.
fn back_to_review(owner: &Run, task: &str, summary: Option<&str>) {
    let resume = json!({"id": task, "status": "in-progress", "model": "codex"});
    tool_execution::run_tool(owner, "orbit.task.update", resume).expect("resume");
    let mut update = json!({"id": task, "status": "review", "model": "codex"});
    if let Some(summary) = summary {
        update["execution_summary"] = json!(summary);
    }
    tool_execution::run_tool(owner, "orbit.task.update", update).expect("back to review");
}

/// Owner configuration requiring `commands`, reviewing on `review_crew`, with
/// each of `crews` defined on the stand-in provider.
fn owner_config(commands: &[&str], review_crew: &str, crews: &[&str]) -> String {
    owner_config_full(
        commands,
        crews,
        &format!("[workflow.purpose_crews]\nreview = [\"{review_crew}\"]\n"),
        None,
    )
}

/// Owner configuration using the canonical review-crew pool setting.
fn owner_config_with_review_pool(
    commands: &[&str],
    pool: &[&str],
    crews: &[&str],
    disabled: Option<&str>,
) -> String {
    let section = format!(
        "[workflow.purpose_crews]\nreview = {}\n",
        serde_json::to_string(pool).unwrap()
    );
    owner_config_full(commands, crews, &section, disabled)
}

fn owner_config_full(
    commands: &[&str],
    crews: &[&str],
    review_section: &str,
    disabled: Option<&str>,
) -> String {
    let cmds = serde_json::to_string(commands).unwrap();
    let mut cfg = format!(
        "[workflow]\ndefault_crew = \"{}\"\nrequired_validation_commands = {cmds}\n\n{review_section}",
        crews[0]
    );
    for crew in crews {
        cfg.push_str(&format!(
            "\n[crews.{crew}]\nprovider = \"codex\"\nmodel = \"fixture-{crew}\"\n"
        ));
        if disabled == Some(*crew) {
            cfg.push_str("enabled = false\n");
        }
    }
    cfg
}

/// A `contains` assertion that names the failing `case` and shows the text.
fn assert_contains(haystack: &str, needle: &str, case: &str) {
    assert!(
        haystack.contains(needle),
        "{case}: expected {haystack:?} to contain {needle:?}"
    );
}

fn assert_val_contains(val: &Value, needle: &str, case: &str) {
    assert_contains(val.as_str().unwrap_or_default(), needle, case);
}

fn assert_outcome(value: &Value, expected: &str, case: &str) {
    assert_eq!(value["outcome"], expected, "{case}: {value:#}");
}

fn assert_failed_both(val: &Value, case: &str) {
    assert_eq!(val["complete"], false, "{case}");
    assert_eq!(val["commands"][0]["head"]["passed"], false, "{case}");
    assert_eq!(val["commands"][0]["baseline"]["passed"], false, "{case}");
}

fn assert_err_contains<T: std::fmt::Debug>(
    res: Result<T, OrbitError>,
    needle: &str,
    case: &str,
) -> OrbitError {
    let err = match res {
        Ok(val) => panic!("{case}: unexpected Ok({val:?})"),
        Err(err) => err,
    };
    assert_contains(&err.to_string(), needle, case);
    err
}

/// A recovered delivery whose merged head carries `verdict`/`findings` from
/// the reviewer: the shared prefix of the scenarios that reconcile a
/// handed-off command list.
fn recovered_delivery(commands: &[&str], verdict: &str, findings: Value) -> Delivery {
    let del = Delivery::handed_off(commands);
    del.recover();
    del.merged();
    del.reviewer_reports(verdict, findings);
    del
}

/// Completion stays refused with `reason`. `case` names the scenario.
fn assert_completion_refusal(snap: &DesktopTaskSnapshot, needle: &str, case: &str) {
    assert!(
        !snap.actions.complete.enabled,
        "{case}: completion unexpectedly enabled: {snap:?}"
    );
    assert_contains(
        snap.actions.complete.reason.as_deref().unwrap_or_default(),
        needle,
        case,
    );
}

fn assert_follower_run_identity(task: &Value, leaf: &str, case: &str) {
    assert_eq!(task["job_run_id"], leaf, "{case}");
    assert_eq!(task["job_run_machine"]["machine_id"], FOLLOWER, "{case}");
}

/// The single desktop mutation every completion leaves behind. `case` names
/// the scenario.
fn assert_single_desktop_mutation(completed: &Value, case: &str) {
    let hist = completed["history"].as_array().unwrap();
    let count = hist
        .iter()
        .filter(|entry| entry["event"] == "desktop_mutation")
        .count();
    assert_eq!(count, 1, "{case}: {completed:#}");
}

/// Complete as the operator on the reconciled head evidence, then replay the
/// lost response. `request_id` names the write and `case` the scenario.
fn complete_on_reconciliation(del: &Delivery, request_id: &str, case: &str) {
    let snap = del.op_snapshot();
    assert!(snap.actions.complete.enabled, "{case}: {snap:?}");
    let shown = del.owner_task();
    let req = review_req(
        &del.task,
        &snap.revision,
        verdict(&shown, &del.head, &del.leaf),
        request_id,
    );
    crate::external_merge_fixture::land_commit_naming(&del.owner, &del.task);
    let op = McpCapability::Operator;
    let done = write_op(&del.owner, req.clone(), op)
        .unwrap_or_else(|err| panic!("{case}: completion: {err}"));
    assert!(!done.replayed, "{case}");
    assert_eq!(done.snapshot.task.status, TaskStatus::Done, "{case}");
    let replay =
        write_op(&del.owner, req, op).unwrap_or_else(|err| panic!("{case}: replay: {err}"));
    assert!(replay.replayed, "{case}");
    assert_eq!(replay.snapshot.task.status, TaskStatus::Done, "{case}");
}

fn a_follower_handoff_records_its_pull_request_once() {
    let (pair, leaf, _task) = handed_off_pair_with(None, |_, _| {});
    let delivered = handoff(&pair.admission(&leaf));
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

fn an_owner_repairs_a_legacy_missing_handoff_pr_ref_once() {
    let url = Some("https://example.com/issues/123".into());
    let unrelated = ExternalRef::try_new("issue".into(), "123".into(), url).unwrap();
    let (pair, _leaf, task) = handed_off_pair_with(None, |pair, task| {
        set_external_refs(&pair.wire.owner, task, vec![unrelated.clone()]);
    });
    let owner = &pair.wire.owner;
    retain_legacy_missing_pr_ref(owner, &task);
    let claims =
        crate::claim_read::without_age(task::inspect_execution_claims(owner.stored()).unwrap());
    let requests = review::landing_start_requests(owner.stored()).unwrap();
    assert_eq!(
        review::repair_missing_handoff_pr_refs(owner).unwrap(),
        vec![task.clone()]
    );
    let expected = vec![
        unrelated,
        ExternalRef::github_pr_with_url("42", Some(PR_URL)).unwrap(),
    ];
    assert_eq!(
        task::get_task(owner.stored(), &task).unwrap().external_refs,
        expected
    );
    assert_eq!(
        task::get_task(owner.stored(), &task).unwrap().status,
        TaskStatus::Review
    );
    assert!(
        review::repair_missing_handoff_pr_refs(owner)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        crate::claim_read::without_age(task::inspect_execution_claims(owner.stored()).unwrap()),
        claims
    );
    assert_eq!(
        review::landing_start_requests(owner.stored()).unwrap(),
        requests
    );
    let hist = task::get_task_history(owner.stored(), &task).unwrap();
    assert_eq!(
        hist.iter()
            .filter(|entry| entry.event == "pull_request_ref_repaired")
            .count(),
        1
    );
}

/// A timed wait can report still-running, then lose the CPU until after both
/// the child's exit and the deadline. That stale poll must not turn a completed
/// provider read into an operator submission failure.
fn a_completed_pr_read_survives_a_delayed_waiter() {
    let del = recovered_delivery(&["test -f src/f0.rs"], "accept", json!([]));
    // Mark the child whose wait we delay, so this regression cannot silently
    // inject into an unrelated Git or process-identity probe instead.
    let gh = "#!/bin/sh\nprintf '%s\\n' \"$$\" > \"$HOME/gh.pid\"\nexec cat \"$HOME/pr.json\"\n";
    bin_script("gh", gh);
    let elapsed = Rc::new(Cell::new(Duration::ZERO));
    let (clock_elapsed, wait_elapsed) = (Rc::clone(&elapsed), Rc::clone(&elapsed));
    let injected = Rc::new(Cell::new(false));
    let wait_injected = Rc::clone(&injected);
    let seam = SupervisorSeam {
        wait: Some(Box::new(move |child| {
            let status = child.wait()?;
            let pid_str = std::fs::read_to_string(home().join("gh.pid")).ok();
            let pid = pid_str.and_then(|txt| txt.trim().parse::<u32>().ok());
            if pid == Some(child.id()) && !wait_injected.replace(true) {
                // Force the ordering without load or sleeps: the poll was
                // empty, the child exits, and only then the waiter resumes.
                assert!(status.success(), "the no-op provider exited: {status}");
                wait_elapsed.set(Duration::from_secs(16));
                let msg = "delayed PR waiter: child exited zero; returning stale None after 16s";
                writeln!(std::io::stderr(), "{msg}").expect("report the injected waiter delay");
                return Ok(None);
            }
            Ok(Some(status))
        })),
        ..Default::default()
    };
    let clock = move || Instant::now() + clock_elapsed.get();
    let sub = with_supervision_clock(clock, || {
        with_supervisor_seam(seam, || del.submit("delayed"))
    });
    assert!(injected.get(), "the provider wait must be exercised");
    assert_outcome(&del.run(&sub), "accepted", "delayed");
}

/// The recovered Mac delivery that motivated this: the follower handed off
/// PR #42, the owner's landing stopped, an operator fixed and merged the PR
/// by hand, revoked the handoff and recovered the claim. The changed merged
/// head completes only after the operator's reconciliation validated and
/// reviewed exactly that head; the original run's identity never changes.
fn a_recovered_follower_delivery_completes_through_a_reconciled_merged_head() {
    let del = Delivery::handed_off(&["test -f src/f0.rs"]);
    let (owner, task, leaf) = (&del.owner, &del.task, &del.leaf);
    let handoff_candidate = "a".repeat(40);
    pull_request_is("MERGED", &handoff_candidate, &del.landing, None);

    // While the handoff holds its claim, the snapshot names the supported way
    // forward, and no reconciliation can bind the live claim.
    del.refuses_completion("revoke the handoff and recover the claim", "recovered");
    del.merged();
    del.submit_err(owner, "live", "recover the claim", "recovered");

    del.recover();
    let shown = del.owner_task();
    assert_follower_run_identity(&shown, leaf, "recovered");
    retain_legacy_missing_pr_ref(owner, task);
    assert_eq!(del.owner_task()["external_refs"], json!([]));

    // A legacy owner's task may have no PR reference. Even with history
    // alone, the exact accepted handoff selects #42's delivered head.
    let candidate = del.head.clone();
    let without_history = del.op_snapshot().reviewed_head;
    assert_eq!(without_history.as_deref(), Some(candidate.as_str()));
    let pr7 =
        ExternalRef::github_pr_with_url("7", Some("https://github.com/owner/repository/pull/7"))
            .unwrap();
    set_external_refs(owner, task, vec![pr7]);
    assert_eq!(del.op_snapshot().reviewed_head, without_history);
    set_external_refs(
        owner,
        task,
        vec![ExternalRef::github_pr_with_url("42", Some(PR_URL)).unwrap()],
    );

    let provider = std::fs::read(home().join("pr.json")).unwrap();
    for branch in [json!("other-branch"), Value::Null] {
        let mut wrong: Value = serde_json::from_slice(&provider).unwrap();
        wrong["headRefName"] = branch;
        std::fs::write(home().join("pr.json"), wrong.to_string()).unwrap();
        assert!(
            del.op_snapshot().reviewed_head.is_none(),
            "branch mismatch cannot identify foreign delivery"
        );
    }
    std::fs::write(home().join("pr.json"), provider).unwrap();

    // An open pull request neither completes nor reconciles, and the head is
    // read by number: the stand-in provider refuses any listing.
    pull_request_is("OPEN", &handoff_candidate, &del.landing, None);
    let open = del.op_snapshot();
    assert_eq!(
        open.reviewed_head.as_deref(),
        Some(handoff_candidate.as_str()),
        "recovered: {open:?}"
    );
    assert!(open.actions.review.enabled, "{:?}", open.actions.review);
    del.refuses_completion("has not merged", "recovered");
    del.submit_err(owner, "open", "has not merged", "recovered");

    // A provider failure names its cause.
    std::fs::write(home().join("pr.fail"), "HTTP 502: upstream unavailable").unwrap();
    del.refuses_completion("could not be read from the provider", "recovered");
    del.refuses_completion("HTTP 502", "recovered");
    std::fs::remove_file(home().join("pr.fail")).unwrap();

    // A head changed after the handoff inherits none of its candidate's
    // evidence, in the snapshot and in the write alike, and the refusal
    // names the operator's reconciliation.
    del.merged();
    pull_request_is("MERGED", &del.head, &del.landing, None);
    let missing_merge = del.inspect();
    assert_eq!(missing_merge["eligible"], false, "{missing_merge:#}");
    assert_val_contains(
        &missing_merge["refusal"],
        "without its merge commit",
        "recovered",
    );
    del.merged();
    let changed = del.op_snapshot();
    assert_eq!(
        changed.reviewed_head.as_deref(),
        Some(del.head.as_str()),
        "recovered: {changed:?}"
    );
    del.refuses_completion("do not carry to a changed head", "recovered");
    del.refuses_completion(
        &format!("orbit task reconcile-review submit {task}"),
        "recovered",
    );
    let vrd = verdict(&shown, &del.head, leaf);
    let stale_req = review_req(task, &changed.revision, vrd.clone(), "stale-head");
    let stale_res = write_op(owner, stale_req, McpCapability::Operator);
    assert_err_contains(stale_res, "do not carry to a changed head", "recovered");

    // Agents can neither produce the evidence nor complete.
    let agent_in = json!({"action": "submit", "request_key": "agent"});
    let agent_res = reconcile_as(owner, task, McpCapability::Agent, agent_in);
    let denied = assert_err_contains(agent_res, "requires the `operator` capability", "recovered");
    assert!(
        matches!(denied, OrbitError::CapabilityDenied(_)),
        "recovered: {denied:?}"
    );
    assert!(
        !del.snapshot(McpCapability::Agent).actions.complete.enabled,
        "recovered"
    );

    // The operator inspects, then submits: the run validates and reviews the
    // exact merged head and settles the record.
    let inspected = del.inspect();
    assert_eq!(inspected["eligible"], true, "recovered: {inspected:#}");
    let merged_head = &inspected["binding"]["pull_request"]["merged_head"]["commit"];
    assert_eq!(*merged_head, del.head.as_str(), "recovered: {inspected:#}");
    assert_eq!(
        inspected["required_commands"],
        json!(["test -f src/f0.rs"]),
        "recovered"
    );
    del.reviewer_reports("accept", json!([]));
    let sub = del.submit("final-head");
    assert_eq!(sub["replayed"], false, "recovered: {sub:#}");
    let rec_id = sub["reconciliation_id"].as_str().unwrap().to_string();
    let replay = del.submit("final-head");
    assert_eq!(replay["replayed"], true, "recovered: {replay:#}");
    assert_eq!(replay["run_id"], sub["run_id"], "recovered");

    let settled = del.run(&sub);
    assert_outcome(&settled, "accepted", "recovered");
    let rec = &settled["record"];
    del.assert_execution_binding(rec, "recovered");
    assert_eq!(
        rec["binding"]["execution"]["candidate_commit"],
        handoff_candidate.as_str()
    );
    let val = &rec["validation"];
    assert_eq!(val["complete"], true, "recovered: {rec:#}");
    assert_eq!(val["run_id"], sub["run_id"], "recovered");
    assert_eq!(
        val["commands"][0]["head"]["commit"],
        del.head.as_str(),
        "recovered: {rec:#}"
    );
    assert_eq!(rec["review"]["verdict"], "accept", "{rec:#}");
    assert_eq!(rec["review"]["crew"], "sol", "recovered: {rec:#}");
    assert!(rec["follow_up_task_id"].is_null(), "recovered");
    let after = del.submit("final-head");
    assert_eq!(after["replayed"], true, "recovered");
    assert_eq!(after["record"]["attempts"].as_array().unwrap().len(), 1);

    // The accepted reconciliation lets the operator, and only the operator,
    // complete.
    let reconciled = del.op_snapshot();
    assert!(
        reconciled.actions.complete.enabled,
        "recovered: {:?}",
        reconciled.actions.complete
    );
    let agent_req = review_req(task, &reconciled.revision, vrd, "agent");
    assert!(
        write_op(owner, agent_req, McpCapability::Agent).is_err(),
        "agent cannot complete"
    );
    complete_on_reconciliation(&del, "complete", "recovered");

    // Provenance and the retained records stay truthful.
    let completed = del.owner_task();
    assert_follower_run_identity(&completed, leaf, "recovered");
    let audit = comments_of(&completed);
    assert_contains(
        &audit,
        &format!("execution_machine={FOLLOWER}"),
        "recovered",
    );
    assert_contains(&audit, &format!("pull_request={PR_URL}"), "recovered");
    assert_contains(&audit, &rec_id, "recovered");
    assert_single_desktop_mutation(&completed, "recovered");
    let retained = review::distributed_claim_console(owner).unwrap();
    assert_eq!(retained["claims"][0]["phase"], "revoked", "recovered");
    let retained_handoff = &retained["claims"][0]["handoff"]["handoff_id"];
    assert_eq!(*retained_handoff, del.handoff_id.as_str(), "recovered");
    // The merged pull request is never rewritten.
    assert_eq!(rev(&del.repo, &del.landing), del.merge);
}

/// A reviewer's open finding refuses the merged head and becomes one
/// follow-up task; the merged pull request stays as it landed.
fn a_rejected_merged_head_files_a_follow_up_and_cannot_complete() {
    let findings = json!([{
        "id": "F1", "severity": "high", "paths": ["src/f0.rs"], "disposition": "open",
        "summary": "The hand fix drops the handed-off change's error handling.",
    }]);
    let del = recovered_delivery(&["test -f src/f0.rs"], "reject", findings);
    let (_sub, settled) = del.settle("reject", "refused", "rejected");
    let follow_up = settled["record"]["follow_up_task_id"]
        .as_str()
        .expect("follow-up")
        .to_string();
    let filed = del.pair.owner_task(&follow_up);
    assert_val_contains(
        &filed["description"],
        "drops the handed-off change's error handling",
        "rejected",
    );
    del.refuses_completion("was refused", "rejected");

    // A refused reconciliation settles; resubmitting its key replays it.
    let replay = del.submit("reject");
    assert_eq!(replay["replayed"], true, "rejected");
    assert_eq!(replay["record"]["follow_up_task_id"], follow_up.as_str());
    assert_eq!(rev(&del.repo, &del.landing), del.merge);
    assert_eq!(del.pair.owner_status(&del.task), "review");
}

/// A required command that also fails at the base waits for an operator's
/// evidence-bound disposition naming a landed remediation; validation stays
/// incomplete even after the disposition lets the task complete.
fn a_baseline_failure_completes_only_on_an_operator_disposition() {
    let cmd = bin_script("verify.sh", "#!/bin/sh\ntest -f NOTICE\n");
    let del = Delivery::handed_off(&[&cmd]);
    del.retain_protocol7_handoff(&cmd);
    del.recover();
    del.merged();
    let inspected = del.inspect();
    assert_eq!(inspected["eligible"], true, "baseline: {inspected:#}");
    del.reviewer_reports("accept", json!([]));
    let (_sub, settled) = del.settle("baseline", "awaiting_disposition", "baseline");
    let rec_id = settled["reconciliation_id"].as_str().unwrap().to_string();
    let recorded = settled["record"]["validation"].clone();
    assert_failed_both(&recorded, "baseline");
    assert_eq!(
        recorded["commands"][0]["command"], "~/bin/verify.sh",
        "redacts HOME"
    );
    let log_in = json!({"id": del.task, "path": recorded["commands"][0]["head"]["log"]["path"]});
    let log_res = tool_execution::run_tool(&del.owner, "orbit.task.artifact.get", log_in)
        .expect("read report");
    let head_log = log_res["content"].as_str().expect("text validation report");
    let home_str = home().to_string_lossy().into_owned();
    assert!(!head_log.contains(&home_str));
    assert_contains(head_log, "~/bin/verify.sh", "baseline");
    del.refuses_completion("orbit task reconcile-review accept-baseline", "baseline");

    let reason_secret = format!("ghp_{}", "A".repeat(36));
    let reason = format!("NOTICE was missing on the landing branch; token={reason_secret}");
    let dispose = |rem: &str| del.dispose_with(&rec_id, &cmd, rem, &reason);
    // The merged head itself remediates nothing.
    let head_err = assert_err_contains(
        dispose(&del.head),
        "is already part of the merged head",
        "baseline",
    );
    assert!(
        matches!(head_err, OrbitError::InvalidInput(_)),
        "baseline: {head_err:?}"
    );
    assert_contains(
        &head_err.to_string(),
        "cannot explain a failure of that head",
        "baseline",
    );
    assert_outcome(&del.status(&rec_id), "awaiting_disposition", "baseline");

    let unrelated = del.land("unrelated.txt", "unrelated\n", "Unrelated landing change");
    assert_err_contains(
        dispose(&unrelated),
        "did not pass at remediation",
        "baseline",
    );
    let failed_check = del.status(&rec_id);
    assert_outcome(&failed_check, "awaiting_disposition", "baseline");
    assert_eq!(failed_check["record"]["validation"]["complete"], false);
    assert_eq!(
        failed_check["record"]["remediation_checks"][0]["run"]["passed"], false,
        "baseline"
    );
    assert!(!del.completes(), "baseline");

    let rem = del.land("NOTICE", "notice\n", "Add NOTICE");
    let fake_secret = format!("ghp_{}", "B".repeat(36));
    let bad_cmd = format!("{cmd} --token={fake_secret}");
    let bad_res = del.dispose_with(&rec_id, &bad_cmd, &rem, "unknown selector");
    let refusal = assert_err_contains(bad_res, "is not a baseline failure", "baseline").to_string();
    assert!(!refusal.contains(&home_str));
    assert!(!refusal.contains(&fake_secret), "baseline: {refusal}");
    let waiting = del.status(&rec_id);
    assert_outcome(&waiting, "awaiting_disposition", "baseline");
    assert_eq!(waiting["record"]["validation"]["complete"], false);

    // Owners previously persisted Option<String> here. Feed those bytes into
    // the store and public reconciliation tool, including unknown strings:
    // only candidate failures at both revisions permit a disposition.
    let orig_json = del.reconciliation_row(&rec_id);
    let kinds = [
        (Some(json!("candidate")), true),
        (Some(json!("environment")), false),
        (Some(json!("future_failure")), false),
        (Some(json!("")), false),
        (Some(Value::Null), false),
        (None, false),
    ];
    for side in ["head", "baseline"] {
        for (kind, candidate) in &kinds {
            let mut row: Value = serde_json::from_str(&orig_json).unwrap();
            let cmd_run = row["validation"]["commands"][0][side]
                .as_object_mut()
                .unwrap();
            if let Some(val) = kind {
                cmd_run.insert("failure_kind".into(), val.clone());
            } else {
                cmd_run.remove("failure_kind");
            }
            del.set_reconciliation_row(&rec_id, &row.to_string());
            let projected = &del.status(&rec_id)["record"]["validation"]["commands"][0][side];
            let expected = kind.as_ref().filter(|val| !val.is_null());
            assert_eq!(projected.get("failure_kind"), expected, "{side}: {kind:?}");
            let stored = del.stored(&rec_id);
            let reproduced = stored.validation.unwrap().commands[0].reproduced_on_base();
            assert_eq!(
                reproduced, *candidate,
                "baseline-historical: {side}: {kind:?}"
            );
            if !candidate {
                let case = format!("baseline-{side}-{kind:?}");
                assert_err_contains(
                    dispose(&rem),
                    "no recorded failure reproduced at the base",
                    &case,
                );
                assert!(del.stored(&rec_id).dispositions.is_empty(), "{case}");
            }
        }
    }
    del.set_reconciliation_row(&rec_id, &orig_json);

    let disposed = dispose(&rem).expect("disposition");
    del.assert_disposed(&disposed, &recorded, &rem, 1, "baseline");
    assert_eq!(
        inspected["contract"]["accepted_commands"],
        json!(["~/bin/verify.sh"]),
        "redacts HOME"
    );
    let disp = &disposed["record"]["dispositions"][0];
    assert_eq!(disp["command"], "~/bin/verify.sh", "baseline");
    assert!(!disp["reason"].as_str().unwrap().contains("ghp_"));
    assert_val_contains(&disp["reason"], "[REDACTED_SECRET]", "baseline");
    assert_eq!(disp["head_commit"], del.head.as_str());
    assert!(disp["remediation_check"]["sha256"].is_string());
    let again = dispose(&rem).expect("an identical disposition replays");
    assert_eq!(again["record"]["dispositions"].as_array().unwrap().len(), 1);

    let stored = del.stored(&rec_id);
    assert_eq!(stored.contract.required_commands, vec![cmd.clone()]);
    assert_eq!(stored.dispositions[0].command, cmd, "baseline");
    let task_comments = comments_of(&del.owner_task());
    assert!(
        !task_comments.contains(&home_str),
        "baseline: {task_comments}"
    );
    assert!(!task_comments.contains(&reason_secret), "{task_comments}");
    assert_contains(&task_comments, "[REDACTED_SECRET]", "baseline");

    let events = audit::list_audit_events(
        del.owner.stored(),
        None,
        Some(RECONCILE.into()),
        None,
        None,
        100,
    )
    .unwrap();
    assert!(
        events.iter().any(|ev| ev.command == "artifact_redaction"),
        "redacted response emits audit record"
    );
    for ev in &events {
        let fields = [
            &ev.arguments_json,
            &ev.error_message,
            &ev.stdout_truncated,
            &ev.stderr_truncated,
        ];
        let text = fields
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text.contains(&home_str), "audit echoed HOME: {ev:#?}");
        assert!(!text.contains("ghp_"), "audit echoed credential: {ev:#?}");
    }

    // The ordinary desktop write completes on the disposition, and a lost
    // response replays rather than completing twice.
    complete_on_reconciliation(&del, "complete-disposed", "baseline");

    // The original run's identity is unchanged, and the failure stays a
    // failure: the disposition is recorded beside it, never instead of it.
    let completed = del.owner_task();
    assert_follower_run_identity(&completed, &del.leaf, "baseline");
    assert_single_desktop_mutation(&completed, "baseline");
    let retained = del.status(&rec_id);
    assert_outcome(&retained, "accepted_with_disposition", "baseline");
    let val = &retained["record"]["validation"];
    assert_failed_both(val, "baseline");
    let disp_sha = &retained["record"]["dispositions"][0]["failure_log_sha256"];
    assert_eq!(
        *disp_sha, val["commands"][0]["head"]["log"]["sha256"],
        "baseline"
    );

    // No ordinary review certificate was invented for the merged head.
    let merged = &retained["record"]["binding"]["pull_request"];
    let store = del.owner.stored().sqlite_store().unwrap();
    let (repo_name, tree) = (
        merged["repository"].as_str().unwrap(),
        merged["merged_head"]["tree"].as_str().unwrap(),
    );
    let tree_certs = store
        .read()
        .and_then(|snap| snap.review().certificates_for_tree(repo_name, tree, 10))
        .unwrap();
    assert!(
        tree_certs.is_empty(),
        "a disposition must not mint a passed review certificate"
    );
    let cert = store
        .read()
        .and_then(|snap| snap.review().certificate(&del.ws(), &rec_id))
        .unwrap();
    assert!(cert.is_none(), "baseline");
}

/// A baseline remediation must contain the delivery that landed. A fix that
/// landed on the landing branch before the pull request merged passes the
/// same required command on its own, while the merged code still fails it
/// for a reason the delivery introduced; the disposition refuses it before
/// running anything, and accepts a remediation landed on top of the merge.
fn a_baseline_remediation_must_contain_the_landed_delivery() {
    // Test A: the landing branch lacks NOTICE. Test B: the delivery's hand
    // fix is a regression. One required command runs both.
    let cmd = bin_script(
        "suite.sh",
        "#!/bin/sh\ntest -f NOTICE || exit 1\n! grep -q fixed_by_hand src/f0.rs\n",
    );
    let del = Delivery::landed(&[&cmd], Landing::Merge, Some(("NOTICE", "notice\n")));
    del.recover();
    del.merged();
    del.reviewer_reports("accept", json!([]));
    let (sub, settled) = del.settle("masked", "awaiting_disposition", "remediation");
    let rec_id = sub["reconciliation_id"].as_str().unwrap().to_string();
    let record = &settled["record"];
    assert_eq!(record["schema_version"], 4, "remediation");
    let landed_commit = &record["binding"]["pull_request"]["landed"]["commit"];
    assert_eq!(*landed_commit, del.merge.as_str(), "merge commit bound");
    let original = record["validation"].clone();
    let original_stored = del.stored(&rec_id).validation;
    assert_failed_both(&original, "remediation");

    // The landing-branch fix landed before the merge: it is on the landing
    // branch, not in the head, and the required command passes there alone.
    let pre_merge = rev(&del.repo, &format!("{}^1", del.merge));
    let alone = del.pair._root.path().join("pre-merge");
    let alone_str = alone.to_str().unwrap();
    git(
        &del.repo,
        &["worktree", "add", "-q", "--detach", alone_str, &pre_merge],
    );
    let suite = std::process::Command::new(home().join("bin/suite.sh"))
        .current_dir(&alone)
        .status()
        .unwrap();
    git(&del.repo, &["worktree", "remove", "--force", alone_str]);
    assert!(suite.success(), "the pre-merge fix passes on its own");

    let missing_msg = format!("does not contain commit {}", del.merge);
    let refused = del.dispose_err(&rec_id, &cmd, &pre_merge, &missing_msg, "remediation");
    assert!(
        matches!(refused, OrbitError::InvalidInput(_)),
        "{refused:?}"
    );
    assert_contains(&refused.to_string(), "land the fix on", "remediation");
    let untouched = del.stored(&rec_id);
    assert!(
        untouched.remediation_checks.is_empty(),
        "the command never ran at the pre-merge fix"
    );
    assert!(untouched.dispositions.is_empty(), "remediation");
    assert_eq!(untouched.validation, original_stored, "remediation");
    assert!(!del.completes(), "remediation");

    // A remediation landed on top of the merge fixes test B as well.
    let rem = del.land(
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
    let hook = format!(
        "#!/bin/sh\necho \"cannot populate {}/cache with token {token}\" >&2\nexit 7\n",
        home().display()
    );
    std::fs::write(hooks.join("post-checkout"), hook).unwrap();
    executable(&hooks.join("post-checkout"));
    git(
        &del.repo,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    let failed = del.dispose_err(
        &rec_id,
        &cmd,
        &rem,
        "cannot populate ~/cache",
        "remediation",
    );
    git(&del.repo, &["config", "--unset", "core.hooksPath"]);
    assert!(
        matches!(failed, OrbitError::Execution(_)),
        "infrastructure failure is not input refusal: {failed:?}"
    );
    let failed = failed.to_string();
    assert!(
        !failed.contains(home().to_string_lossy().as_ref()),
        "remediation: {failed}"
    );
    assert!(!failed.contains(&token), "remediation: {failed}");
    let waiting = del.stored(&rec_id);
    assert!(waiting.dispositions.is_empty(), "remediation");
    assert!(waiting.remediation_checks.is_empty(), "remediation");

    let disposed = del
        .dispose(&rec_id, &cmd, &rem)
        .expect("remediation containing landed delivery disposes");
    del.assert_disposed(&disposed, &original, &rem, 0, "remediation");
    let again = del
        .dispose(&rec_id, &cmd, &rem)
        .expect("an identical disposition replays");
    assert_eq!(again["replayed"], true, "remediation");
    assert_eq!(again["record"]["dispositions"].as_array().unwrap().len(), 1);

    // A record persisted before the landed commit was bound keeps its
    // evidence, never grants completion and is never disposed again; a new
    // request key reconciles the same head with the landed commit bound.
    let legacy = del.retain_as_legacy(&rec_id);
    assert_eq!(legacy.dispositions.len(), 1, "remediation");
    del.refuses_completion(&rec_id, "remediation");
    del.refuses_completion("submit a new request key", "remediation");
    let legacy_msg = "predates binding the pull request's landed commit";
    let legacy_err = del.dispose_err(&rec_id, &cmd, &rem, legacy_msg, "remediation");
    assert!(
        matches!(legacy_err, OrbitError::InvalidInput(_)),
        "{legacy_err:?}"
    );
    assert_eq!(del.stored(&rec_id), legacy, "remediation");

    let (fresh, fresh_settled) = del.settle("masked-landed", "awaiting_disposition", "remediation");
    let fresh_id = fresh["reconciliation_id"].as_str().unwrap().to_string();
    assert_ne!(fresh_id, rec_id, "remediation");
    let fresh_disp = del
        .dispose(&fresh_id, &cmd, &rem)
        .expect("the fresh reconciliation disposes");
    del.assert_disposed(
        &fresh_disp,
        &fresh_settled["record"]["validation"],
        &rem,
        0,
        "remediation",
    );
    assert_eq!(del.stored(&rec_id), legacy, "remediation");
    del.assert_execution_binding(&fresh_disp["record"], "remediation");
    let exec = &fresh_disp["record"]["binding"]["execution"];
    assert_eq!(exec["claim_id"], del.claim_id.as_str());
    assert_eq!(exec["handoff_id"], del.handoff_id.as_str());
}

/// A squash landing keeps none of the head's history: the remediation must
/// contain the squash commit the provider reports, never the head. Provider
/// facts that change before or while the remediation runs refuse the
/// disposition, and completion binds the same landed commit.
fn a_squash_landing_disposes_on_a_remediation_containing_the_squash_commit() {
    // The command can swap the provider's answer while it runs.
    let (swap, swapped) = (home().join("swap-provider"), home().join("pr.swapped.json"));
    let pr_json = home().join("pr.json");
    let notice = format!(
        "#!/bin/sh\nif [ -f '{}' ]; then cp '{}' '{}'; fi\ntest -f NOTICE\n",
        swap.display(),
        swapped.display(),
        pr_json.display()
    );
    let cmd = bin_script("notice.sh", &notice);
    let del = Delivery::landed(&[&cmd], Landing::Squash, None);
    let squash = del.merge.clone();
    let parents = git(&del.repo, &["rev-list", "--parents", "-n", "1", &squash]);
    assert_eq!(
        parents.split_whitespace().count(),
        2,
        "a squash commit has one parent"
    );
    del.recover();
    del.merged();
    del.reviewer_reports("accept", json!([]));
    let (sub, settled) = del.settle("squash", "awaiting_disposition", "squash");
    let rec_id = sub["reconciliation_id"].as_str().unwrap().to_string();
    let landed = &settled["record"]["binding"]["pull_request"]["landed"]["commit"];
    assert_eq!(*landed, squash.as_str(), "squash");
    let original = settled["record"]["validation"].clone();

    let rem = del.land("NOTICE", "notice\n", "Add NOTICE");
    let mut git_cmd = crate::git_test_support::command();
    let ancestor = git_cmd
        .arg("-C")
        .arg(&del.repo)
        .args(["merge-base", "--is-ancestor", &del.head, &rem])
        .status()
        .unwrap();
    assert!(
        !ancestor.success(),
        "the squash remediation does not contain the pull request's head"
    );

    // The provider reports another landed commit before the run: refused
    // before the command runs.
    pull_request_is("MERGED", &del.head, &del.landing, Some(&rem));
    del.dispose_err(&rec_id, &cmd, &rem, "delivery changed", "squash");
    assert!(del.stored(&rec_id).remediation_checks.is_empty(), "squash");
    assert!(!del.completes(), "squash");

    // The provider's answer changes while the command runs: the check is kept
    // as evidence, but no disposition is recorded.
    std::fs::rename(&pr_json, &swapped).unwrap();
    del.merged();
    std::fs::write(&swap, "").unwrap();
    del.dispose_err(&rec_id, &cmd, &rem, "delivery changed", "squash");
    std::fs::remove_file(&swap).unwrap();
    let checked = del.stored(&rec_id);
    assert_eq!(checked.remediation_checks.len(), 1, "squash");
    assert!(checked.remediation_checks[0].run.passed, "squash");
    assert_eq!(
        checked.remediation_checks[0].landed_commit.as_deref(),
        Some(squash.as_str()),
        "squash"
    );
    assert!(checked.dispositions.is_empty(), "squash");

    // With the provider's answer restored, the passing check is reused.
    del.merged();
    let disposed = del
        .dispose(&rec_id, &cmd, &rem)
        .expect("remediation containing squash commit disposes");
    del.assert_disposed(&disposed, &original, &rem, 0, "squash");
    assert_eq!(
        disposed["record"]["remediation_checks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Completion binds the landed commit as the provider reports it now.
    pull_request_is("MERGED", &del.head, &del.landing, Some(&rem));
    assert!(!del.completes(), "squash");
    del.merged();
    assert!(del.completes(), "squash");
}

/// A command that fails as code at the merged head but cannot be judged at
/// the base is not an attributable head-only regression or a baseline
/// disposition candidate.
fn a_baseline_environment_failure_is_not_misreported_as_head_only() {
    let cmd = "grep -q fixed_by_hand src/f0.rs && exit 1 || orbit-baseline-environment-probe-14175";
    let del = recovered_delivery(&[cmd], "accept", json!([]));
    let (_sub, settled) = del.settle("base-env", "refused", "base-env");

    assert_val_contains(
        &settled["next_step"],
        "make the required check runnable at both revisions",
        "base-env",
    );
    let cmd_res = &settled["record"]["validation"]["commands"][0];
    assert_eq!(cmd_res["head"]["passed"], false, "base-env");
    assert_eq!(cmd_res["head"]["failure_kind"], "candidate");
    assert_eq!(cmd_res["baseline"]["passed"], false, "base-env");
    assert_eq!(cmd_res["baseline"]["failure_kind"], "environment");
    assert_eq!(settled["record"]["follow_up_task_id"], Value::Null);
    assert!(settled["record"]["dispositions"].is_null(), "base-env");
    assert!(!del.completes(), "base-env");
}

/// A canonical review pool refusal can be repaired through the operator tool.
fn a_canonical_review_pool_refusal_can_be_repaired_and_retried() {
    let req = "test -f src/f0.rs";
    let del = recovered_delivery(&[req], "accept", json!([]));

    let bad_cfg = owner_config_with_review_pool(&[req], &["gone"], &["sol", "gone"], Some("gone"));
    let unavailable = del.reconfigured(&bad_cfg);
    let refused = del
        .reconcile_on(&unavailable, json!({"action": "inspect"}))
        .expect("inspect unavailable crew");
    assert_eq!(refused["eligible"], false, "{refused:#}");
    assert!(
        refused["refusal"]
            .as_str()
            .is_some_and(|txt| !txt.is_empty()),
        "observable refusal: {refused:#}"
    );

    let repaired = del.reconfigured(&owner_config_with_review_pool(
        &[req],
        &["sol"],
        &["sol"],
        None,
    ));
    let retry = del.submit_on(&repaired, "canonical-review-retry");
    assert_eq!(
        retry["record"]["contract"]["review_crew"], "sol",
        "pool: {retry:#}"
    );
    assert_outcome(&del.run_on(&repaired, &retry), "accepted", "pool");
}

/// The validation commands and review crew are frozen when the operator
/// submits. A configuration edited before the run starts, or before a
/// resubmission, neither drops a requirement nor changes the reviewer; a
/// frozen crew that no longer resolves refuses with the new-request path.
fn a_reconciliation_runs_under_the_contract_frozen_at_submission() {
    let req = "test -f src/f0.rs";
    let del = recovered_delivery(&[req], "accept", json!([]));
    let sub = del.submit("frozen");
    let contract = &sub["record"]["contract"];
    assert_eq!(
        contract["required_commands"],
        json!([req]),
        "frozen: {contract:#}"
    );
    assert_eq!(contract["accepted_commands"], json!([req]), "frozen");
    assert_eq!(contract["commands_source"], "accepted_handoff", "frozen");
    assert_eq!(contract["review_crew"], "sol", "frozen");

    // After submission the owner requires a command this head fails and
    // reviews on another crew. The admitted run still validates and reviews
    // under the frozen contract.
    let edited = del.reconfigured(&owner_config(&["false"], "luna", &["sol", "luna"]));
    let replay = del.submit_on(&edited, "frozen");
    assert_eq!(replay["replayed"], true, "frozen: {replay:#}");
    assert_eq!(replay["record"]["contract"], *contract, "frozen");
    let settled = del.run_on(&edited, &sub);
    assert_outcome(&settled, "accepted", "frozen");
    let rec = &settled["record"];
    let raw_cmds = rec["validation"]["commands"].as_array().unwrap();
    let cmds: Vec<&str> = raw_cmds
        .iter()
        .map(|item| item["command"].as_str().unwrap())
        .collect();
    assert_eq!(cmds, [req], "frozen: {rec:#}");
    assert_eq!(rec["review"]["crew"], "sol", "frozen: {rec:#}");
    assert_eq!(rec["contract"], *contract, "frozen");

    // Only a new request key adopts the edited review crew; the delivery's
    // own captured obligations stay whatever the configuration now says.
    let inspected = del
        .reconcile_on(&edited, json!({"action": "inspect"}))
        .unwrap();
    assert_eq!(
        inspected["contract"]["required_commands"],
        json!([req]),
        "frozen"
    );
    assert_eq!(inspected["contract"]["commands_source"], "accepted_handoff");
    assert_eq!(inspected["contract"]["review_crew"], "luna", "frozen");

    // A frozen crew the owner no longer defines fails the attempt instead of
    // substituting the current crew. Resubmitting the key says how to go on,
    // and once the crew is restored a new attempt runs under the same
    // contract.
    let crew_gone = del.submit("crew-gone");
    assert_eq!(crew_gone["record"]["contract"]["review_crew"], "sol");
    let without_sol = del.reconfigured(&owner_config(&[req], "luna", &["luna"]));
    del.execute_on(&without_sol, crew_gone["run_id"].as_str().unwrap());
    let failed = del.status(crew_gone["reconciliation_id"].as_str().unwrap());
    assert!(failed["outcome"].is_null(), "frozen: {failed:#}");
    assert_eq!(failed["run_state"], "failed", "frozen: {failed:#}");
    assert!(failed["record"]["review"].is_null(), "frozen: {failed:#}");
    let blocked = del.submit_err(
        &without_sol,
        "crew-gone",
        "frozen when it was submitted",
        "frozen",
    );
    assert_contains(&blocked.to_string(), "new request key", "frozen");
    let restored = del.reconfigured(&owner_config(&["false"], "luna", &["sol", "luna"]));
    let retried = del.submit_on(&restored, "crew-gone");
    assert_eq!(retried["record"]["attempts"].as_array().unwrap().len(), 2);
    let settled = del.run_on(&restored, &retried);
    assert_outcome(&settled, "accepted", "frozen");
    assert_eq!(settled["record"]["review"]["crew"], "sol", "frozen");
    assert_eq!(
        settled["record"]["validation"]["commands"][0]["command"], req,
        "frozen"
    );
}

/// An accepted handoff always carries the owner's captured command list. An
/// explicitly empty one is a no-check acceptance, not a missing snapshot: the
/// reconciliation adopts the owner's configuration at submission as its own
/// contract, labelled so, and refuses when there is none to adopt.
fn an_explicit_no_check_acceptance_adopts_a_labelled_owner_contract() {
    let del = Delivery::handed_off(&[]);
    del.recover();
    del.merged();
    let unvalidatable = del.inspect();
    assert_eq!(unvalidatable["eligible"], false, "{unvalidatable:#}");
    assert_val_contains(
        &unvalidatable["refusal"],
        "required no validation command",
        "no-check",
    );
    del.submit_err(
        &del.owner,
        "nothing",
        "required_validation_commands",
        "no-check",
    );

    let req = "test -f src/f0.rs";
    let configured = del.reconfigured(&owner_config(&[req], "sol", &["sol"]));
    del.reviewer_reports("accept", json!([]));
    let sub = del.submit_on(&configured, "adopted");
    let contract = &sub["record"]["contract"];
    assert_eq!(contract["accepted_commands"], json!([]), "{contract:#}");
    assert_eq!(contract["required_commands"], json!([req]), "no-check");
    assert_eq!(
        contract["commands_source"], "owner_configuration_at_submission",
        "no-check"
    );
    let settled = del.run_on(&configured, &sub);
    assert_outcome(&settled, "accepted", "no-check");
    assert_eq!(settled["record"]["validation"]["complete"], true);
}

/// Evidence binds one observation: a head that changes after submission
/// refuses the run, and no run outside the governed submission can produce
/// a record.
fn a_reconciliation_refuses_a_changed_head_and_forged_runs() {
    let del = recovered_delivery(&["test -f src/f0.rs"], "accept", json!([]));
    let owner = &del.owner;

    // Ordinary submission cannot carry the reserved admission.
    let forged = json!({
        "task_id": del.task, "reconciliation_id": "rrc-forged",
        "review_reconciliation_admission": {
            "reconciliation_id": "rrc-forged", "attempt": 1, "authorized_by": "operator",
            "authorizer_provenance": "interactive", "authorized_at": "2026-10-05T06:50:00Z",
        },
    });
    assert_err_contains(
        submit_reconcile_run(owner, forged),
        "review_reconciliation_admission",
        "moved-head",
    );

    let sub = del.submit("moving-head");
    let rec_id = sub["reconciliation_id"].as_str().unwrap().to_string();

    // The pull request's head moves before the admitted run starts.
    git(
        &del.repo,
        &["checkout", "-q", &format!("orbit/{}", del.task)],
    );
    commit_file(
        &del.repo,
        "src/f0.rs",
        "fn work() { again() }\n",
        "Another fix",
    );
    let moved = rev(&del.repo, "HEAD");
    git(&del.repo, &["checkout", "-q", &del.landing]);
    pull_request_is("MERGED", &moved, &del.landing, Some(&del.merge));
    let settled = del.run(&sub);
    assert_outcome(&settled, "refused", "moved-head");
    assert!(settled["record"]["validation"].is_null(), "{settled:#}");

    // A run submitted without the admission cannot act on the record.
    let unadmitted_in = json!({"task_id": del.task, "reconciliation_id": rec_id});
    let unadmitted = submit_reconcile_run(owner, unadmitted_in).expect("ordinary run submitted");
    del.execute_on(owner, &unadmitted.run_id);
    assert_eq!(
        del.status(&rec_id)["record"],
        settled["record"],
        "moved-head"
    );
    del.refuses_completion("orbit task reconcile-review submit", "moved-head");
}

/// A claim recovered while its leaf was still running proves nothing about
/// that run, and a run the owner happens to hold under the same id is a
/// different run: completion refuses instead of substituting it.
fn a_same_named_owner_run_never_stands_in_for_a_follower_run() {
    let (pair, _drain, leaf, task) = running_leaf_pair(None);
    let owner = &pair.wire.owner;
    let operator = session(McpCapability::Operator);

    // A live claim fences the task, and its reason says how to recover it.
    let live = task::desktop_task_snapshot(owner, &task, &operator).unwrap();
    assert_completion_refusal(&live, "recover the claim", "same-run");

    let claim = review::distributed_claim_console(owner).unwrap()["claims"][0].clone();
    recover_claim(
        owner,
        claim["claim_id"].as_str().unwrap(),
        "running",
        "the follower went away",
    );

    // The owner's own job store gains a successful run with the leaf's id.
    let jobs = JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    );
    let local = jobs
        .insert_job_run(LEAF_JOB, 1, Utc::now(), None, None)
        .unwrap()
        .run_id;
    let store = owner.stored().sqlite_store().unwrap();
    let ws = owner.base().workspace_id().unwrap();
    store
        .with_transaction(|tx| {
            let sql = "UPDATE job_runs SET run_id = ?1 WHERE workspace_id = ?2 AND run_id = ?3";
            tx.connection()
                .execute(sql, [leaf.as_str(), ws.as_str(), local.as_str()])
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
    let snap = task::desktop_task_snapshot(owner, &task, &operator).unwrap();
    assert_completion_refusal(&snap, "recovered before the run handed off", "same-run");
    let shown = pair.owner_task(&task);
    let req = review_req(
        &task,
        &snap.revision,
        no_pr_verdict(&shown, &leaf),
        "substitute",
    );
    assert_err_contains(
        write_op(owner, req, McpCapability::Operator),
        "recovered before the run handed off",
        "same-run",
    );
    assert_eq!(pair.owner_status(&task), "review", "same-run");
}

/// A held leaf gives its claim back through the authenticated follower route.
/// Unlike operator recovery, that exact-bound terminal settlement proves the
/// execution stopped, without inventing a handoff or substituting a local run.
fn a_settled_follower_release_completes_on_current_review_evidence() {
    let (pair, drain, leaf, task) = running_leaf_pair(None);
    let owner = &pair.wire.owner;
    let operator = session(McpCapability::Operator);
    let claim_id = pair
        .admission(&leaf)
        .receipt
        .unwrap()
        .claim
        .unwrap()
        .claim_id;
    let hold = BaselineRedHold {
        base_ref: "main".into(),
        base_sha: "b".repeat(40),
        command: "make ci-lint".into(),
        run_id: leaf.clone(),
        selection: None,
        failures: Default::default(),
    };
    let ev = ClaimEvidence {
        summary: Some("The base failed its required check.".into()),
        baseline_red: Some(hold),
        ..Default::default()
    };
    pair.advance(
        &leaf,
        LocalPullMutation::Settle(Box::new(ClaimMutation::Release(ev))),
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
    let settlement = &distributed::leaf_settlements(owner.stored(), None, false).unwrap()[0];
    assert_eq!(settlement.kind, Some(ClaimSettlementKind::Release));
    assert_eq!(settlement.evidence, "baseline_red", "release");
    assert_eq!(settlement.last_event, "baseline_red_hold", "release");
    assert_eq!(settlement.leaf_run_id.as_deref(), Some(leaf.as_str()));
    assert_eq!(settlement.machine_id, FOLLOWER, "release");
    assert_eq!(pair.run_state(&leaf), JobRunState::Held, "release");
    let owner_jobs = JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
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
    let reg = TaskRegistryStore::open(&task_registry_path(&owner.base().global_root())).unwrap();
    let (ws, store) = (
        owner.base().workspace_id().unwrap(),
        owner.stored().sqlite_store().unwrap(),
    );
    let docs = CoordinatedWorkspaceBackends::workspace_coordinated_backends(reg, ws, store)
        .unwrap()
        .task
        .document;
    let orig = task::get_task(owner.stored(), &task).unwrap();
    let bind = |run_id, loc| {
        // A location is immutable while its run remains linked. Each hostile
        // fixture binding is established anew, rather than rewriting one.
        let clear = TaskDocumentUpdateParams {
            actor: "fixture".into(),
            job_run_id: Some(None),
            ..Default::default()
        };
        docs.update_task_document(&task, clear).unwrap();
        let set = TaskDocumentUpdateParams {
            actor: "fixture".into(),
            job_run_id: Some(run_id),
            job_run_machine: Some(loc),
            ..Default::default()
        };
        docs.update_task_document(&task, set).unwrap();
    };
    let mut wrong_host = orig.job_run_machine.clone().unwrap();
    wrong_host.machine_id = "hm_other_follower".into();
    let msg_unbound = "holds no claim bound to that run";
    let msg_unavail = "linked review run is unavailable";
    let hostile = [
        (Some(leaf.clone()), Some(wrong_host), msg_unbound),
        (
            Some("unbound-run".into()),
            orig.job_run_machine.clone(),
            msg_unbound,
        ),
        (Some(leaf.clone()), None, msg_unavail),
    ];
    for (run_id, loc, reason) in hostile {
        bind(run_id, loc);
        let refused = task::desktop_task_snapshot(owner, &task, &operator).unwrap();
        assert_completion_refusal(&refused, reason, "release");
    }
    bind(orig.job_run_id, orig.job_run_machine);
    let shown = pair.owner_task(&task);
    let snap = task::desktop_task_snapshot(owner, &task, &operator).unwrap();
    assert!(
        snap.actions.complete.enabled,
        "release: {:?}",
        snap.actions.complete
    );
    // Release evidence proves only stopped execution. It does not make a PR
    // reconciliation eligible without an accepted PR handoff.
    let rec = reconcile_as(
        owner,
        &task,
        McpCapability::Operator,
        json!({"action": "inspect"}),
    )
    .unwrap();
    assert_eq!(rec["eligible"], false, "{rec:#}");

    let current = no_pr_verdict(&shown, &leaf);
    let cases = [
        ("stale-run", "run", "reviewed run binding changed"),
        ("stale-head", "head", "linked PR head changed"),
        (
            "missing-evidence",
            "evidence",
            "review evidence must reference current",
        ),
    ];
    for (req_id, kind, reason) in cases {
        let mut altered = current.clone();
        match kind {
            "run" => altered.expected_run_id = Some("other-run".into()),
            "head" => altered.expected_head = Some("a".repeat(40)),
            _ => altered.evidence = vec!["missing-artifact".into()],
        }
        let req = review_req(&task, &snap.revision, altered, req_id);
        assert_err_contains(
            write_op(owner, req, McpCapability::Operator),
            reason,
            "release",
        );
        assert_eq!(pair.owner_status(&task), "review", "release");
    }
    let agent_req = review_req(&task, &snap.revision, current.clone(), "agent-release");
    assert!(
        write_op(owner, agent_req, McpCapability::Agent).is_err(),
        "release: an agent session cannot complete"
    );
    crate::external_merge_fixture::land_commit_naming(owner, &task);
    let done_req = review_req(&task, &snap.revision, current, "complete-release");
    let done = write_op(owner, done_req, McpCapability::Operator)
        .expect("exact terminal release permits completion");
    assert_eq!(done.snapshot.task.status, TaskStatus::Done, "release");
    let completed = pair.owner_task(&task);
    assert_follower_run_identity(&completed, &leaf, "release");
    assert!(owner_jobs.get_job_run(&leaf).unwrap().is_none(), "release");
    let kind = distributed::leaf_settlements(owner.stored(), None, false).unwrap()[0].kind;
    assert_eq!(kind, Some(ClaimSettlementKind::Release), "release");
}

/// Deferred required coverage (exit 0 with a `DEFERRED:` notice) is
/// inconclusive at head, base, and remediation — including when reading a
/// legacy persisted contradictory row (`outcome: accepted`, `passed: true`,
/// `failure_kind: environment`). Fixing a transient environment failure lets
/// an operator retry the same remediation commit while preserving the earlier
/// inconclusive attempt.
fn deferred_coverage_is_inconclusive_and_environment_remediation_retries() {
    // 1. Deferred required coverage at the merged head refuses reconciliation.
    let defer_head = bin_script(
        "reconcile-defer-head",
        "#!/bin/sh\necho 'DEFERRED: bwrap unavailable: head_check'\nexit 0\n",
    );
    let del = Delivery::handed_off(&[&defer_head]);
    del.recover();
    del.merged();
    del.reviewer_reports("accept", json!([]));
    let (_sub, settled) = del.settle("defer-head", "refused", "defer-head");
    let head_run = &settled["record"]["validation"]["commands"][0]["head"];
    assert_eq!(head_run["passed"], false, "defer-head: {head_run}");
    assert_eq!(head_run["exit_code"], 0, "defer-head: {head_run}");
    assert_eq!(
        head_run["failure_kind"], "environment",
        "defer-head: {head_run}"
    );
    assert_eq!(settled["record"]["validation"]["complete"], false);
    assert!(!del.completes(), "defer-head");

    // A legacy contradictory row (`outcome: accepted`, `passed: true`,
    // `failure_kind: environment`) must not authorize completion.
    let rec_id = settled["reconciliation_id"].as_str().unwrap().to_string();
    let mut legacy: Value = serde_json::from_str(&del.reconciliation_row(&rec_id)).unwrap();
    legacy["outcome"] = json!({"kind": "accepted"});
    legacy["validation"]["complete"] = json!(true);
    legacy["validation"]["commands"][0]["head"]["passed"] = json!(true);
    legacy["validation"]["commands"][0]["head"]["exit_code"] = json!(0);
    legacy["validation"]["commands"][0]["head"]["failure_kind"] = json!("environment");
    del.set_reconciliation_row(&rec_id, &legacy.to_string());
    assert!(
        !del.stored(&rec_id).accepts_completion(),
        "legacy contradictory accepted row must not satisfy completion"
    );
    assert!(!del.completes(), "legacy contradictory accepted row");

    // 2. Candidate failure at head + deferred exit-0 at base is inconclusive
    //    at base (never misreported as passing on base).
    let defer_base = bin_script(
        "reconcile-defer-base",
        "#!/bin/sh\nif grep -q fixed_by_hand src/f0.rs; then exit 1; fi\n\
         echo 'DEFERRED: bwrap unavailable: base_check'\nexit 0\n",
    );
    let del_base = Delivery::handed_off(&[&defer_base]);
    del_base.recover();
    del_base.merged();
    del_base.reviewer_reports("accept", json!([]));
    let (_sub, settled_base) = del_base.settle("defer-base", "refused", "defer-base");
    let base_reason = settled_base["record"]["outcome"]["reason"]
        .as_str()
        .unwrap_or_default();
    assert_contains(base_reason, "base run did not establish", "defer-base");
    assert!(
        settled_base["record"]["follow_up_task_id"].is_null(),
        "inconclusive base must not file a head-only regression follow-up"
    );
    let base_run = &settled_base["record"]["validation"]["commands"][0]["baseline"];
    assert_eq!(base_run["passed"], false, "defer-base: {base_run}");
    assert_eq!(
        base_run["failure_kind"], "environment",
        "defer-base: {base_run}"
    );

    // 3. Deferred remediation is refused and retained; fixing the environment
    //    permits retrying the same remediation commit and preserves both rows.
    let defer_flag = home().join("remediation-defer-flag");
    std::fs::write(&defer_flag, "defer\n").unwrap();
    let rem_cmd = bin_script(
        "reconcile-rem-retry",
        &format!(
            "#!/bin/sh\nif [ ! -f NOTICE ]; then exit 1; fi\n\
             if [ -f '{}' ]; then echo 'DEFERRED: bwrap unavailable: rem_check'; exit 0; fi\n\
             exit 0\n",
            defer_flag.display()
        ),
    );
    let del_rem = Delivery::handed_off(&[&rem_cmd]);
    del_rem.recover();
    del_rem.merged();
    del_rem.reviewer_reports("accept", json!([]));
    let (sub_rem, waiting) = del_rem.settle("rem-retry", "awaiting_disposition", "rem-retry");
    let rem_rec_id = sub_rem["reconciliation_id"].as_str().unwrap().to_string();
    let orig_validation = waiting["record"]["validation"].clone();
    let rem_commit = del_rem.land("NOTICE", "notice\n", "Fix baseline check");

    del_rem.dispose_err(
        &rem_rec_id,
        &rem_cmd,
        &rem_commit,
        "did not pass at remediation",
        "deferred remediation refused",
    );
    let after_first = del_rem.status(&rem_rec_id);
    assert_outcome(&after_first, "awaiting_disposition", "deferred remediation");
    assert_eq!(
        after_first["record"]["remediation_checks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        after_first["record"]["remediation_checks"][0]["run"]["passed"],
        false
    );
    assert_eq!(
        after_first["record"]["remediation_checks"][0]["run"]["failure_kind"],
        "environment"
    );
    assert!(!del_rem.completes(), "deferred remediation cannot complete");

    // Clear the transient environment deferral and retry the exact same commit.
    std::fs::remove_file(&defer_flag).unwrap();
    let disposed = del_rem
        .dispose(&rem_rec_id, &rem_cmd, &rem_commit)
        .expect("retrying same remediation commit after environment fix succeeds");
    assert_eq!(
        disposed["record"]["remediation_checks"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "earlier inconclusive attempt is retained beside the passing retry"
    );
    assert_eq!(
        disposed["record"]["remediation_checks"][0]["run"]["passed"],
        false
    );
    assert_eq!(
        disposed["record"]["remediation_checks"][0]["run"]["failure_kind"],
        "environment"
    );
    del_rem.assert_disposed(&disposed, &orig_validation, &rem_commit, 1, "rem-retry");
}

/// Replaying after an interrupted reconciliation settlement (outcome stored
/// before task comment and/or settled audit finished) writes exactly one
/// settlement comment and one settled audit event without duplicating the
/// decision or follow-up task.
fn replaying_after_interrupted_settlement_records_one_comment_and_audit() {
    let pass_cmd = bin_script("reconcile-interrupted-pass", "#!/bin/sh\nexit 0\n");
    let del = Delivery::handed_off(&[&pass_cmd]);
    del.recover();
    del.merged();
    del.reviewer_reports("accept", json!([]));
    let (sub, settled) = del.settle("interrupted-settle", "accepted", "interrupted-settle");
    let rec_id = sub["reconciliation_id"].as_str().unwrap().to_string();
    let run_id = sub["run_id"].as_str().unwrap().to_string();
    let task_id = del.task.clone();

    let count_comments = || {
        let prefix = format!("Review reconciliation {rec_id} of merged head ");
        task::get_task_comments(del.owner.stored(), &del.task)
            .unwrap()
            .into_iter()
            .filter(|comment| comment.message.starts_with(&prefix))
            .count()
    };
    let count_settled_audits = || {
        audit::list_audit_events(
            del.owner.stored(),
            None,
            Some("review.reconciliation".into()),
            None,
            None,
            200,
        )
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.arguments_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .is_some_and(|args| {
                    args["event"] == "settled" && args["reconciliation_id"] == rec_id
                })
        })
        .count()
    };
    assert_eq!(count_comments(), 1, "initial settlement writes one comment");
    assert_eq!(
        count_settled_audits(),
        1,
        "initial settlement writes one settled audit"
    );

    // Simulate interruption before audit was written (comment already exists):
    // delete the settled audit row from the test DB and replay same-key submit.
    {
        let conn = del.db();
        conn.execute(
            "DELETE FROM audit_events WHERE tool_name = 'review.reconciliation' \
             AND arguments_json LIKE '%\"event\":\"settled\"%'",
            [],
        )
        .unwrap();
    }
    assert_eq!(count_comments(), 1);
    assert_eq!(count_settled_audits(), 0);

    let replayed = del.submit("interrupted-settle");
    assert_eq!(replayed["replayed"], true);
    assert_eq!(
        count_comments(),
        1,
        "replay finishes missing audit without duplicating comment"
    );
    assert_eq!(
        count_settled_audits(),
        1,
        "replay writes the missing settled audit"
    );

    // Simulate interruption before BOTH comment and audit were written:
    // remove both from the isolated fixture, then replay `review_reconciliation_settle`.
    let interrupt_before_both = || {
        del.db()
            .execute(
                "DELETE FROM audit_events WHERE tool_name = 'review.reconciliation' \
                 AND arguments_json LIKE '%\"event\":\"settled\"%'",
                [],
            )
            .unwrap();
        let reg =
            TaskRegistryStore::open(&task_registry_path(&del.owner.base().global_root())).unwrap();
        let comments_path = reg
            .canonical_task_bundle_path(&del.ws(), &del.task)
            .unwrap()
            .join("comments.jsonl");
        let settled = format!("Review reconciliation {rec_id} of merged head ");
        let kept: String = std::fs::read_to_string(&comments_path)
            .unwrap()
            .lines()
            .filter(|line| !line.contains(&settled))
            .map(|line| format!("{line}\n"))
            .collect();
        std::fs::write(&comments_path, kept).unwrap();
        assert_eq!(count_comments(), 0);
        assert_eq!(count_settled_audits(), 0);
    };
    interrupt_before_both();

    let step_replay = replay_settle(&del.owner, &rec_id, &del.task, &run_id)
        .expect("replaying settle finishes missing comment and audit");
    assert_eq!(step_replay["outcome"], settled["record"]["outcome"]);
    assert_eq!(count_comments(), 1, "settle replay writes one comment");
    assert_eq!(
        count_settled_audits(),
        1,
        "settle replay writes one settled audit"
    );

    // A second replay produces no duplicates.
    let again = del.submit("interrupted-settle");
    assert_eq!(again["replayed"], true);
    assert_eq!(count_comments(), 1, "second replay adds no comment");
    assert_eq!(
        count_settled_audits(),
        1,
        "second replay adds no settled audit"
    );

    // Two replays at once, each over its own runtime as two processes are, one
    // per entry point. Each pauses where its first task write starts, so both
    // have begun before either writes.
    interrupt_before_both();
    let (global_root, repo) = (del.owner.base().global_root(), del.repo.clone());
    let start = std::sync::Barrier::new(2);
    let replay_at_once = |replay: &dyn Fn(&Run)| {
        let owner = open_owner(&global_root, &repo);
        start.wait();
        orbit_store::test_support::with_task_commit_write_hold(
            std::time::Duration::from_secs(2),
            || replay(&owner),
        );
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            replay_at_once(&|owner| {
                let input = json!({"action": "submit", "request_key": "interrupted-settle"});
                let replayed = reconcile_as(owner, &task_id, McpCapability::Operator, input)
                    .expect("same-key submission replays");
                assert_eq!(replayed["replayed"], true);
            });
        });
        scope.spawn(|| {
            replay_at_once(&|owner| {
                replay_settle(owner, &rec_id, &task_id, &run_id).expect("settle step replays");
            });
        });
    });
    assert_eq!(count_comments(), 1, "concurrent replays write one comment");
    assert_eq!(
        count_settled_audits(),
        1,
        "concurrent replays write one settled audit"
    );
}

/// Run the settle step again for the settled reconciliation `rec_id`.
fn replay_settle(
    owner: &Run,
    rec_id: &str,
    task_id: &str,
    run_id: &str,
) -> Result<Value, orbit_engine::DispatchError> {
    orbit_engine::Dispatch::run_deterministic(
        &EngineHost::new(owner),
        "review_reconciliation_settle",
        &json!({}),
        &json!({"reconciliation_id": rec_id, "task_id": task_id}),
        ToolContext {
            reservation_owner: Some(orbit_tools::ReservationOwnerContext {
                owner_run_id: run_id.to_string(),
                owner_metadata: None,
            }),
            ..ToolContext::default()
        },
    )
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_follower_handoff_records_its_pull_request_once_scenarios,
    a_follower_handoff_records_its_pull_request_once,
    an_owner_repairs_a_legacy_missing_handoff_pr_ref_once,
    a_completed_pr_read_survives_a_delayed_waiter
);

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
    a_baseline_environment_failure_is_not_misreported_as_head_only,
    deferred_coverage_is_inconclusive_and_environment_remediation_retries,
    replaying_after_interrupted_settlement_records_one_comment_and_audit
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
