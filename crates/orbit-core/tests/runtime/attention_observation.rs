//! Attention is observational: a pending task-commit journal must survive
//! an `orbit.attention` query untouched and be reported as degraded, while
//! an ordinary operational metadata read still recovers it.

mod parked_lock;
mod stalled_review;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_engine::activity_job::load_job_asset;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, RunLifecycle, TaskAutomationUpdate, V2AuditWriter, execute_job_with_resume,
};
use orbit_store::contract::{
    AdmissionRunContext, ClaimInspection, ClaimRun, ExecutionClaim, ExecutionClaimPhase,
    ExecutionLocation, FrictionAddParams, JobRunStepParams, LeafObservation, LocalPullAdmission,
    LocalPullPhase, PullDestination,
};
use orbit_tools::ToolContext;
use orbit_types::record::FrictionStatus;
use orbit_types::task::{CANDIDATE_DISCARDED_EVENT, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::tool::{
    ATTENTION_REASON_FULL_MAX_CHARS, ATTENTION_REASON_MAX_CHARS, AttentionItem, McpCapability,
    ToolSessionContext,
};
use orbit_types::workflow::PipelineState;
use orbit_types::workflow::activity_job::{JobV2, ScriptOutputSet};
use orbit_types::workflow::{
    AgentBlocker, COMPLETION_HELD_EVENT, ChildDispatch, CompletionHold, CompletionHoldField,
    JobRunState, JobTargetType, UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, mpsc};

use crate::external_merge_fixture::{Authority, Fixture, partial_criterion_report};
use crate::task_external_merge::{LANDS_ON_BASE, merge_outside_at};

const ATTENTION_HOST: &str = "attention-host";

const CONFIG: &str = "[workflow]\ndefault_crew = \"sol\"\n\n\
     [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [crews.dk]\nkind = \"human\"\ndescription = \"Operator work\"\n";

const LOCAL_DELIVERY_CODE: &str = "delivery_source_repair_decision";

const CURRENT_HOLD_RULE: &str = "orbit-security-paths";

const FOLLOWER_HOLD_RUN: &str = "jrun-follower-hold";

const OPEN_HANDOFF_RUN: &str = "open-handoff";

struct PausingHost {
    runtime: Run,
    pause_step: String,
    entered: mpsc::Sender<()>,
    release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl_test_host! { impl RuntimeHostRunSettings for PausingHost {} }

impl_test_host! { impl HostEnvironment for PausingHost {} }

impl_test_host! { impl ReviewGate for PausingHost {} }

impl_test_host! { impl RunLifecycle for PausingHost {} }

impl_test_host! {
    impl Recovery for PausingHost {
        fn checkpoint_step(
            &self,
            run_id: &str,
            step_index: u32,
            step_id: &str,
            output: &Value,
            compound_outputs: &BTreeMap<String, Value>,
            script_outputs: &BTreeMap<String, ScriptOutputSet>,
        ) -> Result<(), DispatchError> {
            orbit_engine::Recovery::checkpoint_step(
                &orbit_core::test_support::EngineHost::new(&self.runtime),
                run_id,
                step_index,
                step_id,
                output,
                compound_outputs,
                script_outputs,
            )
        }
    }
}

impl_test_host! {
    impl Dispatch for PausingHost {
        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            input: &Value,
            _tool_context: ToolContext,
        ) -> Result<Value, DispatchError> {
            assert_eq!(action, "probe");
            let label = input["label"].as_str().unwrap_or_default();
            if label == self.pause_step {
                let _ = self.entered.send(());
                if let Some(rx) = self.release.lock().unwrap().take() { let _ = rx.recv(); }
            }
            Ok(json!({ "probed": label }))
        }
    }
}

struct StaleBaseFx {
    _root: tempfile::TempDir,
    runtime: Run,
    repo: PathBuf,
    base: String,
    local: String,
    remote: String,
    now: DateTime<Utc>,
}

impl StaleBaseFx {
    fn new() -> Self {
        let (root, runtime) = attention_runtime();
        let repo = root.path().join("repo");
        let (base, local, remote) = setup_diverged_owner_base(&repo);
        Self {
            _root: root,
            runtime,
            repo,
            base,
            local,
            remote,
            now: Utc::now() - Duration::minutes(10),
        }
    }

    fn git(&self, args: &[&str]) -> String {
        run_git(&self.repo, args)
    }

    fn reset(&self, sha: &str) {
        self.git(&["reset", "--hard", sha]);
    }

    fn dirty(&self, text: &str) {
        std::fs::write(self.repo.join("tracked.txt"), text).unwrap();
    }

    fn query(&self) -> Value {
        op_kind(&self.runtime, "delivery_stale_base")
    }

    fn at(&self, secs: i64) -> DateTime<Utc> {
        self.now + Duration::seconds(secs)
    }

    fn ok(&self, branch: &str, secs: i64) -> String {
        self.local_run(branch, secs, None)
    }

    /// Production live shape of a later delivery whose setup was admitted:
    /// the checkpoint records the worktree step in pipeline state, and no
    /// Activity step row exists while the run is live.
    fn admitted_later_run(&self, secs: i64) -> String {
        let inp = sync_in("agent-main", "local");
        let run_id = seed_job_run(
            &self.runtime,
            "task_local_pipeline",
            self.at(secs),
            Some(inp.clone()),
            None,
        );
        let mut st = PipelineState::new(run_id.clone(), "task_local_pipeline".into(), inp);
        let out = json!({"workspace_path": self.repo.to_str().unwrap()});
        st.record_step(0, JobRunState::Success, Some(out.clone()), None);
        st.record_pipeline_output("worktree", out);
        self.runtime
            .stored()
            .stores()
            .jobs()
            .write_run_state(&run_id, &st)
            .unwrap();
        run_id
    }

    fn hold(&self, branch: &str, secs: i64) -> String {
        let msg = self.msg(&self.repo, branch, &self.local);
        self.local_run(branch, secs, Some(msg))
    }

    fn msg(&self, dir: &Path, branch: &str, local: &str) -> String {
        let (d, rem) = (dir.display(), &self.remote);
        format!(
            "worktree setup refusing stale base: owner checkout '{d}' holds '{branch}' at {local}, and origin/{branch} is at {rem}; the checkout has diverged"
        )
    }

    fn local_run(&self, branch: &str, secs: i64, err: Option<String>) -> String {
        self.rec("task_local_pipeline", sync_in(branch, "local"), secs, err)
    }

    fn rec(&self, job: &str, inp: Value, secs: i64, err: Option<String>) -> String {
        record_setup(&self.runtime, job, inp, [self.at(secs); 4], err)
    }

    fn rec_series(&self, specs: &[(&str, Value)]) {
        for (i, (job, inp)) in specs.iter().enumerate() {
            let t = [self.now + Duration::seconds((i + 1) as i64); 4];
            record_setup(&self.runtime, job, inp.clone(), t, None);
        }
    }

    fn assert_hold(&self, branch: &str, ctx: &str) -> Value {
        let r = self.query();
        let item = one_item(&r, ctx);
        assert_eq!(item["detail"]["base"], branch, "{ctx}: {r}");
        assert_eq!(item["detail"]["ahead"], 1, "{ctx}: {r}");
        assert_eq!(item["detail"]["behind"], 1, "{ctx}: {r}");
        r
    }

    fn assert_cleared(&self, ctx: &str) {
        empty(&self.query()["items"], ctx);
    }

    fn setup_crowded_release(&self, count: usize, prefix: &str) {
        self.git(&["checkout", "-b", "release", &self.base]);
        self.git(&["commit", "--allow-empty", "-m", "release local [ORB-298]"]);
        let rel_local = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/remotes/origin/release", &self.remote]);
        self.git(&["checkout", "agent-main"]);
        self.local_run(
            "release",
            0,
            Some(self.msg(&self.repo, "release", &rel_local)),
        );
        let (mut db, ws) = (
            open_db(&self.runtime),
            self.runtime.base().workspace_id().unwrap(),
        );
        let tx = db.transaction().unwrap();
        let (inp, msg) = (
            sync_in("agent-main", "local").to_string(),
            self.msg(&self.repo, "agent-main", &self.local),
        );
        for i in 0..count {
            let ts = (self.at(1) + Duration::milliseconds(i as i64)).to_rfc3339();
            let id = format!("{prefix}-{i:04}");
            raw_run(&tx, &ws, (&id, "task_local_pipeline", "held"), &ts, &inp);
            raw_step(
                &tx,
                &ws,
                &id,
                (0, "job", "task_local_pipeline", "held"),
                &ts,
                Some(("delivery_stale_branch", &msg)),
            );
        }
        tx.commit().unwrap();
        self.ok("agent-main", 300);
    }
}

fn base_runtime() -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let (global, orbit) = (
        root.path().join("home/.orbit"),
        root.path().join("repo/.orbit"),
    );
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    (
        root,
        orbit_core::composition::from_roots(&global, &orbit).unwrap(),
    )
}

fn attention_runtime() -> (tempfile::TempDir, Run) {
    let (root, rt) = base_runtime();
    (
        root,
        orbit_core::runtime::with_automation_machine_identity(rt, Some(ATTENTION_HOST.into())),
    )
}

fn replica_rt(rt: Run) -> Run {
    orbit_core::runtime::with_coordination_write_owner(rt, Some("hm_owner".into()))
}

fn open_db(rt: &Run) -> rusqlite::Connection {
    rusqlite::Connection::open(rt.base().global_root().join("orbit.db")).unwrap()
}

fn session(cap: McpCapability) -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [cap].into(),
        ..Default::default()
    }
}

fn call(rt: &Run, input: Value, sess: &ToolSessionContext) -> Value {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        rt,
        "orbit.attention",
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        sess.clone(),
    )
    .map(|o| o.value)
    .unwrap_or_else(|e| panic!("attention call failed: {e}"))
}

fn op_kind(rt: &Run, kind: &str) -> Value {
    call(rt, json!({"kind": kind}), &session(McpCapability::Operator))
}

fn one_item<'a>(r: &'a Value, ctx: &str) -> &'a Value {
    let items = r["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{ctx}: {r}");
    &items[0]
}

fn empty(arr: &Value, ctx: &str) {
    assert!(arr.as_array().unwrap().is_empty(), "{ctx}: {arr}");
}

fn has(v: &Value, sub: &str) {
    assert!(
        v.as_str().is_some_and(|s| s.contains(sub)),
        "missing {sub:?} in {v}"
    );
}

fn unavail<'a>(r: &'a Value, kind: Option<&str>, ctx: &str) -> &'a Value {
    let d = r["degraded"].as_array().unwrap();
    assert_eq!(d.len(), 1, "{ctx}: {r}");
    if let Some(k) = kind {
        assert_eq!(d[0]["kind"], k, "{ctx}: {r}");
    }
    assert_eq!(d[0]["code"], "source_unavailable", "{ctx}: {r}");
    &d[0]
}

fn counters() -> (u64, u64) {
    (
        orbit_core::test_support::job_run_full_step_reads(),
        orbit_core::test_support::job_run_rows_hydrated(),
    )
}

fn qdelta(before: (u64, u64), steps: u64, rows: Option<u64>, ctx: &str) -> u64 {
    let (s, r) = counters();
    assert_eq!(s - before.0, steps, "{ctx}");
    let delta = r - before.1;
    if let Some(exp) = rows {
        assert_eq!(delta, exp, "{ctx}");
    }
    delta
}

fn journal_state(rt: &Run, journal_id: &str) -> Option<String> {
    open_db(rt)
        .query_row(
            "SELECT state FROM task_commit_journal WHERE journal_id = ?1",
            [journal_id],
            |r| r.get(0),
        )
        .ok()
}

fn insert_pending_journal_at(db: &Path, ws_id: &str, journal_id: &str, task_id: &str) {
    rusqlite::Connection::open(db)
        .unwrap()
        .execute(
            "INSERT INTO task_commit_journal (journal_id, workspace_id, task_id, state, intent_json, created_at) VALUES (?1, ?2, ?3, 'prepared', '{}', ?4)",
            rusqlite::params![journal_id, ws_id, task_id, Utc::now().to_rfc3339()],
        )
        .unwrap();
}

fn check_pending_journal(rt: &Run, title: &str, jid: &str, observe: impl FnOnce(&Run)) {
    let tid = add_named_task(rt, title, TaskStatus::Backlog);
    insert_pending_journal_at(
        &rt.base().global_root().join("orbit.db"),
        &rt.base().workspace_id().unwrap(),
        jid,
        &tid,
    );
    assert_eq!(journal_state(rt, jid).as_deref(), Some("prepared"));
    let before = task::observe_task_metadata(rt.stored()).unwrap();
    assert!(
        task::inspect_execution_claims(rt.stored()).is_err(),
        "the pending journal makes claim inspection unavailable"
    );

    observe(rt);

    assert_eq!(
        journal_state(rt, jid).as_deref(),
        Some("prepared"),
        "attention must not abort or replay the pending commit"
    );
    assert_eq!(task::observe_task_metadata(rt.stored()).unwrap(), before);
    assert!(
        task::inspect_execution_claims(rt.stored()).is_err(),
        "attention left the pending commit for an ordinary read"
    );

    task::list_task_metadata(rt.stored()).unwrap();
    assert_eq!(
        journal_state(rt, jid).as_deref(),
        Some("aborted"),
        "an ordinary metadata read aborts the prepared journal row"
    );
    assert!(task::inspect_execution_claims(rt.stored()).is_ok());
}

fn degraded_kinds(r: &Value) -> Vec<String> {
    r["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap_or_default().into())
        .collect()
}

fn add_named_task(rt: &Run, title: &str, status: TaskStatus) -> String {
    add_task_with(rt, title, status, &[], &[])
}

fn add_task_with(
    rt: &Run,
    title: &str,
    status: TaskStatus,
    tags: &[&str],
    deps: &[&str],
) -> String {
    let params = TaskAddParams {
        title: title.into(),
        description: "Fixture task.".into(),
        acceptance_criteria: vec!["Fixture task is observable.".into()],
        status: Some(status),
        tags: tags.iter().map(|&s| s.into()).collect(),
        dependencies: deps.iter().map(|&s| s.into()).collect(),
        ..Default::default()
    };
    task::add_task(rt, params).unwrap().id
}

fn add_proposed_warning(rt: &Run, title: &str, tags: &[&str], deps: &[&str], a: Value) -> String {
    let id = add_task_with(rt, title, TaskStatus::Proposed, tags, deps);
    let comment = format!(
        "operation_id={}\n{}",
        "a".repeat(64),
        json!({"assessment": a})
    );
    task::update_task_as_human(
        rt,
        &id,
        TaskUpdateParams {
            comment: Some(comment),
            ..Default::default()
        },
        "task-pilot".into(),
    )
    .unwrap();
    id
}

fn settle_task(rt: &Run, id: &str) {
    let params = TaskUpdateParams {
        status: Some(TaskStatus::Done),
        execution_summary: Some("Landed through a later run.".into()),
        ..Default::default()
    };
    task::update_task_with_identity(rt, id, params, Some("codex".into()), None).unwrap();
}

fn seed_job_run(
    rt: &Run,
    job_id: &str,
    at: DateTime<Utc>,
    input: Option<Value>,
    final_state: Option<JobRunState>,
) -> String {
    let jobs = rt.stored().stores().jobs();
    let run = jobs.insert_job_run(job_id, 1, at, input, None).unwrap();
    jobs.mark_job_run_running(&run.run_id, at, std::process::id())
        .unwrap();
    if let Some(state) = final_state {
        jobs.finalize_job_run(&run.run_id, state, at, None).unwrap();
    }
    run.run_id
}

fn record_step(
    rt: &Run,
    run_id: &str,
    step: (usize, &str, JobRunState),
    times: (DateTime<Utc>, DateTime<Utc>),
    err: Option<(&str, String)>,
    resp: Option<Value>,
) {
    record_typed_step(rt, run_id, JobTargetType::Activity, step, times, err, resp);
}

fn record_typed_step(
    rt: &Run,
    run_id: &str,
    target_type: JobTargetType,
    step: (usize, &str, JobRunState),
    times: (DateTime<Utc>, DateTime<Utc>),
    err: Option<(&str, String)>,
    resp: Option<Value>,
) {
    let (error_code, error_message) = err.map_or((None, None), |(c, m)| (Some(c.into()), Some(m)));
    let params = JobRunStepParams {
        lock_wait_ms: None,
        step_index: step.0,
        target_type,
        target_id: step.1.into(),
        started_at: times.0,
        finished_at: times.1,
        duration_ms: Some(1),
        exit_code: None,
        agent_response_json: resp,
        state: step.2,
        error_code,
        error_message,
    };
    rt.stored()
        .stores()
        .jobs()
        .complete_job_run_step(run_id, &params)
        .unwrap();
}

fn fail_run(rt: &Run, task_id: Option<&str>) -> String {
    seed_job_run(
        rt,
        "task_pr_pipeline",
        Utc::now(),
        task_id.map(|id| json!({"task_id": id})),
        Some(JobRunState::Failed),
    )
}

fn fail_task_run(rt: &Run, title: &str, status: TaskStatus) -> (String, String) {
    let task = add_named_task(rt, title, status);
    let run_id = fail_run(rt, Some(&task));
    (task, run_id)
}

fn run_item<'a>(r: &'a Value, run_id: &str) -> &'a Value {
    r["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["refs"]["run_id"] == run_id)
        .unwrap_or_else(|| panic!("missing run {run_id} in {r}"))
}

