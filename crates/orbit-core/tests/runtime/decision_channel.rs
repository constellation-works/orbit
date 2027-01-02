//! The delegated-human decision channel (`docs/design/human-decision-channel/2_design.md` §3–§5):
//! a registered test channel submits a human's answer through core with a per-request token, and
//! every refusal in the §5 table applies nothing.

mod dashboard_answer;

use DecisionGate::{
    BlockTriage, ConsensusDecision as ConsensusGate, ProposedApproval, ReviewApproval,
};
use DecisionRequestState::{Answered, Expired, Open, Superseded};
use DecisionSubmitCaller::{Agent, Operator, Unknown};
use TaskStatus::{Backlog, Blocked as StBlocked, Proposed, Rejected, Review};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use orbit_common::OrbitError;
use orbit_core::adapter::command::{
    ToolEntryPoint, execute_tool_command_dispatch_with_session_context,
};
use orbit_core::adapter::tool_execution::run_tool;
use orbit_core::app::task::{
    self, DecisionChannelInfo, DecisionDigest, DecisionSubmitCaller, DecisionSubmitParams,
    DkimTxtResolver, FinalRecoveryCompletion, FinalRecoveryRequest, TaskUpdateParams,
};
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::test_support::EngineHost;
use orbit_engine::{HostEnvironment, RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding,
    DecisionGate, DecisionOption, DecisionRequest, DecisionRequestState, DecisionRewrite,
    DecisionRiskTier, Task, TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{
    CANDIDATE_HELD_EVENT, ConsensusCallRoute, ConsensusDecision, ConsensusList, HeldCandidate,
};
use rsa::PrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::{DecodePrivateKey, EncodePublicKey};
use rsa::signature::{SignatureEncoding, Signer};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::fmt::Debug;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
use tempfile::TempDir;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::prelude::*;

const CHANNEL: &str = "email";

const PLUGIN: &str = "decision-mail";

const HUMAN: &str = "human:operator";

const SENDER: &str = "operator@example.com";

const AUTH_PASS: &str = concat!(
    "mx.example.com; dkim=pass header.d=example.com; ",
    "spf=pass smtp.mailfrom=example.com; dmarc=pass",
);

const AUTH_DMARC_FAIL: &str = "mx.example.com; dkim=pass; spf=pass; dmarc=fail";

const FORGED: &str = "forged@example.net";

#[cfg(unix)]
const REFUSED_STORE: &str = "refusing the decision channel store";

struct Fixture {
    _root: TempDir,
    global: PathBuf,
    repo: PathBuf,
    runtime: Run,
    runs: Cell<u32>,
}

impl Fixture {
    fn plugin_caller() -> DecisionSubmitCaller {
        DecisionSubmitCaller::PluginCallback {
            plugin: PLUGIN.into(),
        }
    }

    fn human(&self) -> Run {
        let rt = orbit_core::composition::from_roots(&self.global, &self.repo.join(".orbit"));
        orbit_core::runtime::with_actor(rt.unwrap(), ActorIdentity::human(HUMAN))
    }

    fn store_dir(&self) -> PathBuf {
        self.global.join("state/decision-channels")
    }

    fn ws_id(&self) -> String {
        self.runtime.base().workspace_id().unwrap()
    }

    fn add_task(&self, title: &str, desc: &str, crit: &str) -> String {
        let ws = self.repo.to_string_lossy();
        let input = json!({
            "title": title,
            "description": desc,
            "acceptance_criteria": [crit],
            "complexity": "low",
            "type": "chore",
            "workspace": ws,
            "model": "codex",
        });
        run_tool(&self.runtime, "orbit.task.add", input).unwrap()["id"]
            .as_str()
            .unwrap()
            .into()
    }

    fn task(&self) -> String {
        let id = self.add_task(
            "Decide an escalated block",
            "Decision channel fixture task.",
            "Recovered.",
        );
        self.update(json!({"id": id, "plan": "1. Do it."}));
        self.set_status(&id, "backlog");
        id
    }

    fn proposed(&self, title: &str) -> String {
        let t = self.add_task(
            title,
            "A proposed task awaiting approval.",
            "It is decided.",
        );
        self.is_status(&t, Proposed, title);
        t
    }

    fn update(&self, mut input: Value) {
        input["model"] = json!("codex");
        run_tool(&self.runtime, "orbit.task.update", input).unwrap();
    }

    fn set_status(&self, task: &str, status: &str) {
        self.update(json!({"id": task, "status": status}));
    }

    fn set_desc(&self, task: &str, desc: &str) {
        self.update(json!({"id": task, "description": desc}));
    }

    fn set_crit(&self, task: &str, crit: &str) {
        self.update(json!({"id": task, "acceptance_criteria": [crit]}));
    }

    fn get_task(&self, task: &str) -> Task {
        task::get_task(self.runtime.stored(), task).unwrap()
    }

    fn history(&self, task: &str) -> Vec<TaskHistoryEntry> {
        task::get_task_history(self.runtime.stored(), task).unwrap()
    }

    fn comments(&self, task: &str) -> usize {
        task::get_task_comments(self.runtime.stored(), task)
            .unwrap()
            .len()
    }

    fn status(&self, task: &str) -> TaskStatus {
        self.get_task(task).status
    }

    fn is_status(&self, task: &str, want: TaskStatus, label: &str) {
        assert_eq!(self.status(task), want, "{label}");
    }

    fn mint(&self, req: &DecisionRequest) -> String {
        task::mint_decision_token(&self.runtime, CHANNEL, &req.id).unwrap()
    }

    fn blocked(&self) -> Blocked {
        self.blocked_expiring(None)
    }

    fn requests(&self, task: &str) -> Vec<DecisionRequest> {
        task::get_task_decision_requests(&self.runtime, task).unwrap()
    }

    fn digest(&self, caller: DecisionSubmitCaller) -> Result<DecisionDigest, OrbitError> {
        task::decision_digest(&self.runtime, CHANNEL, caller)
    }

    fn p_digest(&self) -> DecisionDigest {
        self.digest(Self::plugin_caller()).unwrap()
    }

    fn raise_for(&self, task: &str) -> DecisionRequest {
        request_for(&self.p_digest().raised, task)
    }

    fn list(&self) -> Result<Vec<DecisionChannelInfo>, OrbitError> {
        task::list_decision_channels(self.runtime.base())
    }

    fn rotate(&self) -> Result<DecisionChannelInfo, OrbitError> {
        task::rotate_decision_channel_key(self.runtime.base(), CHANNEL)
    }

    fn revoke(&self) -> Result<DecisionChannelInfo, OrbitError> {
        task::revoke_decision_channel(self.runtime.base(), CHANNEL)
    }

    fn register(&self) {
        self.reg(CHANNEL, HUMAN, vec![SENDER.into()]).unwrap();
    }

    fn reg(
        &self,
        ch: &str,
        human: &str,
        senders: Vec<String>,
    ) -> Result<DecisionChannelInfo, OrbitError> {
        task::register_decision_channel(self.runtime.base(), ch, human, PLUGIN, senders)
    }

    fn reg_dkim(&self, req: bool) -> DecisionChannelInfo {
        task::register_decision_channel_with_dkim_requirement(
            self.runtime.base(),
            CHANNEL,
            HUMAN,
            PLUGIN,
            vec![SENDER.into()],
            req,
        )
        .unwrap()
    }

    fn sub(
        &self,
        req: &DecisionRequest,
        ans: &str,
        tok: &str,
    ) -> Result<DecisionRequest, OrbitError> {
        task::submit_decision_via_channel(&self.runtime, plugin_submission(req, ans, tok))
    }

    fn sub_b(&self, b: &Blocked, ans: &str) -> Result<DecisionRequest, OrbitError> {
        self.sub(&b.request, ans, &b.token)
    }

    fn sub_m(&self, req: &DecisionRequest, ans: &str) -> Result<DecisionRequest, OrbitError> {
        self.sub(req, ans, &self.mint(req))
    }

    fn apply(&self, task: &str, update: TaskAutomationUpdate) {
        EngineHost::new(&self.runtime)
            .apply_task_automation_update(task, update)
            .unwrap();
    }

    fn append_req(&self, task: &str, req: &DecisionRequest) -> DecisionRequest {
        self.apply(
            task,
            TaskAutomationUpdate {
                append_history: vec![req.history_entry("system")],
                ..Default::default()
            },
        );
        self.requests(task)
            .into_iter()
            .find(|c| c.id == req.id)
            .expect("stored request reads back")
    }

    fn escalate(&self, task: &str) {
        self.set_status(task, "in_progress");
        let observed =
            task::final_recovery_revision(self.runtime.stored(), &self.get_task(task)).unwrap();
        self.runs.set(self.runs.get() + 1);
        let req = FinalRecoveryRequest {
            task_id: task.into(),
            run_id: format!("jrun-channel-{}", self.runs.get()),
            observed,
            repo_root: self.repo.clone(),
            base_ref: "main".into(),
            completion: FinalRecoveryCompletion::Review,
            requeue_bound: Default::default(),
        };
        let body = json!({
            "decision": "escalate",
            "diagnosis": "the worker crashed while the host was rebooting",
            "human_action": "decide how to proceed",
        });
        task::apply_final_recovery(&self.runtime, &req, Some(&body)).unwrap();
        self.is_status(task, StBlocked, "escalate");
    }

    fn blocked_expiring(&self, expires_at: Option<chrono::DateTime<chrono::Utc>>) -> Blocked {
        self.blocked_offering(expires_at, rewrite_answer("The old API stays retired."))
    }

    /// A blocked task whose open request offers `first` and a dismissal.
    fn blocked_offering(
        &self,
        expires_at: Option<chrono::DateTime<chrono::Utc>>,
        first: DecisionAnswer,
    ) -> Blocked {
        let task = self.task();
        self.escalate(&task);
        let hist = self.history(&task);
        let at = hist
            .iter()
            .rfind(|e| e.to_status == Some(StBlocked))
            .expect("block")
            .at;
        let answers = vec![
            first,
            decision_answer(
                "dismiss",
                "Dismiss",
                "Leave blocked, stop asking for this episode.",
            ),
        ];
        let ep = at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let binding = DecisionBinding::BlockEpisode { episode: ep };
        let mut req = DecisionRequest::new(
            task.clone(),
            BlockTriage,
            answers,
            binding,
            "block_triage".into(),
            chrono::Utc::now(),
        );
        req.expires_at = expires_at.unwrap_or(req.expires_at);
        let stored = self.append_req(&task, &req);
        let token = self.mint(&stored);
        Blocked {
            task,
            request: stored,
            token,
        }
    }

    fn sub_dkim(
        &self,
        b: &Blocked,
        raw: Option<String>,
        resolver: &dyn DkimTxtResolver,
    ) -> Result<DecisionRequest, OrbitError> {
        let mut p = plugin_submission(&b.request, "1", &b.token);
        p.raw_message = raw;
        task::submit_decision_via_channel_with_resolver(&self.runtime, p, resolver)
    }

    fn refused_untouched<T: Debug>(
        &self,
        b: &Blocked,
        code: &str,
        f: impl FnOnce() -> Result<T, OrbitError>,
    ) {
        let before = self.comments(&b.task);
        refusal(f(), code);
        self.is_status(&b.task, StBlocked, &format!("{code} applied"));
        assert_eq!(self.comments(&b.task), before, "{code} wrote a comment");
    }

    fn dkim_refused(&self, b: &Blocked, raw: String, label: &str) {
        let err = self
            .sub_dkim(b, Some(raw), &FixtureResolver)
            .expect_err(label)
            .to_string();
        assert!(err.contains("dkim_verification_failed"), "{label}: {err}");
        self.is_status(&b.task, StBlocked, label);
    }

    fn dkim_applies(&self, b: &Blocked, raw: String, label: &str) {
        let ans = self
            .sub_dkim(b, Some(raw), &FixtureResolver)
            .unwrap_or_else(|e| panic!("{label}: valid message refused: {e}"));
        assert_answered(&ans, label);
        self.is_status(&b.task, Backlog, label);
    }

    fn prepare_footprint(&self, task: &str) {
        std::fs::write(self.repo.join("README.md"), "# fixture\n").unwrap();
        self.update(json!({"id": task, "context_files": ["file:README.md"]}));
    }

    fn seed_pilot_duplicate_hold(&self, task: &str) {
        let audit = json!({
            "assessment": {
                "disposition": "selectors",
                "duplicate_of": {
                    "task_id": task,
                    "evidence": "The same work is already covered by existing work.",
                },
                "already_landed": null,
            },
        });
        let msg = format!("operation_id={}\n{audit}", "a".repeat(64));
        self.apply(
            task,
            TaskAutomationUpdate {
                append_comments: vec![TaskComment {
                    actor: None,
                    at: chrono::Utc::now(),
                    by: "task-pilot".into(),
                    message: msg,
                    operation_id: None,
                }],
                ..Default::default()
            },
        );
    }

    fn is_state(&self, task: &str, req: &str, state: DecisionRequestState) {
        let got = self
            .requests(task)
            .into_iter()
            .find(|c| c.id == req)
            .unwrap()
            .state;
        assert_eq!(got, state, "request {req}");
    }

    fn is_sup(&self, task: &str, ids: &[&str]) {
        for id in ids {
            self.is_state(task, id, Superseded);
        }
    }

    fn open_proposal(&self, task: &str) -> DecisionRequest {
        self.requests(task)
            .into_iter()
            .find(|r| r.gate == ProposedApproval && r.state == Open)
            .unwrap()
    }

    fn req_entries(&self, task: &str) -> usize {
        self.history(task)
            .iter()
            .filter(|e| e.event == DECISION_REQUESTED_EVENT)
            .count()
    }

    fn hold_candidate(&self, task: &str, head: &str) {
        let held = HeldCandidate {
            run_id: format!("jrun-{head}"),
            machine_id: None,
            branch: "orbit/candidate".into(),
            head_sha: head.into(),
            failed_step_id: "review".into(),
            durable_ref: None,
            carry_failure: None,
            task_spec_digest: self.get_task(task).spec_digest(),
        };
        let entry = TaskHistoryEntry {
            actor: None,
            at: chrono::Utc::now(),
            by: "system".into(),
            event: CANDIDATE_HELD_EVENT.into(),
            note: Some(held.text()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: Some(TaskDecision::CandidateHeld(held)),
            surface: None,
            caller: None,
        };
        self.apply(
            task,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        );
    }

    fn plugin_secrets(&self) -> Value {
        let p = self
            .global
            .join("state/plugin-secrets")
            .join(format!("{PLUGIN}.json"));
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    fn key_hex(&self) -> String {
        self.plugin_secrets()["secrets"]["channel_key"]["value"]
            .as_str()
            .expect("mirrored channel key")
            .into()
    }
}

struct Blocked {
    task: String,
    request: DecisionRequest,
    token: String,
}

struct ParkTaskBoundaryReport {
    parked: Sender<()>,
    release: Mutex<Receiver<()>>,
    captured: AtomicBool,
}

impl<S: tracing::Subscriber> Layer<S> for ParkTaskBoundaryReport {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() != "orbit.common.fs.file_lock" {
            return;
        }
        let mut f = BoundaryFields::default();
        event.record(&mut f);
        if f.label.contains("task commit boundary")
            && f.message
                .contains("advisory file lock held past its threshold")
            && !self.captured.swap(true, Ordering::SeqCst)
        {
            let _ = self.parked.send(());
            let _ = self.release.lock().expect("report release lock").recv();
        }
    }
}

#[derive(Default)]
struct BoundaryFields {
    label: String,
    message: String,
}

impl tracing::field::Visit for BoundaryFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn Debug) {
        match field.name() {
            "label" => self.label = format!("{value:?}"),
            "message" => self.message = format!("{value:?}"),
            _ => {}
        }
    }
}