fn assert_run_failed_claim(item: &Value, held: bool, leaf: bool, severity: &str) {
    assert_eq!(item["kind"], "run_failed", "{item}");
    assert_eq!(item["detail"]["held_claim"], json!(held), "{item}");
    assert_eq!(item["detail"]["claimed_leaf"], json!(leaf), "{item}");
    assert_eq!(item["severity"], severity, "{item}");
    if leaf {
        assert_eq!(item["next"]["input"]["action"], "show", "{item}");
    }
}

fn run_failed_degraded(r: &Value) -> Vec<&Value> {
    r["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "run_failed")
        .collect()
}

fn parent_run_ctx(run_id: &str) -> AdmissionRunContext {
    AdmissionRunContext {
        run_id: format!("parent-{run_id}"),
        job_name: "workspace_auto_pipeline".into(),
        machine_name: None,
    }
}

pub(crate) fn seed_bound_claim(
    rt: &Run,
    task_id: &str,
    run_id: &str,
    phase: ExecutionClaimPhase,
    machine_id: &str,
) {
    let now = Utc::now().to_rfc3339();
    let claim = ExecutionClaim {
        claim_id: format!("claim-{run_id}"),
        task_id: task_id.into(),
        request_id: format!("request-{run_id}"),
        executed_on: ExecutionLocation {
            machine_id: machine_id.into(),
            machine_name: None,
        },
        run_context: parent_run_ctx(run_id),
        footprint: Vec::new(),
        reservation_id: format!("reservation-{run_id}"),
        reservation_expires_at: (Utc::now() + Duration::minutes(30)).to_rfc3339(),
        phase,
        repair: None,
    };
    let inspection = ClaimInspection {
        claim: claim.clone(),
        bound_run: Some(ClaimRun {
            machine_id: machine_id.into(),
            run_id: run_id.into(),
        }),
        created_at: now.clone(),
        updated_at: now.clone(),
        last_event: "claim_failed".into(),
        age_seconds: Some(1),
        unresolved_merge_intent: None,
        landing_invalidated: false,
        release: None,
        preserved_candidate: None,
        settlement: None,
        steering: None,
        leaf_run_evidence: None,
        late_leaf_effort: None,
        late_leaf_model: None,
        leaf_observation: None,
        leaf_invocations: None,
    };
    let (conn, ws_id) = (open_db(rt), rt.base().workspace_id().unwrap());
    let sql = "INSERT INTO task_coordination_rows (workspace_id, kind, row_id, payload_json, \
               journal_id, created_at) VALUES (?1, ?2, ?3, ?4, 'fixture', ?5)";
    for (kind, payload) in [
        (
            "distributed-execution-claim-v1",
            serde_json::to_string(&claim).unwrap(),
        ),
        (
            "distributed-claim-lifecycle-v1",
            serde_json::to_string(&inspection).unwrap(),
        ),
    ] {
        conn.execute(
            sql,
            rusqlite::params![ws_id, kind, claim.claim_id, payload, now],
        )
        .unwrap();
    }
}

pub(crate) fn seed_local_pull(rt: &Run, run_id: &str, phase: LocalPullPhase, req_id: &str) {
    let dest = PullDestination {
        owner_machine_id: "owner-m".into(),
        owner_workspace_id: "owner-ws".into(),
        selector: "owner-m/owner-ws".into(),
        execution_machine_id: "exec-m".into(),
    };
    let req = crate::admission_test_support::admission_request(
        req_id.into(),
        parent_run_ctx(run_id),
        crate::admission_test_support::admission_ship_contract(),
    );
    let admission = LocalPullAdmission {
        destination: dest,
        request: req,
        receipt: None,
        leaf_run_id: Some(run_id.into()),
        phase,
        settlement: None,
        refusal: None,
        settlement_refusal: None,
        settlement_phase: None,
        build_output_reclaim_complete: false,
    };
    let rec = serde_json::to_string(&admission).unwrap();
    open_db(rt)
        .execute(
            "INSERT INTO local_pull_admissions (workspace_id, owner_machine, owner_workspace, execution_machine, request_id, claim_id, leaf_run_id, record_json) \
             VALUES (?1, 'owner-m', 'owner-ws', 'exec-m', ?2, NULL, ?3, ?4)",
            rusqlite::params![rt.base().workspace_id().unwrap(), req_id, run_id, rec],
        )
        .unwrap();
}

fn attention_does_not_recover_a_pending_task_commit() {
    let (_root, runtime) = base_runtime();
    // A committed-transition committer that died before applying leaves an
    // unsettled journal row nobody holds a lease for.
    check_pending_journal(
        &runtime,
        "Pending commit attention fixture",
        "attention-pending-1",
        |rt| {
            for kind in ["claim_stale", "run_failed", "run_stuck"] {
                let r = op_kind(rt, kind);
                assert!(
                    degraded_kinds(&r).iter().any(|d| d == kind),
                    "{kind} must degrade while a commit is pending: {r}"
                );
                assert_eq!(
                    journal_state(rt, "attention-pending-1").as_deref(),
                    Some("prepared"),
                    "{kind} attention must not abort or replay the pending commit"
                );
            }
            let r = call(rt, json!({}), &session(McpCapability::Operator));
            assert!(
                degraded_kinds(&r).iter().any(|k| k == "pilot_hold"),
                "default attention must degrade task-level sources: {r}"
            );
        },
    );
}

fn pilot_warning_distinguishes_operator_held_proposals() {
    let (_root, runtime) = attention_runtime();
    let msg =
        json!({"contract_conflicts": [{"criterion": 1, "evidence": "Conflicting requirement"}]});
    let ids: Vec<String> = [
        vec!["no-auto-approve"],
        vec!["no-drain"],
        vec!["security"],
        vec![],
    ]
    .into_iter()
    .map(|tags| add_proposed_warning(&runtime, "Proposed warning", &tags, &[], msg.clone()))
    .collect();

    let r = op_kind(&runtime, "pilot_warning");
    let items = r["items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "{r}");
    for (idx, id) in ids.iter().enumerate() {
        let item = items.iter().find(|i| i["refs"]["task_id"] == *id).unwrap();
        assert_eq!(item["kind"], "pilot_warning");
        assert_eq!(item["detail"]["held"], idx < 3);
        assert_eq!(item["severity"], if idx < 3 { "low" } else { "high" });
    }
}

fn attention_reads_say_and_filter_who_each_item_waits_for() {
    let (_root, runtime) = attention_runtime();
    let msg =
        json!({"contract_conflicts": [{"criterion": 1, "evidence": "Conflicting requirement"}]});
    let warned = add_proposed_warning(&runtime, "Proposed warning", &[], &[], msg.clone());
    let held = add_proposed_warning(&runtime, "Held proposal", &["no-drain"], &[], msg);
    let blocked = add_task_with(&runtime, "Blocked work", TaskStatus::InProgress, &[], &[]);
    let block = TaskUpdateParams {
        status: Some(TaskStatus::Blocked),
        ..Default::default()
    };
    task::update_task_with_identity(&runtime, &blocked, block, Some("codex".into()), None).unwrap();
    let escalated = TaskHistoryEntry::new(Utc::now(), "system", "final_recovery_escalated");
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &blocked,
            TaskAutomationUpdate {
                append_history: vec![escalated],
                ..Default::default()
            },
        )
        .unwrap();
    let operator = session(McpCapability::Operator);
    let read = |awaits: Value| {
        let input = json!({"kind": ["pilot_warning", "blocked"], "awaits": awaits});
        call(&runtime, input, &operator)
    };

    for (awaits, id) in [("operator", &blocked), ("agent", &warned), ("held", &held)] {
        let response = read(json!([awaits]));
        let item = one_item(&response, awaits);
        assert_eq!(item["refs"]["task_id"], id.as_str(), "{response}");
        assert_eq!(item["awaits"], awaits, "{response}");
    }
    let either = read(json!(["operator", "held"]));
    assert_eq!(either["items"].as_array().unwrap().len(), 2, "{either}");
}

/// A stopped task's cause comes from its records, and is no part of the
/// fingerprint.
fn attention_names_what_a_stopped_task_waits_for() {
    let (root, runtime) = attention_runtime();
    let dependency = add_named_task(&runtime, "Ship the parser", TaskStatus::Backlog);
    let host = orbit_core::test_support::EngineHost::new(&runtime);
    let stop = |title: &str, deps: &[&str], blocker: Option<&str>| {
        let id = add_task_with(&runtime, title, TaskStatus::InProgress, &[], deps);
        let block = TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        };
        task::update_task_with_identity(&runtime, &id, block, Some("codex".into()), None).unwrap();
        let mut history = Vec::new();
        if let Some(kind) = blocker {
            let mut entry = TaskHistoryEntry::new(Utc::now(), "system", "task_blocked_by_agent");
            entry.to_status = Some(TaskStatus::Blocked);
            entry.decision = Some(TaskDecision::AgentBlocked {
                blocker: AgentBlocker {
                    kind: kind.into(),
                    evidence: "The fixture is missing.".into(),
                    requires_os: None,
                },
            });
            history.push(entry);
        }
        history.push(TaskHistoryEntry::new(
            Utc::now(),
            "system",
            "final_recovery_escalated",
        ));
        host.apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                append_history: history,
                ..Default::default()
            },
        )
        .unwrap();
        id
    };
    let waiting = stop("Use the parser", &[&dependency], Some("missing_fixture"));
    let unrecorded = stop("Nothing recorded", &[], None);
    // A dependency may name a task of another workspace on this host.
    let other = root.path().join("other/.orbit");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("config.toml"), CONFIG).unwrap();
    let elsewhere =
        orbit_core::composition::from_roots(&runtime.base().global_root(), &other).unwrap();
    let foreign = add_named_task(&elsewhere, "Ship the schema", TaskStatus::Backlog);
    assert!(task::get_task(runtime.stored(), &foreign).is_err());
    let abroad = stop("Use the schema", &[&foreign], None);
    let copy = add_proposed_warning(
        &runtime,
        "Ship the parser again",
        &[],
        &[],
        json!({"duplicate_of": {"task_id": dependency, "evidence": "Same change"}}),
    );

    let read = || op_kind(&runtime, "blocked");
    let item = |response: &Value, id: &str| {
        response["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["refs"]["task_id"] == id)
            .unwrap_or_else(|| panic!("no item for {id}: {response}"))
            .clone()
    };
    let first = read();
    let named = json!([{"task_id": dependency, "title": "Ship the parser"}]);
    assert_eq!(
        item(&first, &waiting)["cause"],
        json!({"blocker_kind": "missing_fixture", "dependencies": named}),
        "{first}"
    );
    assert!(item(&first, &unrecorded).get("cause").is_none(), "{first}");
    assert_eq!(
        item(&first, &abroad)["cause"]["dependencies"],
        json!([{
            "task_id": foreign,
            "title": "Ship the schema",
            "workspace_id": elsewhere.base().workspace_id().unwrap(),
        }]),
        "{first}"
    );

    let held = op_kind(&runtime, "pilot_hold");
    assert_eq!(
        item(&held, &copy)["cause"]["duplicate_of"]["task_id"],
        dependency.as_str(),
        "{held}"
    );

    let retitled = TaskUpdateParams {
        title: Some("Ship the reader".into()),
        ..Default::default()
    };
    task::update_task_as_human(&runtime, &dependency, retitled, "operator".into()).unwrap();
    let second = read();
    assert_eq!(
        item(&second, &waiting)["cause"]["dependencies"][0]["title"],
        "Ship the reader"
    );
    assert_eq!(
        item(&second, &waiting)["fingerprint"],
        item(&first, &waiting)["fingerprint"]
    );
}

/// When the dependency status index cannot be read, a blocked item is
/// still returned but its cause is incomplete, and the response must say
/// so — for a blocked-only read and for an all-kinds read alike.
fn blocked_attention_reports_incomplete_causes_when_dependencies_unreadable() {
    let (_root, runtime) = attention_runtime();
    let dependency = add_named_task(&runtime, "Ship the parser", TaskStatus::Backlog);
    let done = add_named_task(&runtime, "Finished work", TaskStatus::InProgress);
    task::update_task_with_identity(
        &runtime,
        &done,
        TaskUpdateParams {
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    settle_task(&runtime, &done);
    let blocked = add_task_with(
        &runtime,
        "Use the parser",
        TaskStatus::InProgress,
        &[],
        &[&dependency],
    );
    task::update_task_with_identity(
        &runtime,
        &blocked,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &blocked,
            TaskAutomationUpdate {
                append_history: vec![TaskHistoryEntry::new(
                    Utc::now(),
                    "system",
                    "final_recovery_escalated",
                )],
                ..Default::default()
            },
        )
        .unwrap();

    let before = op_kind(&runtime, "blocked");
    let named = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["refs"]["task_id"] == blocked)
        .unwrap_or_else(|| panic!("no blocked item before corrupting the index: {before}"))
        .clone();
    assert_eq!(
        named["cause"]["dependencies"],
        json!([{"task_id": dependency, "title": "Ship the parser"}]),
        "{before}"
    );

    // Break only the global status projection: an invalid indexed status
    // on a terminal row, which the open-task listing never selects.
    let db = runtime
        .base()
        .global_root()
        .join("tasks")
        .join("index.sqlite");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE task_bundle_index SET status = 'not-a-status' WHERE task_id = ?1",
            rusqlite::params![done],
        )
        .unwrap();

    let assert_report = |response: &Value, ctx: &str| {
        let item = response["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["kind"] == "blocked" && item["refs"]["task_id"] == blocked)
            .unwrap_or_else(|| panic!("{ctx}: blocked item missing: {response}"));
        assert!(
            item["cause"]["dependencies"].is_null(),
            "{ctx}: an unreadable index must not name dependencies: {response}"
        );
        let entry = response["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == "blocked")
            .unwrap_or_else(|| panic!("{ctx}: no blocked degraded entry: {response}"));
        assert_eq!(entry["code"], "source_unavailable", "{ctx}: {response}");
        has(&entry["message"], "causes are incomplete");
    };
    assert_report(&op_kind(&runtime, "blocked"), "blocked-only");
    assert_report(
        &call(&runtime, json!({}), &session(McpCapability::Operator)),
        "all-kinds",
    );
}

fn pilot_warning_attention_disappears_after_reassignment_to_human_crew() {
    let (_root, runtime) = attention_runtime();
    let msg =
        json!({"contract_conflicts": [{"criterion": 1, "evidence": "Conflicting requirement"}]});
    let id = add_proposed_warning(
        &runtime,
        "Proposed warning reassigned to an operator",
        &[],
        &[],
        msg,
    );

    let before = op_kind(&runtime, "pilot_warning");
    let warning = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["refs"]["task_id"] == id)
        .expect("agent-owned proposal has pilot warning attention");
    assert_eq!(warning["next"]["tool"], "orbit.task.recover");
    assert_eq!(warning["next"]["input"]["action"], "repilot");

    let params = TaskUpdateParams {
        crew: Some(Some("dk".into())),
        ..Default::default()
    };
    task::update_task_as_human(&runtime, &id, params, "human:daniel".into()).unwrap();

    let after = op_kind(&runtime, "pilot_warning");
    assert!(
        after["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["refs"]["task_id"] != id),
        "human-owned proposal must not expose stale pilot attention: {after}"
    );

    let comments = task::get_task_comments(runtime.stored(), &id).unwrap();
    let assessment = comments
        .iter()
        .find(|c| c.by == "task-pilot")
        .and_then(|c| c.receipt())
        .and_then(|r| serde_json::from_str::<Value>(r.body).ok())
        .expect("the original pilot assessment remains readable in task history");
    assert_eq!(
        assessment["assessment"]["contract_conflicts"][0]["evidence"],
        "Conflicting requirement"
    );
}

fn pilot_warning_attention_preserves_a_commit_interrupted_during_traversal() {
    use orbit_core::test_support::fixture_store::maintenance::task_registry::{
        TaskRegistryStore, task_registry_path,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tracing_subscriber::layer::Context;
    use tracing_subscriber::prelude::*;

    struct InterruptOnRead<F>(AtomicBool, F);
    impl<
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
        F: Fn() + Send + Sync + 'static,
    > tracing_subscriber::Layer<S> for InterruptOnRead<F>
    {
        fn on_enter(&self, id: &tracing::Id, ctx: Context<'_, S>) {
            let span = ctx
                .span(id)
                .is_some_and(|s| s.name() == "task_bundle_canonical_read");
            if span && !self.0.swap(true, Ordering::Relaxed) {
                (self.1)();
            }
        }
    }

    let (_root, runtime) = attention_runtime();
    let prereq = add_named_task(&runtime, "Warning prerequisite", TaskStatus::Backlog);
    let direct = add_task_with(
        &runtime,
        "Direct prerequisite",
        TaskStatus::Backlog,
        &[],
        &[&prereq],
    );
    let blocked = json!({"blocked_by": ["Confirm the operator workflow"]});
    let proposal = add_proposed_warning(
        &runtime,
        "Proposed warning subject",
        &[],
        &[&direct],
        blocked,
    );

    let reg = TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root())).unwrap();
    let bdir = reg
        .find_task_binding(&prereq)
        .unwrap()
        .unwrap()
        .canonical_path;
    let dir = bdir.parent().unwrap().join(".task-commit-applying");
    let lease = dir.join(&prereq);
    std::fs::create_dir_all(&dir).unwrap();
    let (ws_id, db, journal) = (
        runtime.base().workspace_id().unwrap(),
        runtime.base().global_root().join("orbit.db"),
        "attention-pilot-warning",
    );
    let interrupt = {
        let (lease, tid) = (lease.clone(), prereq.clone());
        move || {
            // The direct prerequisite is already read; interrupt the transitive one first.
            std::fs::File::create(&lease).unwrap();
            insert_pending_journal_at(&db, &ws_id, journal, &tid);
        }
    };
    let sub =
        tracing_subscriber::registry().with(InterruptOnRead(AtomicBool::new(false), interrupt));
    let query = || op_kind(&runtime, "pilot_warning");
    let r = tracing::subscriber::with_default(sub, query);
    assert_eq!(
        journal_state(&runtime, journal).as_deref(),
        Some("prepared"),
        "{r}"
    );
    assert!(lease.exists());
    empty(&r["items"], "interrupted pilot_warning");
    has(
        &unavail(&r, Some("pilot_warning"), "interrupted")["message"],
        &prereq,
    );

    task::get_task(runtime.stored(), &proposal).unwrap();
    assert_eq!(journal_state(&runtime, journal).as_deref(), Some("aborted"));
    assert!(!lease.exists());
    let r = query();
    empty(&r["degraded"], "after get_task");
    assert_eq!(r["items"][0]["refs"]["task_id"], proposal);
}

fn friction_attention_does_not_recover_a_pending_task_commit() {
    let (_root, runtime) = base_runtime();
    let store = orbit_core::runtime::stored::friction::store_for(runtime.stored()).unwrap();
    let add_f = |title: &str, body: &str, status| {
        let p = FrictionAddParams {
            actor: None,
            model: "test".into(),
            title: Some(title.into()),
            body: body.into(),
            tags: vec!["other".into()],
            status,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: Utc::now(),
        };
        store.add(p).unwrap().record.id
    };
    let open_id = add_f("Open friction", "Open friction body", FrictionStatus::Open);
    add_f("Triaged friction", "Triaged body", FrictionStatus::Triaged);

    check_pending_journal(
        &runtime,
        "Pending commit friction fixture",
        "attention-pending-friction-1",
        |rt| {
            // Friction reads use a separate workspace-partitioned store, so a
            // friction-only query must return the open record.
            let r = op_kind(rt, "friction_untriaged");
            let item = one_item(&r, "friction_untriaged before settle");
            assert_eq!(item["kind"], "friction_untriaged", "{r}");
            assert_eq!(item["refs"]["friction_id"], open_id, "{r}");
        },
    );

    let r = op_kind(&runtime, "friction_untriaged");
    let item = one_item(&r, "friction_untriaged after settle");
    assert_eq!(item["refs"]["friction_id"], open_id, "{r}");
}

/// A source repair held at `pr_open` leaves its task `in-progress`, where a new
/// repair request and a discarding status update are both refused. The run
/// records only a job-level step, as finalization does for a held run.
fn delivery_hold_of_a_source_repair_held_at_pr_open_names_in_progress_routes() {
    for code in [
        "delivery_forge_observation_unavailable",
        "delivery_merge_quota_unsent",
    ] {
        let (_root, rt) = base_runtime();
        let now = Utc::now();
        let tid = add_named_task(&rt, "Held source repair fixture", TaskStatus::InProgress);
        let mut input = json!({"task_ids": [tid]});
        input[orbit_types::workflow::SOURCE_REPAIR_KEY] = json!({});
        let run_id = seed_job_run(&rt, "task_pr_pipeline", now, Some(input), None);
        record_typed_step(
            &rt,
            &run_id,
            JobTargetType::Job,
            (0, "task_pr_pipeline", JobRunState::Held),
            (now, now),
            Some((code, "held".into())),
            None,
        );
        rt.stored()
            .stores()
            .jobs()
            .finalize_job_run(&run_id, JobRunState::Held, now, None)
            .unwrap();

        let waited =
            orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                &rt,
                "orbit.pipeline.wait",
                json!({"run_ids": [run_id], "timeout_seconds": 0}),
                None,
                None,
                ToolEntryPoint::Mcp,
                session(McpCapability::Operator),
            )
            .map(|o| o.value)
            .unwrap_or_else(|e| panic!("pipeline wait failed: {e}"));
        let next = &waited["results"][0]["delivery_holds"][0]["next"];
        for expected in [
            &format!("Inspect run {run_id}"),
            "`orbit task settle-merged <task-id>`",
            "`orbit task requeue <task-id> --discard-candidate --reason '<why>'`",
        ] {
            has(next, expected);
        }
        let text = next.as_str().unwrap_or_default();
        for refused in ["orbit job resume", "source-repair request", "task update"] {
            assert!(!text.contains(refused), "{code}: {text}");
        }
    }
}

fn seed_held_source_repair_run(rt: &Run, task_ids: &[&str], code: &str) -> String {
    let now = Utc::now();
    let mut input = json!({"task_ids": task_ids});
    input[orbit_types::workflow::SOURCE_REPAIR_KEY] = json!({});
    let run_id = seed_job_run(rt, "task_pr_pipeline", now, Some(input), None);
    record_typed_step(
        rt,
        &run_id,
        JobTargetType::Job,
        (0, "task_pr_pipeline", JobRunState::Held),
        (now, now),
        Some((code, "held".into())),
        None,
    );
    rt.stored()
        .stores()
        .jobs()
        .finalize_job_run(&run_id, JobRunState::Held, now, None)
        .unwrap();
    run_id
}

fn wait_for_run_holds(rt: &Run, run_id: &str) -> Value {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        rt,
        "orbit.pipeline.wait",
        json!({"run_ids": [run_id], "timeout_seconds": 0}),
        None,
        None,
        ToolEntryPoint::Mcp,
        session(McpCapability::Operator),
    )
    .map(|o| o.value)
    .unwrap_or_else(|e| panic!("pipeline wait failed: {e}"))
}

fn plant_unsettled_envelope_pending_write(rt: &Run, task_id: &str) -> PathBuf {
    use orbit_types::task::{
        TASK_ACCEPTANCE_FILE_NAME, TASK_COMMENTS_FILE_NAME, TASK_DESCRIPTION_FILE_NAME,
        TASK_ENVELOPE_FILE_NAME, TASK_EVENTS_FILE_NAME, TASK_EXECUTION_SUMMARY_FILE_NAME,
        TASK_PLAN_FILE_NAME,
    };
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(&rt.base().global_root()),
    )
    .unwrap();
    let bundle = registry
        .canonical_task_bundle_path(&rt.base().workspace_id().unwrap(), task_id)
        .unwrap();
    let documents: serde_json::Map<String, Value> = [
        TASK_DESCRIPTION_FILE_NAME,
        TASK_ACCEPTANCE_FILE_NAME,
        TASK_PLAN_FILE_NAME,
        TASK_EXECUTION_SUMMARY_FILE_NAME,
    ]
    .into_iter()
    .map(|name| {
        (
            name.to_string(),
            Value::String(std::fs::read_to_string(bundle.join(name)).unwrap()),
        )
    })
    .collect();
    let events_len =
        std::fs::metadata(bundle.join(TASK_EVENTS_FILE_NAME)).map_or(0, |meta| meta.len());
    let comments_len =
        std::fs::metadata(bundle.join(TASK_COMMENTS_FILE_NAME)).map_or(0, |meta| meta.len());
    // Record a pre-image hash distinct from the current `task.yaml` and set
    // `published_sha256` to the current file so `inspect_pending_write`
    // classifies the envelope as unsettled (requiring recovery).
    let published_sha256 = orbit_common::security::release::sha256_hex(
        std::fs::read(bundle.join(TASK_ENVELOPE_FILE_NAME)).unwrap(),
    );
    let pending = json!({
        "schema_version": 2,
        "events_len": events_len,
        "comments_len": comments_len,
        "envelope_sha256": "0".repeat(64),
        "published_sha256": published_sha256,
        "documents": documents,
        "target": task_id,
        "generation": 1,
        "phase": "prepared",
        "commit_file": "envelope",
    });
    let pending_path = bundle.join(".pending-write.yaml");
    std::fs::write(&pending_path, serde_yaml::to_string(&pending).unwrap()).unwrap();
    pending_path
}

/// Source-repair delivery-hold projections read settled task envelopes without
/// entering the commit boundary: a pending task-commit journal survives
/// untouched for both `in-progress` and `review` routes, and an unsettled
/// envelope snapshot falls back to the review one-attempt route without
/// recovering the bundle or masking another settled `in-progress` task.
fn source_repair_delivery_hold_observes_settled_status_without_recovery() {
    for code in [
        "delivery_forge_observation_unavailable",
        "delivery_merge_quota_unsent",
    ] {
        for (status, expect_in_progress) in
            [(TaskStatus::InProgress, true), (TaskStatus::Review, false)]
        {
            let (_root, rt) = base_runtime();
            let tid = add_named_task(&rt, "Pending journal source repair", status);
            let run_id = seed_held_source_repair_run(&rt, &[&tid], code);
            let jid = format!("hold-{code}-{status}");
            insert_pending_journal_at(
                &rt.base().global_root().join("orbit.db"),
                &rt.base().workspace_id().unwrap(),
                &jid,
                &tid,
            );
            let before = task::observe_task_metadata(rt.stored()).unwrap();

            let waited = wait_for_run_holds(&rt, &run_id);

            assert_eq!(
                journal_state(&rt, &jid).as_deref(),
                Some("prepared"),
                "{code}/{status}: delivery-hold read must not settle the pending journal"
            );
            assert_eq!(task::observe_task_metadata(rt.stored()).unwrap(), before);
            let next = &waited["results"][0]["delivery_holds"][0]["next"];
            let text = next.as_str().unwrap_or_default();
            assert!(
                !text.contains("orbit job resume"),
                "{code}/{status}: {text}"
            );
            if expect_in_progress {
                has(
                    next,
                    "`orbit task requeue <task-id> --discard-candidate --reason '<why>'`",
                );
                assert!(
                    !text.contains("source-repair request"),
                    "{code}/{status}: {text}"
                );
            } else {
                has(next, "source-repair request");
                has(
                    next,
                    "`orbit task update <task-id> --status backlog --discard-candidate`",
                );
                assert!(
                    !text.contains("orbit task requeue"),
                    "{code}/{status}: {text}"
                );
            }
        }

        // Unavailable settled snapshot: an unsettled envelope `.pending-write.yaml`
        // plus a pending journal row must remain untouched and fall back to the
        // review one-attempt route.
        let (_root, rt) = base_runtime();
        let tid = add_named_task(
            &rt,
            "Unsettled envelope source repair",
            TaskStatus::InProgress,
        );
        let healthy = add_named_task(&rt, "Settled sibling", TaskStatus::InProgress);
        let run_id = seed_held_source_repair_run(&rt, &[&tid], code);
        let multi_run_id = seed_held_source_repair_run(&rt, &[&tid, &healthy], code);
        let pending_path = plant_unsettled_envelope_pending_write(&rt, &tid);
        let pending_before = std::fs::read_to_string(&pending_path).unwrap();
        let envelope_err = rt
            .stored()
            .stores()
            .tasks()
            .observe_task_envelopes_for_ids(&std::collections::BTreeSet::from([tid.clone()]))
            .unwrap_err()
            .to_string();
        assert!(
            envelope_err.contains("pending-write recovery required"),
            "{code}: expected unsettled envelope error, got: {envelope_err}"
        );
        let jid = format!("hold-unsettled-{code}");
        insert_pending_journal_at(
            &rt.base().global_root().join("orbit.db"),
            &rt.base().workspace_id().unwrap(),
            &jid,
            &tid,
        );

        let waited = wait_for_run_holds(&rt, &run_id);

        assert_eq!(
            journal_state(&rt, &jid).as_deref(),
            Some("prepared"),
            "{code}: unavailable settled snapshot must not settle the pending journal"
        );
        assert_eq!(
            std::fs::read_to_string(&pending_path).unwrap(),
            pending_before,
            "{code}: unavailable settled snapshot must not alter .pending-write.yaml"
        );
        let next = &waited["results"][0]["delivery_holds"][0]["next"];
        let text = next.as_str().unwrap_or_default();
        has(next, "source-repair request");
        has(
            next,
            "`orbit task update <task-id> --status backlog --discard-candidate`",
        );
        assert!(!text.contains("orbit job resume"), "{code}: {text}");
        assert!(!text.contains("orbit task requeue"), "{code}: {text}");

        // Per-task isolation: an unsettled sibling must not hide a settled
        // `in-progress` task carried by the same held source-repair run.
        let waited_multi = wait_for_run_holds(&rt, &multi_run_id);
        assert_eq!(journal_state(&rt, &jid).as_deref(), Some("prepared"));
        assert_eq!(
            std::fs::read_to_string(&pending_path).unwrap(),
            pending_before
        );
        has(
            &waited_multi["results"][0]["delivery_holds"][0]["next"],
            "`orbit task requeue <task-id> --discard-candidate --reason '<why>'`",
        );
    }
}

/// A replica reads a held source-repair task's status from its own store, so
/// it still names the `in-progress` routes.
fn a_replica_delivery_hold_readout_keeps_the_in_progress_route() {
    let (_root, rt) = base_runtime();
    let tid = add_named_task(&rt, "Replica source repair", TaskStatus::InProgress);
    let run_id = seed_held_source_repair_run(&rt, &[&tid], "delivery_merge_quota_unsent");
    let rt = orbit_core::runtime::with_coordination_write_owner(rt, Some("hm_owner".into()));

    let waited = wait_for_run_holds(&rt, &run_id);

    let next = &waited["results"][0]["delivery_holds"][0]["next"];
    has(
        next,
        "`orbit task requeue <task-id> --discard-candidate --reason '<why>'`",
    );
    let text = next.as_str().unwrap_or_default();
    assert!(!text.contains("source-repair request"), "{text}");
}

fn claimed_task_hold_requires_operator_shell() {
    let fx = Fixture::new();
    let handoff = fx.handed_off(4974, Authority::Stopped);
    let rt = &fx.runtime;
    let now = Utc::now();
    let run = seed_job_run(
        rt,
        "task_pr_pipeline",
        now,
        Some(json!({"task_ids": [handoff.task]})),
        None,
    );
    record_step(
        rt,
        &run,
        (1, "complete", JobRunState::Held),
        (now, now),
        Some(("delivery_task_held", "held".into())),
        None,
    );
    rt.stored()
        .stores()
        .jobs()
        .finalize_job_run(&run, JobRunState::Held, now, None)
        .unwrap();
    crate::task_hold_fixture::set(rt, &handoff.task);
    let answer = op_kind(rt, "review_waiting");
    let item = one_item(&answer, "claimed hold");
    let next = &item["next"];
    assert!(next["tool"].is_null() && next["input"].is_null(), "{next}");
    assert_eq!(item["refs"]["claim_id"], handoff.claim_id);
    assert_eq!(
        next["command"],
        format!(
            "orbit --workspace '{}' task update {} --release-hold",
            rt.base().workspace_id().unwrap(),
            handoff.task
        )
    );
    crate::task_hold_fixture::release(rt, &handoff.task);
    let answer = op_kind(rt, "review_waiting");
    let next = &one_item(&answer, "released handoff")["next"];
    assert_eq!(next["input"]["action"], "show", "{next}");
    assert!(
        !next["summary"].as_str().unwrap().contains("Release"),
        "{next}"
    );
}