fn fixture() -> Fixture {
    fixture_with_config("[decision_channel]\nenabled = true\n")
}

fn registered_fixture() -> Fixture {
    let fx = fixture();
    fx.register();
    fx
}

fn fixture_with_config(config: &str) -> Fixture {
    crate::scenarios::require_isolated_mutable_fixture("decision_channel::fixture");
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let (global, repo) = (root.path().join("global"), root.path().join("repo"));
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    if !config.is_empty() {
        std::fs::write(repo.join(".orbit/config.toml"), config).unwrap();
    }
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
    Fixture {
        _root: root,
        global,
        repo,
        runtime,
        runs: Cell::new(0),
    }
}

fn plugin_submission(req: &DecisionRequest, answer: &str, token: &str) -> DecisionSubmitParams {
    DecisionSubmitParams {
        channel: CHANNEL.into(),
        request_id: req.id.clone(),
        answer_id: answer.into(),
        note: None,
        token: token.into(),
        sender: Some(SENDER.into()),
        auth_results: Some(AUTH_PASS.into()),
        raw_message: None,
        caller: Fixture::plugin_caller(),
    }
}

fn assert_answered(ans: &DecisionRequest, label: &str) {
    assert_eq!(ans.state, Answered, "{label}");
}

fn assert_human_answered(ans: DecisionRequest, label: &str) -> Option<String> {
    assert_answered(&ans, label);
    let res = ans.resolution.unwrap();
    assert_eq!(res.answered_by, HUMAN, "{label}");
    res.provenance
}

fn refusal<T: Debug>(result: Result<T, OrbitError>, code: &str) -> String {
    let err = result.expect_err("the call is refused").to_string();
    assert!(err.contains(code), "want {code}: {err}");
    err
}

fn request_for(requests: &[DecisionRequest], task: &str) -> DecisionRequest {
    requests
        .iter()
        .find(|r| r.task_id == task)
        .unwrap_or_else(|| panic!("no request for {task}"))
        .clone()
}

fn revision(req: &DecisionRequest) -> (Option<&str>, &TaskStatus) {
    match &req.binding {
        DecisionBinding::TaskRevision {
            candidate, status, ..
        } => (candidate.as_deref(), status),
        other => panic!("{:?} binds to a task revision: {other:?}", req.gate),
    }
}

fn rogue_plugin() -> DecisionSubmitCaller {
    DecisionSubmitCaller::PluginCallback {
        plugin: "other-plugin".into(),
    }
}

fn decision_answer(id: &str, label: &str, consequence: &str) -> DecisionAnswer {
    DecisionAnswer {
        risk_tier: Default::default(),
        id: id.into(),
        label: label.into(),
        consequence: consequence.into(),
        option: None,
        acts: Vec::new(),
    }
}

/// A request as the retired blocked-task triage raised it keeps its change in a
/// comment, which no answer reads: it lists, expires and can be dismissed, and a
/// numbered answer applies nothing.
fn an_answer_with_no_change_on_its_request_applies_nothing() {
    let fx = registered_fixture();
    let old = || decision_answer("1", "Drop criterion 2", "the old API stays retired");
    let b = fx.blocked_offering(None, old());
    let comment = "blocked_task_triage disposition=decision outcome=proposed\n\n\
                   Option 1: Drop criterion 2\nApplies to: acceptance_criteria\n\
                   Replacement text:\n- The old API stays retired.";
    let up = TaskUpdateParams {
        comment: Some(comment.into()),
        ..Default::default()
    };
    task::force_update_task_with_identity(&fx.runtime, &b.task, up, None, None).unwrap();
    fx.refused_untouched(&b, "answer_not_applicable", || fx.sub_b(&b, "1"));

    let token = fx.mint(&b.request);
    let dismissed = fx.sub(&b.request, "dismiss", &token).unwrap();
    assert_answered(&dismissed, "dismiss");

    let expired = fx.blocked_offering(Some(chrono::Utc::now() - chrono::Duration::hours(1)), old());
    assert_eq!(expired.request.state, Expired);
    refusal(fx.sub_b(&expired, "1"), "request_expired");
}

fn rewrite_answer(criterion: &str) -> DecisionAnswer {
    let mut answer = decision_answer("1", "Drop criterion 2", "the old API stays retired");
    answer.option = Some(DecisionOption {
        summary: "Retire the old API criterion".into(),
        rewrite: Some(DecisionRewrite {
            description: None,
            acceptance_criteria: Some(vec![criterion.into()]),
        }),
        action: None,
    });
    answer
}

fn a_slow_decision_task_report_does_not_hold_the_channel_store_lock() {
    let fx = registered_fixture();
    let b = fx.blocked();
    let lock_path = fx.store_dir().join("channels.lock");
    let (parked_tx, parked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (rt, params) = (
        fx.runtime.clone(),
        plugin_submission(&b.request, "1", &b.token),
    );
    let submit = std::thread::spawn(move || {
        let sub = tracing_subscriber::registry().with(ParkTaskBoundaryReport {
            parked: parked_tx,
            release: Mutex::new(release_rx),
            captured: AtomicBool::new(false),
        });
        tracing::subscriber::with_default(sub, || {
            orbit_store::test_support::with_task_commit_write_hold(
                Duration::from_millis(2_100),
                || task::submit_decision_via_channel(&rt, params),
            )
        })
    });
    let parked = parked_rx.recv_timeout(Duration::from_secs(10)).is_ok();
    let acquired = parked
        && orbit_common::fs::io::try_acquire_exclusive_file_lock(
            &lock_path,
            "decision channel report probe",
        )
        .expect("probe lock")
        .is_some();
    let _ = release_tx.send(());
    let res = submit.join().expect("submission thread");
    assert!(
        parked,
        "slow task write did not emit parked boundary report"
    );
    assert!(
        acquired,
        "channels.lock stayed held while boundary report parked"
    );
    assert_answered(&res.expect("submission applies"), "slow task report");
    fx.is_status(&b.task, Backlog, "slow task report");
}

fn a_registered_channel_applies_an_answer_as_the_human_with_provenance() {
    let fx = registered_fixture();
    let ch = fx.list().unwrap();
    assert_eq!(ch.len(), 1);
    assert_eq!(ch[0].epoch, 1);
    assert!(!ch[0].revoked);
    assert_eq!(ch[0].human, HUMAN);
    assert_eq!(ch[0].plugin, PLUGIN);
    let secrets = fx.plugin_secrets();
    assert!(secrets.to_string().contains("channel_key"), "{secrets}");
    let listing = serde_json::to_string(&ch).unwrap();
    assert!(
        !listing.contains(&fx.key_hex()),
        "listing leaked key: {listing}"
    );
    let b = fx.blocked();
    assert_eq!(b.request.state, Open);
    assert_eq!(b.token.len(), 26, "{}", b.token);
    let ans = fx.sub_b(&b, "1").unwrap();
    assert_answered(&ans, "registered apply");
    let res = ans.resolution.unwrap();
    assert_eq!(res.answered_by, HUMAN);
    assert_eq!(res.answer_id, "1");
    let prov = res.provenance.unwrap();
    assert!(
        prov.starts_with("decision-channel email (request ") && prov.contains(", token sha256:"),
        "{prov}"
    );
    fx.is_status(&b.task, Backlog, "the answer applied");
    let hist = fx.history(&b.task);
    let entry = hist
        .iter()
        .find(|e| e.event == DECISION_ANSWERED_EVENT)
        .expect("answer on history");
    assert_eq!(entry.by, HUMAN, "written as the human");
    let comm = fx.comments(&b.task);
    refusal(fx.sub_b(&b, "dismiss"), "token_consumed");
    fx.is_status(&b.task, Backlog, "replay");
    assert_eq!(fx.comments(&b.task), comm, "replay wrote no comment");
}

fn every_refusal_applies_nothing() {
    let fx = registered_fixture();
    let b = fx.blocked();
    type Tweak = fn(&mut DecisionSubmitParams);
    let cases: [(&str, Tweak); 14] = [
        ("caller_not_allowed", |p| p.caller = Agent),
        ("caller_not_allowed", |p| p.caller = Unknown),
        ("channel_not_registered", |p| p.caller = rogue_plugin()),
        ("sender_not_allowed", |p| p.sender = Some(FORGED.into())),
        ("sender_not_allowed", |p| {
            p.caller = Operator;
            p.sender = Some(FORGED.into());
        }),
        ("authentication_failed", |p| {
            p.auth_results = Some(AUTH_DMARC_FAIL.into())
        }),
        ("authentication_failed", |p| p.auth_results = None),
        ("sender_not_allowed", |p| p.sender = None),
        ("token_invalid", |p| p.token = "A".repeat(26)),
        ("token_invalid", |p| p.token = "not-a-token".into()),
        ("answer_not_allowed", |p| p.answer_id = "bogus".into()),
        ("answer_not_allowed", |p| p.answer_id = String::new()),
        ("channel_not_registered", |p| p.channel = "pager".into()),
        ("request_not_found", |p| p.request_id = "dr-gone".into()),
    ];
    let comm = fx.comments(&b.task);
    for (i, (want, tweak)) in cases.iter().enumerate() {
        let mut p = plugin_submission(&b.request, "1", &b.token);
        tweak(&mut p);
        refusal(task::submit_decision_via_channel(&fx.runtime, p), want);
        fx.is_status(&b.task, StBlocked, &format!("case {i}"));
        assert_eq!(fx.comments(&b.task), comm, "case {i} wrote comment");
        fx.is_state(&b.task, &b.request.id, Open);
    }
    assert_answered(
        &fx.sub(&b.request, "dismiss", &b.token.to_ascii_lowercase())
            .unwrap(),
        "lowercase token",
    );
    fx.is_status(&b.task, StBlocked, "dismiss stays blocked");

    let exp = fx.blocked_expiring(Some(chrono::Utc::now() - chrono::Duration::hours(1)));
    assert_eq!(exp.request.state, Expired);
    refusal(fx.sub_b(&exp, "1"), "request_expired");
    fx.is_status(&exp.task, StBlocked, "expired");
    refusal(fx.sub_b(&exp, "1"), "token_consumed");

    let sup = fx.blocked();
    task::answer_decision_request_as_human(
        &fx.human(),
        &sup.request.id,
        "dismiss",
        None,
        HUMAN.into(),
        Some("dashboard".into()),
    )
    .unwrap();
    fx.refused_untouched(&sup, "request_superseded", || fx.sub_b(&sup, "1"));

    let rot = fx.blocked();
    assert_eq!(fx.rotate().unwrap().epoch, 2);
    refusal(fx.sub_b(&rot, "1"), "token_consumed");
    fx.is_status(&rot.task, StBlocked, "rotated old token");
    let fresh = fx.mint(&rot.request);
    assert_ne!(fresh, rot.token);
    fx.sub(&rot.request, "1", &fresh).unwrap();
    fx.is_status(&rot.task, Backlog, "rotated fresh token");

    let rev = fx.blocked();
    fx.revoke().unwrap();
    fx.refused_untouched(&rev, "channel_revoked", || fx.sub_b(&rev, "1"));
}

fn plugin_minted_token(key_hex: &str, epoch: u64, req: &str, task: &str, exp: i64) -> String {
    let key: Vec<u8> = (0..key_hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&key_hex[i..i + 2], 16).unwrap())
        .collect();
    let msg = format!("{req}|{task}|{epoch}|{exp}");
    let mut block = [0u8; 64];
    block[..key.len()].copy_from_slice(&key);
    let inner = Sha256::digest([block.map(|b| b ^ 0x36).as_slice(), msg.as_bytes()].concat());
    let mac = Sha256::digest([block.map(|b| b ^ 0x5c).as_slice(), inner.as_slice()].concat());
    const ALPHA: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut token = String::new();
    for g in mac.chunks(5) {
        let v = g.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b)) << (8 * (5 - g.len()));
        for s in (0..8).rev() {
            token.push(ALPHA[((v >> (s * 5)) & 0x1f) as usize] as char);
        }
    }
    token.chars().take(26).collect()
}

fn a_plugin_minted_token_from_the_mirrored_secret_verifies() {
    let vec_key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    assert_eq!(
        plugin_minted_token(vec_key, 1, "dr-test", "ORB-1", 1_893_456_000),
        "X4SKRKLQ5ZXQZIYYPW4VGNZQ2W"
    );
    let fx = registered_fixture();
    let b = fx.blocked();
    let tok = plugin_minted_token(
        &fx.key_hex(),
        1,
        &b.request.id,
        &b.task,
        b.request.expires_at.timestamp(),
    );
    assert_eq!(tok, b.token, "core and plugin mint the same token");
    assert_answered(
        &fx.sub(&b.request, "1", &tok).unwrap(),
        "plugin-minted token",
    );
    fx.is_status(&b.task, Backlog, "plugin-minted token");
}

fn an_operator_caller_may_test_a_channel() {
    let fx = registered_fixture();
    let b = fx.blocked();
    let p = DecisionSubmitParams {
        caller: Operator,
        sender: None,
        ..plugin_submission(&b.request, "dismiss", &b.token)
    };
    assert_human_answered(
        task::submit_decision_via_channel(&fx.runtime, p).unwrap(),
        "operator caller",
    );
    fx.is_status(&b.task, StBlocked, "operator caller");
}

fn an_empty_plugin_sender_is_refused_with_or_without_an_allowlist() {
    for allowed in [vec![], vec![SENDER.into()]] {
        let fx = fixture();
        fx.reg(CHANNEL, HUMAN, allowed).unwrap();
        let b = fx.blocked();
        for sender in ["", " \t "] {
            let mut p = plugin_submission(&b.request, "1", &b.token);
            p.sender = Some(sender.into());
            fx.refused_untouched(&b, "sender_not_allowed", || {
                task::submit_decision_via_channel(&fx.runtime, p)
            });
            fx.is_state(&b.task, &b.request.id, Open);
        }
    }
}

fn registration_refuses_an_automation_human_and_a_duplicate() {
    let fx = fixture();
    refusal(fx.reg("robot", "task-pilot", vec![]), "automation actor");
    fx.register();
    refusal(fx.reg(CHANNEL, HUMAN, vec![]), "already registered");
    assert_eq!(fx.list().unwrap()[0].epoch, 1);
    let rev = fx.revoke().unwrap();
    assert_eq!(rev.epoch, 1);
    assert_eq!(fx.reg(CHANNEL, HUMAN, vec![]).unwrap().epoch, rev.epoch + 1);
}

fn channel_keys_are_not_saved_without_owner_only_files() {
    const REFUSED: &str = "on Windows yet";
    let unprotected = |op: &dyn Fn() -> Result<DecisionChannelInfo, OrbitError>| {
        refusal(task::without_owner_only_channel_files(op), REFUSED)
    };
    let fx = fixture();
    unprotected(&|| fx.reg(CHANNEL, HUMAN, vec![]));
    unprotected(&|| fx.rotate());
    refusal(
        task::without_owner_only_channel_files(|| fx.revoke()),
        "no decision channel",
    );
    assert!(!fx.global.join("state/plugin-secrets").exists());
    assert!(!fx.store_dir().exists(), "a refusal creates nothing");

    // With a stored channel, every change would save its key again.
    fx.register();
    let file = fx.store_dir().join("channels.json");
    let lock = fx.store_dir().join("channels.lock");
    std::fs::remove_file(&lock).unwrap();
    let (stored, secrets) = (std::fs::read(&file).unwrap(), fx.plugin_secrets());
    unprotected(&|| fx.reg("sms", HUMAN, vec![]));
    unprotected(&|| fx.rotate());
    let revoke = unprotected(&|| fx.revoke());
    assert!(revoke.contains(&file.display().to_string()), "{revoke}");
    assert_eq!(std::fs::read(&file).unwrap(), stored);
    assert_eq!(fx.plugin_secrets(), secrets);
    assert!(!lock.exists(), "a refusal takes no lock");
    assert!(fx.revoke().unwrap().revoked);
}

fn submission_is_refused_while_the_decision_channel_is_disabled() {
    let fx = fixture_with_config("");
    fx.register();
    let b = fx.blocked();
    fx.refused_untouched(&b, "decision_channel_disabled", || fx.sub_b(&b, "1"));
}

fn a_retired_consensus_request_is_offered_by_no_queue() {
    let fx = registered_fixture();
    let task = fx.task();
    let ans = vec![
        decision_answer("proceed", "Proceed", "The route goes ahead."),
        decision_answer("hold", "Hold", "Nothing changes."),
    ];
    let mut req = DecisionRequest::new(
        task.clone(),
        ConsensusGate,
        ans,
        DecisionBinding::ResidentAuthority { revision: 0 },
        ConsensusGate.as_str().into(),
        chrono::Utc::now(),
    );
    req.expires_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let route = ConsensusCallRoute {
        list: ConsensusList::OperatorOnly,
        decided_by: "operator".into(),
        leader_term: None,
        to_operator: true,
        reader: None,
        panel: None,
    };
    req.consensus_decision = Some(Box::new(ConsensusDecision {
        tags: vec![],
        cycle: "rcy-legacy".into(),
        route,
        verdicts: vec![],
        disputes: vec![],
        election: None,
    }));
    let stored = fx.append_req(&task, &req);
    assert_eq!(stored.state, Open);
    assert!(stored.awaits_operator(), "{stored:?}");
    let d = fx.p_digest();
    assert!(
        d.requests.iter().all(|r| r.id != req.id),
        "{:?}",
        d.requests
    );
    assert!(
        d.expiring.iter().all(|r| r.id != req.id),
        "{:?}",
        d.expiring
    );
    let ctx = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let att = execute_tool_command_dispatch_with_session_context(
        &fx.runtime,
        "orbit.attention",
        json!({}),
        None,
        None,
        ToolEntryPoint::Mcp,
        ctx,
    )
    .unwrap()
    .value;
    assert!(!att.to_string().contains(&req.id), "{att}");
}

fn attention_says_what_each_answer_of_a_stopped_task_changes() {
    let fx = registered_fixture();
    let blocked = fx.blocked();
    let ctx = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let read = execute_tool_command_dispatch_with_session_context(
        &fx.runtime,
        "orbit.attention",
        json!({"kind": "blocked"}),
        None,
        None,
        ToolEntryPoint::Mcp,
        ctx,
    )
    .unwrap()
    .value;
    let item = &read["items"][0];
    assert_eq!(item["refs"]["task_id"], blocked.task.as_str(), "{read}");
    assert_eq!(
        item["answers"],
        json!([
            {"option_id": "1", "changes": true},
            {"option_id": "dismiss", "changes": false},
        ]),
        "{read}"
    );
    assert_eq!(
        item["cause"],
        json!({"decision_id": blocked.request.id}),
        "{read}"
    );
}