fn delivery_hold_attention_next_is_workspace_qualified_with_tool() {
    for (code, source_repair, action, verb) in [
        ("delivery_task_held", false, "show", "run show"),
        ("delivery_task_held", true, "show", "run show"),
        (
            "delivery_forge_observation_unavailable",
            false,
            "resume",
            "job resume",
        ),
        (
            "delivery_forge_observation_unavailable",
            true,
            "show",
            "run show",
        ),
        ("delivery_merge_quota_unsent", false, "resume", "job resume"),
        ("delivery_merge_quota_unsent", true, "show", "run show"),
        ("delivery_pr_draft", false, "show", "run show"),
        ("delivery_repair_dispatched", false, "show", "run show"),
    ] {
        let (_root, rt) = base_runtime();
        let (ws, now) = (rt.base().workspace_id().unwrap(), Utc::now());
        let tid = add_named_task(&rt, "Delivery hold attention fixture", TaskStatus::Review);
        let mut input = json!({"task_ids": [tid]});
        if source_repair {
            input[orbit_types::workflow::SOURCE_REPAIR_KEY] = json!({});
        }
        let run_id = seed_job_run(&rt, "task_pr_pipeline", now, Some(input), None);
        record_step(
            &rt,
            &run_id,
            (1, "complete", JobRunState::Held),
            (now, now),
            Some((code, "held".into())),
            None,
        );
        rt.stored()
            .stores()
            .jobs()
            .finalize_job_run(&run_id, JobRunState::Held, now, None)
            .unwrap();

        let r = op_kind(&rt, "review_waiting");
        let item = one_item(&r, code);
        let (detail, next, ctx) = (
            &item["detail"],
            &item["next"],
            format!("{code} (source_repair={source_repair}): {r}"),
        );
        assert_eq!(item["kind"], "review_waiting", "{ctx}");
        assert_eq!(detail["waiting_on"], "delivery_hold", "{ctx}");
        assert_eq!(detail["code"], code, "{ctx}");
        assert_eq!(detail["run_id"], run_id, "{ctx}");
        // The reason is a sentence for a person; the code stays in the detail.
        let reason = item["reason"].as_str().unwrap_or_default();
        assert!(
            !reason.is_empty() && !reason.starts_with("delivery_") && reason != code,
            "{ctx}: the reason must say why in words: {reason}"
        );
        if code == "delivery_pr_draft" {
            assert!(reason.contains("draft"), "{ctx}: {reason}");
        }
        let waited =
            orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                &rt,
                "orbit.pipeline.wait",
                json!({"run_ids": [run_id], "timeout_seconds": 0}),
                None,
                None,
                ToolEntryPoint::Mcp,
                session(McpCapability::Operator),
            )
            .map(|o| o.value)
            .unwrap_or_else(|e| panic!("pipeline wait failed: {e}"));
        let delivery_next = &waited["results"][0]["delivery_holds"][0]["next"];
        if code == "delivery_task_held" {
            has(&next["summary"], "restore");
            assert!(
                !next["summary"].as_str().unwrap().contains("Release"),
                "{ctx}"
            );
            has(delivery_next, "Restore");
        }
        if source_repair {
            for field in [&next["summary"], delivery_next] {
                let text = field.as_str().unwrap_or_default();
                assert!(
                    !text.contains("orbit job resume"),
                    "{ctx}: must not recommend generic resume: {text}"
                );
                for expected in [
                    &format!("Inspect run {run_id}"),
                    "operator source-repair authority covers one attempt only",
                    "explicit source-repair request",
                    "`orbit task settle-merged <task-id>`",
                    "`orbit task update <task-id> --status backlog --discard-candidate`",
                ] {
                    has(field, expected);
                }
            }
        } else if matches!(
            code,
            "delivery_forge_observation_unavailable" | "delivery_merge_quota_unsent"
        ) {
            for field in [&next["summary"], delivery_next] {
                has(field, &format!("orbit job resume {run_id}"));
            }
        } else if code == "delivery_repair_dispatched" {
            // A spent no-edit rerun holds again on the same head even with repair budget.
            for f in [
                "inspect the hold reason",
                "unchanged-head rerun is spent",
                "repair and publish a new head",
                "no-edit rerun is not spent",
                "remaining per-PR repair budget on the same head",
            ] {
                has(&next["summary"], f);
            }
        }
        let (cmd, exp) = (
            format!("orbit --workspace '{ws}' {verb} {run_id}"),
            json!({"action": action, "id": run_id, "workspace": ws}),
        );
        assert_eq!(
            next["command"], cmd,
            "{code} (source_repair={source_repair}): next.command must carry --workspace"
        );
        assert_eq!(
            next["tool"], "orbit.run",
            "{code} (source_repair={source_repair}): next.tool must name the MCP tool"
        );
        assert_eq!(
            next["input"], exp,
            "{code} (source_repair={source_repair}): next.input must carry run id and workspace"
        );

        let agent_r = call(
            &rt,
            json!({"kind": "review_waiting"}),
            &session(McpCapability::Agent),
        );
        let agent_item = one_item(&agent_r, &format!("agent {code}"));
        let agent_next = &agent_item["next"];
        if !source_repair
            && matches!(
                code,
                "delivery_forge_observation_unavailable" | "delivery_merge_quota_unsent"
            )
        {
            assert!(
                agent_next.get("tool").is_none(),
                "{code}: agent reader must not get a tool for resumable delivery hold: {agent_item}"
            );
            assert!(
                agent_next.get("input").is_none(),
                "{code}: agent reader must not get tool input without a tool: {agent_item}"
            );
            has(
                &agent_next["summary"],
                &format!("orbit job resume {run_id}"),
            );
            assert_eq!(agent_next["command"], cmd, "{code}: command stays intact");
            let hold = orbit_core::app::run::ReviewHold {
                task_held: false,
                task_hold_claim_id: None,
                kind: orbit_core::app::run::ReviewHoldKind::DeliveryHold,
                code: Some(code.into()),
                rule: None,
                field: None,
                pattern: None,
                matched: None,
                run_id: run_id.clone(),
                pr_number: None,
                since: now,
                reason: code.into(),
                next_summary: format!("Run `orbit job resume {run_id}`."),
                handed_off_claim: None,
                source_repair: false,
            };
            assert_eq!(hold.next_tool(false), None, "{code}");
            assert_eq!(hold.next_input(&ws, &tid, false), None, "{code}");
            assert_eq!(
                hold.next_tool(true),
                Some("orbit.workflow.run.resume"),
                "{code}"
            );
            assert_eq!(
                hold.next_input(&ws, &tid, true),
                Some(json!({"id": run_id, "workspace": ws})),
                "{code}"
            );
        } else {
            assert!(agent_next.get("tool").is_none(), "{code}: {agent_item}");
            assert!(agent_next.get("input").is_none(), "{code}: {agent_item}");
            has(
                &agent_next["summary"],
                &format!("operator should inspect run {run_id}"),
            );
            if source_repair || code == "delivery_pr_draft" {
                let hold = orbit_core::app::run::ReviewHold {
                    task_held: false,
                    task_hold_claim_id: None,
                    kind: orbit_core::app::run::ReviewHoldKind::DeliveryHold,
                    code: Some(code.into()),
                    rule: None,
                    field: None,
                    pattern: None,
                    matched: None,
                    run_id: run_id.clone(),
                    pr_number: None,
                    since: now,
                    reason: code.into(),
                    next_summary: format!("Inspect run {run_id}."),
                    handed_off_claim: None,
                    source_repair,
                };
                assert_eq!(
                    hold.next_tool(false),
                    None,
                    "{code} (source_repair={source_repair})"
                );
                assert_eq!(hold.next_input(&ws, &tid, false), None);
                assert_eq!(
                    hold.next_input(&ws, &tid, true),
                    Some(json!({"id": run_id, "workspace": ws}))
                );
                assert_eq!(
                    hold.next_tool(true),
                    Some("orbit.workflow.run.show"),
                    "{code} (source_repair={source_repair})"
                );
            }
        }
    }

    // Both completion_hold (ReviewHold::next_command) and unmet_criteria_held
    // (Subject::approve_next) keep --approve when no handed-off claim is open.
    // With an open claim, a completion hold asks for a manual merge.
    // A partial criterion owed to merged evidence names settle-merged with
    // recover-claim in `also`; other criteria name recover-claim first.
    // (waiting_on, held criterion, whether merge can discharge a shortfall)
    let holds = [
        ("completion_hold", json!(null), false),
        (
            "unmet_criteria_held",
            json!({"criterion": 1, "status": "unmet", "reason": "not started"}),
            false,
        ),
        (
            "unmet_criteria_held",
            json!({"criterion": 1, "status": "partial", "reason": "needs manual check"}),
            false,
        ),
        (
            "unmet_criteria_held",
            json!({
                "criterion": 1,
                "status": "partial",
                "reason": "needs manual check",
                "owed_to": "merged",
            }),
            true,
        ),
    ];
    for (waiting_on, criterion, merge_clears) in holds {
        for with_claim in [false, true] {
            let (_root, rt) = base_runtime();
            let (ws, now) = (rt.base().workspace_id().unwrap(), Utc::now());
            let tid = add_named_task(&rt, "Review hold claim next fixture", TaskStatus::Review);
            let entries = if waiting_on == "completion_hold" {
                vec![
                    TaskHistoryEntry::new(now, "system", COMPLETION_HELD_EVENT).with_decision(
                        Some(TaskDecision::CompletionHeld(CompletionHold {
                            rule: "guarded".into(),
                            field: CompletionHoldField::Paths,
                            pattern: "src/**".into(),
                            matched: "src/lib.rs".into(),
                            matched_task_id: None,
                            run_id: "jrun-hold".into(),
                        })),
                    ),
                ]
            } else {
                vec![
                    TaskHistoryEntry::new(now, "system", UNMET_CRITERIA_REPORTED_EVENT).with_note(
                        Some(
                            json!({
                                "run_id": "jrun-shortfall",
                                "criteria": [criterion],
                            })
                            .to_string(),
                        ),
                    ),
                    TaskHistoryEntry::new(now, "system", UNMET_CRITERIA_HELD_EVENT).with_note(
                        Some(format!(
                            "held for review: criterion 1 {}",
                            criterion["status"].as_str().unwrap_or_default()
                        )),
                    ),
                ]
            };
            orbit_core::test_support::EngineHost::new(&rt)
                .apply_task_automation_update(
                    &tid,
                    TaskAutomationUpdate {
                        append_history: entries,
                        ..Default::default()
                    },
                )
                .unwrap();
            let claim_id = "claim-handed-off-review";
            if with_claim {
                seed_bound_claim(
                    &rt,
                    &tid,
                    "handed-off-review",
                    ExecutionClaimPhase::HandedOff,
                    ATTENTION_HOST,
                );
            }

            let status = criterion["status"].as_str().unwrap_or("none");
            let case = format!("{waiting_on}/status={status}/with_claim={with_claim}");
            let r = op_kind(&rt, "review_waiting");
            let item = one_item(&r, &case);
            let next = &item["next"];
            assert_eq!(item["detail"]["waiting_on"], waiting_on, "{case}: {r}");
            if with_claim && waiting_on == "completion_hold" {
                assert_eq!(item["refs"]["claim_id"], claim_id, "{case}: {r}");
                assert_eq!(
                    next["summary"], "Review it, then merge it on GitHub.",
                    "{case}: {r}"
                );
                assert_eq!(next["command"], "", "{case}: {r}");
                assert!(next.get("tool").is_none(), "{case}: {r}");
                assert!(next.get("input").is_none(), "{case}: {r}");
                let also = next["also"].as_array().unwrap();
                assert_eq!(also.len(), 1, "{case}: {r}");
                assert_eq!(also[0]["tool"], "orbit.task.show", "{case}: {r}");
            } else if with_claim && !merge_clears {
                assert_eq!(item["refs"]["claim_id"], claim_id, "{case}: {r}");
                assert_eq!(next["tool"], "orbit.task.recover", "{case}: {r}");
                assert_eq!(
                    next["command"],
                    format!(
                        "orbit --workspace '{ws}' task recover-claim {claim_id} --phase handed_off --status done --reason '<reason>' --request '<key>'"
                    ),
                    "{case}: {r}"
                );
                assert_eq!(
                    next["input"],
                    json!({
                        "action": "recover_claim",
                        "claim_id": claim_id,
                        "workspace": ws,
                        "expected_phase": "handed_off",
                        "status": "done",
                    }),
                    "{case}: {r}"
                );
                assert_eq!(
                    next["needs"],
                    json!(["reason", "request_key"]),
                    "{case}: {r}"
                );
                let summary = next["summary"].as_str().unwrap_or_default();
                assert!(summary.contains("unmet criteria"), "{case}: {r}");
                assert!(summary.contains("criterion 1"), "{case}: {r}");
                assert_eq!(next["also"][0]["tool"], "orbit.task.show", "{case}: {r}");
                assert!(
                    next["also"].as_array().unwrap().iter().all(|alt| {
                        !alt["command"]
                            .as_str()
                            .unwrap_or_default()
                            .contains("settle-merged")
                    }),
                    "{case}: {r}"
                );
            } else if with_claim {
                assert_eq!(item["refs"]["claim_id"], claim_id, "{case}: {r}");
                assert_eq!(
                    next["command"],
                    format!("orbit --workspace '{ws}' task settle-merged {tid}"),
                    "{case}: {r}"
                );
                assert!(
                    !next["command"].as_str().unwrap().contains("--approve"),
                    "{case}: {r}"
                );
                assert!(next.get("tool").is_none(), "{case}: {r}");
                assert!(next.get("input").is_none(), "{case}: {r}");
                let recover = &next["also"][0];
                assert_eq!(recover["tool"], "orbit.task.recover", "{case}: {r}");
                assert_eq!(
                    recover["input"],
                    json!({
                        "action": "recover_claim",
                        "claim_id": claim_id,
                        "workspace": ws,
                        "expected_phase": "handed_off",
                        "status": "done",
                    }),
                    "{case}: {r}"
                );
                assert_eq!(
                    recover["command"],
                    format!(
                        "orbit --workspace '{ws}' task recover-claim {claim_id} --phase handed_off --status done --reason '<reason>' --request '<key>'"
                    ),
                    "{case}: {r}"
                );
                assert_eq!(
                    recover["needs"],
                    json!(["reason", "request_key"]),
                    "{case}: {r}"
                );
            } else {
                assert_eq!(
                    next["command"],
                    format!("orbit --workspace '{ws}' task update {tid} --approve"),
                    "{case}: {r}"
                );
                assert_eq!(next["tool"], "orbit.task.update", "{case}: {r}");
                assert_eq!(
                    next["input"],
                    json!({"id": tid, "workspace": ws, "status": "done"}),
                    "{case}: {r}"
                );
                assert!(
                    next["also"].as_array().unwrap().iter().all(|alt| {
                        !alt["command"]
                            .as_str()
                            .unwrap_or_default()
                            .contains("recover-claim")
                    }),
                    "{case}: {r}"
                );
            }
        }
    }
}

fn run_stuck_respects_declared_windows_and_progress() {
    let (_root, runtime) = base_runtime();
    let (jobs, now) = (runtime.stored().stores().jobs(), Utc::now());

    // Seed running run started `started` ago; `dl` stamps window, `prog` sets `updated_at`.
    let seed = |job: &str, secs: Option<u64>, started: i64, dl: Option<i64>, prog: Option<i64>| {
        let input = secs.map_or_else(|| json!({}), |s| json!({"for_seconds": s}));
        let id = seed_job_run(
            &runtime,
            job,
            now + Duration::hours(started),
            Some(input.clone()),
            None,
        );
        if let Some(dl_h) = dl {
            let mut st = PipelineState::new(id.clone(), job.into(), input);
            let stamp = (now + Duration::hours(dl_h)).to_rfc3339_opts(SecondsFormat::Secs, true);
            st.record_pipeline_output("open_window", json!({"deadline": stamp}));
            st.updated_at = prog.map_or(now, |h| now + Duration::hours(h));
            jobs.write_run_state(&id, &st).unwrap();
        }
        id
    };

    let healthy = seed("workspace_auto_pipeline", Some(18000), -3, Some(2), Some(0));
    let past_dl = seed("workspace_auto_pipeline", Some(3600), -6, Some(-5), Some(0));
    let stalled = seed(
        "workspace_auto_pipeline",
        Some(18000),
        -3,
        Some(2),
        Some(-3),
    );
    let boundless = seed("some_job", None, -3, None, None);

    let r = op_kind(&runtime, "run_stuck");
    let flagged: Vec<&str> = r["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["refs"]["run_id"].as_str().unwrap())
        .collect();
    assert!(
        !flagged.contains(&healthy.as_str()),
        "healthy window run flagged: {r}"
    );
    for exp in [&past_dl, &stalled, &boundless] {
        assert!(flagged.contains(&exp.as_str()), "missing run {exp}: {r}");
    }
    assert!(
        run_item(&r, &past_dl)["detail"]["declared_deadline"].is_string(),
        "missing declared_deadline: {r}"
    );
}

fn run_paused_probes(rt: &Run, specs: &[(&str, &[&str], bool)]) -> (Value, Value) {
    let pstep = |id: &str| {
        json!({"id": id, "default_input": {"label": id},
               "spec": {"type": "deterministic", "action": "probe", "config": {}}})
    };
    let build_job = |ids: &[&str], parallel: bool| -> JobV2 {
        let steps = if parallel {
            json!([{"id": "fan",
                    "parallel": {"join": {"mode": "all"}, "branches": [pstep(ids[0])]}}])
        } else {
            json!(ids.iter().map(|id| pstep(id)).collect::<Vec<_>>())
        };
        let doc = json!({"schemaVersion": 2, "kind": "Job", "metadata": {"name": "some_job"},
                         "spec": {"state": "enabled", "kind": "workflow", "steps": steps}});
        load_job_asset(&doc.to_string()).unwrap().spec
    };
    let (mut hosts, mut audits) = (Vec::new(), Vec::new());
    let (ws, host_st) = (
        rt.base().workspace_id().unwrap(),
        rt.stored().stores().host_store().clone(),
    );
    let (adir, repo) = (
        &rt.base().paths().audit_dir,
        Some(rt.base().paths().repo_root.as_path()),
    );
    for &(run_id, ids, parallel) in specs {
        let ((etx, erx), (rtx, rrx)) = (mpsc::channel(), mpsc::channel());
        let host = PausingHost {
            runtime: rt.clone(),
            pause_step: (*ids.last().unwrap()).into(),
            entered: etx,
            release: Mutex::new(Some(rrx)),
        };
        hosts.push((run_id, build_job(ids, parallel), host, erx, rtx));
        audits.push(
            V2AuditWriter::with_disk_sinks(adir, host_st.clone(), &ws, run_id, "system", repo)
                .unwrap(),
        );
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = hosts
            .iter()
            .zip(audits)
            .map(|((id, job, host, _, _), audit)| {
                scope.spawn(move || {
                    execute_job_with_resume(job, json!({}), id, audit, host, None).unwrap()
                })
            })
            .collect();
        for (_, _, _, erx, _) in &hosts {
            erx.recv().unwrap();
        }
        let r = op_kind(rt, "run_stuck");
        for (_, _, _, _, rtx) in &hosts {
            let _ = rtx.send(());
        }
        for h in handles {
            h.join().unwrap();
        }
        (r, op_kind(rt, "run_stuck"))
    })
}

fn step_eq(item: &Value, src: &str, id: Option<&str>, st: Option<&str>) {
    assert_eq!(item["detail"]["current_step_source"], src, "{item}");
    assert_eq!(item["detail"]["current_step_id"], json!(id), "{item}");
    assert_eq!(item["detail"]["current_step_status"], json!(st), "{item}");
}