fn the_digest_raises_one_proposed_approval_per_proposed_task_idempotently() {
    let fx = registered_fixture();
    let (one, two) = (
        fx.proposed("First proposal"),
        fx.proposed("Second proposal"),
    );
    let exp = fx
        .blocked_expiring(Some(chrono::Utc::now() + chrono::Duration::hours(1)))
        .request;
    let d = fx.p_digest();
    assert_eq!(d.raised.len(), 2, "{:?}", d.raised);
    let mut raised: Vec<&str> = d.raised.iter().map(|r| r.task_id.as_str()).collect();
    raised.sort_unstable();
    let mut both = vec![one.as_str(), two.as_str()];
    both.sort_unstable();
    assert_eq!(raised, both);
    let cat = format!("{}/proposed_approval", fx.ws_id());
    for r in &d.raised {
        assert_eq!(r.gate, ProposedApproval);
        assert_eq!(r.risk_tier, DecisionRiskTier::Authority);
        assert_eq!(r.category.as_deref(), Some(cat.as_str()));
        assert_eq!(r.raised_by, "digest");
        assert_eq!(r.state, Open);
        let ans: Vec<&str> = r.answers.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ans, ["approve", "reject"]);
    }
    assert!(
        d.expiring.iter().any(|r| r.id == exp.id),
        "{:?}",
        d.expiring
    );
    for e in d.raised.iter().chain([&exp]) {
        assert!(
            d.requests.iter().any(|r| r.id == e.id),
            "digest carries {}",
            e.id
        );
    }
    let again = fx.p_digest();
    assert!(again.raised.is_empty(), "{:?}", again.raised);
    let ids = |rs: &[DecisionRequest]| {
        let mut v: Vec<_> = rs.iter().map(|r| r.id.clone()).collect();
        v.sort_unstable();
        v
    };
    assert_eq!(ids(&again.requests), ids(&d.requests));
    assert_eq!(fx.req_entries(&one), 1);
    assert_eq!(fx.req_entries(&two), 1);
}

#[test]
fn dangling_artifacts_do_not_abort_workspace_decision_and_task_listings() {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::TaskArtifact;
    if !crate::dispatch_admission::isolated(
        "decision_channel::dangling_artifacts_do_not_abort_workspace_decision_and_task_listings",
    ) {
        return;
    }
    let fx = registered_fixture();
    let healthy = fx.proposed("Readable proposal");
    let damaged = fx.proposed("Proposal with missing evidence");
    let d = fx.p_digest();
    let dmg_req = request_for(&d.requests, &damaged);
    let ok_req = request_for(&d.requests, &healthy);
    let no_dec = fx.task();
    let reg =
        TaskRegistryStore::open(&task_registry_path(&fx.runtime.base().global_root())).unwrap();
    for id in [&damaged, &no_dec] {
        let up = TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "checks/owner-gates-after.log",
                "passed",
            )],
            ..Default::default()
        };
        task::update_task_with_identity(&fx.runtime, id, up, None, Some("codex".into())).unwrap();
        let file = task::get_task_artifact_manifest(fx.runtime.stored(), id)
            .unwrap()
            .remove(0);
        let path = reg
            .canonical_task_bundle_path(&fx.ws_id(), id)
            .unwrap()
            .join("artifacts")
            .join(file.blob);
        std::fs::remove_file(path).unwrap();
    }
    let dec_res = run_tool(&fx.runtime, "orbit.decision.list", json!({}));
    let task_res = run_tool(
        &fx.runtime,
        "orbit.task.list",
        json!({"fields": ["id", "title", "open_decisions"], "limit": 10}),
    );
    assert!(
        dec_res.is_ok() && task_res.is_ok(),
        "decisions: {dec_res:?}; tasks: {task_res:?}"
    );
    let (decisions, tasks) = (dec_res.unwrap(), task_res.unwrap());
    assert_eq!(decisions["count"], 1);
    assert_eq!(decisions["requests"][0]["id"], ok_req.id);
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 3);
    for val in [&decisions, &tasks] {
        let warns = val["warnings"]
            .as_array()
            .expect("partial listings disclose warnings");
        assert_eq!(warns.len(), 2, "{val}");
        for id in [&damaged, &no_dec] {
            assert!(
                warns
                    .iter()
                    .any(|w| w.as_str().is_some_and(|t| t.contains(id))),
                "{val}"
            );
        }
    }
    for row in tasks["tasks"].as_array().unwrap() {
        if row["id"] == healthy {
            assert_eq!(row["open_decisions"][0]["id"], ok_req.id);
        } else {
            assert!(
                row["open_decisions"].is_null(),
                "unreadable differs from none: {row}"
            );
        }
    }
    let d = fx
        .digest(Fixture::plugin_caller())
        .expect("digest skips corrupt bundles too");
    assert_eq!(d.requests.len(), 1);
    assert_eq!(d.requests[0].id, ok_req.id);
    assert_eq!(d.warnings.len(), 2, "{d:?}");
    let errs = [
        task::get_task(fx.runtime.stored(), &damaged).unwrap_err(),
        task::get_decision_request(&fx.runtime, &dmg_req.id).unwrap_err(),
        task::answer_decision_request_as_human(
            &fx.human(),
            &dmg_req.id,
            "reject",
            None,
            HUMAN.into(),
            Some("cli".into()),
        )
        .unwrap_err(),
        run_tool(
            &fx.runtime,
            "orbit.decision.list",
            json!({"task_id": damaged}),
        )
        .unwrap_err(),
    ];
    for err in errs {
        assert!(matches!(err, OrbitError::TaskBundleCorrupt { .. }), "{err}");
        let msg = err.to_string();
        assert!(
            msg.contains(&damaged) || msg.contains(&no_dec),
            "strict scan names corrupt bundle: {msg}"
        );
    }
}

#[test]
fn a_workspace_decision_listing_warns_for_a_bundle_that_lost_its_envelope() {
    if !crate::dispatch_admission::isolated(
        "decision_channel::a_workspace_decision_listing_warns_for_a_bundle_that_lost_its_envelope",
    ) {
        return;
    }
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    let fx = registered_fixture();
    let healthy = fx.proposed("Readable proposal");
    let damaged = fx.proposed("Proposal that loses its envelope");
    let requests = fx.p_digest().requests;
    let healthy_request = request_for(&requests, &healthy);
    let bundle = TaskRegistryStore::open(&task_registry_path(&fx.runtime.base().global_root()))
        .unwrap()
        .canonical_task_bundle_path(&fx.ws_id(), &damaged)
        .unwrap();
    std::fs::remove_file(bundle.join("task.yaml")).unwrap();

    let listing = run_tool(&fx.runtime, "orbit.decision.list", json!({})).unwrap();
    assert_eq!(listing["count"], 1, "{listing}");
    assert_eq!(listing["requests"][0]["id"], healthy_request.id);
    let warnings = listing["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 1, "{listing}");
    assert!(
        warnings[0].as_str().unwrap().contains(&damaged),
        "{listing}"
    );

    let scoped_error = run_tool(
        &fx.runtime,
        "orbit.decision.list",
        json!({"task_id": damaged}),
    )
    .unwrap_err();
    assert!(
        matches!(scoped_error, OrbitError::NotFound { .. }),
        "{scoped_error}"
    );
    let search = run_tool(
        &fx.runtime,
        "orbit.search",
        json!({"kind": "decision", "query": "proposal"}),
    )
    .unwrap();
    assert!(search["notes"].to_string().contains(&damaged), "{search}");
}

#[test]
fn workspace_decision_scans_skip_missing_and_unpublished_bundles() {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    if !crate::dispatch_admission::isolated(
        "decision_channel::workspace_decision_scans_skip_missing_and_unpublished_bundles",
    ) {
        return;
    }
    let fx = registered_fixture();
    let healthy = fx.proposed("Readable proposal");
    let healthy_request = request_for(&fx.p_digest().requests, &healthy);
    let missing_bundle = fx.task();
    let unpublished_stub = fx.task();
    let missing_index_row = fx.task();
    let registry_path = task_registry_path(&fx.runtime.base().global_root());
    let reg = TaskRegistryStore::open(&registry_path).unwrap();
    let missing_path = reg
        .canonical_task_bundle_path(&fx.ws_id(), &missing_bundle)
        .unwrap();
    std::fs::remove_dir_all(&missing_path).unwrap();
    let stub_path = reg
        .canonical_task_bundle_path(&fx.ws_id(), &unpublished_stub)
        .unwrap();
    std::fs::remove_dir_all(&stub_path).unwrap();
    std::fs::create_dir(&stub_path).unwrap();

    let deleted = rusqlite::Connection::open(&registry_path)
        .unwrap()
        .execute(
            "DELETE FROM task_bundle_index WHERE task_id = ?1",
            [&missing_index_row],
        )
        .unwrap();
    assert_eq!(deleted, 1, "expected the index to be incomplete");
    let index = rusqlite::Connection::open(&registry_path).unwrap();
    let index_row_count = |task_id: &str| {
        index
            .query_row(
                "SELECT COUNT(*) FROM task_bundle_index WHERE task_id = ?1",
                [task_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    assert_eq!(index_row_count(&missing_bundle), 1);
    assert_eq!(index_row_count(&unpublished_stub), 1);
    assert_eq!(index_row_count(&missing_index_row), 0);

    let listing = run_tool(&fx.runtime, "orbit.decision.list", json!({})).unwrap();
    assert_eq!(listing["count"], 1, "{listing}");
    assert_eq!(listing["requests"][0]["id"], healthy_request.id);

    let digest = fx.p_digest();
    assert_eq!(digest.requests.len(), 1, "{:?}", digest.requests);
    assert_eq!(digest.requests[0].id, healthy_request.id);

    let scoped_error = run_tool(
        &fx.runtime,
        "orbit.decision.list",
        json!({"task_id": missing_bundle}),
    )
    .unwrap_err();
    assert!(
        matches!(scoped_error, OrbitError::NotFound { .. }),
        "{scoped_error}"
    );
    assert!(
        scoped_error.to_string().contains(&missing_bundle),
        "{scoped_error}"
    );
}

#[cfg(unix)]
#[test]
fn linked_artifact_manifest_does_not_abort_workspace_decision_scans() {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::{TASK_ARTIFACT_MANIFEST_FILE_NAME, TaskArtifact};
    use std::os::unix::fs::symlink;
    if !crate::dispatch_admission::isolated(
        "decision_channel::linked_artifact_manifest_does_not_abort_workspace_decision_scans",
    ) {
        return;
    }
    let fx = registered_fixture();
    let healthy = fx.proposed("Readable proposal");
    let damaged = fx.proposed("Proposal with linked manifest");
    let healthy_request = request_for(&fx.p_digest().requests, &healthy);
    task::update_task_with_identity(
        &fx.runtime,
        &damaged,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text("checks/proof.log", "passed")],
            ..Default::default()
        },
        None,
        Some("codex".into()),
    )
    .unwrap();

    let reg =
        TaskRegistryStore::open(&task_registry_path(&fx.runtime.base().global_root())).unwrap();
    let bundle = reg
        .canonical_task_bundle_path(&fx.ws_id(), &damaged)
        .unwrap();
    let manifest = bundle
        .join("artifacts")
        .join(TASK_ARTIFACT_MANIFEST_FILE_NAME);
    let outside = fx._root.path().join("linked-artifact-manifest.yaml");
    std::fs::copy(&manifest, &outside).unwrap();
    std::fs::remove_file(&manifest).unwrap();
    symlink(&outside, &manifest).unwrap();

    let tool_listing = run_tool(&fx.runtime, "orbit.decision.list", json!({})).unwrap();
    assert_eq!(tool_listing["count"], 1, "{tool_listing}");
    assert_eq!(tool_listing["requests"][0]["id"], healthy_request.id);
    assert!(
        tool_listing["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().any(|warning| {
                warning
                    .as_str()
                    .is_some_and(|warning| warning.contains(&damaged))
            })),
        "{tool_listing}"
    );

    let digest = fx.p_digest();
    assert_eq!(digest.requests.len(), 1, "{:?}", digest.requests);
    assert_eq!(digest.requests[0].id, healthy_request.id);
    assert!(
        digest
            .warnings
            .iter()
            .any(|warning| warning.contains(&damaged)),
        "{:?}",
        digest.warnings
    );

    let strict_error = task::get_task(fx.runtime.stored(), &damaged).unwrap_err();
    assert!(matches!(strict_error, OrbitError::TaskBundleCorrupt { .. }));
    assert!(
        strict_error.to_string().contains(&damaged),
        "{strict_error}"
    );
    let task_list_error = run_tool(&fx.runtime, "orbit.task.list", json!({})).unwrap_err();
    assert!(matches!(
        task_list_error,
        OrbitError::TaskBundleCorrupt { .. }
    ));
    assert!(
        task_list_error.to_string().contains(&damaged),
        "{task_list_error}"
    );
}

#[cfg(unix)]
#[test]
fn linked_artifact_manifest_with_missing_index_row_keeps_healthy_digest_requests() {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::{TASK_ARTIFACT_MANIFEST_FILE_NAME, TaskArtifact};
    use std::os::unix::fs::symlink;
    if !crate::dispatch_admission::isolated(
        "decision_channel::linked_artifact_manifest_with_missing_index_row_keeps_healthy_digest_requests",
    ) {
        return;
    }
    let fx = registered_fixture();
    let healthy = fx.proposed("Readable proposal");
    let damaged = fx.proposed("Proposal with linked manifest");
    let missing_row = fx.task();
    task::update_task_with_identity(
        &fx.runtime,
        &damaged,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text("checks/proof.log", "passed")],
            ..Default::default()
        },
        None,
        Some("codex".into()),
    )
    .unwrap();

    let registry_path = task_registry_path(&fx.runtime.base().global_root());
    let reg = TaskRegistryStore::open(&registry_path).unwrap();
    let bundle = reg
        .canonical_task_bundle_path(&fx.ws_id(), &damaged)
        .unwrap();
    let manifest = bundle
        .join("artifacts")
        .join(TASK_ARTIFACT_MANIFEST_FILE_NAME);
    let outside = fx
        ._root
        .path()
        .join("linked-artifact-manifest-missing-row.yaml");
    std::fs::copy(&manifest, &outside).unwrap();
    std::fs::remove_file(&manifest).unwrap();
    symlink(&outside, &manifest).unwrap();

    let conn = rusqlite::Connection::open(&registry_path).unwrap();
    let deleted = conn
        .execute(
            "DELETE FROM task_bundle_index WHERE task_id = ?1",
            [&missing_row],
        )
        .unwrap();
    assert_eq!(deleted, 1, "expected one deleted index row");
    drop(conn);

    let digest = fx.p_digest();
    assert_eq!(digest.requests.len(), 1, "{:?}", digest.requests);
    assert_eq!(digest.requests[0].task_id, healthy);
    assert_eq!(digest.raised.len(), 1, "{:?}", digest.raised);
    assert_eq!(digest.raised[0].id, digest.requests[0].id);
    assert!(
        digest.requests.iter().all(|req| req.task_id != damaged),
        "{:?}",
        digest.requests
    );
    assert!(
        digest
            .warnings
            .iter()
            .any(|warning| warning.contains(&damaged)),
        "{:?}",
        digest.warnings
    );

    let still_missing: i64 = rusqlite::Connection::open(&registry_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM task_bundle_index WHERE task_id = ?1",
            [&missing_row],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(still_missing, 0, "index row remains missing");

    let healthy_request_id = digest.requests[0].id.clone();
    let second_digest = fx.p_digest();
    assert!(
        second_digest.raised.is_empty(),
        "{:?}",
        second_digest.raised
    );
    assert_eq!(
        second_digest.requests.len(),
        1,
        "{:?}",
        second_digest.requests
    );
    assert_eq!(second_digest.requests[0].id, healthy_request_id);
    assert!(
        second_digest
            .warnings
            .iter()
            .any(|warning| warning.contains(&damaged)),
        "{:?}",
        second_digest.warnings
    );

    let tool_listing = run_tool(&fx.runtime, "orbit.decision.list", json!({})).unwrap();
    assert_eq!(tool_listing["count"], 1, "{tool_listing}");
    assert_eq!(tool_listing["requests"][0]["id"], healthy_request_id);
    assert!(
        tool_listing["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().any(|warning| {
                warning
                    .as_str()
                    .is_some_and(|warning| warning.contains(&damaged))
            })),
        "{tool_listing}"
    );

    let strict_error = task::get_task(fx.runtime.stored(), &damaged).unwrap_err();
    assert!(matches!(strict_error, OrbitError::TaskBundleCorrupt { .. }));
    assert!(
        strict_error.to_string().contains(&damaged),
        "{strict_error}"
    );
    let task_list_error = run_tool(&fx.runtime, "orbit.task.list", json!({})).unwrap_err();
    assert!(matches!(
        task_list_error,
        OrbitError::TaskBundleCorrupt { .. }
    ));
    assert!(
        task_list_error.to_string().contains(&damaged),
        "{task_list_error}"
    );
}

#[cfg(unix)]
#[test]
fn linked_artifacts_directory_is_refused_by_strict_bundle_reads() {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::TASK_ARTIFACT_MANIFEST_FILE_NAME;
    use std::os::unix::fs::symlink;
    if !crate::dispatch_admission::isolated(
        "decision_channel::linked_artifacts_directory_is_refused_by_strict_bundle_reads",
    ) {
        return;
    }
    let fx = registered_fixture();
    let damaged = fx.proposed("Proposal with linked artifacts directory");
    task::update_task_with_identity(
        &fx.runtime,
        &damaged,
        TaskUpdateParams {
            upsert_artifacts: vec![orbit_types::task::TaskArtifact::from_text(
                "checks/proof.log",
                "passed",
            )],
            ..Default::default()
        },
        None,
        Some("codex".into()),
    )
    .unwrap();
    let reg =
        TaskRegistryStore::open(&task_registry_path(&fx.runtime.base().global_root())).unwrap();
    let bundle = reg
        .canonical_task_bundle_path(&fx.ws_id(), &damaged)
        .unwrap();
    let artifacts = bundle.join("artifacts");
    let outside = fx._root.path().join("linked-artifacts");
    std::fs::create_dir(&outside).unwrap();
    std::fs::copy(
        artifacts.join(TASK_ARTIFACT_MANIFEST_FILE_NAME),
        outside.join(TASK_ARTIFACT_MANIFEST_FILE_NAME),
    )
    .unwrap();
    for file in task::get_task_artifact_manifest(fx.runtime.stored(), &damaged).unwrap() {
        let destination = outside.join(&file.blob);
        std::fs::create_dir_all(destination.parent().expect("artifact blob parent")).unwrap();
        std::fs::copy(artifacts.join(&file.blob), destination).unwrap();
    }
    std::fs::remove_dir_all(&artifacts).unwrap();
    symlink(&outside, &artifacts).unwrap();

    let error = task::get_task(fx.runtime.stored(), &damaged).unwrap_err();
    assert!(
        matches!(error, OrbitError::TaskBundleCorrupt { .. }),
        "{error}"
    );
    assert!(error.to_string().contains(&damaged), "{error}");
}

#[cfg(unix)]
#[test]
fn linked_artifact_payload_keeps_its_containment_error() {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::TaskArtifact;
    use std::os::unix::fs::symlink;
    if !crate::dispatch_admission::isolated(
        "decision_channel::linked_artifact_payload_keeps_its_containment_error",
    ) {
        return;
    }
    let fx = registered_fixture();
    let task_id = fx.task();
    task::update_task_with_identity(
        &fx.runtime,
        &task_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text("checks/proof.log", "passed")],
            ..Default::default()
        },
        None,
        Some("codex".into()),
    )
    .unwrap();
    let entry = task::get_task_artifact_manifest(fx.runtime.stored(), &task_id)
        .unwrap()
        .remove(0);
    let reg =
        TaskRegistryStore::open(&task_registry_path(&fx.runtime.base().global_root())).unwrap();
    let payload = reg
        .canonical_task_bundle_path(&fx.ws_id(), &task_id)
        .unwrap()
        .join("artifacts")
        .join(&entry.blob);
    let outside = fx._root.path().join("linked-artifact-payload.log");
    std::fs::copy(&payload, &outside).unwrap();
    std::fs::remove_file(&payload).unwrap();
    symlink(&outside, &payload).unwrap();

    let error = task::get_task(fx.runtime.stored(), &task_id).unwrap_err();
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");
    assert!(
        error.to_string().contains(&format!(
            "artifact blob '{}' resolves outside the task artifact directory",
            entry.blob
        )),
        "{error}"
    );
}

#[test]
fn unreadable_pilot_evidence_does_not_abort_workspace_decision_listings() {
    use orbit_types::task::{PilotAdmissionVerdict, TaskArtifact};
    if !crate::dispatch_admission::isolated(
        "decision_channel::unreadable_pilot_evidence_does_not_abort_workspace_decision_listings",
    ) {
        return;
    }
    let fx = registered_fixture();
    let healthy = fx.proposed("Readable proposal");
    let ok_req = request_for(&fx.p_digest().requests, &healthy);

    // One backlog task per kind of damage: an undecodable receipt body, a
    // missing assessment artifact and a digest mismatch. Only the first
    // carries a decision request.
    let damaged: Vec<(String, &str)> = [
        "decode pilot assessment:",
        "not found",
        "pilot assessment artifact digest mismatch",
    ]
    .into_iter()
    .map(|cause| (fx.task(), cause))
    .collect();
    let dmg_req = fx.append_req(
        &damaged[0].0,
        &DecisionRequest::new(
            damaged[0].0.clone(),
            DecisionGate::PilotAdmission,
            PilotAdmissionVerdict::decision_answers(),
            DecisionBinding::PilotOperation {
                operation_id: format!("{:064x}", 0),
            },
            "task_pilot".into(),
            chrono::Utc::now(),
        ),
    );
    let artifact = "pilot/assessment.json";
    task::update_task_with_identity(
        &fx.runtime,
        &damaged[2].0,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(artifact, "{}")],
            ..Default::default()
        },
        None,
        Some("codex".into()),
    )
    .unwrap();
    for (variant, (id, _)) in damaged.iter().enumerate() {
        let operation_id = format!("{variant:064x}");
        let body = if variant == 0 {
            "{\"assessment\":broken".to_string()
        } else {
            json!({
                "summary": "damaged",
                "assessment_artifact": artifact,
                "assessment_sha256": "f".repeat(64),
                "operation_id": operation_id,
            })
            .to_string()
        };
        task::update_task_as_human(
            &fx.runtime,
            id,
            TaskUpdateParams {
                comment: Some(format!("operation_id={operation_id}\n{body}")),
                ..Default::default()
            },
            "task-pilot".to_string(),
        )
        .unwrap();
    }

    let assert_warnings =
        |warnings: &[String]| {
            assert_eq!(warnings.len(), damaged.len(), "{warnings:?}");
            for (id, cause) in &damaged {
                assert!(
                    warnings.iter().any(|warning| warning.contains(id)
                        && warning.to_ascii_lowercase().contains(cause)),
                    "{id} {cause}: {warnings:?}"
                );
            }
        };
    let warnings_of = |value: &Value| -> Vec<String> {
        serde_json::from_value(value["warnings"].clone()).expect("warnings")
    };

    let listed = run_tool(&fx.runtime, "orbit.decision.list", json!({})).unwrap();
    assert_eq!(listed["count"], 1, "{listed}");
    assert_eq!(listed["requests"][0]["id"], ok_req.id);
    let warnings = warnings_of(&listed);
    assert_warnings(&warnings);

    // The envelope `GET /api/decisions` serves.
    let dashboard = task::list_decision_requests_projected(
        &fx.runtime,
        &task::DecisionListQuery::default(),
        task::DecisionListProfile::Dashboard,
    )
    .unwrap();
    assert_eq!(dashboard["total"], 1, "{dashboard}");
    assert_eq!(dashboard["items"][0]["id"], ok_req.id);
    assert_eq!(warnings_of(&dashboard), warnings);

    let digest = fx.p_digest();
    assert_eq!(digest.requests.len(), 1, "{digest:?}");
    assert_eq!(digest.requests[0].id, ok_req.id);
    assert_eq!(digest.warnings, warnings);

    let found = run_tool(
        &fx.runtime,
        "orbit.search",
        // The healthy request is open; search defaults to answered ones.
        json!({"query": "reject", "kind": "decision", "all": true}),
    )
    .unwrap();
    assert_eq!(found["results"][0]["id"], ok_req.id, "{found}");
    let notes = found["notes"].to_string();
    for warning in &warnings {
        assert!(notes.contains(warning.as_str()), "{warning}: {found}");
    }

    let tasks = run_tool(
        &fx.runtime,
        "orbit.task.list",
        json!({"fields": ["id", "open_decisions"], "limit": 10}),
    )
    .unwrap();
    assert_eq!(warnings_of(&tasks).len(), damaged.len(), "{tasks}");
    assert_warnings(&warnings_of(&tasks));
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 4, "{tasks}");
    for row in tasks["tasks"].as_array().unwrap() {
        if row["id"] == healthy {
            assert_eq!(row["open_decisions"][0]["id"], ok_req.id);
        } else {
            assert!(row["open_decisions"].is_null(), "{row}");
        }
    }

    for (id, _) in &damaged {
        let admission = task::has_resolvable_pilot_admission_hold(&fx.runtime, id).unwrap_err();
        for err in [
            task::get_task_decision_requests(&fx.runtime, id).unwrap_err(),
            task::list_decision_requests(&fx.runtime, None, Some(id), false).unwrap_err(),
            run_tool(&fx.runtime, "orbit.decision.list", json!({"task_id": id})).unwrap_err(),
        ] {
            assert_eq!(err.to_string(), admission.to_string());
        }
    }
    let admission =
        task::has_resolvable_pilot_admission_hold(&fx.runtime, &damaged[0].0).unwrap_err();
    let answer = task::answer_decision_request_as_human(
        &fx.human(),
        &dmg_req.id,
        "clear",
        None,
        HUMAN.into(),
        Some("cli".into()),
    )
    .unwrap_err();
    assert_eq!(answer.to_string(), admission.to_string());
    assert!(task::get_decision_request(&fx.runtime, &dmg_req.id).is_err());
    assert!(task::list_decision_requests(&fx.runtime, None, None, false).is_err());
}