/// A stuck run's item names the run's latest recorded step, so a caller
/// without the operator-only run read can tell an active run from an
/// abandoned one. A run with no recorded step reports null.
fn run_stuck_names_the_current_step() {
    let (_root, runtime) = attention_runtime();
    let jobs = runtime.stored().stores().jobs();
    let started = Utc::now() - Duration::hours(3);

    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead_pid = child.id();
    child.wait().unwrap();
    let seed = |pid: u32, with_state: bool| -> String {
        let run = jobs
            .insert_job_run("some_job", 1, started, Some(json!({})), None)
            .unwrap();
        jobs.mark_job_run_running(&run.run_id, started, pid)
            .unwrap();
        if with_state {
            let st = PipelineState::new(run.run_id.clone(), "some_job".into(), json!({}));
            jobs.write_run_state(&run.run_id, &st).unwrap();
        }
        run.run_id
    };

    let (slow, dead, fresh) = (
        seed(std::process::id(), false),
        seed(dead_pid, false),
        seed(dead_pid, false),
    );
    let [first, second, parallel] = [(); 3].map(|()| seed(std::process::id(), true));
    let resp = json!({"log": "never copied into attention"});
    for (id, idx, target, st) in [
        (&slow, 0, "worktree", JobRunState::Success),
        (&slow, 1, "implement", JobRunState::Success),
        (&dead, 0, "worktree", JobRunState::Failed),
    ] {
        record_step(
            &runtime,
            id,
            (idx, target, st),
            (started, started),
            None,
            Some(resp.clone()),
        );
    }

    #[cfg(unix)]
    let foreign = {
        let id = seed(std::process::id(), false);
        let ns = match orbit_common::process::identity::current_pid_namespace() {
            Some("999999999999") => "999999999998",
            _ => "999999999999",
        };
        let s = format!("ps-lstart-utc-v2:pidns={ns}:1");
        open_db(&runtime)
            .execute(
                "UPDATE job_runs SET pid_start_time = ?1 WHERE run_id = ?2",
                rusqlite::params![s, id],
            )
            .unwrap();
        id
    };

    let probes: &[(&str, &[&str], bool)] = &[
        (&first, &["execute"], false),
        (&second, &["prepare", "execute"], false),
        (&parallel, &["branch_a"], true),
    ];
    let (r, after_finish) = run_paused_probes(&runtime, probes);

    let slow_item = run_item(&r, &slow);
    let (ws, cancel) = (
        runtime.base().workspace_id().unwrap(),
        &slow_item["next"]["also"][0],
    );
    let cancel_in = json!({"run_id": slow, "confirm": true, "workspace": ws});
    assert_eq!(cancel["tool"], "orbit.pipeline.cancel", "{slow_item}");
    assert_eq!(cancel["input"], cancel_in, "{slow_item}");
    let cancel_cmd = format!("orbit --workspace '{ws}' run cancel {slow}");
    assert_eq!(cancel["command"], cancel_cmd, "{slow_item}");
    let reg = runtime.host().tool_registry();
    let (op, call) = reg
        .resolve_tool_call(cancel["tool"].as_str().unwrap(), cancel_in)
        .unwrap();
    assert_eq!(reg.check_input(&op, &call).unwrap(), Vec::<String>::new());
    let slow_live = if cfg!(unix) { "alive" } else { "unknown" };
    assert_eq!(slow_item["detail"]["owner_liveness"], slow_live);
    assert!(slow_item["detail"]["last_progress_at"].is_string());
    assert!(
        !slow_item
            .to_string()
            .contains("never copied into attention"),
        "step output stays out of attention: {slow_item}"
    );

    let (dead_item, fresh_item) = (run_item(&r, &dead), run_item(&r, &fresh));
    #[cfg(unix)]
    {
        assert_eq!(dead_item["detail"]["cause"], "dead_owner");
        assert_eq!(dead_item["detail"]["owner_liveness"], "stopped");
        assert_eq!(fresh_item["detail"]["cause"], "dead_owner");
    }
    assert_eq!(slow_item["detail"]["cause"], "wall_clock_bound");

    step_eq(slow_item, "step_row", Some("implement"), Some("success"));
    step_eq(dead_item, "step_row", Some("worktree"), Some("failed"));
    step_eq(fresh_item, "none", None, None);
    for (id, exp) in [
        (&first, "execute"),
        (&second, "execute"),
        (&parallel, "branch_a"),
    ] {
        step_eq(run_item(&r, id), "audit", Some(exp), None);
    }
    step_eq(
        run_item(&after_finish, &first),
        "audit",
        Some("execute"),
        Some("success"),
    );
    #[cfg(unix)]
    if !cfg!(target_os = "linux")
        || orbit_common::process::identity::current_pid_namespace().is_some()
    {
        let foreign_item = run_item(&r, &foreign);
        assert_eq!(foreign_item["detail"]["owner_liveness"], "unknown");
        assert_eq!(foreign_item["detail"]["cause"], "wall_clock_bound");
    }
}

fn owner_run_failed_skips_a_terminal_task_and_keeps_an_open_one() {
    let (_root, runtime) = attention_runtime();
    let (done, done_run) = fail_task_run(&runtime, "Settled owner task", TaskStatus::Review);
    settle_task(&runtime, &done);
    let (open, open_run) = fail_task_run(&runtime, "Open owner task", TaskStatus::Backlog);
    let raw = "recorded worker process is no longer alive";
    let now = Utc::now();
    record_step(
        &runtime,
        &open_run,
        (0, "implement_one", JobRunState::Interrupted),
        (now, now),
        Some(("worker_terminated", raw.into())),
        None,
    );

    let r = op_kind(&runtime, "run_failed");
    assert!(
        !r["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["refs"]["run_id"] == done_run),
        "a terminal owner task suppresses its failed run: {r}"
    );
    let item = one_item(&r, "owner run_failed");
    assert_eq!(item["refs"]["run_id"], open_run, "{r}");
    assert_eq!(item["refs"]["task_id"], open, "{r}");
    assert_eq!(item["reason"], raw, "{r}");
    assert_eq!(
        item["detail"]["error_sentence"], "The run's process ended before the run was finished",
        "the item says what its run page says: {r}"
    );
    assert_run_failed_claim(item, false, false, "medium");
    assert!(
        run_failed_degraded(&r).is_empty(),
        "the owner can read task status, so run_failed is not degraded: {r}"
    );
}

/// A failed child whose step recorded `child_code` and a failed parent whose
/// own step recorded `parent_code`. The parent names no child until
/// [`link_child`] records the dispatch.
fn failed_parent_and_child(
    rt: &Run,
    child_code: Option<&str>,
    parent_code: Option<&str>,
) -> (String, String) {
    let now = Utc::now();
    let child = seed_job_run(rt, "task_pr_pipeline", now, None, Some(JobRunState::Failed));
    record_step(
        rt,
        &child,
        (0, "implement_one", JobRunState::Failed),
        (now, now),
        child_code.map(|code| (code, "raw child text".into())),
        None,
    );
    let parent = seed_job_run(
        rt,
        "workspace_auto_pipeline",
        now,
        None,
        Some(JobRunState::Failed),
    );
    if let Some(code) = parent_code {
        record_step(
            rt,
            &parent,
            (0, "fan_out", JobRunState::Failed),
            (now, now),
            Some((code, "raw parent text".into())),
            None,
        );
    }
    (parent, child)
}

fn link_child(rt: &Run, parent: &str, child: &str) {
    // `update_run_state` skips a run with no checkpoint yet, and the parent
    // has none, so start its state here.
    let initial = PipelineState::new(
        parent.to_string(),
        "workspace_auto_pipeline".into(),
        json!({}),
    );
    rt.stored()
        .stores()
        .jobs()
        .update_or_initialize_run_state(parent, &initial, &mut |_, state| {
            state.record_child_dispatch(ChildDispatch::submitted(
                child.to_string(),
                "task_pr_pipeline".into(),
                "invoke_detached".into(),
                false,
                false,
                Utc::now(),
            ));
            Ok(())
        })
        .unwrap();
}

fn parent_run_failed_names_the_child_root_cause_sentence() {
    let (_root, runtime) = attention_runtime();
    let (parent, child) = failed_parent_and_child(&runtime, Some("worker_terminated"), None);
    let sentence = "The run's process ended before the run was finished";

    let before = op_kind(&runtime, "run_failed");
    let parent_before = run_item(&before, &parent);
    assert!(
        parent_before["detail"]["error_sentence"].is_null(),
        "no child is named yet, so no sentence: {before}"
    );
    let fingerprint = parent_before["fingerprint"].clone();

    link_child(&runtime, &parent, &child);
    let r = op_kind(&runtime, "run_failed");
    let item = run_item(&r, &parent);
    assert_eq!(
        item["detail"]["error_sentence"], sentence,
        "the parent carries its child's root-cause sentence: {r}"
    );
    assert_eq!(
        run_item(&r, &child)["detail"]["error_sentence"],
        sentence,
        "the child's own item says the same sentence: {r}"
    );
    assert_eq!(
        item["fingerprint"], fingerprint,
        "the sentence is not part of the fingerprint: {r}"
    );
    assert_run_failed_claim(item, false, false, "medium");
}

fn parent_run_failed_keeps_its_own_or_a_null_sentence() {
    // Each case gets its own runtime: `run_failed` keeps only the newest run
    // per job and task, so two parents of one job would fold into one item.
    for (child_code, parent_code, expected) in [
        // A child code Orbit does not define names no sentence.
        (Some("agent_made_up_code"), None, Value::Null),
        // A child with no code at all names no sentence.
        (None, None, Value::Null),
        // The parent's own step code stands; the child's sentence does not replace it.
        (
            Some("worker_terminated"),
            Some("worker_resource_limit"),
            json!("The run used more of the machine than it may and was stopped"),
        ),
    ] {
        let (_root, runtime) = attention_runtime();
        let (parent, child) = failed_parent_and_child(&runtime, child_code, parent_code);
        link_child(&runtime, &parent, &child);
        let r = op_kind(&runtime, "run_failed");
        let item = run_item(&r, &parent);
        assert_eq!(
            item["detail"]["error_sentence"], expected,
            "child {child_code:?}, parent {parent_code:?}: {r}"
        );
        assert_run_failed_claim(item, false, false, "medium");
    }
}

fn a_taskless_run_failure_is_superseded_only_by_a_taskless_submission() {
    let (_root, runtime) = attention_runtime();
    let bare = fail_run(&runtime, None);
    let task = add_named_task(&runtime, "Bound to the same job", TaskStatus::Backlog);
    seed_job_run(
        &runtime,
        "task_pr_pipeline",
        Utc::now(),
        Some(json!({"task_id": task})),
        Some(JobRunState::Success),
    );
    let r = op_kind(&runtime, "run_failed");
    let item = one_item(&r, "a task-bound run is another subject");
    assert_eq!(item["refs"]["run_id"], bare, "{r}");

    // Still running since before the failure window, so only the store lookup
    // can find it.
    seed_job_run(
        &runtime,
        "task_pr_pipeline",
        Utc::now() - Duration::hours(72),
        None,
        None,
    );
    let r = op_kind(&runtime, "run_failed");
    empty(&r["items"], "a newer taskless submission supersedes");
}

fn follower_run_failed_degrades_when_the_owner_task_status_cannot_be_read() {
    let (_root, runtime) = attention_runtime();
    let (done, done_run) = fail_task_run(&runtime, "Done on the shared store", TaskStatus::Review);
    settle_task(&runtime, &done);
    let (_, open_run) = fail_task_run(&runtime, "Open on the shared store", TaskStatus::Backlog);
    let replica = replica_rt(runtime);

    let r = op_kind(&replica, "run_failed");
    assert_eq!(r["items"].as_array().unwrap().len(), 2, "{r}");
    let settled = run_item(&r, &done_run);
    assert_eq!(settled["refs"]["task_id"], done, "{r}");
    assert_run_failed_claim(settled, false, false, "medium");
    assert_run_failed_claim(run_item(&r, &open_run), false, false, "medium");
    let degraded = run_failed_degraded(&r);
    assert_eq!(degraded.len(), 1, "{r}");
    assert_eq!(degraded[0]["code"], "source_unavailable", "{r}");
    let msg = "Task records on a replica are not authoritative; read the workspace owner";
    assert_eq!(degraded[0]["message"], msg, "{r}");

    // A failed run that names no task does not, by itself, degrade the kind.
    let (_taskless_root, taskless) = attention_runtime();
    let taskless = replica_rt(taskless);
    let bare = fail_run(&taskless, None);
    let r = op_kind(&taskless, "run_failed");
    let item = run_item(&r, &bare);
    assert!(!item["refs"]["task_id"].is_string(), "{r}");
    assert_run_failed_claim(item, false, false, "medium");
    assert!(
        run_failed_degraded(&r).is_empty(),
        "a taskless follower failure is not an owner-status gap: {r}"
    );
}

fn watcher_supersession_requires_a_newer_verified_delivery() {
    let (_root, rt) = attention_runtime();
    let (jobs, db, now) = (rt.stored().stores().jobs(), open_db(&rt), Utc::now());
    for (title, newer, delivery, matches_task) in [
        ("Replaced", true, true, true),
        ("Current parent", false, true, true),
        ("Different job", true, false, true),
        ("Different task", true, true, false),
    ] {
        let task = add_named_task(&rt, title, TaskStatus::Backlog);
        let inp = Some(json!({"task_ids": [task]}));
        let wid = seed_job_run(
            &rt,
            "task_pr_watch_pipeline",
            now,
            inp,
            Some(JobRunState::Failed),
        );
        let before = op_kind(&rt, "run_failed");
        let original_next = run_item(&before, &wid)["next"].clone();
        let job_id = if delivery {
            "task_pr_pipeline"
        } else {
            "other_job"
        };
        let target = if matches_task { task.as_str() } else { "other" };
        let owner = jobs
            .insert_job_run(job_id, 1, now, Some(json!({"task_ids": [target]})), None)
            .unwrap();
        // Explicit timestamps make ordering independent of clock resolution.
        let ow_time = (now + Duration::minutes(if newer { 1 } else { -1 })).to_rfc3339();
        db.execute(
            "UPDATE job_runs SET created_at = ?1 WHERE run_id = ?2",
            rusqlite::params![ow_time, owner.run_id],
        )
        .unwrap();
        let p = TaskUpdateParams {
            job_run_id: Some(Some(owner.run_id)),
            ..Default::default()
        };
        task::update_task_with_identity(&rt, &task, p, Some("codex".into()), None).unwrap();
        let r = op_kind(&rt, "run_failed");
        let item = run_item(&r, &wid);
        if newer && delivery && matches_task {
            assert_eq!(item["detail"]["superseded"], true, "{item}");
            assert_eq!(item["next"]["tool"], "orbit.task.show", "{item}");
            assert_eq!(item["next"]["input"]["id"], task, "{item}");
            assert!(!item["next"].to_string().contains("resume"), "{item}");
        } else {
            assert!(item["detail"]["superseded"].is_null(), "{item}");
            assert_eq!(item["next"], original_next, "{item}");
        }
    }
}

fn claim_stale_attention_suggests_a_bounded_claims_listing() {
    let (_root, runtime) = attention_runtime();
    let task_id = add_named_task(&runtime, "Stale claim attention", TaskStatus::Backlog);
    seed_bound_claim(
        &runtime,
        &task_id,
        "stale-attention",
        ExecutionClaimPhase::Running,
        ATTENTION_HOST,
    );

    let response = op_kind(&runtime, "claim_stale");
    let item = one_item(&response, "claim_stale");
    let claims = &item["next"]["also"][0];
    assert_eq!(claims["tool"], "orbit.drain.claims", "{item}");
    assert_eq!(claims["input"]["task_id"], task_id, "{item}");
    assert_eq!(claims["input"]["state"], "active", "{item}");
    let command = claims["command"].as_str().unwrap_or_default();
    assert!(
        command.starts_with("ORBIT_OPERATOR=1 orbit --workspace "),
        "{item}"
    );
    assert!(command.contains(&task_id), "{item}");
    assert!(command.contains("\"state\":\"active\""), "{item}");
}

fn run_stuck_names_memory_for_a_run_its_worker_records_as_stalled() {
    let (_root, rt) = attention_runtime();
    let task_id = add_named_task(&rt, "Stalled on memory", TaskStatus::InProgress);
    // Far inside the wall-clock bound, so only the stall can raise it.
    let started = Utc::now() - Duration::minutes(40);
    let run_id = seed_job_run(
        &rt,
        "memory-job",
        started,
        Some(json!({"task_id": task_id})),
        None,
    );
    let ws = rt.base().workspace_id().unwrap();
    let observe = |since: Option<DateTime<Utc>>, observed: DateTime<Utc>| {
        rt.stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.run_memory_pressure()
                    .observe(&ws, &run_id, since, observed)
            })
            .unwrap();
    };
    empty(&op_kind(&rt, "run_stuck")["items"], "no pressure recorded");

    let since = Utc::now() - Duration::minutes(25);
    observe(Some(since), Utc::now());
    let response = op_kind(&rt, "run_stuck");
    let item = one_item(&response, "stalled run");
    assert_eq!(item["detail"]["cause"], "memory_pressure", "{item}");
    assert_eq!(item["refs"]["run_id"], run_id, "{item}");
    assert_eq!(item["host"]["machine_id"], ATTENTION_HOST, "{item}");
    has(&item["reason"], "memory limit for 25 minutes");
    assert_eq!(item["next"]["input"]["action"], "show", "{item}");
    let age = item["age_seconds"].as_u64().unwrap();
    assert!((1500..1560).contains(&age), "{item}");

    // A worker that died without clearing its record stops counting.
    observe(Some(since), Utc::now() - Duration::minutes(16));
    empty(&op_kind(&rt, "run_stuck")["items"], "stale record");
    observe(None, Utc::now());
    empty(&op_kind(&rt, "run_stuck")["items"], "pressure ended");
    observe(Some(since), Utc::now());
    rt.stored()
        .stores()
        .jobs()
        .finalize_job_run(&run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();
    empty(&op_kind(&rt, "run_stuck")["items"], "finished run");
}