fn a_changed_proposal_supersedes_its_request_and_the_digest_raises_a_fresh_one() {
    let fx = registered_fixture();
    let task = fx.proposed("Mutable proposal");
    let first = fx.p_digest().raised[0].clone();
    fx.set_crit(&task, "It is decided differently.");
    fx.is_sup(&task, &[&first.id]);
    let d = fx.p_digest();
    assert_eq!(d.raised.len(), 1);
    let second = d.raised[0].clone();
    assert_ne!(second.id, first.id);
    assert_eq!(second.state, Open);
    fx.set_desc(&task, "A rewritten proposal.");
    fx.is_sup(&task, &[&second.id]);
    assert_eq!(fx.p_digest().raised.len(), 1);
    fx.is_status(&task, Proposed, "changed proposal");
}

fn a_superseded_proposal_request_stays_superseded_after_the_task_is_restored() {
    let fx = registered_fixture();
    let task = fx.proposed("Round-trip proposal");
    let first = fx.p_digest().raised[0].clone();
    fx.set_crit(&task, "It is decided differently.");
    fx.is_sup(&task, &[&first.id]);
    fx.set_crit(&task, "It is decided.");
    fx.is_sup(&task, &[&first.id]);
    assert!(fx.requests(&task).iter().all(|r| r.state != Open));
    fx.set_desc(&task, "A rewritten proposal.");
    fx.set_desc(&task, "A proposed task awaiting approval.");
    fx.is_sup(&task, &[&first.id]);
    let second = fx.p_digest().raised[0].clone();
    assert_ne!(second.id, first.id);
    fx.is_state(&task, &second.id, Open);
    fx.is_sup(&task, &[&first.id]);
    assert!(fx.p_digest().raised.is_empty());
    fx.set_status(&task, "backlog");
    fx.is_sup(&task, &[&second.id]);
    fx.set_status(&task, "proposed");
    fx.is_status(&task, Proposed, "restored proposal");
    fx.is_sup(&task, &[&second.id, &first.id]);
    let third = fx.p_digest().raised[0].clone();
    assert_ne!(third.id, second.id);
    fx.is_state(&task, &third.id, Open);
}

fn a_review_approval_binds_to_the_candidate_and_supersedes_on_replacement() {
    let fx = registered_fixture();
    let task = fx.task();
    fx.set_status(&task, "in_progress");
    fx.set_status(&task, "review");
    fx.is_status(&task, Review, "review setup");
    let desc = fx.get_task(&task).description;
    fx.hold_candidate(&task, "candidate-a");
    let first = fx.raise_for(&task);
    assert_eq!(first.gate, ReviewApproval);
    assert_eq!(first.risk_tier, DecisionRiskTier::Irreversible);
    assert_eq!(
        first.category.as_deref(),
        Some(format!("{}/review_approval", fx.ws_id()).as_str())
    );
    assert_eq!(first.state, Open);
    assert_eq!(revision(&first), (Some("candidate-a"), &Review));
    fx.hold_candidate(&task, "candidate-b");
    fx.is_sup(&task, &[&first.id]);
    let second = fx.raise_for(&task);
    assert_ne!(second.id, first.id);
    assert_eq!(second.state, Open);
    assert_eq!(revision(&second).0, Some("candidate-b"));
    fx.hold_candidate(&task, "candidate-a");
    fx.is_sup(&task, &[&first.id, &second.id]);
    let third = fx.raise_for(&task);
    assert_eq!(third.state, Open);
    fx.set_desc(&task, "Review text changed.");
    fx.set_desc(&task, &desc);
    fx.is_sup(&task, &[&third.id]);
}