fn an_expired_claim_with_a_live_local_run_suggests_inspecting_the_run_first() {
    let (_root, rt) = attention_runtime();
    let task_id = add_named_task(&rt, "Outlived its reservation", TaskStatus::InProgress);
    // `seed_job_run` records this test process as the worker, so it is alive.
    let run_id = seed_job_run(&rt, "leaf-job", Utc::now(), None, None);
    seed_bound_claim(
        &rt,
        &task_id,
        &run_id,
        ExecutionClaimPhase::Running,
        ATTENTION_HOST,
    );
    expire_claim(&rt, &format!("claim-{run_id}"));

    let response = op_kind(&rt, "claim_stale");
    let item = one_item(&response, "expired claim, live run");
    assert_eq!(item["next"]["tool"], "orbit.run", "{item}");
    assert_eq!(item["next"]["input"]["id"], run_id, "{item}");
    assert_eq!(item["detail"]["run_alive"], true, "{item}");
    assert!(
        !item["next"].to_string().contains("recover"),
        "recovery is not offered while the run works: {item}"
    );

    rt.stored()
        .stores()
        .jobs()
        .finalize_job_run(&run_id, JobRunState::Failed, Utc::now(), None)
        .unwrap();
    let response = op_kind(&rt, "claim_stale");
    let item = one_item(&response, "expired claim, ended run");
    assert_eq!(item["next"]["tool"], "orbit.task.recover", "{item}");
}

/// The inspection command is copied into a shell, so it must read back as the
/// arguments it was built from even when an ID holds spaces or an apostrophe.
fn the_run_inspection_command_survives_shell_parsing() {
    const RUN: &str = "leaf o'clock run";
    let words = |item: &Value| {
        let command = item["next"]["command"].as_str().unwrap();
        orbit_config::read_shell_words(command).unwrap_or_else(|e| panic!("{e:?}: {command}"))
    };
    let (_root, rt) = attention_runtime();
    let ws = rt.base().workspace_id().unwrap();

    // A live run on this host.
    let task_id = add_named_task(&rt, "Local leaf", TaskStatus::InProgress);
    let seeded = seed_job_run(&rt, "leaf-job", Utc::now(), None, None);
    open_db(&rt)
        .execute(
            "UPDATE job_runs SET run_id = ?1 WHERE run_id = ?2",
            [RUN, &seeded],
        )
        .unwrap();
    seed_bound_claim(
        &rt,
        &task_id,
        RUN,
        ExecutionClaimPhase::Running,
        ATTENTION_HOST,
    );
    expire_claim(&rt, &format!("claim-{RUN}"));
    let response = op_kind(&rt, "claim_stale");
    let item = one_item(&response, "live local run");
    assert_eq!(
        words(item),
        ["orbit", "--workspace", &ws, "run", "show", RUN],
        "{item}"
    );

    // The same run ID on another machine, whose own ID needs quoting too.
    let (_root, rt) = attention_runtime();
    let ws = rt.base().workspace_id().unwrap();
    let machine = "dan's build host";
    let task_id = add_named_task(&rt, "Remote leaf", TaskStatus::InProgress);
    seed_bound_claim(&rt, &task_id, RUN, ExecutionClaimPhase::Running, machine);
    rt.stored()
        .stores()
        .tasks()
        .record_leaf_observation(
            &format!("claim-{RUN}"),
            &LeafObservation {
                machine_id: machine.into(),
                run_id: RUN.into(),
                received_at: Utc::now(),
                memory_stalled_since: Some(Utc::now() - Duration::minutes(25)),
            },
        )
        .unwrap();
    let response = op_kind(&rt, "run_stuck");
    let item = one_item(&response, "stalled remote run");
    let words = words(item);
    assert_eq!(
        words[..words.len() - 1],
        [
            "orbit",
            "--workspace",
            &format!("{machine}/{ws}"),
            "tool",
            "run",
            "orbit.run",
            "--input"
        ],
        "{item}"
    );
    let input: Value = serde_json::from_str(words.last().unwrap()).unwrap();
    assert_eq!(input, json!({"action": "show", "id": RUN}), "{item}");
}

/// Put a seeded claim's reservation in the past.
pub(crate) fn expire_claim(rt: &Run, claim_id: &str) {
    let changed = open_db(rt)
        .execute(
            "UPDATE task_coordination_rows
             SET payload_json = CASE kind
                 WHEN 'distributed-execution-claim-v1'
                     THEN json_set(payload_json, '$.reservation_expires_at', ?2)
                 ELSE json_set(payload_json, '$.claim.reservation_expires_at', ?2) END
             WHERE row_id = ?1
               AND kind IN ('distributed-execution-claim-v1', 'distributed-claim-lifecycle-v1')",
            rusqlite::params![claim_id, (Utc::now() - Duration::minutes(5)).to_rfc3339()],
        )
        .unwrap();
    assert!(changed > 0, "claim {claim_id} has rows");
}

fn run_failed_settled_claims_are_not_held_and_a_live_claim_is() {
    use ExecutionClaimPhase::{Failed, Landed, Revoked, Running};
    let (_root, runtime) = attention_runtime();
    let seeded: Vec<_> = [
        (
            "Failed claim",
            Failed,
            ATTENTION_HOST,
            false,
            true,
            "medium",
        ),
        (
            "Landed claim",
            Landed,
            ATTENTION_HOST,
            false,
            true,
            "medium",
        ),
        (
            "Revoked claim",
            Revoked,
            ATTENTION_HOST,
            false,
            true,
            "medium",
        ),
        ("Running claim", Running, ATTENTION_HOST, true, true, "high"),
        (
            "Other host claim",
            Running,
            "other-host",
            false,
            false,
            "medium",
        ),
    ]
    .into_iter()
    .map(|(title, phase, host, held, leaf, sev)| {
        let (task, run_id) = fail_task_run(&runtime, title, TaskStatus::Backlog);
        seed_bound_claim(&runtime, &task, &run_id, phase, host);
        (run_id, held, leaf, sev)
    })
    .collect();

    let r = op_kind(&runtime, "run_failed");
    assert_eq!(r["items"].as_array().unwrap().len(), 5, "{r}");
    for (run_id, held, leaf, sev) in seeded {
        assert_run_failed_claim(run_item(&r, &run_id), held, leaf, sev);
    }
    assert!(
        run_failed_degraded(&r).is_empty(),
        "owner claim inspection is not a replica status gap: {r}"
    );
}