fn a_reproposed_task_with_a_historical_candidate_keeps_one_open_proposal() {
    let fx = registered_fixture();
    let task = fx.task();
    fx.set_status(&task, "in_progress");
    fx.set_status(&task, "review");
    fx.hold_candidate(&task, "candidate-a");
    fx.set_status(&task, "backlog");
    fx.set_status(&task, "proposed");
    fx.is_status(&task, Proposed, "reproposed");
    let d = fx.p_digest();
    let raised: Vec<_> = d.raised.iter().filter(|r| r.task_id == task).collect();
    assert_eq!(raised.len(), 1, "{:?}", d.raised);
    let prop = raised[0].clone();
    assert_eq!(prop.gate, ProposedApproval);
    assert_eq!(revision(&prop), (None, &Proposed));
    let open = || {
        fx.requests(&task)
            .into_iter()
            .filter(|r| r.state == Open)
            .map(|r| r.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(open(), vec![prop.id.clone()]);
    let again = fx.p_digest();
    assert!(
        again.raised.iter().all(|r| r.task_id != task),
        "{:?}",
        again.raised
    );
    assert_eq!(open(), vec![prop.id.clone()]);
    assert_eq!(fx.req_entries(&task), 1);
}

fn the_digest_writes_nothing_while_the_decision_channel_is_disabled() {
    let fx = fixture_with_config("");
    fx.register();
    let task = fx.proposed("Undecided while disabled");
    let hist = fx.history(&task).len();
    let d = fx.p_digest();
    assert!(d.requests.is_empty() && d.raised.is_empty() && d.expiring.is_empty());
    assert_eq!(fx.req_entries(&task), 0, "no request written");
    assert_eq!(fx.history(&task).len(), hist, "no history entry written");
}

fn the_digest_refuses_agents_and_plugins_the_channel_is_not_bound_to() {
    let fx = registered_fixture();
    let task = fx.proposed("Guarded proposal");
    for (caller, code) in [
        (Agent, "caller_not_allowed"),
        (Unknown, "caller_not_allowed"),
        (rogue_plugin(), "channel_not_registered"),
    ] {
        refusal(fx.digest(caller), code);
        assert_eq!(fx.req_entries(&task), 0, "the refusal raised nothing");
    }
    assert_eq!(fx.p_digest().raised.len(), 1);
    let op = fx.digest(Operator).unwrap();
    assert!(op.raised.is_empty());
    assert_eq!(op.requests.len(), 1);
}

fn an_approve_through_the_channel_lands_like_a_screened_approval() {
    let fx = registered_fixture();
    let decided = fx.proposed("Decided by channel");
    fx.prepare_footprint(&decided);
    let rejected = fx.proposed("Rejected by channel");
    let direct = fx.proposed("Decided directly");
    let d = fx.p_digest();
    assert_human_answered(
        fx.sub_m(&request_for(&d.raised, &decided), "approve")
            .unwrap(),
        "channel approve",
    );
    task::approve_task_screened(&fx.runtime, &direct, None, None, None, Default::default())
        .unwrap();
    assert_eq!(fx.status(&decided), fx.status(&direct));
    fx.is_status(&decided, Backlog, "channel approve");
    fx.sub_m(&request_for(&d.raised, &rejected), "reject")
        .unwrap();
    fx.is_status(&rejected, Rejected, "channel reject");
}

fn an_edit_between_an_answers_lookup_and_its_apply_supersedes_the_answer() {
    let fx = registered_fixture();
    let task = fx.proposed("Edited while answered");
    fx.prepare_footprint(&task);
    let stale = fx.raise_for(&task);
    let comm = fx.comments(&task);
    let editor = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let edited = task.clone();
    let rewritten = "A proposal rewritten while the answer was in flight.";
    let refused = orbit_core::test_support::with_decision_answer_checkpoint(
        move || {
            run_tool(
                &editor,
                "orbit.task.update",
                json!({"id": edited, "description": rewritten, "model": "codex"}),
            )
            .unwrap();
        },
        || fx.sub_m(&stale, "approve"),
    );
    refusal(refused, "request_superseded");
    let stored = fx.get_task(&task);
    assert_eq!(stored.status, Proposed, "no approval applied");
    assert_eq!(stored.description, rewritten);
    assert_eq!(fx.comments(&task), comm, "no answer comment");
    let hist = fx.history(&task);
    assert!(
        !hist
            .iter()
            .any(|e| e.event == DECISION_ANSWERED_EVENT || e.event == "proposal_approved"),
        "no answer recorded: {hist:?}"
    );
    fx.is_sup(&task, &[&stale.id]);

    let cur = fx.raise_for(&task);
    assert_ne!(cur.id, stale.id);
    let prov = assert_human_answered(fx.sub_m(&cur, "approve").unwrap(), "current edit apply");
    assert!(
        prov.as_deref()
            .is_some_and(|p| p.starts_with("decision-channel email")),
        "{prov:?}"
    );
    fx.is_status(&task, Backlog, "current edit apply");
    let hist = fx.history(&task);
    let answers: Vec<_> = hist
        .iter()
        .filter(|e| e.event == DECISION_ANSWERED_EVENT)
        .collect();
    assert_eq!(answers.len(), 1, "{hist:?}");
    assert_eq!(answers[0].by, HUMAN);
}

fn a_digest_approve_is_refused_while_the_pilot_holds_or_no_footprint_is_prepared() {
    let fx = registered_fixture();
    let held = fx.proposed("Held by pilot");
    fx.seed_pilot_duplicate_hold(&held);
    let unprep = fx.proposed("No footprint yet");
    let no_diff = fx.proposed("No diff expected");
    let tags = TaskUpdateParams {
        tags: Some(vec!["no-diff-expected".into()]),
        ..Default::default()
    };
    task::update_task_as_human(&fx.human(), &no_diff, tags, HUMAN.into()).unwrap();
    let d = fx.p_digest();
    let held_req = request_for(&d.raised, &held);
    let held_tok = fx.mint(&held_req);
    for _ in 0..2 {
        let err = refusal(fx.sub(&held_req, "approve", &held_tok), "pilot_duplicate");
        assert!(!err.contains("token_consumed"), "{err}");
        fx.is_status(&held, Proposed, "pilot_duplicate");
        let r = fx.open_proposal(&held);
        assert_eq!(r.id, held_req.id);
        assert!(r.resolution.is_none(), "{r:?}");
    }
    refusal(
        fx.sub_m(&request_for(&d.raised, &unprep), "approve"),
        "missing_context_files",
    );
    fx.is_status(&unprep, Proposed, "missing_context_files");
    assert!(fx.open_proposal(&unprep).resolution.is_none());
    fx.prepare_footprint(&unprep);
    fx.p_digest();
    assert_human_answered(
        fx.sub_m(&fx.open_proposal(&unprep), "approve").unwrap(),
        "prepared footprint",
    );
    fx.is_status(&unprep, Backlog, "prepared footprint");
    assert!(!fx.get_task(&unprep).context_files.is_empty());
    assert_answered(
        &fx.sub_m(&request_for(&d.raised, &no_diff), "approve")
            .unwrap(),
        "no-diff",
    );
    fx.is_status(&no_diff, Backlog, "no-diff");
}

const DKIM_TEST_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\nMIIEugIBADANBgkqhkiG9w0BAQEFAASCBKQwggSgAgEAAoIBAQCm2u0dz1peTq24\nhrMtjjX3pNRgq6HkFYgmXQeCM6v4I0saUprgYl+/nCzhjMYmDCmAMsSd05H/WQF3\n7S1s/zxip4T8n/ZK2F4d/eDbWww5zWbYNJctLvjJqbJtv5WuOzhbvoQ2Y/kVxZQn\nIOMKyjXD9hVj/1JMoPhDYMj0WDe3eBo6A7A2zGmAbDgZ1//AVNQlo42YBvMdlkoJ\nwD6y1d0cQb7gLoVNF8DHpGr39gpRqWEreO80+onas4cPFLy1a8LCq68GXNJWP4kM\nCEnLp69wOjafsToTEVw9CtYVHpLZq0fvG52nwQrlAxtisnMz4mVXuwlELiHBsNUf\n2i1EYab5AgMBAAECggEACpAvlMSMzw2iF92HOGoZZo0r2Nbkz+DBFtSq5gZJa9Mo\nLQlvvqbbsvC7MqhL3xrEAda09dzwED9dRW9hgdYCx6gdVjT2TbS2+KUa+CgidQJY\n8XUa4QRpQbMZlbMcUcR0A/LiweLAYS15/KQrW4KDtt08a3E9j5ZdQT6+WiG/nUDG\nAnMLUHwZcuXD1CV8c7xnp/r1BI1NGDZHkkzhaiKD7O8YF9Dm2aER6/RVjV1FBWbg\njSB0tFYnjWEF6MtlaoJKqeGJuJc8mOXdcjw4IjrJw2dXfY9JFJ5b5jFMNsyJ8Uoi\nVz1nYb2l7xOgxktLTnYmV5Z7N/6Xg9AXd5ESh2mHhQKBgQDerHHohl+BMs7AjQeG\nJZVcu5/7NYghWyfBqqGvdjaeai8m779g3ZASTfIimCERCLMRG984pqcrXYB3aem4\nY5+t/JYLqp643QIoH/LvBOPkfo+eJTJSQA5Oa8Ov2V+vO21ITOXulaoI3DqR2+Pm\nL5sRdUPY1ho8zPb91OMUZOLVfwKBgQC/09gia2rgGNjXQTXgI4yZon6qqe0aGpSN\n45CaCJymU5szADrm0x8QNY/iNw7jRx4NLRfnQFfxHvIST0KyglAM3YTJizGX5FNC\n7dTqVBD7XjFrkNh08Rhe68wnJycOskpcmEqfwn4xcCkcAtKl1flpIE0urEjdV3kJ\nejIELE9vhwKBgBNPGtWSCWgXsswJrrRYP/p5nqbW/oX99JWbqUeg1Z2pEYur0Imi\nzOJ5ddzAGmXyvixmoVW1RdvB0OkJ+yVtJiSdOZmrYvYe3BgEpTlK0EQ5IVUSXqm5\nOkRcnex6ygxU9+YEHRAyVDtOdZm+WqXUTPsXkxmTf1T0ZRqfwk07blwbAoGAN2xG\nmxM8CslDBVZC8aJzwgPP4xE7fvpFB4XDRq3MTMYFJkQfwIcpB27iRnKv63ylsxrf\nOCJABltxh1a9J4Q9CqqJ7g04Y/FFGSZMCPQHAAlj7/cmgwsRhoNMNde7EiTzFTOv\nA9+WxEPqrLwoDl/3MqdxhVWjq8fVIabbgpcm0EsCfwR4UYOfsGFcIJl9CAIiVRka\nu44WfM0XDgDiTU0/jwShujodtpLxSItBlePia5LVhCnUzAOwWNyqQ8N18Q0FP0ZQ\nFjOSep46iySeOWMhVNShL0N8ASafJp8HiCZe+o4C6b4dRRVHTqWC4smRLAfFfMEa\nBCHfmiJz+zMwgBzvMH4=\n-----END PRIVATE KEY-----\n";

const DKIM_HEADERS: [(&str, &str); 4] = [
    ("From", "Operator <operator@example.com>"),
    ("To", "orbit@example.com"),
    ("Subject", "Re: decision"),
    ("Date", "Mon, 26 Oct 2026 10:00:00 +0000"),
];

struct FixtureResolver;

impl DkimTxtResolver for FixtureResolver {
    fn lookup_txt(&self, name: &str) -> Result<Vec<String>, String> {
        if name != "test1._domainkey.example.com" {
            return Ok(Vec::new());
        }
        let key =
            PrivateKey::from_pkcs8_pem(DKIM_TEST_PRIVATE_KEY_PEM).map_err(|e| e.to_string())?;
        let der = key
            .to_public_key()
            .to_public_key_der()
            .map_err(|e| e.to_string())?;
        Ok(vec![format!(
            "v=DKIM1; k=rsa; p={}",
            STANDARD.encode(der.as_bytes())
        )])
    }
}

struct FailingResolver;

impl DkimTxtResolver for FailingResolver {
    fn lookup_txt(&self, name: &str) -> Result<Vec<String>, String> {
        Err(format!("DNS TXT lookup for `{name}` timed out after 5s"))
    }
}

fn dkim_build(body: &str, canon: &str, sb: &str, pb: Option<&str>) -> (String, String) {
    let cbody = format!("{}\r\n", body.trim_end_matches(['\r', '\n']));
    let bh = STANDARD.encode(Sha256::digest(cbody.as_bytes()));
    let prefix =
        format!("v=1; a=rsa-sha256; c={canon}; d=example.com; s=test1; h=from:to:subject:date");
    let signed_val = match pb {
        Some(_) => format!("{prefix}; {sb}; bh={bh}"),
        None => format!("{prefix}; bh={bh}; {sb}"),
    };
    let relaxed = canon.starts_with("relaxed/");
    let hdrs: String = DKIM_HEADERS
        .iter()
        .map(|(n, v)| format!("{n}: {v}\r\n"))
        .collect();
    let mut input = if relaxed {
        DKIM_HEADERS
            .iter()
            .map(|(n, v)| format!("{}:{v}\r\n", n.to_ascii_lowercase()))
            .collect()
    } else {
        hdrs.clone()
    };
    input.push_str(if relaxed {
        "dkim-signature:"
    } else {
        "DKIM-Signature: "
    });
    let key = PrivateKey::from_pkcs8_pem(DKIM_TEST_PRIVATE_KEY_PEM).unwrap();
    let sig: rsa::pkcs1v15::Signature =
        SigningKey::<Sha256>::new(key).sign((input + &signed_val).as_bytes());
    let b64 = STANDARD.encode(sig.to_bytes());
    let presented = match pb {
        Some(p) => signed_val.replacen(
            &format!("{sb};"),
            &format!("{};", p.replace("{sig}", &b64)),
            1,
        ),
        None => format!("{signed_val}{b64}"),
    };
    (
        format!("DKIM-Signature: {presented}\r\n{hdrs}\r\n{cbody}"),
        b64,
    )
}

fn dkim_signed_message(body: &str) -> String {
    dkim_build(body, "relaxed/relaxed", "b=", None).0
}

fn dkim_fixture(req: bool) -> (Fixture, Blocked) {
    let fx = fixture();
    fx.reg_dkim(req);
    let b = fx.blocked();
    (fx, b)
}

fn core_dkim_verification_applies_a_signed_message_and_refuses_forgeries() {
    let (fx, b) = dkim_fixture(false);
    let signed = dkim_signed_message("approve");
    let tam = signed.replacen("approve\r\n", "approv3\r\n", 1);
    fx.dkim_refused(&b, tam, "a tampered body");
    let hdrs: String = DKIM_HEADERS
        .iter()
        .map(|(n, v)| format!("{n}: {v}\r\n"))
        .collect();
    fx.dkim_refused(&b, format!("{hdrs}\r\napprove\r\n"), "an unsigned message");
    let err = fx
        .sub_dkim(&b, Some(signed.clone()), &FailingResolver)
        .expect_err("DNS refused");
    assert!(
        matches!(
            &err,
            OrbitError::DecisionRefused { code, .. }
                if code.as_str() == "dkim_verification_unavailable" && code.is_retryable()
        ),
        "{err}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("dkim_verification_unavailable") && msg.contains("retryable"),
        "{msg}"
    );
    fx.is_status(&b.task, StBlocked, "DNS failure");
    fx.dkim_applies(&b, signed, "the signed message");
}

fn core_dkim_accepts_legal_folding_around_a_b_value_with_a_following_tag() {
    let (folded, spaced) = ("b=\r\n\t{sig}", "b = \r\n\t{sig} \r\n\t");
    for (label, canon, sb, pb) in [
        ("unfolded relaxed", "relaxed/relaxed", "b=", "b={sig}"),
        ("folded relaxed", "relaxed/relaxed", "b=", folded),
        ("spaced relaxed", "relaxed/relaxed", "b =", spaced),
        ("folded simple", "simple/simple", "b=", folded),
        ("folded simple/relaxed", "simple/relaxed", "b=", folded),
        ("folded relaxed/simple", "relaxed/simple", "b=", folded),
    ] {
        let (fx, b) = dkim_fixture(true);
        let (signed, sig) = dkim_build("approve", canon, sb, Some(pb));
        fx.dkim_refused(&b, signed.replacen("approve\r\n", "approv3\r\n", 1), label);
        let mut chars: Vec<char> = sig.chars().collect();
        chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
        fx.dkim_refused(
            &b,
            signed.replacen(&sig, &chars.into_iter().collect::<String>(), 1),
            label,
        );
        fx.dkim_applies(&b, signed, label);
    }
}

crate::scenario_table!(
    raw_message_ingress,
    simple_body_signature_survives_governed_submit
);

fn simple_body_signature_survives_governed_submit() {
    use orbit_core::test_support::with_decision_dkim_resolver;
    use orbit_tools::ToolContext;
    let raw_fix: Value =
        serde_json::from_str(include_str!("../fixtures/decision-simple-body.json")).unwrap();
    let signed = raw_fix["raw_message"].as_str().unwrap();
    assert!(signed.ends_with("approve \r\n"));
    let tampered = signed.replacen("approve \r\n", "approv3 \r\n", 1);
    for through_tool in [false, true] {
        let (fx, b) = dkim_fixture(true);
        let comm = fx.comments(&b.task);
        let submit = |raw: &str| {
            if !through_tool {
                return fx
                    .sub_dkim(&b, Some(raw.into()), &FixtureResolver)
                    .map(|r| json!({"state": r.state.as_str()}));
            }
            let sc = ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            };
            let ctx = ToolContext {
                session_context: sc,
                ..Default::default()
            };
            let input = json!({
                "id": b.request.id,
                "channel": CHANNEL,
                "answer": "1",
                "token": b.token,
                "sender": SENDER,
                "auth_results": AUTH_PASS,
                "raw_message": raw,
            });
            let host = EngineHost::new(&fx.runtime);
            with_decision_dkim_resolver(FixtureResolver, || {
                host.run_tool_with_context("orbit.decision.submit", input, ctx)
            })
        };
        let err = submit(&tampered)
            .expect_err("changed byte refused")
            .to_string();
        assert!(err.contains("dkim_verification_failed"), "{err}");
        fx.is_status(&b.task, StBlocked, "tampered simple body");
        assert_eq!(fx.comments(&b.task), comm);
        fx.is_state(&b.task, &b.request.id, Open);
        assert!(fx.requests(&b.task)[0].resolution.is_none());
        let ok = submit(signed).expect("authentic simple body survives");
        assert_eq!(ok["state"], "answered");
        fx.is_status(&b.task, Backlog, "authentic simple body");
        let rep = submit(signed).expect_err("token consumed").to_string();
        assert!(rep.contains("token_consumed"), "{rep}");
    }
}

fn core_dkim_verifies_a_body_ending_in_non_wsp_unicode_whitespace() {
    let (fx, b) = dkim_fixture(true);
    fx.dkim_applies(&b, dkim_signed_message("approve\u{a0}"), "a U+00A0 body");
}

fn core_dkim_refuses_non_wsp_bytes_added_to_a_signed_body() {
    let (fx, b) = dkim_fixture(true);
    let signed = dkim_signed_message("approve");
    for (label, to) in [
        ("added", "approve\u{a0}\r\n"),
        ("changed", "approv\u{a0}\r\n"),
    ] {
        fx.dkim_refused(&b, signed.replacen("approve\r\n", to, 1), label);
        fx.is_state(&b.task, &b.request.id, Open);
    }
    fx.dkim_applies(
        &b,
        signed.replacen("approve\r\n", "approve \t\r\n", 1),
        "trailing WSP",
    );
}

fn core_dkim_refuses_non_wsp_bytes_added_to_a_signed_header() {
    let (fx, b) = dkim_fixture(true);
    let signed = dkim_signed_message("approve");
    let subj = "Subject: Re: decision\r\n";
    let cases = [
        ("value", "Subject: Re: decision\u{a0}\r\n"),
        ("name", "Subject\u{a0}: Re: decision\r\n"),
    ];
    for (label, to) in cases {
        fx.dkim_refused(&b, signed.replacen(subj, to, 1), label);
    }
    fx.dkim_applies(&b, signed, "the signed header");
}

fn a_channel_requiring_dkim_refuses_a_submission_without_a_raw_message() {
    let fx = fixture();
    assert!(fx.reg_dkim(true).require_dkim_verification);
    let b = fx.blocked();
    refusal(
        fx.sub_dkim(&b, None, &FixtureResolver),
        "dkim_verification_required",
    );
    fx.is_status(&b.task, StBlocked, "missing raw message");
    fx.dkim_applies(&b, dkim_signed_message("approve"), "the signed message");
}

fn a_masked_decision_channel_store_refuses_instead_of_reading_as_empty() {
    const MASKED: &str = "decision channel store is not visible from an agent sandbox";
    let fx = registered_fixture();
    let b = fx.blocked();
    let store = fx.store_dir();
    let sentinel = store.join(orbit_core::runtime::plugin::sandbox_mask::PLUGIN_MASK_SENTINEL_FILE);
    std::fs::write(&sentinel, b"masked").unwrap();
    let before = std::fs::read(store.join("channels.json")).unwrap();
    refusal(fx.list(), MASKED);
    refusal(fx.reg("sms", HUMAN, vec![SENDER.into()]), MASKED);
    refusal(fx.rotate(), MASKED);
    refusal(
        task::mint_decision_token(&fx.runtime, CHANNEL, &b.request.id),
        MASKED,
    );
    refusal(fx.digest(Fixture::plugin_caller()), MASKED);
    refusal(fx.sub_b(&b, "1"), MASKED);
    assert_eq!(std::fs::read(store.join("channels.json")).unwrap(), before);
    fx.is_status(&b.task, StBlocked, "nothing was applied");
    std::fs::remove_file(&sentinel).unwrap();
    assert_eq!(fx.list().unwrap().len(), 1);
}

#[cfg(unix)]
fn chmod(p: &Path, bits: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(bits)).unwrap();
}