fn a_replica_leaves_claims_to_the_owner_and_says_who_a_gap_could_miss() {
    let (_root, rt) = attention_runtime();
    fail_task_run(&rt, "Failed on a follower", TaskStatus::Backlog);
    let replica = replica_rt(rt);
    let mut aggregator = session(McpCapability::Operator);
    aggregator.mcp_client_name = Some("orbit-federated-mux".into());
    let gaps = |response: &Value| {
        response["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (entry["kind"].to_string(), entry["awaits"].to_string()))
            .collect::<BTreeMap<_, _>>()
    };
    let run_failed = (r#""run_failed""#.to_string(), r#""agent""#.to_string());
    let claim_stale = (r#""claim_stale""#.to_string(), r#""operator""#.to_string());
    let input = json!({"kind": ["run_failed", "claim_stale"]});

    let direct = call(&replica, input.clone(), &session(McpCapability::Operator));
    assert_eq!(
        gaps(&direct),
        BTreeMap::from([run_failed.clone(), claim_stale]),
        "{direct}"
    );
    let mut candidate = input;
    candidate["candidate_read"] = json!(true);
    let candidate = call(&replica, candidate, &aggregator);
    assert_eq!(
        gaps(&candidate),
        BTreeMap::from([run_failed]),
        "{candidate}"
    );
}

fn follower_run_failed_settled_local_pull_is_not_a_held_claim() {
    use LocalPullPhase::{Launched, Settled};
    let (_root, rt) = attention_runtime();
    let (_, settled_run) = fail_task_run(&rt, "Settled pull", TaskStatus::Backlog);
    let (_, live_run) = fail_task_run(&rt, "Live pull", TaskStatus::Backlog);
    seed_local_pull(&rt, &settled_run, Settled, "pull-settled");
    seed_local_pull(&rt, &live_run, Launched, "pull-launched");
    let replica = replica_rt(rt);

    let r = op_kind(&replica, "run_failed");
    assert_eq!(r["items"].as_array().unwrap().len(), 2, "{r}");
    assert_run_failed_claim(run_item(&r, &settled_run), false, true, "medium");
    assert_run_failed_claim(run_item(&r, &live_run), true, true, "high");
    let degraded = run_failed_degraded(&r);
    assert_eq!(
        degraded.len(),
        1,
        "task-naming follower runs still say the owner status was not read: {r}"
    );
    assert_eq!(degraded[0]["code"], "source_unavailable", "{r}");
}

fn run_git(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn setup_diverged_owner_base(repo: &Path) -> (String, String, String) {
    run_git(repo, &["init", "-b", "agent-main"]);
    run_git(repo, &["config", "user.email", "test@example.com"]);
    run_git(repo, &["config", "user.name", "Test"]);
    std::fs::write(repo.join("tracked.txt"), "base").unwrap();
    for args in [
        vec!["add", "tracked.txt"],
        vec!["commit", "-m", "base"],
        vec!["commit", "--allow-empty", "-m", "local delivery [ORB-123]"],
    ] {
        run_git(repo, &args);
    }
    let (local, base) = (
        run_git(repo, &["rev-parse", "HEAD"]),
        run_git(repo, &["rev-parse", "HEAD~1"]),
    );
    run_git(repo, &["checkout", "--detach", &base]);
    run_git(repo, &["commit", "--allow-empty", "-m", "remote change"]);
    let remote = run_git(repo, &["rev-parse", "HEAD"]);
    run_git(
        repo,
        &["update-ref", "refs/remotes/origin/agent-main", &remote],
    );
    run_git(repo, &["checkout", "agent-main"]);
    (base, local, remote)
}

fn record_setup(
    rt: &Run,
    job: &str,
    inp: Value,
    t: [DateTime<Utc>; 4],
    err: Option<String>,
) -> String {
    // A held run records its refusal on a diagnostic step for the job; only a
    // successful run records its setup, under the shipped step id.
    let (target_type, target, st) = if err.is_some() {
        (JobTargetType::Job, job, JobRunState::Held)
    } else {
        (JobTargetType::Activity, "worktree", JobRunState::Success)
    };
    let run_id = seed_job_run(rt, job, t[0], Some(inp), None);
    let err = err.map(|m| ("delivery_stale_branch", m));
    record_typed_step(
        rt,
        &run_id,
        target_type,
        (0, target, st),
        (t[1], t[2]),
        err,
        None,
    );
    rt.stored()
        .stores()
        .jobs()
        .finalize_job_run(&run_id, st, t[3], None)
        .unwrap();
    run_id
}

fn sync_in(branch: &str, sync: &str) -> Value {
    json!({"base_branch": branch, "base_sync": sync})
}

fn raw_step(
    conn: &rusqlite::Connection,
    ws: &str,
    run_id: &str,
    step: (usize, &str, &str, &str),
    ts: &str,
    err: Option<(&str, &str)>,
) {
    let (ec, em) = (err.map(|e| e.0), err.map(|e| e.1));
    conn.execute(
        "INSERT INTO job_run_steps(workspace_id, run_id, step_index, target_type, target_id, state, started_at, finished_at, duration_ms, error_code, error_message, agent_response_json) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, 1, ?8, ?9, '{malformed')",
        rusqlite::params![ws, run_id, step.0, step.1, step.2, step.3, ts, ec, em],
    ).unwrap();
}

fn raw_run(
    tx: &rusqlite::Transaction<'_>,
    ws: &str,
    run: (&str, &str, &str),
    ts: &str,
    input: &str,
) {
    tx.execute(
        "INSERT INTO job_runs(run_id, workspace_id, job_id, attempt, state, scheduled_at, started_at, finished_at, duration_ms, created_at, input_json) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?5, ?5, 1, ?5, ?6)",
        rusqlite::params![run.0, ws, run.1, run.2, ts, input],
    ).unwrap();
}

fn insert_historical_setup_runs(rt: &Run, at: DateTime<Utc>, count: usize) {
    let (mut db, ws, ts) = (
        open_db(rt),
        rt.base().workspace_id().unwrap(),
        at.to_rfc3339(),
    );
    let tx = db.transaction().unwrap();
    let jobs = [
        "task_pr_pipeline",
        "task_local_pipeline",
        "task_claimed_pr_pipeline",
        "task_claimed_local_pipeline",
    ];
    let states = ["held", "failed", "success", "success", "success", "success"];
    let blob = "x".repeat(512);
    for i in 0..count {
        let (st, id) = (states[i % 6], format!("hist-run-{i}"));
        let sync = if i % 4 == 1 { "local" } else { "remote" };
        let input = json!({
            "base_branch": "agent-main", "base_sync": sync,
            "task_ids": ["ORB-99999", "ORB-99998"], "huge_unprojected_blob": blob,
        })
        .to_string();
        raw_run(&tx, &ws, (&id, jobs[i % 4], st), &ts, &input);
        if st == "success" {
            for (idx, step) in ["worktree", "implement"].into_iter().enumerate() {
                raw_step(&tx, &ws, &id, (idx, "activity", step, st), &ts, None);
            }
        } else {
            let err = Some(("baseline_red", "baseline is red"));
            raw_step(&tx, &ws, &id, (0, "job", jobs[i % 4], st), &ts, err);
        }
    }
    tx.commit().unwrap();
}

#[test]
fn stale_owner_base_attention_deduplicates_and_clears() {
    let fx = StaleBaseFx::new();
    fx.hold("agent-main", 0);
    fx.hold("agent-main", 1);

    let r = fx.assert_hold("agent-main", "deduplicated hold");
    let item = &r["items"][0];
    assert_eq!(item["detail"]["owner_only_commits"][0]["sha"], fx.local);
    assert_eq!(
        item["detail"]["owner_only_commits"][0]["task_id"],
        "ORB-123"
    );

    fx.dirty("dirty diverged");
    assert_eq!(fx.query()["items"][0]["detail"]["tracked_changes"], true);

    fx.reset(&fx.local);
    assert_eq!(fx.query()["items"][0]["id"], item["id"]);

    fx.reset(&fx.base);
    fx.dirty("dirty");
    let dirty = fx.query();
    let d_item = &dirty["items"][0];
    assert_eq!(d_item["detail"]["ahead"], 0, "{dirty}");
    assert_eq!(d_item["detail"]["tracked_changes"], true);
    has(&d_item["reason"], "tracked changes");
    has(
        &d_item["next"]["command"],
        "status --short --untracked-files=no",
    );
    has(&d_item["next"]["command"], fx.repo.to_str().unwrap());

    fx.reset(&fx.base);
    fx.assert_cleared("clean checkout");
    fx.reset(&fx.local);
    fx.ok("agent-main", 2);
    fx.assert_cleared("cleared after success");
}

/// A Git command may hold the checkout, so the status read must not write its
/// index, not even to refresh the recorded file times.
#[test]
fn stale_owner_base_attention_leaves_the_checkout_index_unchanged() {
    let fx = StaleBaseFx::new();
    fx.hold("agent-main", 0);
    std::fs::File::options()
        .write(true)
        .open(fx.repo.join("tracked.txt"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    let index = || std::fs::read(fx.repo.join(".git/index")).unwrap();
    let before = index();

    let r = fx.assert_hold("agent-main", "stale file time");

    assert_eq!(r["items"][0]["detail"]["tracked_changes"], false, "{r}");
    assert!(index() == before, "the attention read wrote the index");
}

#[test]
fn stale_owner_base_attention_keeps_diverged_alert_when_checkout_is_gone() {
    let fx = StaleBaseFx::new();
    let msg = fx.msg(
        &fx._root.path().join("moved-checkout"),
        "agent-main",
        &fx.local,
    );
    fx.local_run("agent-main", 0, Some(msg));

    let r = fx.assert_hold("agent-main", "checkout gone");
    let item = &r["items"][0];
    assert!(item["detail"]["tracked_changes"].is_null(), "{r}");
    assert_eq!(item["detail"]["tracked_status"], "unavailable");
    has(&item["reason"], "tracked status unavailable");
    let d = unavail(&r, None, "gone checkout");
    assert_eq!(d["subject"], "agent-main", "{r}");
    has(&d["message"], "recorded checkout");

    // A behind-only hold whose cleanliness cannot be read stays degraded.
    fx.reset(&fx.base);
    let behind_only = fx.query();
    empty(&behind_only["items"], "behind_only");
    unavail(&behind_only, None, "behind_only");
}

#[test]
fn stale_owner_base_attention_bounds_commits_and_reads_trailers() {
    let fx = StaleBaseFx::new();
    for i in 0..21 {
        let msg = format!("delivery {i}");
        fx.git(&[
            "commit",
            "--allow-empty",
            "-m",
            &msg,
            "-m",
            "Orbit-Task: ORB-456",
        ]);
    }
    let local = fx.git(&["rev-parse", "HEAD"]);
    let msg = fx.msg(&fx.repo, "agent-main", &local);
    fx.local_run("agent-main", 0, Some(msg));
    let r = fx.query();
    let detail = &r["items"][0]["detail"];
    assert_eq!(detail["ahead"], 22, "{r}");
    let commits = detail["owner_only_commits"].as_array().unwrap();
    assert_eq!(commits.len(), 20);
    assert_eq!(commits[0]["task_id"], "ORB-456");
}

#[test]
fn stale_owner_base_attention_continues_after_unavailable_newer_base() {
    let fx = StaleBaseFx::new();
    fx.hold("agent-main", 0);
    fx.hold("missing-base", 1);

    let r = fx.assert_hold("agent-main", "older valid base survives");
    let d = unavail(&r, Some("delivery_stale_base"), "missing");
    assert_eq!(d["subject"], "missing-base", "{r}");
    has(&d["message"], "missing-base");
    has(&d["message"], "refs/heads/missing-base");
}

#[test]
fn stale_owner_base_attention_ignores_earlier_admitted_overlapping_run_finishing_later() {
    let fx = StaleBaseFx::new();
    let timed = |r0, s0, s1, r1| {
        let t = [fx.at(r0), fx.at(s0), fx.at(s1), fx.at(r1)];
        record_setup(
            &fx.runtime,
            "task_local_pipeline",
            sync_in("agent-main", "local"),
            t,
            None,
        );
    };

    // Run 1 passed setup before the t2 hold and finished at t3 > t2; run 2 overlapped it.
    timed(0, 0, 1, 10);
    timed(0, 1, 6, 12);
    fx.hold("agent-main", 5);
    fx.assert_hold("agent-main", "overlapping setup ignored");

    timed(20, 20, 21, 25);
    fx.assert_cleared("cleared by newer local-base admission");
}

/// Only a successful later delivery clears the hold. A still-running later
/// delivery records its admitted setup only in its pipeline checkpoint, and
/// a failed or held one keeps that checkpoint beside a single diagnostic
/// job step; neither writes the Activity row a successful run records.
#[test]
fn stale_owner_base_attention_clears_only_after_a_later_delivery_succeeds() {
    let fx = StaleBaseFx::new();
    fx.hold("agent-main", 0);

    let running = fx.admitted_later_run(10);
    fx.assert_hold("agent-main", "running later delivery does not clear");

    for (secs, state, label) in [
        (
            20,
            JobRunState::Failed,
            "failed later delivery does not clear",
        ),
        (30, JobRunState::Held, "held later delivery does not clear"),
    ] {
        let run_id = if state == JobRunState::Failed {
            let id = running.clone();
            record_typed_step(
                &fx.runtime,
                &id,
                JobTargetType::Job,
                (0, "task_local_pipeline", state),
                (fx.at(secs), fx.at(secs + 1)),
                Some(("step_failed", "a later step failed".into())),
                None,
            );
            id
        } else {
            let id = fx.admitted_later_run(secs);
            record_typed_step(
                &fx.runtime,
                &id,
                JobTargetType::Job,
                (0, "task_local_pipeline", state),
                (fx.at(secs + 5), fx.at(secs + 6)),
                Some(("held", "a later step held the run".into())),
                None,
            );
            id
        };
        fx.runtime
            .stored()
            .stores()
            .jobs()
            .finalize_job_run(&run_id, state, fx.at(secs + 6), None)
            .unwrap();
        fx.assert_hold("agent-main", label);
    }

    fx.ok("agent-main", 40);
    fx.assert_cleared("successful later delivery clears");
}

#[test]
fn stale_owner_base_attention_ignores_later_remote_sync_runs() {
    let fx = StaleBaseFx::new();
    fx.hold("agent-main", 0);
    let (remote, bare) = (
        sync_in("agent-main", "remote"),
        json!({"base_branch": "agent-main"}),
    );
    fx.rec_series(&[
        ("task_pr_pipeline", remote.clone()),
        ("task_claimed_pr_pipeline", remote.clone()),
        ("task_local_pipeline", remote),
        ("task_local_pipeline", bare.clone()),
    ]);
    fx.assert_hold("agent-main", "remote sync does not clear");

    fx.ok("agent-main", 10);
    fx.assert_cleared("cleared by local sync");

    // A claimed local leaf (defaulting base_sync to local) also clears a newer hold.
    let (job, msg) = (
        "task_claimed_local_pipeline",
        fx.msg(&fx.repo, "agent-main", &fx.local),
    );
    fx.rec(job, bare.clone(), 20, Some(msg));
    fx.assert_hold("agent-main", "reheld by claimed local leaf");

    fx.rec(job, bare, 21, None);
    fx.assert_cleared("cleared by claimed local leaf");
}

#[test]
fn stale_owner_base_attention_clears_same_host_beyond_other_host_page() {
    let fx = StaleBaseFx::new();
    let held = fx.hold("agent-main", 0);
    let (mut db, ws) = (
        open_db(&fx.runtime),
        fx.runtime.base().workspace_id().unwrap(),
    );
    let local = json!({"machine_id": ATTENTION_HOST}).to_string();
    let remote = json!({"machine_id": "host-remote"}).to_string();
    db.execute(
        "UPDATE job_runs SET executed_on_json = ?1 WHERE workspace_id = ?2 AND run_id = ?3",
        rusqlite::params![local, ws, held],
    )
    .unwrap();
    let tx = db.transaction().unwrap();
    for i in 0..65 {
        let id = format!("other-host-{i:03}");
        let ts = fx.at(20 + i).to_rfc3339();
        raw_run(
            &tx,
            &ws,
            (&id, "task_local_pipeline", "success"),
            &ts,
            &sync_in("agent-main", "local").to_string(),
        );
        raw_step(
            &tx,
            &ws,
            &id,
            (0, "activity", "worktree", "success"),
            &ts,
            None,
        );
        tx.execute(
            "UPDATE job_runs SET executed_on_json = ?1 WHERE workspace_id = ?2 AND run_id = ?3",
            rusqlite::params![remote, ws, id],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    fx.assert_hold("agent-main", "other hosts cannot clear the hold");

    let success = fx.ok("agent-main", 10);
    db.execute(
        "UPDATE job_runs SET executed_on_json = ?1 WHERE workspace_id = ?2 AND run_id = ?3",
        rusqlite::params![local, ws, success],
    )
    .unwrap();
    fx.assert_cleared("same-host success behind other hosts clears the hold");
}

#[test]
fn stale_owner_base_attention_bounds_queries_across_historical_runs() {
    let fx = StaleBaseFx::new();
    insert_historical_setup_runs(&fx.runtime, fx.now - Duration::hours(2), 240);

    let before = counters();
    let r = fx.query();
    empty(&r["items"], "empty history");
    empty(&r["degraded"], "empty history");
    qdelta(before, 0, Some(0), "empty history");

    let (db, ws) = (
        open_db(&fx.runtime),
        fx.runtime.base().workspace_id().unwrap(),
    );
    let local_in =
        json!({"base_branch": "agent-main", "base_sync": "local", "extra_payload": "ignored"});
    let rec_bad = |secs, step_st, err| {
        let id = fx.rec("task_local_pipeline", local_in.clone(), secs, err);
        raw_step(
            &db,
            &ws,
            &id,
            (1, "activity", "implement", step_st),
            &fx.at(secs).to_rfc3339(),
            None,
        );
    };
    rec_bad(0, "failed", Some(fx.msg(&fx.repo, "agent-main", &fx.local)));
    fx.rec_series(&[
        ("task_pr_pipeline", sync_in("agent-main", "remote")),
        ("task_local_pipeline", sync_in("other-branch", "local")),
    ]);

    let before = counters();
    fx.assert_hold("agent-main", "held under historical runs");
    qdelta(before, 0, Some(1), "only matching held run hydrated");

    rec_bad(10, "success", None);
    let before = counters();
    fx.assert_cleared("cleared under historical runs");
    qdelta(before, 0, Some(2), "only held + clearing run hydrated");
}

#[test]
fn stale_owner_base_attention_keeps_older_unresolved_base_when_another_is_crowded() {
    let fx = StaleBaseFx::new();
    fx.setup_crowded_release(200, "crowded-main");

    let before = counters();
    let r = fx.assert_hold("release", "older release survives crowded main");
    empty(&r["degraded"], "complete observation within scan budget");
    qdelta(before, 0, None, "crowded full step reads");

    let replica = replica_rt(fx.runtime.clone());
    let mut agg = session(McpCapability::Operator);
    agg.mcp_client_name = Some("orbit-federated-mux".into());
    let cand = call(
        &replica,
        json!({"kind": "delivery_stale_base", "candidate_read": true}),
        &agg,
    );
    empty(&cand["items"], "candidate replica");
    empty(&cand["degraded"], "candidate replica");
    let direct = op_kind(&replica, "delivery_stale_base");
    empty(&direct["items"], "direct replica");
    unavail(&direct, None, "direct replica");

    fx.ok("release", 360);
    let cleared = fx.query();
    empty(&cleared["items"], "cleared release");
    empty(&cleared["degraded"], "cleared release");
}

#[test]
fn stale_owner_base_attention_reports_incomplete_coverage_when_scan_budget_exhausted() {
    let fx = StaleBaseFx::new();
    // Older unresolved hold on `release` sits beyond the 1024-row scan budget.
    fx.setup_crowded_release(1050, "budget-main");

    let before = counters();
    let r = fx.query();
    empty(&r["items"], "holds past the scan budget are not observed");
    let deg = &unavail(&r, Some("delivery_stale_base"), "exhausted scan budget")["message"];
    has(deg, "scan budget");
    let hydrated = qdelta(before, 0, None, "scan budget full step reads");
    assert!(
        hydrated <= 1025,
        "scan must stay bounded at 1024 held rows plus 1 clearing row, got {hydrated}"
    );
}

/// Before a merge, a revoked handoff's hold offers claim recovery. A verified
/// merge of the accepted candidate can close it even after authority was
/// revoked, with other outstanding evidence carried into follow-up.
fn revoked_completion_authority_routes_a_dischargeable_partial_to_claim_recovery() {
    let rows = [
        (Authority::Revoked, "merged"),
        (Authority::Revoked, "required_checks"),
        (Authority::Revoked, "bubblewrap_tests"),
        (Authority::Stopped, "merged"),
    ];
    for (authority, owed_to) in rows {
        let case = format!("{authority:?}/owed_to={owed_to}");
        let fx = Fixture::with_config(LANDS_ON_BASE);
        let mut report = partial_criterion_report();
        report["criteria"][0]["owed_to"] = json!(owed_to);
        if owed_to == "bubblewrap_tests" {
            report["criteria"][0]["bubblewrap_tests"] = json!(["orbit-exec::sandbox masks"]);
        }
        *fx.report_before_claim.borrow_mut() = Some(report.to_string());
        fx.hold_report_before_claim.set(true);
        *fx.handoff_unmet_criteria.borrow_mut() = None;
        let handoff = fx.handed_off(4973, authority);
        let (task_id, claim_id) = (handoff.task.as_str(), handoff.claim_id.as_str());
        let ws = fx.runtime.base().workspace_id().unwrap();
        let recover = format!(
            "orbit --workspace '{ws}' task recover-claim {claim_id} --phase handed_off --status done --reason '<reason>' --request '<key>'"
        );
        let settle = format!("orbit --workspace '{ws}' task settle-merged {task_id}");

        let r = op_kind(&fx.runtime, "review_waiting");
        let item = one_item(&r, &case);
        assert_eq!(
            item["detail"]["waiting_on"], "unmet_criteria_held",
            "{case}: {r}"
        );
        let next = &item["next"];
        if authority == Authority::Revoked {
            assert_eq!(next["command"], recover, "{case}: {r}");
            assert_eq!(next["tool"], "orbit.task.recover", "{case}: {r}");
            assert_eq!(next["also"][0]["tool"], "orbit.task.show", "{case}: {r}");
            assert!(!next.to_string().contains("settle-merged"), "{case}: {r}");
            merge_outside_at(&fx, &handoff, authority, 4973, false);
            fx.settle_one(task_id);
            fx.assert_done(task_id, &case);
            assert_eq!(
                fx.claim_phase(claim_id),
                orbit_store::contract::ExecutionClaimPhase::Revoked,
                "{case}"
            );
            let after = op_kind(&fx.runtime, "review_waiting");
            empty(&after["items"], "the merged task needs no claim recovery");
        } else {
            assert_eq!(next["command"], settle, "{case}: {r}");
            assert_eq!(next["also"][0]["command"], recover, "{case}: {r}");
        }
    }
}

/// The short `reason` field keeps its 240-character limit and meaning for
/// CLI/agent readers while `reason_full` carries the bounded full text (up to
/// 2000 characters) only when the source exceeds that limit. Older wire
/// payloads without `reason_full` still deserialize cleanly.
fn attention_keeps_short_reason_bounded_and_exposes_bounded_full_reason() {
    let (_root, runtime) = attention_runtime();
    let short_text = "Short conflict warning within limit.";
    let trailing_cmd = "`orbit task update ORB-1 --tag ui,no-pilot`";
    let medium_text = format!(
        "{} Run {trailing_cmd} on the owner.",
        "This pilot warning carries enough context to cross the 240 character short reason limit. "
            .repeat(3)
            .trim()
    );
    assert!(medium_text.chars().count() > ATTENTION_REASON_MAX_CHARS);
    assert!(medium_text.chars().count() < ATTENTION_REASON_FULL_MAX_CHARS);
    let very_long_text = format!(
        "{} END_MARKER",
        "word ".repeat(ATTENTION_REASON_FULL_MAX_CHARS / 4)
    );
    assert!(very_long_text.chars().count() > ATTENTION_REASON_FULL_MAX_CHARS);

    let short_id = add_proposed_warning(
        &runtime,
        "Short reason",
        &[],
        &[],
        json!({"contract_conflicts": [{"criterion": 1, "evidence": short_text}]}),
    );
    let medium_id = add_proposed_warning(
        &runtime,
        "Medium reason",
        &[],
        &[],
        json!({"contract_conflicts": [{"criterion": 1, "evidence": medium_text}]}),
    );
    let long_id = add_proposed_warning(
        &runtime,
        "Very long reason",
        &[],
        &[],
        json!({"contract_conflicts": [{"criterion": 1, "evidence": very_long_text}]}),
    );

    let response = op_kind(&runtime, "pilot_warning");
    let find_item = |id: &str| {
        response["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["refs"]["task_id"] == id)
            .unwrap_or_else(|| panic!("no pilot_warning item for {id}: {response}"))
            .clone()
    };

    let short_item = find_item(&short_id);
    let short_reason = short_item["reason"].as_str().unwrap();
    assert!(short_reason.contains(short_text), "{short_item}");
    assert!(short_reason.chars().count() <= ATTENTION_REASON_MAX_CHARS);
    assert!(
        short_item.get("reason_full").is_none(),
        "short reason must omit reason_full: {short_item}"
    );

    let medium_item = find_item(&medium_id);
    let medium_reason = medium_item["reason"].as_str().unwrap();
    assert_eq!(
        medium_reason.chars().count(),
        ATTENTION_REASON_MAX_CHARS,
        "{medium_item}"
    );
    assert!(medium_reason.ends_with('…'), "{medium_item}");
    let medium_full = medium_item["reason_full"]
        .as_str()
        .expect("medium reason must populate reason_full");
    assert!(medium_full.contains(trailing_cmd), "{medium_item}");
    assert!(!medium_full.ends_with('…'), "{medium_item}");
    assert!(
        medium_full.starts_with(medium_reason.trim_end_matches('…')),
        "short reason prefix must match reason_full: {medium_item}"
    );

    let long_item = find_item(&long_id);
    let long_reason = long_item["reason"].as_str().unwrap();
    assert_eq!(
        long_reason.chars().count(),
        ATTENTION_REASON_MAX_CHARS,
        "{long_item}"
    );
    assert!(long_reason.ends_with('…'), "{long_item}");
    let long_full = long_item["reason_full"]
        .as_str()
        .expect("very long reason must populate bounded reason_full");
    assert_eq!(
        long_full.chars().count(),
        ATTENTION_REASON_FULL_MAX_CHARS,
        "{long_item}"
    );
    assert!(long_full.ends_with('…'), "{long_item}");
    assert!(
        long_full.starts_with(long_reason.trim_end_matches('…')),
        "short reason prefix must match bounded reason_full: {long_item}"
    );

    // Older federated hosts omit `reason_full`; deserializing stays compatible.
    let mut legacy = medium_item.clone();
    legacy.as_object_mut().unwrap().remove("reason_full");
    let decoded: AttentionItem = serde_json::from_value(legacy).unwrap();
    assert_eq!(decoded.reason, medium_reason);
    assert_eq!(decoded.reason_full, None);
}

fn append_review_history(rt: &Run, task_id: &str, entries: Vec<TaskHistoryEntry>) {
    orbit_core::test_support::EngineHost::new(rt)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: entries,
                ..Default::default()
            },
        )
        .unwrap();
}

fn review_event(at: DateTime<Utc>, event: &str) -> TaskHistoryEntry {
    TaskHistoryEntry::new(at, "system", event)
}

fn current_hold_entry(at: DateTime<Utc>) -> TaskHistoryEntry {
    TaskHistoryEntry::new(at, "system", COMPLETION_HELD_EVENT).with_decision(Some(
        TaskDecision::CompletionHeld(CompletionHold {
            rule: CURRENT_HOLD_RULE.into(),
            field: CompletionHoldField::Paths,
            pattern: "src/**".into(),
            matched: "src/lib.rs".into(),
            matched_task_id: None,
            run_id: FOLLOWER_HOLD_RUN.into(),
        }),
    ))
}

fn seed_held_local_delivery(rt: &Run, task_id: &str, at: DateTime<Utc>) -> String {
    let run_id = seed_job_run(
        rt,
        "task_pr_pipeline",
        at,
        Some(json!({"task_ids": [task_id]})),
        None,
    );
    record_step(
        rt,
        &run_id,
        (1, "complete", JobRunState::Held),
        (at, at),
        Some((LOCAL_DELIVERY_CODE, "held".into())),
        None,
    );
    rt.stored()
        .stores()
        .jobs()
        .finalize_job_run(&run_id, JobRunState::Held, at, None)
        .unwrap();
    run_id
}

fn open_handed_off_claim(rt: &Run, task_id: &str) -> String {
    seed_bound_claim(
        rt,
        task_id,
        OPEN_HANDOFF_RUN,
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    format!("claim-{OPEN_HANDOFF_RUN}")
}

fn assert_current_completion_hold(rt: &Run, task_id: &str, claim_id: Option<&str>, ctx: &str) {
    let response = op_kind(rt, "review_waiting");
    let item = one_item(&response, ctx);
    let detail = &item["detail"];
    assert_eq!(detail["waiting_on"], "completion_hold", "{ctx}: {item}");
    assert_eq!(detail["rule"], CURRENT_HOLD_RULE, "{ctx}: {item}");
    assert_eq!(detail["field"], "paths", "{ctx}: {item}");
    assert_eq!(detail["run_id"], FOLLOWER_HOLD_RUN, "{ctx}: {item}");
    assert!(detail["code"].is_null(), "{ctx}: {item}");
    let next = &item["next"];
    if let Some(claim_id) = claim_id {
        assert_eq!(item["refs"]["claim_id"], claim_id, "{ctx}: {item}");
        assert_eq!(
            next["summary"], "Review it, then merge it on GitHub.",
            "{ctx}: {item}"
        );
        assert_eq!(next["command"], "", "{ctx}: {item}");
        assert!(next.get("tool").is_none(), "{ctx}: {item}");
    } else {
        let ws = rt.base().workspace_id().unwrap();
        assert_eq!(
            next["command"],
            format!("orbit --workspace '{ws}' task update {task_id} --approve"),
            "{ctx}: {item}"
        );
        assert_eq!(next["tool"], "orbit.task.update", "{ctx}: {item}");
    }
}

fn assert_own_delivery_hold(rt: &Run, run_id: &str, ctx: &str) {
    let response = op_kind(rt, "review_waiting");
    let item = one_item(&response, ctx);
    let detail = &item["detail"];
    assert_eq!(detail["waiting_on"], "delivery_hold", "{ctx}: {item}");
    assert_eq!(detail["code"], LOCAL_DELIVERY_CODE, "{ctx}: {item}");
    assert_eq!(detail["run_id"], run_id, "{ctx}: {item}");
    assert!(detail["rule"].is_null(), "{ctx}: {item}");
    let command = item["next"]["command"].as_str().unwrap_or_default();
    assert!(
        command.contains("run show") && command.contains(run_id),
        "{ctx}: {command}"
    );
}

/// A local held run is not the current review hold once history after it
/// finished records a discard, a requeue or a claim hand-off. The same
/// refusal still wins when nothing later retires it, when the run itself
/// is later than those events, and when the newest run is live. An
/// unreadable delivery run stays an error.
fn a_superseded_local_delivery_hold_yields_the_current_completion_hold() {
    let finished = Utc::now() - Duration::hours(2);
    let later = |seconds: i64| finished + Duration::seconds(seconds);

    let (_root, rt) = base_runtime();
    let tid = add_named_task(&rt, "Superseded local delivery hold", TaskStatus::Review);
    seed_held_local_delivery(&rt, &tid, finished);
    append_review_history(
        &rt,
        &tid,
        vec![
            review_event(later(60), CANDIDATE_DISCARDED_EVENT),
            review_event(later(120), "operator_requeued"),
            review_event(later(180), "claim_handed_off"),
            current_hold_entry(later(240)),
        ],
    );
    let claim_id = open_handed_off_claim(&rt, &tid);
    assert_current_completion_hold(&rt, &tid, Some(&claim_id), "discard, requeue and hand-off");

    for (event, with_claim) in [
        (CANDIDATE_DISCARDED_EVENT, false),
        ("operator_requeued", false),
        ("claim_handed_off", true),
    ] {
        let (_root, rt) = base_runtime();
        let tid = add_named_task(&rt, event, TaskStatus::Review);
        seed_held_local_delivery(&rt, &tid, finished);
        append_review_history(
            &rt,
            &tid,
            vec![
                review_event(later(60), event),
                current_hold_entry(later(120)),
            ],
        );
        let claim_id = with_claim.then(|| open_handed_off_claim(&rt, &tid));
        assert_current_completion_hold(&rt, &tid, claim_id.as_deref(), event);
    }

    let (_root, rt) = base_runtime();
    let tid = add_named_task(&rt, "Standing delivery hold", TaskStatus::Review);
    let run_id = seed_held_local_delivery(&rt, &tid, finished);
    append_review_history(&rt, &tid, vec![current_hold_entry(later(60))]);
    assert_own_delivery_hold(&rt, &run_id, "no later discard, requeue or hand-off");

    let (_root, rt) = base_runtime();
    let tid = add_named_task(&rt, "Delivery hold after hand-off", TaskStatus::Review);
    let before = finished - Duration::hours(1);
    let run_id = seed_held_local_delivery(&rt, &tid, finished);
    append_review_history(
        &rt,
        &tid,
        vec![
            review_event(before, "operator_requeued"),
            review_event(before + Duration::seconds(1), "claim_handed_off"),
            current_hold_entry(later(60)),
        ],
    );
    open_handed_off_claim(&rt, &tid);
    assert_own_delivery_hold(&rt, &run_id, "held after hand-off and requeue");

    let (_root, rt) = base_runtime();
    let tid = add_named_task(&rt, "Live delivery run", TaskStatus::Review);
    let now = Utc::now();
    seed_job_run(
        &rt,
        "task_pr_pipeline",
        now,
        Some(json!({"task_ids": [tid]})),
        None,
    );
    append_review_history(&rt, &tid, vec![current_hold_entry(now)]);
    let live = op_kind(&rt, "review_waiting");
    empty(&live["items"], "live newest delivery run");
    empty(&live["degraded"], "live newest delivery run");

    let (_root, rt) = base_runtime();
    let tid = add_named_task(&rt, "Unreadable delivery run", TaskStatus::Review);
    let run_id = seed_held_local_delivery(&rt, &tid, finished);
    append_review_history(&rt, &tid, vec![current_hold_entry(later(60))]);
    open_db(&rt)
        .execute(
            "UPDATE job_runs SET state = 'not-a-state' WHERE run_id = ?1",
            rusqlite::params![run_id],
        )
        .unwrap();
    let unread = op_kind(&rt, "review_waiting");
    empty(&unread["items"], "unreadable delivery run");
    let degraded = unread["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "review_waiting")
        .collect::<Vec<_>>();
    assert_eq!(degraded.len(), 1, "{unread}");
    assert_eq!(degraded[0]["code"], "source_unavailable", "{unread}");
}

fn set_claim_lifecycle_field(rt: &Run, claim_id: &str, field: &str, value: Value) {
    let changed = open_db(rt)
        .execute(
            "UPDATE task_coordination_rows
             SET payload_json = json_set(payload_json, ?2, json(?3))
             WHERE row_id = ?1 AND kind = 'distributed-claim-lifecycle-v1'",
            rusqlite::params![claim_id, format!("$.{field}"), value.to_string()],
        )
        .unwrap();
    assert_eq!(changed, 1, "claim {claim_id} lifecycle row");
}

fn unmet_criteria_hold_entries(at: DateTime<Utc>, run_id: &str) -> Vec<TaskHistoryEntry> {
    let report = json!({
        "run_id": run_id,
        "criteria": [{"criterion": 1, "status": "partial", "reason": "needs manual check"}]
    });
    vec![
        TaskHistoryEntry::new(at, "system", UNMET_CRITERIA_REPORTED_EVENT)
            .with_note(Some(report.to_string())),
        TaskHistoryEntry::new(
            at + Duration::seconds(1),
            "system",
            UNMET_CRITERIA_HELD_EVENT,
        ),
    ]
}

fn a_held_handed_off_claim_is_quiet_and_other_stale_claims_stay_visible() {
    // 1. Handed-off claim in review with a completion hold and bound_run_absent.
    let (_root, rt) = attention_runtime();
    let tid = add_named_task(&rt, "Held handed-off absent run", TaskStatus::Review);
    let now = Utc::now();
    append_review_history(&rt, &tid, vec![current_hold_entry(now)]);
    seed_bound_claim(
        &rt,
        &tid,
        "handed-off-absent",
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    expire_claim(&rt, "claim-handed-off-absent");
    empty(
        &op_kind(&rt, "claim_stale")["items"],
        "completion_hold + reservation_expired + bound_run_absent",
    );
    let waiting = op_kind(&rt, "review_waiting");
    let item = one_item(&waiting, "completion_hold review_waiting");
    assert_eq!(item["detail"]["waiting_on"], "completion_hold", "{item}");

    // 2. Handed-off claim in review with a completion hold and bound_run_terminal.
    let (_root, rt) = attention_runtime();
    let tid = add_named_task(&rt, "Held handed-off terminal run", TaskStatus::Review);
    let now = Utc::now();
    let run_id = seed_job_run(
        &rt,
        "leaf-job",
        now - Duration::hours(1),
        None,
        Some(JobRunState::Success),
    );
    append_review_history(&rt, &tid, vec![current_hold_entry(now)]);
    seed_bound_claim(
        &rt,
        &tid,
        &run_id,
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    expire_claim(&rt, &format!("claim-{run_id}"));
    empty(
        &op_kind(&rt, "claim_stale")["items"],
        "completion_hold + reservation_expired + bound_run_terminal",
    );
    assert_eq!(
        one_item(&op_kind(&rt, "review_waiting"), "completion_hold")["detail"]["waiting_on"],
        "completion_hold"
    );

    // 3. Handed-off claim in review with a delivery hold and bound_run_terminal.
    let (_root, rt) = attention_runtime();
    let tid = add_named_task(&rt, "Delivery-held handed-off", TaskStatus::Review);
    let finished = Utc::now() - Duration::hours(1);
    let run_id = seed_held_local_delivery(&rt, &tid, finished);
    seed_bound_claim(
        &rt,
        &tid,
        &run_id,
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    expire_claim(&rt, &format!("claim-{run_id}"));
    empty(
        &op_kind(&rt, "claim_stale")["items"],
        "delivery_hold + reservation_expired + bound_run_terminal",
    );
    assert_eq!(
        one_item(&op_kind(&rt, "review_waiting"), "delivery_hold")["detail"]["waiting_on"],
        "delivery_hold"
    );

    // 4. Handed-off claim in review with an unmet-criteria hold and bound_run_absent.
    let (_root, rt) = attention_runtime();
    let tid = add_named_task(&rt, "Shortfall-held handed-off", TaskStatus::Review);
    append_review_history(
        &rt,
        &tid,
        unmet_criteria_hold_entries(Utc::now() - Duration::minutes(10), "shortfall-run"),
    );
    seed_bound_claim(
        &rt,
        &tid,
        "shortfall-run",
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    expire_claim(&rt, "claim-shortfall-run");
    empty(
        &op_kind(&rt, "claim_stale")["items"],
        "unmet_criteria_held + reservation_expired + bound_run_absent",
    );
    assert_eq!(
        one_item(&op_kind(&rt, "review_waiting"), "unmet_criteria_held")["detail"]["waiting_on"],
        "unmet_criteria_held"
    );

    // 5. Held handed-off claim with unresolved_merge_intent still reports.
    let (_root, rt) = attention_runtime();
    let tid = add_named_task(&rt, "Unresolved merge intent", TaskStatus::Review);
    append_review_history(&rt, &tid, vec![current_hold_entry(Utc::now())]);
    seed_bound_claim(
        &rt,
        &tid,
        "merge-intent-run",
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    expire_claim(&rt, "claim-merge-intent-run");
    set_claim_lifecycle_field(
        &rt,
        "claim-merge-intent-run",
        "unresolved_merge_intent",
        json!("intent-1"),
    );
    let response = op_kind(&rt, "claim_stale");
    let item = one_item(&response, "unresolved_merge_intent");
    assert!(
        item["detail"]["diagnostics"]
            .as_array()
            .unwrap()
            .contains(&json!("unresolved_merge_intent")),
        "{item}"
    );

    // 6. Held handed-off claim with landing_invalidated still reports.
    let (_root, rt) = attention_runtime();
    let tid = add_named_task(&rt, "Invalidated landing", TaskStatus::Review);
    append_review_history(&rt, &tid, vec![current_hold_entry(Utc::now())]);
    seed_bound_claim(
        &rt,
        &tid,
        "invalidated-run",
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    expire_claim(&rt, "claim-invalidated-run");
    set_claim_lifecycle_field(
        &rt,
        "claim-invalidated-run",
        "landing_invalidated",
        json!(true),
    );
    let response = op_kind(&rt, "claim_stale");
    let item = one_item(&response, "landing_invalidated");
    assert!(
        item["detail"]["diagnostics"]
            .as_array()
            .unwrap()
            .contains(&json!("landing_invalidated")),
        "{item}"
    );

    // 7. Handed-off claim in review with no current review hold still reports.
    let (_root, rt) = attention_runtime();
    let tid = add_named_task(&rt, "Unhold handed-off", TaskStatus::Review);
    seed_bound_claim(
        &rt,
        &tid,
        "no-hold-run",
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    expire_claim(&rt, "claim-no-hold-run");
    let response = op_kind(&rt, "claim_stale");
    let item = one_item(&response, "no current review hold");
    assert_eq!(item["detail"]["phase"], "handed_off", "{item}");

    // 8. Handed-off claim whose task is not in review (even with hold history) still reports.
    let (_root, rt) = attention_runtime();
    let tid = add_named_task(&rt, "In-progress handed-off", TaskStatus::InProgress);
    append_review_history(&rt, &tid, vec![current_hold_entry(Utc::now())]);
    seed_bound_claim(
        &rt,
        &tid,
        "in-progress-run",
        ExecutionClaimPhase::HandedOff,
        ATTENTION_HOST,
    );
    expire_claim(&rt, "claim-in-progress-run");
    let response = op_kind(&rt, "claim_stale");
    let item = one_item(&response, "task not in review");
    assert_eq!(item["detail"]["phase"], "handed_off", "{item}");

    // 9. Expired claimed and running claims with no live run still report.
    for (phase, expected) in [
        (ExecutionClaimPhase::Claimed, "claimed"),
        (ExecutionClaimPhase::Running, "running"),
    ] {
        let (_root, rt) = attention_runtime();
        let tid = add_named_task(&rt, expected, TaskStatus::InProgress);
        let run_id = format!("expired-{expected}");
        seed_bound_claim(&rt, &tid, &run_id, phase, ATTENTION_HOST);
        expire_claim(&rt, &format!("claim-{run_id}"));
        let response = op_kind(&rt, "claim_stale");
        let item = one_item(&response, expected);
        assert_eq!(item["detail"]["phase"], expected, "{item}");
        assert!(item["detail"]["run_alive"].is_null(), "{item}");
    }
}

crate::scenario_table!(
    attention_observation,
    a_held_handed_off_claim_is_quiet_and_other_stale_claims_stay_visible,
    a_superseded_local_delivery_hold_yields_the_current_completion_hold,
    revoked_completion_authority_routes_a_dischargeable_partial_to_claim_recovery,
    attention_keeps_short_reason_bounded_and_exposes_bounded_full_reason,
    attention_does_not_recover_a_pending_task_commit,
    pilot_warning_attention_preserves_a_commit_interrupted_during_traversal,
    pilot_warning_distinguishes_operator_held_proposals,
    attention_reads_say_and_filter_who_each_item_waits_for,
    attention_names_what_a_stopped_task_waits_for,
    blocked_attention_reports_incomplete_causes_when_dependencies_unreadable,
    pilot_warning_attention_disappears_after_reassignment_to_human_crew,
    friction_attention_does_not_recover_a_pending_task_commit,
    claimed_task_hold_requires_operator_shell,
    delivery_hold_attention_next_is_workspace_qualified_with_tool,
    delivery_hold_of_a_source_repair_held_at_pr_open_names_in_progress_routes,
    source_repair_delivery_hold_observes_settled_status_without_recovery,
    a_replica_delivery_hold_readout_keeps_the_in_progress_route,
    run_stuck_respects_declared_windows_and_progress,
    run_stuck_names_the_current_step,
    owner_run_failed_skips_a_terminal_task_and_keeps_an_open_one,
    parent_run_failed_names_the_child_root_cause_sentence,
    parent_run_failed_keeps_its_own_or_a_null_sentence,
    watcher_supersession_requires_a_newer_verified_delivery,
    claim_stale_attention_suggests_a_bounded_claims_listing,
    run_stuck_names_memory_for_a_run_its_worker_records_as_stalled,
    an_expired_claim_with_a_live_local_run_suggests_inspecting_the_run_first,
    the_run_inspection_command_survives_shell_parsing,
    follower_run_failed_degrades_when_the_owner_task_status_cannot_be_read,
    a_taskless_run_failure_is_superseded_only_by_a_taskless_submission,
    run_failed_settled_claims_are_not_held_and_a_live_claim_is,
    follower_run_failed_settled_local_pull_is_not_a_held_claim,
    a_replica_leaves_claims_to_the_owner_and_says_who_a_gap_could_miss,
);