fn an_unsafe_decision_channel_store_refuses_before_parsing_keys() {
    #[cfg(unix)]
    unsafe_store_refusals();
}

#[cfg(unix)]
fn unsafe_store_refusals() {
    use std::os::unix::fs::symlink;
    const CANARY: &str = "canary-channel-key-not-for-logs";
    let fx = registered_fixture();
    let (store, file) = (fx.store_dir(), fx.store_dir().join("channels.json"));
    let orig = std::fs::read(&file).unwrap();
    let one = || assert_eq!(fx.list().unwrap().len(), 1);
    let bad = |why: &str| {
        let err = refusal(fx.list(), REFUSED_STORE);
        assert!(
            err.contains(why) && !err.contains(CANARY),
            "want {why}: {err}"
        );
        refusal(fx.reg("sms", HUMAN, vec![SENDER.into()]), REFUSED_STORE);
    };
    chmod(&file, 0o640);
    bad("mode 640");
    chmod(&file, 0o600);
    one();
    let target = fx.global.join("elsewhere.json");
    std::fs::write(&target, CANARY).unwrap();
    chmod(&target, 0o600);
    std::fs::remove_file(&file).unwrap();
    symlink(&target, &file).unwrap();
    bad("is a symlink");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    bad("is not a regular file");
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, &orig).unwrap();
    chmod(&file, 0o600);
    one();
    chmod(&store, 0o750);
    bad("mode 750");
    chmod(&store, 0o700);
    one();
    let moved = fx.global.join("moved-channels");
    std::fs::rename(&store, &moved).unwrap();
    symlink(&moved, &store).unwrap();
    bad("is a symlink");
    std::fs::remove_file(&store).unwrap();
    std::fs::rename(&moved, &store).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), orig, "nothing written");
    one();
    std::fs::remove_dir_all(&store).unwrap();
    assert!(fx.list().unwrap().is_empty());
}

fn a_symlinked_decision_channel_store_leaf_at_staging_is_refused() {
    #[cfg(unix)]
    staging_symlink_refusal();
}

#[cfg(unix)]
fn staging_symlink_refusal() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    const CANARY: &str = "canary-decision-channel-referent";
    let fx = fixture();
    let (store, file) = (fx.store_dir(), fx.store_dir().join("channels.json"));
    let check_refused =
        |name: &str, rm: bool, op: &dyn Fn() -> Result<DecisionChannelInfo, OrbitError>| {
            let out = fx.global.join(name);
            std::fs::write(&out, CANARY).unwrap();
            let planted = out.clone();
            let hook = move |t: &Path| {
                if rm {
                    std::fs::remove_file(t).unwrap();
                }
                symlink(&planted, t).unwrap();
            };
            let err =
                orbit_core::test_support::with_decision_channel_store_write_hook(hook, || {
                    refusal(op(), REFUSED_STORE)
                });
            assert!(
                err.contains("is a symlink") && !err.contains(CANARY),
                "{name}: {err}"
            );
            assert!(
                std::fs::symlink_metadata(&file)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{name}: symlink gone"
            );
            assert_eq!(std::fs::read_link(&file).unwrap(), out);
            assert_eq!(std::fs::read_to_string(&out).unwrap(), CANARY);
            let tmp: Vec<_> = std::fs::read_dir(&store)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".tmp"))
                .collect();
            assert!(tmp.is_empty(), "temp files left: {tmp:?}");
        };
    let reg = || fx.reg(CHANNEL, HUMAN, vec![SENDER.into()]);
    let mode_of = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    check_refused("outside-first-channels.json", false, &reg);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(reg().unwrap().epoch, 1);
    assert_eq!(mode_of(&file), 0o600);
    let saved = std::fs::read(&file).unwrap();
    check_refused("outside-rotate-channels.json", true, &|| fx.rotate());
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, &saved).unwrap();
    chmod(&file, 0o600);
    assert_eq!(fx.rotate().unwrap().epoch, 2);
    assert_eq!(mode_of(&file), 0o600);
}

crate::scenario_table!(
    mutable_scenarios,
    a_retired_consensus_request_is_offered_by_no_queue,
    a_slow_decision_task_report_does_not_hold_the_channel_store_lock,
    a_registered_channel_applies_an_answer_as_the_human_with_provenance,
    every_refusal_applies_nothing,
    an_answer_with_no_change_on_its_request_applies_nothing,
    a_plugin_minted_token_from_the_mirrored_secret_verifies,
    an_operator_caller_may_test_a_channel,
    an_empty_plugin_sender_is_refused_with_or_without_an_allowlist,
    registration_refuses_an_automation_human_and_a_duplicate,
    channel_keys_are_not_saved_without_owner_only_files,
    submission_is_refused_while_the_decision_channel_is_disabled,
    attention_says_what_each_answer_of_a_stopped_task_changes,
    the_digest_raises_one_proposed_approval_per_proposed_task_idempotently,
    a_changed_proposal_supersedes_its_request_and_the_digest_raises_a_fresh_one,
    a_superseded_proposal_request_stays_superseded_after_the_task_is_restored,
    a_review_approval_binds_to_the_candidate_and_supersedes_on_replacement,
    a_reproposed_task_with_a_historical_candidate_keeps_one_open_proposal,
    the_digest_writes_nothing_while_the_decision_channel_is_disabled,
    the_digest_refuses_agents_and_plugins_the_channel_is_not_bound_to,
    an_approve_through_the_channel_lands_like_a_screened_approval,
    an_edit_between_an_answers_lookup_and_its_apply_supersedes_the_answer,
    a_digest_approve_is_refused_while_the_pilot_holds_or_no_footprint_is_prepared,
    core_dkim_verification_applies_a_signed_message_and_refuses_forgeries,
    core_dkim_accepts_legal_folding_around_a_b_value_with_a_following_tag,
    core_dkim_verifies_a_body_ending_in_non_wsp_unicode_whitespace,
    core_dkim_refuses_non_wsp_bytes_added_to_a_signed_body,
    core_dkim_refuses_non_wsp_bytes_added_to_a_signed_header,
    a_channel_requiring_dkim_refuses_a_submission_without_a_raw_message,
    a_masked_decision_channel_store_refuses_instead_of_reading_as_empty,
    an_unsafe_decision_channel_store_refuses_before_parsing_keys,
    a_symlinked_decision_channel_store_leaf_at_staging_is_refused,
);
