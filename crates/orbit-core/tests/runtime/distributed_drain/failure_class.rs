//! [ORB-14257] A launched claimed leaf's settlement carries a typed failure
//! class. External prerequisites hold the task for an operator while retaining
//! release evidence; transient failures still release within a per-task budget.

use orbit_core::app::run::JobRunCancelOutcome;
use orbit_core::app::task;
use orbit_core::unit::distributed::{
    FollowerRunObserver, LeafHydrationOutcome, LeafHydrationReport, LeafHydrationRequest,
    LeafSettlement, PullCrewWindow,
};
use orbit_engine::{Dispatch, DispatchError, HostEnvironment};
use orbit_store::contract::ClaimSettlementKind;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    BASELINE_RED_HOLD_EVENT, BaselineRedHold, ClaimFailureClass, CrewExclusion,
    CrewExclusionSource, DeliveryRefusal, FORGE_UNAVAILABLE_ERROR_CODE, ForgeUnavailableHold,
    PROVIDER_FAILURE_HOLD_EVENT, ProviderFailureClass, ProviderFailureHold, StepFailureCode,
};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// The candidate branch and head the claimed leaves below commit.
const BRANCH: &str = "orbit/claimed-candidate";

const HEAD: &str = "c0ffee0000000000000000000000000000000001";

/// The error a `claude` leaf fails with when its provider refuses the login.
const UNAUTHORIZED: &str =
    "[provider_unavailable] claude provider authentication failure (HTTP 401)";

const CODEX_CREWS: &str = "\
[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"

[crews.luna]
provider = \"codex\"
model = \"gpt-luna\"
";

const CLAUDE_OPUS: &str = "[crews.opus]\nprovider = \"claude\"\nmodel = \"claude-opus\"\n";

const WORKTREE_JOB_YAML: &str = r#"schemaVersion: 2
kind: Job
metadata:
  name: task_claimed_pr_pipeline
spec:
  state: enabled
  steps:
    - id: worktree
      target: activity:worktree_setup
      retry:
        max_attempts: 4
        initial_backoff_ms: 10
        backoff_cap_ms: 50
        backoff_strategy: exponential
      default_input:
        task_ids: "{{ input.task_ids }}"
        base: "{{ input.base_branch }}"
        base_sync: "{{ input.base_sync }}"
        dependency_delivery: ignore
"#;

/// An operator's read of one follower run record, through the follower's own
/// `orbit.workflow.run.observe`; `alter` stands in for a follower that answers
/// otherwise.
type Alter<'a> = Box<dyn Fn(&str, Value) -> Result<Value, OrbitError> + 'a>;

struct FollowerShow<'a> {
    pair: &'a Pair,
    alter: Alter<'a>,
    asked: std::cell::RefCell<Vec<(String, String)>>,
}

impl<'a> FollowerShow<'a> {
    fn new(pair: &'a Pair) -> Self {
        Self::altered(pair, |_, answer| Ok(answer))
    }

    fn altered(
        pair: &'a Pair,
        alter: impl Fn(&str, Value) -> Result<Value, OrbitError> + 'a,
    ) -> Self {
        Self {
            pair,
            alter: Box::new(alter),
            asked: Default::default(),
        }
    }

    /// A follower that answers as it does, except `edit` rewrites the answer
    /// about its drain run (`of_drain`) or about a leaf run (otherwise).
    fn edited(pair: &'a Pair, of_drain: bool, edit: fn(&mut Value)) -> Self {
        Self::altered(pair, move |_, mut answer| {
            if (answer["job_id"] == "workspace_pull_pipeline") == of_drain {
                edit(&mut answer);
            }
            Ok(answer)
        })
    }
}

impl FollowerRunObserver for FollowerShow<'_> {
    fn observe_run(&self, machine_id: &str, run_id: &str) -> Result<Value, OrbitError> {
        self.asked
            .borrow_mut()
            .push((machine_id.to_string(), run_id.to_string()));
        let mut answer = observe_run_tool(&self.pair.follower, run_id, true)?;
        // The fixture's drain run is created without its input and host; a
        // real one records the destination it pulls from and where it ran.
        if answer["job_id"] == "workspace_pull_pipeline" {
            answer["input"] = json!({"destination": self.pair.destination});
            answer["executed_on"] = json!({"machine_id": self.pair.wire.caller});
        }
        (self.alter)(run_id, answer)
    }
}

struct Unreachable;

impl OwnerCoordinator for Unreachable {
    fn call(&self, _: &str, _: Value, _: ToolSessionContext) -> Result<Value, OrbitError> {
        Err(OrbitError::UnreachableDestination(
            "ssh: connect to host owner port 22: Connection timed out".into(),
        ))
    }
}

/// Shared owner/follower fixture holding one running claimed leaf and its task.
struct Claimed {
    pair: Pair,
    drain: String,
    leaf: String,
    task: String,
}

impl Claimed {
    fn on(crews: &[Option<&str>]) -> Self {
        let pair = Pair::with_crews(crews);
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        let task = pair.claimed_task(&leaf);
        Self {
            pair,
            drain,
            leaf,
            task,
        }
    }

    fn sol() -> Self {
        Self::on(&[Some("sol")])
    }

    fn completed(crews: &[Option<&str>], outputs: Value) -> Self {
        let fx = Self::on(crews);
        leaf_completed(&fx.pair, &fx.leaf, outputs);
        fx
    }

    fn fail_settle(&self, error: &str) -> Value {
        fail_and_settle(&self.pair, &self.drain, &self.leaf, error)
    }

    fn settle(&self) -> Value {
        settle_only(&self.pair, &self.drain)
    }

    fn end_settle(
        &self,
        step: (usize, &str),
        state: JobRunState,
        code: Option<&str>,
        message: String,
    ) -> Value {
        end_and_settle(
            &self.pair,
            &self.drain,
            &self.leaf,
            step,
            state,
            code,
            message,
        )
    }

    fn settlement(&self) -> Value {
        settlement_of(&self.pair, &self.leaf)
    }

    fn only_settlement(&self) -> LeafSettlement {
        only_settlement(&self.pair)
    }

    fn status(&self) -> String {
        self.pair.owner_status(&self.task)
    }

    fn phase(&self) -> Value {
        self.pair.owner_claim_for_leaf(&self.leaf)["claim"]["phase"].clone()
    }

    fn bound(&self, route: Arc<dyn OwnerCoordinator>) -> Run {
        bound_to(&self.pair.follower, &self.pair, &self.leaf, route)
    }
}

fn edit_run_state(pair: &Pair, leaf: &str, edit: impl FnOnce(&mut PipelineState)) {
    let mut state = orbit_core::app::run::read_run_state(pair.follower.stored(), leaf)
        .unwrap()
        .expect("the leaf's pipeline state");
    edit(&mut state);
    orbit_core::app::run::write_run_state(pair.follower.stored(), leaf, &state).unwrap();
}

/// Record `outputs` as the steps `leaf` completed, the way its pipeline
/// state holds them when it stops.
fn leaf_completed(pair: &Pair, leaf: &str, outputs: Value) {
    edit_run_state(pair, leaf, |state| {
        for (step, output) in outputs.as_object().expect("step outputs") {
            state.pipeline[step] = output.clone();
        }
    });
}

/// What a claimed PR leaf's steps leave once its candidate is committed and
/// its branch prepared, before it is synchronized onto the base.
fn prepared() -> Value {
    json!({
        "commit": {"commit_sha": HEAD},
        "prepare_branch": {"head": BRANCH, "head_sha": HEAD, "base": "main", "base_sha": "b0"},
    })
}

fn synchronized() -> Value {
    let mut outputs = prepared();
    outputs["sync_base"] =
        json!({"head": BRANCH, "head_sha": HEAD, "base": "main", "base_sha": "b0"});
    outputs
}

/// [`prepared`] and what a leaf leaves once it has pushed its branch and
/// opened pull request 42, with its before-landing review admitted.
fn pushed() -> Value {
    let mut outputs = synchronized();
    outputs["review_gate_admit"] = json!({"applies": false});
    outputs["review_gate_settle"] = json!({"applies": false});
    outputs["validate"] = json!({"decision": "passed"});
    outputs["push"] = json!({"branch": BRANCH, "local_sha": HEAD});
    outputs["pr_open"] = json!({"pr_number": "42"});
    outputs["landing_review_gate_admit"] = json!({"applies": true});
    outputs
}

/// The drain's crew window, as `orbit run show <drain>` reports it.
fn window(pair: &Pair, drain: &str) -> PullCrewWindow {
    orbit_core::unit::distributed::pull_drain_crew_window(&pair.follower, drain)
        .unwrap()
        .expect("a pull drain has a crew window")
}

/// The settlement the follower delivered for `leaf`'s claim.
fn settlement_of(pair: &Pair, leaf: &str) -> Value {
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
        .map(|settle| settle["settlement"].clone())
        .expect("the leaf's settlement was delivered")
}

fn settlements(pair: &Pair) -> Vec<LeafSettlement> {
    orbit_core::unit::distributed::leaf_settlements(pair.wire.owner.stored(), None, false).unwrap()
}

#[track_caller]
fn only_settlement(pair: &Pair) -> LeafSettlement {
    let items = settlements(pair);
    let [settlement] = items.as_slice() else {
        panic!("one settled claim: {items:?}");
    };
    settlement.clone()
}

#[track_caller]
fn assert_acct(record: &LeafSettlement, outcome: &str, counts: bool, reason: &str, ctx: &str) {
    assert_eq!(
        serde_json::to_value(record).unwrap()["accounting"],
        json!({"outcome": outcome, "counts_as_failure": counts, "reason": reason}),
        "{ctx}"
    );
}

fn pull_failure_class(pair: &Pair, leaf: &str) -> Option<ClaimFailureClass> {
    orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), leaf)
        .unwrap()
        .expect("claimed leaf")
        .failure_class
}

fn owner_sql(pair: &Pair, sql: &str) -> usize {
    let conn = pair
        .wire
        .owner
        .stored()
        .sqlite_store()
        .unwrap()
        .connection();
    conn.lock().unwrap().execute(sql, ()).unwrap()
}

/// A pass that only settles: its window is over, so it requests no claim.
fn settle_only(pair: &Pair, drain: &str) -> Value {
    pair.pass_over(drain, json!({"window_expired": true}))
}

/// `leaf` fails with `error` and one settle-only pass settles it.
fn fail_and_settle(pair: &Pair, drain: &str, leaf: &str, error: &str) -> Value {
    pair.leaf_fails_with(leaf, error);
    settle_only(pair, drain)
}

/// The branch and head the claim of `leaf` carries to resume, if it carries one.
fn kept_candidate(pair: &Pair, leaf: &str) -> Option<(String, String)> {
    pair.admission(leaf)
        .receipt
        .and_then(|receipt| receipt.task)
        .and_then(|task| task.resume_candidate)
        .map(|candidate| (candidate.branch, candidate.head_sha))
}

/// `leaf`'s claim resumes the candidate [`prepared`] committed.
#[track_caller]
fn assert_resumes_candidate(pair: &Pair, leaf: &str, context: &str) {
    assert_eq!(
        kept_candidate(pair, leaf),
        Some((BRANCH.into(), HEAD.into())),
        "{context}: the claim carries the kept candidate"
    );
}

#[track_caller]
fn assert_pull_resumes(pair: &Pair, drain: &str, task: &str, ctx: &str) -> String {
    let next = pair.running_leaf(drain, 1);
    assert_eq!(pair.claimed_task(&next), task, "{ctx}: pulled again");
    assert_resumes_candidate(pair, &next, ctx);
    next
}

#[track_caller]
fn assert_candidate(
    cand: &Value,
    step: Option<&str>,
    published: Option<bool>,
    pr: Option<&str>,
    ctx: &str,
) {
    assert_eq!(cand["branch"], BRANCH, "{ctx}: {cand}");
    assert_eq!(cand["head_sha"], HEAD, "{ctx}: {cand}");
    if let Some(step_id) = step {
        assert_eq!(cand["failed_step_id"], step_id, "{ctx}: {cand}");
    }
    if let Some(flag) = published {
        assert_eq!(cand["published"], flag, "{ctx}: {cand}");
    }
    if let Some(num) = pr {
        assert_eq!(cand["pull_request"], num, "{ctx}: {cand}");
    }
}

#[track_caller]
fn assert_calm(pair: &Pair, drain: &str, ctx: &str) {
    assert_eq!(sol_exclusion(pair, drain), None, "{ctx}: crew kept");
    assert_eq!(
        window(pair, drain).host_suppressed,
        None,
        "{ctx}: host kept"
    );
}

#[track_caller]
fn assert_no_blocked_recovery(pair: &Pair, ctx: &str) {
    assert!(
        task::blocked_recovery_view(pair.wire.owner.stored(), Utc::now())
            .unwrap()
            .is_empty(),
        "{ctx}"
    );
}

/// The first pull request of `pair`'s drain, replayed under `id`, as a drain
/// built it before an earlier release reached the owner. `another_drain`
/// sends it as a different drain's request.
fn replay_pull(pair: &Pair, id: &str, another_drain: bool) -> Value {
    let mut request = pair.wire.calls("orbit.task.pull")[0].clone();
    request["request_id"] = json!(id);
    if another_drain {
        request["run_context"]["run_id"] = json!(format!("jrun-{id}"));
    }
    pair.wire.call("", "orbit.task.pull", request).unwrap()
}

/// The entry of a pull's receipt `list` (say `crew_unavailable`) holding `task`.
fn held_entry<'a>(pull: &'a Value, list: &str, task: &str) -> Option<&'a Value> {
    pull["receipt"][list]
        .as_array()?
        .iter()
        .find(|held| held["task_id"] == task)
}

/// Cancel `leaf` as an operator does with `orbit run cancel`.
fn cancel_leaf(pair: &Pair, leaf: &str, reason: &str, block: bool) {
    let cancel = orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &pair.follower,
        leaf,
        "operator",
        "cli",
        Some(reason),
        false,
        block,
    )
    .expect("cancel the leaf");
    assert_eq!(cancel.outcome, JobRunCancelOutcome::Cancelled, "{cancel:?}");
}

/// End `leaf` at its `step_index`th step, activity `target`, in `state` and settle once.
fn end_and_settle(
    pair: &Pair,
    drain: &str,
    leaf: &str,
    (step_index, target): (usize, &str),
    state: JobRunState,
    error_code: Option<&str>,
    message: String,
) -> Value {
    let now = Utc::now();
    pair.follower_jobs
        .complete_job_run_step(
            leaf,
            &JobRunStepParams {
                lock_wait_ms: None,
                step_index,
                target_type: JobTargetType::Activity,
                target_id: target.into(),
                started_at: now,
                finished_at: now,
                duration_ms: None,
                exit_code: (state == JobRunState::Failed).then_some(1),
                agent_response_json: None,
                state,
                error_code: error_code.map(Into::into),
                error_message: Some(message),
            },
        )
        .unwrap();
    pair.follower_jobs
        .finalize_job_run(leaf, state, now, None)
        .unwrap();
    settle_only(pair, drain)
}

/// `runtime` bound to `leaf`'s claim, as the leaf's worker is, calling the
/// owner through `route`.
fn bound_to(runtime: &Run, pair: &Pair, leaf: &str, route: Arc<dyn OwnerCoordinator>) -> Run {
    let record = pair.admission(leaf);
    let claim = record.receipt.as_ref().unwrap().claim.clone().unwrap();
    orbit_core::runtime::with_worker_invocation(
        runtime.clone(),
        orbit_types::tool::WorkerInvocation {
            owner_machine_id: OWNER.into(),
            owner_workspace_id: record.destination.owner_workspace_id.clone(),
            owner_destination: record.destination.selector.clone(),
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            execution: claim.executed_on.clone(),
            bound_run_id: leaf.into(),
        },
        route,
    )
    .unwrap()
}

fn git_head(repo: &Path, rev: &str) -> String {
    git(repo, &["rev-parse", rev]).trim().to_string()
}

fn commit_file(repo: &Path, file: &str, content: &str, msg: &str) -> String {
    std::fs::write(repo.join(file), content).unwrap();
    git(repo, &["add", file]);
    git(repo, &["commit", "-q", "-m", msg]);
    git_head(repo, "HEAD")
}

fn det_action(runtime: &Run, name: &str, input: &Value) -> Result<Value, OrbitError> {
    orbit_engine::execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(runtime),
        name,
        &json!({}),
        input,
        false,
        &std::collections::HashMap::new(),
        None,
    )
}

fn run_det(runtime: &Run, name: &str, input: &Value) -> Value {
    orbit_core::test_support::EngineHost::new(runtime)
        .run_deterministic(name, &json!({}), input, ToolContext::default())
        .unwrap()
}

fn observe_run_tool(runtime: &Run, run_id: &str, operator: bool) -> Result<Value, OrbitError> {
    let caps = if operator {
        BTreeSet::from([McpCapability::Operator])
    } else {
        BTreeSet::new()
    };
    orbit_core::test_support::EngineHost::new(runtime).run_tool_with_context(
        "orbit.workflow.run.observe",
        json!({"id": run_id}),
        ToolContext {
            session_context: ToolSessionContext {
                effective_capabilities: caps,
                ..ToolSessionContext::default()
            },
            ..ToolContext::default()
        },
    )
}

fn baseline_hold(base_sha: &str, command: &str) -> BaselineRedHold {
    BaselineRedHold {
        base_ref: "main".into(),
        base_sha: base_sha.into(),
        command: command.into(),
        run_id: String::new(),
        selection: None,
        failures: Default::default(),
    }
}

/// ORB-14717: settle the actual handoff fetch error as the last failed
/// step of a claimed leaf. A timeout releases finished work; an unknown
/// remote ref retains the existing candidate failure and blocks the task.
fn handoff_fetch_timeout_releases_the_owner_but_missing_ref_still_blocks() {
    for timeout in [true, false] {
        let leaf = super::claimed_review::ReviewedLeaf::admit();
        let pair = &leaf.pair;
        let repo = &pair.follower_repo;
        let mut input = json!({
            "workspace_path": repo,
            "base_sync": "local",
            "base_sha": leaf.base.commit,
            "pull_request": "7",
        });
        let validated = det_action(&leaf.bound, "claim_validate", &input).unwrap();
        input["candidate"] = validated["candidate"].clone();
        input["validation"] = validated["validation"].clone();
        input["base_sync"] = json!("remote");
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        if timeout {
            let origin = format!(
                "git://{}/owner/repository.git",
                silent.local_addr().unwrap()
            );
            git(repo, &["remote", "set-url", "origin", &origin]);
            input["git_timeouts"] = json!({"fetch": 1});
        } else {
            let remote = pair._root.path().join("empty-origin.git");
            git(
                pair._root.path(),
                &["init", "--bare", remote.to_str().unwrap()],
            );
            git(
                repo,
                &["remote", "set-url", "origin", remote.to_str().unwrap()],
            );
        }
        let error = det_action(&leaf.bound, "claim_handoff", &input)
            .expect_err("the final fetch cannot resolve the remote base")
            .to_string();
        assert!(
            error.contains(if timeout {
                "timed out after 1ms"
            } else {
                "couldn't find remote ref"
            }),
            "{error}"
        );
        let head = git_head(repo, "HEAD");
        leaf_completed(
            pair,
            &leaf.leaf,
            json!({
                "commit": {"commit_sha": head},
                "sync_base": {"base_sha": leaf.base.commit, "head_sha": head},
                "review_gate_settle": {"gate": "passed", "reviewed_head_sha": head},
                "validate": validated,
                "pin_validation": validated,
            }),
        );
        let job_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/jobs/task_claimed_pr_pipeline.yaml");
        let job =
            orbit_engine::activity_job::load_job_asset(&std::fs::read_to_string(job_path).unwrap())
                .unwrap()
                .spec;
        let step_index = job
            .steps
            .iter()
            .position(|step| step.id == "handoff")
            .unwrap();
        let pass = end_and_settle(
            pair,
            &leaf.drain,
            &leaf.leaf,
            (step_index, "claim_handoff"),
            JobRunState::Failed,
            None,
            error,
        );
        let settlement = settlement_of(pair, &leaf.leaf);
        let (kind, class, status) = if timeout {
            ("Release", "transient", "backlog")
        } else {
            ("Fail", "candidate", "blocked")
        };
        assert_eq!(settlement[kind]["failure"]["class"], class, "{settlement}");
        assert!(
            settlement[kind]["failure"]["reason"]
                .as_str()
                .unwrap()
                .contains("fetch"),
            "the release names the fetch failure: {settlement}"
        );
        assert_eq!(pair.owner_status(&leaf.task), status, "{pass}");
        assert_eq!(
            pull_failure_class(pair, &leaf.leaf).map(|cls| cls.as_str()),
            Some(class)
        );
    }
}

/// A claimed leaf on the first of the owner's `crews` that fails on `error`
/// after `progress` recorded what it did, settled by one pass: the owner's
/// task returns to the backlog, and the release names `class`. Returns that
/// settle-only pass and the drain, for the caller's window assertions.
fn released(
    crews: &[Option<&str>],
    error: &str,
    class: &str,
    progress: impl Fn(&Pair, &str),
) -> (Pair, String, Value) {
    let ctx = Claimed::on(crews);
    assert_eq!(
        ctx.task, ctx.pair.tasks[0],
        "the `sol` task is claimed first"
    );
    progress(&ctx.pair, &ctx.leaf);
    let pass = ctx.fail_settle(error);
    assert_eq!(ctx.status(), "backlog", "{pass}");
    assert_eq!(
        pass["consecutive_failures"], 0,
        "a release is no failure: {pass}"
    );
    let release = &ctx.settlement()["Release"];
    assert_eq!(release["failure"]["class"], class, "{release}");
    assert_eq!(release["failure"]["crew"], "sol", "{release}");
    assert!(
        release["failure"]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.contains("[") && !reason.is_empty()),
        "the reason quotes the error without Orbit's marker: {release}"
    );
    assert_eq!(ctx.phase(), "revoked");
    assert!(
        comments_of(&ctx.pair.owner_task(&ctx.task)).contains(class),
        "the release comment names the class: {}",
        ctx.pair.owner_task(&ctx.task)
    );
    assert_eq!(
        pull_failure_class(&ctx.pair, &ctx.leaf).map(|cls| cls.as_str()),
        Some(class),
        "`orbit run show <leaf>` exposes the class under its pull claim"
    );
    (ctx.pair, ctx.drain, pass)
}

/// [`released`] for one `sol` task and a leaf that did nothing before it failed.
fn a_released_failure(error: &str, class: &str) -> (Pair, String, Value) {
    released(&[Some("sol")], error, class, |_, _| {})
}

/// Whether the drain's window still runs `crew`, and the exclusion naming it.
fn sol_exclusion(pair: &Pair, drain: &str) -> Option<CrewExclusion> {
    window(pair, drain)
        .excluded
        .into_iter()
        .find(|exclusion| exclusion.crew == "sol")
}

/// A failure of the leaf's crew on this host releases the claim and
/// excludes that crew for the drain's window, so the same task is not pulled
/// straight back to fail the same way. A transient failure after the leaf
/// pushed keeps the published candidate and its pull request.
fn crew_failures_release_the_claim_and_exclude_the_crew_for_the_window() {
    for (error, class) in [
        (
            "[transient_failure] action pin check could not connect (status 000)",
            "transient",
        ),
        (UNAUTHORIZED, "provider"),
    ] {
        let after_push = class == "transient";
        let (pair, drain, _) = released(&[Some("sol")], error, class, |pair, leaf| {
            if after_push {
                let mut outputs = pushed();
                outputs["landing_review_gate_admit"] = json!({"applies": false});
                outputs["landing_review_gate_settle"] = json!({"applies": false});
                outputs["landing_review_validate"] = json!({"decision": "passed"});
                leaf_completed(pair, leaf, outputs);
            }
        });
        let exclusion = sol_exclusion(&pair, &drain)
            .unwrap_or_else(|| panic!("{class} excludes the crew for the window"));
        let source = if class == "provider" {
            CrewExclusionSource::ProviderUnavailable
        } else {
            CrewExclusionSource::LeafReleased
        };
        assert_eq!(exclusion.source, source, "{class}: {exclusion:?}");
        assert!(
            exclusion.reason.contains(pair.tasks[0].as_str()),
            "{class}: {exclusion:?}"
        );
        assert_eq!(window(&pair, &drain).host_suppressed, None, "{class}");

        let pass = pair.pass(&drain);
        assert_eq!(pass["admitted"], 0, "{class}: {pass}");
        let last = pair.wire.calls("orbit.task.pull");
        let excluded = last.last().expect("the pass asked again")["crews"]["excluded"].clone();
        assert!(
            excluded
                .as_array()
                .is_some_and(|list| list.iter().any(|item| item["crew"] == "sol")),
            "{class}: the owner is told the crew is excluded: {excluded}"
        );
        assert_eq!(pair.owner_claims().len(), 1, "{class}: not pulled back");

        let leaf = pair.leaf_runs()[0].clone();
        let candidate = &settlement_of(&pair, &leaf)["Release"]["failure"]["candidate"];
        if after_push {
            assert_candidate(
                candidate,
                Some("pin_validation"),
                Some(true),
                Some("42"),
                class,
            );
        } else {
            assert!(candidate.is_null(), "nothing was committed: {candidate}");
        }
    }
}

/// [ORB-24694] The Codex quota classification the completion path now
/// emits (`[provider_unavailable] provider=codex … Quota exceeded…`) feeds
/// the same drain accounting as the Claude authentication failure above:
/// the claim releases as `provider` and the crew is excluded for the window
/// as provider-unavailable.
fn a_codex_quota_failure_releases_the_claim_and_excludes_the_crew() {
    let quota = "[provider_unavailable] provider=codex codex provider quota exceeded: \
         Quota exceeded. Check your plan and billing details.";
    let (pair, drain, _) = a_released_failure(quota, "provider");
    let exclusion = sol_exclusion(&pair, &drain)
        .expect("provider-unavailable quota excludes the crew for the window");
    assert_eq!(
        exclusion.source,
        CrewExclusionSource::ProviderUnavailable,
        "{exclusion:?}"
    );
}

/// An Orbit upgrade replaced the follower's `orbit` while a claimed leaf's
/// before-landing reviewer ran, and its agent declared the refusal under one
/// of the kinds agents gave it. The claim releases as `transient`, as a leaf
/// interrupted at a step boundary by the same upgrade does: the task returns
/// to the backlog rather than blocked, the pushed candidate rides on the
/// release, and the task's next claim resumes it.
fn an_upgrade_refused_agent_releases_the_claim_and_the_next_claim_resumes_it() {
    for kind in [
        "upgrade_admission_refused",
        "orbit_upgrade_admission_refused",
        "orbit.generation_switch_pending",
    ] {
        let blocker = orbit_types::workflow::AgentBlocker {
            kind: kind.to_string(),
            evidence:
                "cannot record the pending generation switch: Operation not permitted (os error 1)"
                    .to_string(),
            requires_os: None,
        };
        let error = format!(
            "{}\noriginal error before recovery: the review report was never recorded",
            blocker.step_failure_message()
        );
        let (pair, _, _) = released(&[Some("sol")], &error, "transient", |pair, leaf| {
            leaf_completed(pair, leaf, pushed());
        });
        let leaf = pair.leaf_runs()[0].clone();
        let candidate = &settlement_of(&pair, &leaf)["Release"]["failure"]["candidate"];
        assert_candidate(candidate, None, None, Some("42"), kind);

        // A new drain: this one's window excluded the crew the transient
        // release ran on.
        assert_pull_resumes(&pair, &pair.run_drain(), &pair.tasks[0], kind);
    }
}

/// An upgrade's designed pause of a claimed leaf is accounted apart from
/// failures, from the leaf's recorded step code; a leaf interrupted any other
/// way stays a failure. The claim is released to the backlog either way.
fn an_upgrade_quiesced_leaf_settles_outside_the_failure_count() {
    let ctx = Claimed::sol();
    orbit_core::app::run::record_upgrade_interruption_for_test(
        &ctx.pair.follower,
        &ctx.leaf,
        4242,
        orbit_common::fs::generation::ParticipantRole::Drain,
    );
    assert_eq!(ctx.pair.run_state(&ctx.leaf), JobRunState::Interrupted);
    ctx.settle();
    assert_eq!(ctx.status(), "backlog");
    let settlement = ctx.only_settlement();
    assert_eq!(settlement.failure_class, Some(ClaimFailureClass::Transient));
    assert_acct(
        &settlement,
        "upgrade_paused",
        false,
        "upgrade_quiesce",
        "upgrade pause",
    );

    let ctx = Claimed::sol();
    ctx.end_settle(
        (1, "implement_one"),
        JobRunState::Interrupted,
        Some("process_not_found"),
        "the worker process is gone: reason=process_not_found".into(),
    );
    let settlement = ctx.only_settlement();
    assert_eq!(settlement.failure_class, Some(ClaimFailureClass::Transient));
    assert_acct(
        &settlement,
        "failure",
        true,
        "settlement_failure",
        "non-upgrade interrupt",
    );
}

/// A provider-limit release keeps its specific outcome only when the leaf
/// recorded the `provider_limit` root code. Without that root code, an
/// authenticated `provider_unavailable` provider release projects
/// `provider_unavailable_hold`.
fn provider_limit_settlement_accounting_uses_recorded_root() {
    let ctx = Claimed::sol();
    ctx.end_settle(
        (0, "implement_one"),
        JobRunState::Held,
        Some("provider_limit"),
        "held on a provider usage limit".into(),
    );
    assert_eq!(ctx.status(), "backlog");
    let record = ctx.only_settlement();
    assert_eq!(record.kind, Some(ClaimSettlementKind::Release));
    assert_eq!(record.evidence, "provider_unavailable");
    assert_eq!(record.failure_class, Some(ClaimFailureClass::Provider));
    assert_eq!(record.run_evidence.root_cause_state, "recorded");
    assert_eq!(
        record
            .run_evidence
            .root_cause
            .as_ref()
            .unwrap()
            .code
            .as_deref(),
        Some("provider_limit")
    );
    assert_acct(
        &record,
        "provider_limit_hold",
        false,
        "provider_limit",
        "recorded limit",
    );

    // Historical typed settlement records remain readable without newer fields.
    let historical: orbit_store::contract::ClaimSettlementRecord = serde_json::from_value(json!({
        "kind": "release", "evidence": "provider_unavailable", "failure_class": "provider",
        "reason": "usage limit", "settled_at": record.settled_at,
    }))
    .unwrap();
    assert_eq!(historical.kind, ClaimSettlementKind::Release);

    forget_leaf_evidence(&ctx.pair, 1);
    let unrecorded = ctx.only_settlement();
    assert_eq!(unrecorded.run_evidence.root_cause_state, "unrecorded");
    assert_acct(
        &unrecorded,
        "provider_unavailable_hold",
        false,
        "provider_unavailable",
        "deleted run evidence keeps authenticated provider_unavailable release held",
    );

    let (pair, _, _) = a_released_failure(UNAUTHORIZED, "provider");
    assert_acct(
        &only_settlement(&pair),
        "provider_unavailable_hold",
        false,
        "provider_unavailable",
        "401",
    );
}

/// An authenticated `provider_unavailable` release with no attempted work and
/// an absent root code is accounted as `provider_unavailable_hold` while
/// keeping the task in backlog and excluding the crew. Malformed kinds,
/// incompatible classes, absent typed evidence, legacy records, and unrelated
/// candidate failures stay counted failures.
fn provider_unavailable_settlement_accounting_uses_typed_evidence() {
    let ctx = Claimed::sol();
    let error = "[provider_unavailable] grok provider authentication failure (HTTP 401)";
    ctx.end_settle(
        (0, "implement_one"),
        JobRunState::Failed,
        None,
        error.into(),
    );
    assert_eq!(ctx.status(), "backlog");
    let exclusion = sol_exclusion(&ctx.pair, &ctx.drain)
        .expect("provider_unavailable excludes the crew for the drain window");
    assert_eq!(exclusion.source, CrewExclusionSource::ProviderUnavailable);

    let record = ctx.only_settlement();
    assert_eq!(record.kind, Some(ClaimSettlementKind::Release));
    assert_eq!(record.evidence, "provider_unavailable");
    assert_eq!(record.failure_class, Some(ClaimFailureClass::Provider));
    assert_eq!(record.run_evidence.root_cause_state, "recorded");
    assert!(
        record
            .run_evidence
            .root_cause
            .as_ref()
            .unwrap()
            .code
            .is_none(),
        "root code is absent: {:?}",
        record.run_evidence.root_cause
    );
    assert_acct(
        &record,
        "provider_unavailable_hold",
        false,
        "provider_unavailable",
        "provider_unavailable release with absent root code",
    );

    let rewrite_settlement = |value: Value| {
        let conn = ctx
            .pair
            .wire
            .owner
            .stored()
            .sqlite_store()
            .unwrap()
            .connection();
        let updated = conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE task_coordination_rows \
                 SET payload_json = json_set(payload_json, '$.settlement', json(?1)) \
                 WHERE kind = 'distributed-claim-lifecycle-v1' \
                 AND json_extract(payload_json, '$.settlement') IS NOT NULL",
                [value.to_string()],
            )
            .unwrap();
        assert_eq!(updated, 1, "one settled claim rewritten");
    };
    let settled_at = record.settled_at.clone();

    // Older typed settlement records without newer optional fields remain
    // compatible and stay held when their typed fields authenticate the hold.
    rewrite_settlement(json!({
        "kind": "release",
        "evidence": "provider_unavailable",
        "failure_class": "provider",
        "reason": "provider unavailable",
        "settled_at": settled_at,
    }));
    assert_acct(
        &ctx.only_settlement(),
        "provider_unavailable_hold",
        false,
        "provider_unavailable",
        "legacy typed provider_unavailable release",
    );

    // Negative cases: incompatible kind/class, absent typed evidence,
    // unrelated candidate failure, or pending-decision flag stay failures.
    for (case, settlement, outcome, reason) in [
        (
            "fail kind with provider_unavailable evidence",
            json!({
                "kind": "fail", "evidence": "provider_unavailable",
                "failure_class": "provider", "reason": "provider unavailable",
                "settled_at": settled_at,
            }),
            "failure",
            "settlement_failure",
        ),
        (
            "transient class with provider_unavailable evidence",
            json!({
                "kind": "release", "evidence": "provider_unavailable",
                "failure_class": "transient", "reason": "provider unavailable",
                "settled_at": settled_at,
            }),
            "failure",
            "settlement_failure",
        ),
        (
            "candidate class with provider_unavailable evidence",
            json!({
                "kind": "release", "evidence": "provider_unavailable",
                "failure_class": "candidate", "reason": "provider unavailable",
                "settled_at": settled_at,
            }),
            "failure",
            "candidate_failure",
        ),
        (
            "missing failure_class with provider_unavailable evidence",
            json!({
                "kind": "release", "evidence": "provider_unavailable",
                "reason": "provider unavailable", "settled_at": settled_at,
            }),
            "failure",
            "settlement_failure",
        ),
        (
            "provider release without typed provider_unavailable evidence",
            json!({
                "kind": "release", "evidence": "failure",
                "failure_class": "provider", "reason": "provider unavailable",
                "settled_at": settled_at,
            }),
            "failure",
            "settlement_failure",
        ),
        (
            "unrelated candidate failure",
            json!({
                "kind": "fail", "evidence": "failure",
                "failure_class": "candidate", "reason": "tests failed",
                "settled_at": settled_at,
            }),
            "failure",
            "candidate_failure",
        ),
        (
            "pending decision flag on provider_unavailable release",
            json!({
                "kind": "release", "evidence": "provider_unavailable",
                "failure_class": "provider", "review_decision_pending": true,
                "reason": "provider unavailable", "settled_at": settled_at,
            }),
            "failure",
            "review_decision_pending_without_candidate_failure",
        ),
    ] {
        rewrite_settlement(settlement);
        assert_acct(&ctx.only_settlement(), outcome, true, reason, case);
    }

    // Legacy claim with no settlement record stays counted as
    // legacy_release_class when only a pre-settlement release record exists,
    // and as unrecorded when neither record exists.
    let cleared = owner_sql(
        &ctx.pair,
        "UPDATE task_coordination_rows \
         SET payload_json = json_remove(payload_json, '$.settlement') \
         WHERE kind = 'distributed-claim-lifecycle-v1' \
         AND json_extract(payload_json, '$.settlement') IS NOT NULL",
    );
    assert_eq!(cleared, 1, "one settlement removed");
    assert_acct(
        &ctx.only_settlement(),
        "failure",
        true,
        "legacy_release_class",
        "legacy provider release without settlement record",
    );
    let cleared_release = owner_sql(
        &ctx.pair,
        "UPDATE task_coordination_rows \
         SET payload_json = json_remove(payload_json, '$.release') \
         WHERE kind = 'distributed-claim-lifecycle-v1' \
         AND json_extract(payload_json, '$.release') IS NOT NULL",
    );
    assert_eq!(cleared_release, 1, "one release record removed");
    assert_acct(
        &ctx.only_settlement(),
        "unrecorded",
        true,
        "unrecorded",
        "legacy claim without settlement or release record",
    );
}

fn git_object_link_hold_releases_without_failure_and_suppresses_host() {
    let ctx = Claimed::sol();
    ctx.end_settle(
        (0, "implement_one"),
        JobRunState::Held,
        Some("git_object_link_escape"),
        "Git object has an external hard link".into(),
    );
    assert_eq!(ctx.status(), "backlog");
    let record = ctx.only_settlement();
    assert_eq!(record.kind, Some(ClaimSettlementKind::Release));
    assert_eq!(record.failure_class, Some(ClaimFailureClass::Transient));
    assert!(window(&ctx.pair, &ctx.drain).host_suppressed.is_some());
    assert_acct(
        &record,
        "git_object_link_hold",
        false,
        "git_object_link_escape",
        "Git hold",
    );
    forget_leaf_evidence(&ctx.pair, 1);
    assert_acct(
        &ctx.only_settlement(),
        "failure",
        true,
        "settlement_failure",
        "missing evidence",
    );
}

/// Pre-existing settled claim records without any newer schema field
/// deserialize cleanly, and `complete_no_diff` accounting derives solely from
/// owner-recorded `final_recovery_completed` history for the claim's bound
/// leaf run id (supporting both legacy note-only and typed transition entries).
fn legacy_complete_no_diff_settlement_accounting_reads_owner_history() {
    use orbit_types::task::{TaskDecision, TaskHistoryEntry};

    let ctx = Claimed::sol();
    let claim = ctx
        .pair
        .admission(&ctx.leaf)
        .receipt
        .unwrap()
        .claim
        .unwrap();
    let settlement = ClaimMutation::Fail(ClaimEvidence {
        summary: Some("sync_base absorbed".into()),
        failure: Some(orbit_store::contract::ClaimFailure {
            class: ClaimFailureClass::Candidate,
            review_decision_pending: false,
            reason: "[candidate_absorbed] git_rebase: base already carries change".into(),
            crew: Some("sol".into()),
            candidate: None,
            provider_limit: false,
            provider_refusal: false,
            owner_busy: false,
            delivery_hold: false,
            os_requirement: None,
            upgrade_pending: false,
        }),
        final_recovery: Some(orbit_store::contract::ClaimFinalRecovery {
            fault: Default::default(),
            run_id: ctx.leaf.clone(),
            decision: FinalRecoveryDecision::Escalate {
                diagnosis: "synthetic pre-existing settlement".into(),
                human_action: "none".into(),
                summary: None,
                act: None,
            },
        }),
        ..ClaimEvidence::default()
    });
    ctx.pair
        .wire
        .call(
            "",
            "orbit.drain.claim.settle",
            json!({"claim_id": claim.claim_id, "run_id": ctx.leaf, "settlement": settlement}),
        )
        .unwrap();
    let recorded = ctx.only_settlement();
    let legacy_json = json!({
        "kind": "fail",
        "evidence": "final_recovery",
        "failure_class": "candidate",
        "reason": "[candidate_absorbed] git_rebase: base already carries change",
        "settled_at": recorded.settled_at,
    });
    let legacy_record: orbit_store::contract::ClaimSettlementRecord =
        serde_json::from_value(legacy_json.clone())
            .expect("pre-existing final_recovery settlement deserializes without new fields");
    assert_eq!(legacy_record.kind, ClaimSettlementKind::Fail);
    assert_eq!(legacy_record.evidence.as_str(), "final_recovery");
    assert_eq!(
        legacy_record.failure_class,
        Some(ClaimFailureClass::Candidate)
    );

    // Rewrite the stored claim row's `$.settlement` to the minimal legacy JSON.
    let conn = ctx
        .pair
        .wire
        .owner
        .stored()
        .sqlite_store()
        .unwrap()
        .connection();
    let updated = conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE task_coordination_rows \
             SET payload_json = json_set(payload_json, '$.settlement', json(?1)) \
             WHERE kind = 'distributed-claim-lifecycle-v1' \
             AND json_extract(payload_json, '$.settlement') IS NOT NULL",
            [legacy_json.to_string()],
        )
        .unwrap();
    assert_eq!(updated, 1, "one settled claim rewritten to legacy shape");

    // Without `final_recovery_completed`, the settlement stays a counted failure.
    assert_acct(
        &ctx.only_settlement(),
        "failure",
        true,
        "candidate_failure",
        "legacy settlement without final_recovery_completed",
    );

    // Non-system and mismatched-run entries never satisfy owner verification.
    let append_history = |pair: &Pair, task_id: &str, event_id: &str, entry: TaskHistoryEntry| {
        let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
            &orbit_store::maintenance::task_registry::task_registry_path(
                &pair.wire.owner.base().global_root(),
            ),
        )
        .unwrap();
        let events = registry
            .find_task_binding(task_id)
            .unwrap()
            .expect("owner task binding")
            .canonical_path
            .join(orbit_types::task::TASK_EVENTS_FILE_NAME);
        let row = orbit_types::task::TaskEventRowV2 {
            actor: None,
            schema_version: orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION,
            event_id: event_id.into(),
            at: entry.at,
            by: entry.by,
            event_type: entry.event,
            note: entry.note,
            from_status: entry.from_status,
            to_status: entry.to_status,
            operation_id: entry.operation_id,
            decision: entry.decision,
            surface: None,
            caller: None,
        };
        let mut content = std::fs::read_to_string(&events).unwrap();
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&serde_json::to_string(&row).unwrap());
        content.push('\n');
        std::fs::write(&events, content).unwrap();
    };
    append_history(
        &ctx.pair,
        &ctx.task,
        "evt-human-complete",
        TaskHistoryEntry::new(Utc::now(), "human:fixture", "final_recovery_completed")
            .with_decision(Some(TaskDecision::RunTransition {
                run_id: ctx.leaf.clone(),
                failure: None,
            })),
    );
    assert_acct(
        &ctx.only_settlement(),
        "failure",
        true,
        "candidate_failure",
        "non-system final_recovery_completed is ignored",
    );
    append_history(
        &ctx.pair,
        &ctx.task,
        "evt-other-run",
        TaskHistoryEntry::new(Utc::now(), "system", "final_recovery_completed").with_decision(
            Some(TaskDecision::RunTransition {
                run_id: "jrun-other-leaf".into(),
                failure: None,
            }),
        ),
    );
    assert_acct(
        &ctx.only_settlement(),
        "failure",
        true,
        "candidate_failure",
        "mismatched leaf run id stays a failure",
    );

    // A pre-existing note-only system `final_recovery_completed` entry for the
    // matching leaf run id satisfies verification without any new schema field.
    append_history(
        &ctx.pair,
        &ctx.task,
        "evt-legacy-note-complete",
        TaskHistoryEntry::new(Utc::now(), "system", "final_recovery_completed").with_note(Some(
            format!(
                "final recovery (run_id={}): covering commit deadbeef is reachable from \
                 'refs/remotes/origin/agent-main'",
                ctx.leaf
            ),
        )),
    );
    assert_acct(
        &ctx.only_settlement(),
        "complete_no_diff",
        false,
        "final_recovery_completed",
        "legacy note-only final_recovery_completed matches bound leaf run id",
    );

    // A typed `RunTransition` system entry on a fresh claim also matches.
    let typed_ctx = Claimed::sol();
    let typed_claim = typed_ctx
        .pair
        .admission(&typed_ctx.leaf)
        .receipt
        .unwrap()
        .claim
        .unwrap();
    typed_ctx
        .pair
        .wire
        .call(
            "",
            "orbit.drain.claim.settle",
            json!({
                "claim_id": typed_claim.claim_id,
                "run_id": typed_ctx.leaf,
                "settlement": ClaimMutation::Fail(ClaimEvidence {
                    summary: Some("sync_base absorbed".into()),
                    failure: Some(orbit_store::contract::ClaimFailure {
                        class: ClaimFailureClass::Candidate,
                        review_decision_pending: false,
                        reason: "[candidate_absorbed] git_rebase".into(),
                        crew: Some("sol".into()),
                        candidate: None,
                        provider_limit: false,
                        provider_refusal: false,
                        owner_busy: false,
                        delivery_hold: false,
                        os_requirement: None,
                        upgrade_pending: false,
                    }),
                    final_recovery: Some(orbit_store::contract::ClaimFinalRecovery {
                        fault: Default::default(),
                        run_id: typed_ctx.leaf.clone(),
                        decision: FinalRecoveryDecision::Escalate {
                            diagnosis: "synthetic typed settlement".into(),
                            human_action: "none".into(),
                            summary: None,
                            act: None,
                        },
                    }),
                    ..ClaimEvidence::default()
                }),
            }),
        )
        .unwrap();
    append_history(
        &typed_ctx.pair,
        &typed_ctx.task,
        "evt-typed-complete",
        TaskHistoryEntry::new(Utc::now(), "system", "final_recovery_completed").with_decision(
            Some(TaskDecision::RunTransition {
                run_id: typed_ctx.leaf.clone(),
                failure: None,
            }),
        ),
    );
    assert_acct(
        &typed_ctx.only_settlement(),
        "complete_no_diff",
        false,
        "final_recovery_completed",
        "typed RunTransition final_recovery_completed matches bound leaf run id",
    );
}

#[cfg(unix)]
#[test]
fn claimed_implement_git_link_refusal_finalizes_as_hold() {
    if !isolated(
        module_path!(),
        "claimed_implement_git_link_refusal_finalizes_as_hold",
    ) {
        return;
    }
    use orbit_types::workflow::ExecutorSandboxKind;
    let pair = Pair::with_crews(&[Some("sol")]);
    init_origin_and_worktree_job(&pair);
    let drain = pair.run_drain();
    let (leaf, task, bound, seeded) = seed_worktree(&pair, &drain, "create assigned checkout");
    let repo = serde_json::to_string(seeded["workspace_path"].as_str().unwrap()).unwrap();
    let task_json = serde_json::to_string(&task).unwrap();
    let job = format!(
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_claimed_pr_pipeline\nspec:\n  state: enabled\n  final_recovery_activity: final_recovery\n  failure_activity: claim_candidate_carry\n  steps:\n    - id: implement_one\n      target: activity:agent_implement\n      default_input:\n        task_id: {task_json}\n        claimed: true\n        workspace_path: {repo}\n        repo_root: {repo}\n"
    );
    std::fs::create_dir_all(&pair.follower.base().paths().job_runs_dir).unwrap();
    std::fs::write(
        pair.follower
            .base()
            .paths()
            .job_runs_dir
            .join(format!("{leaf}.job.yaml")),
        job,
    )
    .unwrap();
    let mut executor = pair
        .follower
        .stored()
        .list_executor_defs()
        .unwrap()
        .into_iter()
        .find(|e| e.name == "codex")
        .unwrap();
    executor.sandbox = Some(if cfg!(target_os = "linux") {
        ExecutorSandboxKind::LinuxBwrap
    } else {
        ExecutorSandboxKind::MacosSandboxExec
    });
    executor.allow_fallback = true;
    pair.follower
        .stored()
        .upsert_executor_def(&executor)
        .unwrap();
    let object = git(&pair.follower_repo, &["rev-parse", "HEAD:base.txt"]);
    let object = object.trim();
    let object_path = pair
        .follower_repo
        .join(".git/objects")
        .join(&object[..2])
        .join(&object[2..]);
    std::fs::hard_link(object_path, pair._root.path().join("outside-object")).unwrap();
    let result = orbit_core::app::run::execute_pipeline_run_worker(&bound, &leaf);
    assert!(
        matches!(result, Err(OrbitError::GitObjectLinkEscape(_))),
        "{result:?}"
    );
    let run = orbit_core::app::run::show_job_run(&pair.follower, &leaf).unwrap();
    assert_eq!(run.state, JobRunState::Held, "{:?}", run.steps);
    assert!(
        run.steps
            .iter()
            .any(|step| step.error_code.as_deref() == Some("git_object_link_escape")),
        "{:?}",
        run.steps
    );
    let state = orbit_core::app::run::read_run_state(pair.follower.stored(), &leaf)
        .unwrap()
        .unwrap();
    assert!(state.final_recovery.is_none());
    assert!(state.failure_activity_checkpoint.is_none());
    settle_only(&pair, &drain);
    let record = only_settlement(&pair);
    assert_eq!(record.kind, Some(ClaimSettlementKind::Release));
    assert_eq!(record.failure_class, Some(ClaimFailureClass::Transient));
    assert_acct(
        &record,
        "git_object_link_hold",
        false,
        "git_object_link_escape",
        "claimed implement",
    );
    assert!(window(&pair, &drain).host_suppressed.is_some());
}

/// Policy holds require a failed candidate and a valid recorded blocker root.
#[test]
fn policy_decision_settlement_accounting_uses_recorded_root() {
    if !isolated(
        module_path!(),
        "policy_decision_settlement_accounting_uses_recorded_root",
    ) {
        return;
    }
    let blocked = Some("task_blocked_by_agent");
    let prefix = "[task_blocked_by_agent] kind=unresolved_policy_decision";
    for (code, message, expected) in [
        (blocked, format!("{prefix}\nNeed an approved policy"), true),
        (blocked, format!("{prefix}\n   "), false),
        (blocked, format!("{prefix}!\nBad kind"), false),
        (Some("other_error"), format!("{prefix}\nNeed policy"), false),
        (blocked, "ordinary candidate failure".into(), false),
    ] {
        let ctx = Claimed::sol();
        ctx.end_settle(
            (0, "implement_one"),
            JobRunState::Failed,
            code,
            message.clone(),
        );
        let record = ctx.only_settlement();
        assert_eq!(record.kind, Some(ClaimSettlementKind::Fail));
        assert_eq!(record.failure_class, Some(ClaimFailureClass::Candidate));
        let (outcome, counts, reason) = if expected {
            ("policy_decision_hold", false, "unresolved_policy_decision")
        } else {
            ("failure", true, "candidate_failure")
        };
        assert_acct(
            &record,
            outcome,
            counts,
            reason,
            &format!("{code:?}: {message:?}"),
        );
        if expected {
            forget_leaf_evidence(&ctx.pair, 1);
            assert_acct(
                &ctx.only_settlement(),
                "failure",
                true,
                "candidate_failure",
                "no evidence",
            );
        }
    }
}

/// [ORB-14439] The owner's run history never holds a follower's leaf, so the
/// owner keeps what the leaf's settlement said: a failure scan on the owner
/// reads a follower's provider outage, typed, from the owner's own store.
fn the_owner_lists_a_follower_leaf_release_with_its_evidence_class() {
    let (pair, _, _) = a_released_failure(UNAUTHORIZED, "provider");
    let leaf = pair.leaf_runs()[0].clone();
    let settlement = only_settlement(&pair);
    assert_eq!(settlement.task_id, pair.tasks[0]);
    assert_eq!(settlement.machine_id, pair.wire.caller);
    assert_eq!(settlement.leaf_run_id.as_deref(), Some(leaf.as_str()));
    assert_eq!(settlement.kind, Some(ClaimSettlementKind::Release));
    assert_eq!(settlement.evidence, "provider_unavailable");
    assert_eq!(settlement.failure_class, Some(ClaimFailureClass::Provider));
    assert_eq!(settlement.crew.as_deref(), Some("sol"));
    assert!(
        settlement
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("HTTP 401")),
        "{settlement:?}"
    );
    // [ORB-20906] The leaf's job, build and failing step reach the owner with
    // the settlement, from the leaf's own run record, though the owner's run
    // history never holds that run.
    let run = pair.follower_jobs.get_job_run(&leaf).unwrap().unwrap();
    assert!(
        orbit_core::adapter::tool_execution::run_tool(
            &pair.wire.owner,
            "orbit.workflow.run.show",
            json!({"id": leaf})
        )
        .is_err(),
        "the owner holds no record of the follower's leaf"
    );
    let evidence = &settlement.run_evidence;
    assert_eq!(evidence.provenance, Some("settlement"), "{evidence:?}");
    assert_eq!(evidence.job_id.as_deref(), Some(run.job_id.as_str()));
    assert_eq!(evidence.build, run.build, "the build the run recorded");
    assert_eq!(evidence.build_state, "recorded");
    let cause = evidence.root_cause.as_ref().expect("the failing step");
    assert_eq!(cause.step.as_deref(), Some("implement_one"), "{cause:?}");
    assert!(
        cause
            .message
            .as_deref()
            .is_some_and(|message| message.contains("HTTP 401")),
        "{cause:?}"
    );
    assert_eq!(evidence.root_cause_state, "recorded");

    let later = chrono::Utc::now() + chrono::Duration::minutes(1);
    assert!(
        orbit_core::unit::distributed::leaf_settlements(
            pair.wire.owner.stored(),
            Some(later),
            false
        )
        .unwrap()
        .is_empty(),
        "`since` bounds the scan window"
    );
}

/// What a follower that holds no run `run` answers.
fn no_such_run(run: &str) -> OrbitError {
    OrbitError::NotFound {
        kind: orbit_common::NotFoundKind::JobRun,
        id: run.to_string(),
        guidance: None,
    }
}

/// The settled claim's evidence as the owner lists it.
fn run_evidence_of(pair: &Pair) -> orbit_core::unit::distributed::LeafRunEvidenceView {
    only_settlement(pair).run_evidence
}

/// Settle `claims` claims as a build that predates the evidence: the owner
/// holds the settlements and none of the leaves' run records.
fn forget_leaf_evidence(pair: &Pair, claims: usize) {
    let removed = owner_sql(
        pair,
        "DELETE FROM task_coordination_rows WHERE kind = 'distributed-leaf-run-evidence-v1'",
    );
    assert_eq!(removed, claims, "each settlement recorded the evidence");
}

fn hydrate_report(
    pair: &Pair,
    observer: &FollowerShow<'_>,
    limit: Option<usize>,
    recheck: bool,
    after_claim_id: Option<String>,
) -> LeafHydrationReport {
    orbit_core::unit::distributed::hydrate_leaf_run_evidence(
        pair.wire.owner.stored(),
        &LeafHydrationRequest {
            recheck,
            limit,
            after_claim_id,
            ..LeafHydrationRequest::default()
        },
        observer,
    )
    .unwrap()
}

fn hydrate(
    pair: &Pair,
    observer: &FollowerShow<'_>,
    recheck: bool,
) -> Vec<(LeafHydrationOutcome, Option<String>)> {
    let report = hydrate_report(pair, observer, None, recheck, None);
    assert_eq!(report.remaining, 0);
    report
        .rows
        .into_iter()
        .map(|row| (row.outcome, row.detail))
        .collect()
}

/// [ORB-20906] A claim settled before the follower sent its leaf's run
/// record has none of it: the owner does not guess it, from its own build or
/// from the settlement's text. An operator keeps what the follower's run
/// record says, once, as evidence distinct from the settlement; a replay
/// confirms it, a different observation never overwrites it, and a record
/// that is not this claim's leaf is refused. A worker bound to a claim is
/// refused hydration, which reads run records with an operator's own route.
fn the_owner_hydrates_a_legacy_leaf_settlement_from_its_follower_once() {
    let (pair, _, _) = a_released_failure(UNAUTHORIZED, "provider");
    let leaf = pair.leaf_runs()[0].clone();
    let sent = run_evidence_of(&pair);
    assert_eq!(sent.provenance, Some("settlement"));
    let claim = pair.owner_claim_for_leaf(&leaf);
    let task = pair.owner_task(&pair.tasks[0]);

    // The reproduced gap: nothing on the owner says what the leaf ran.
    forget_leaf_evidence(&pair, 1);
    let legacy = run_evidence_of(&pair);
    assert_eq!(legacy.provenance, None);
    assert_eq!(
        (legacy.build_state, legacy.root_cause_state),
        ("unrecorded", "unrecorded")
    );
    assert!(legacy.job_id.is_none() && legacy.build.is_none() && legacy.root_cause.is_none());
    assert!(
        settlements(&pair)
            .iter()
            .all(|row| row.run_evidence.build.is_none()),
        "no current build is substituted"
    );

    // A bound worker is refused.
    let worker = bound_to(&pair.wire.owner, &pair, &leaf, Arc::new(NoWorkerRoute));
    let observer = FollowerShow::new(&pair);
    let error = orbit_core::unit::distributed::hydrate_leaf_run_evidence(
        worker.stored(),
        &LeafHydrationRequest::default(),
        &observer,
    )
    .unwrap_err();
    assert!(
        matches!(error, OrbitError::CapabilityRefused(_)),
        "{error:?}"
    );
    assert!(observer.asked.borrow().is_empty());
    assert_eq!(run_evidence_of(&pair).provenance, None);

    // Refusals leave the claim without evidence.
    let machine = pair.wire.caller.clone();
    let assert_refused = |name: &str, expected: LeafHydrationOutcome, obs: FollowerShow<'_>| {
        let rows = hydrate(&pair, &obs, false);
        assert_eq!(rows.len(), 1, "{name}: {rows:?}");
        assert_eq!(rows[0].0, expected, "{name}: {rows:?}");
        assert!(rows[0].1.is_some(), "{name}: says why");
        assert_eq!(
            run_evidence_of(&pair).provenance,
            None,
            "{name}: nothing was recorded"
        );
        assert!(
            obs.asked.borrow().iter().all(|(host, _)| *host == machine),
            "{name}: only the claim's own follower is asked"
        );
    };
    type PatchCase = (&'static str, bool, fn(&mut Value));
    let patch_cases: [PatchCase; 6] = [
        ("another machine's run", false, |ans| {
            ans["executed_on"]["machine_id"] = json!("hm_other")
        }),
        ("another task's run", false, |ans| {
            ans["task_ids"] = json!(["ORB-9"])
        }),
        ("not a claimed leaf job", false, |ans| {
            ans["job_id"] = json!("some_other_job")
        }),
        ("a run still going", false, |ans| {
            ans["state"] = json!("running")
        }),
        ("a drain that pulls from another owner", true, |ans| {
            ans["input"]["destination"]["owner_workspace_id"] = json!("ws_other")
        }),
        ("a drain of another machine", true, |ans| {
            ans["executed_on"]["machine_id"] = json!("hm_other")
        }),
    ];
    for (name, of_drain, edit) in patch_cases {
        assert_refused(
            name,
            LeafHydrationOutcome::Mismatch,
            FollowerShow::edited(&pair, of_drain, edit),
        );
    }
    assert_refused(
        "a follower that holds no such run",
        LeafHydrationOutcome::Absent,
        FollowerShow::altered(&pair, |run, _| Err(no_such_run(run))),
    );
    assert_refused(
        "a follower that cannot be reached",
        LeafHydrationOutcome::Unreachable,
        FollowerShow::altered(&pair, |_, _| {
            Err(OrbitError::UnreachableDestination(
                "connection refused".into(),
            ))
        }),
    );

    // The follower's record is kept, as hydrated evidence.
    let observer = FollowerShow::new(&pair);
    assert_eq!(
        hydrate(&pair, &observer, false),
        vec![(LeafHydrationOutcome::Hydrated, None)]
    );
    let hydrated = run_evidence_of(&pair);
    assert_eq!(
        (
            hydrated.provenance,
            &hydrated.job_id,
            &hydrated.build,
            hydrated.build_state
        ),
        (
            Some("hydrated"),
            &sent.job_id,
            &sent.build,
            sent.build_state
        )
    );
    assert_eq!(
        (&hydrated.root_cause, hydrated.root_cause_state),
        (&sent.root_cause, "recorded")
    );

    // Hydration changed no claim, task or run.
    assert_eq!(pair.owner_claim_for_leaf(&leaf)["claim"], claim["claim"]);
    assert_eq!(pair.owner_task(&pair.tasks[0])["status"], task["status"]);
    assert_eq!(pair.leaf_runs(), vec![leaf.clone()]);

    // A claim holding evidence is not observed again unless asked.
    assert!(
        hydrate_report(&pair, &observer, None, false, None)
            .rows
            .is_empty()
    );
    assert_eq!(
        hydrate(&pair, &observer, true),
        vec![(LeafHydrationOutcome::Replayed, None)],
        "an identical replay is confirmed"
    );
    let changed = FollowerShow::edited(&pair, false, |answer| {
        answer["error_message"] = json!("a different failure")
    });
    let rows = hydrate(&pair, &changed, true);
    assert_eq!(rows[0].0, LeafHydrationOutcome::Conflict, "{rows:?}");
    assert_eq!(
        run_evidence_of(&pair),
        hydrated,
        "a conflicting observation never overwrites the held evidence"
    );
}

/// Hydration must not reconcile either follower record while gathering evidence.
fn hydration_observes_stored_runs_without_reconciliation() {
    for orphan in [true, false] {
        let (pair, drain, _) = a_released_failure(UNAUTHORIZED, "provider");
        let leaf = pair.leaf_runs()[0].clone();
        forget_leaf_evidence(&pair, 1);
        let store = pair.follower.stored().sqlite_store().unwrap();
        let workspace = pair.follower.base().workspace_id().unwrap();
        // Leave a run unfinished, and, when `orphaned`, running under a dead process.
        let unfinish = |id: &str, orphaned: bool| {
            let mut run = pair.follower_jobs.get_job_run(id).unwrap().unwrap();
            run.finished_at = None;
            run.duration_ms = None;
            if orphaned {
                run.state = JobRunState::Running;
                run.started_at = Some(Utc::now() - chrono::Duration::minutes(5));
                run.pid = Some(u32::MAX);
                run.pid_start_time = None;
            }
            store
                .write(|tx| tx.job_run().put(&workspace, &run, None))
                .unwrap();
        };
        unfinish(&leaf, orphan);
        unfinish(&drain, true);
        let run_json =
            |id: &str| serde_json::to_value(pair.follower_jobs.get_job_run(id).unwrap()).unwrap();
        let (before_leaf, before_drain) = (run_json(&leaf), run_json(&drain));
        let task = pair.owner_task(&pair.tasks[0]);
        let reservations = || {
            let conn = store.connection();
            let conn = conn.lock().unwrap();
            let sql =
                "SELECT reservation_id, released_at FROM task_reservations ORDER BY reservation_id";
            let mut stmt = conn.prepare(sql).unwrap();
            stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
        };
        store
            .connection()
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO task_reservations (reservation_id, workspace_orbit_dir, workspace_id, \
                 task_ids_json, files_json, actor, created_at, expires_at, owner_run_id) \
                 VALUES (?1, ?2, ?3, ?4, '[]', 'fixture', '2020-01-01T00:00:00Z', '2999-01-01T00:00:00Z', ?5)",
                rusqlite::params![
                    "fixture-reservation",
                    pair.follower_repo.join(".orbit").to_string_lossy().as_ref(),
                    workspace,
                    json!([pair.tasks[0]]).to_string(),
                    leaf
                ],
            )
            .unwrap();
        let before_reservations = reservations();
        assert_eq!(
            before_reservations,
            vec![("fixture-reservation".to_string(), None)]
        );
        assert!(
            observe_run_tool(&pair.follower, &leaf, false).is_err(),
            "an agent without operator authority is refused"
        );
        let observer = FollowerShow::new(&pair);
        let result = hydrate(&pair, &observer, false);
        assert_eq!(
            result[0].0,
            if orphan {
                LeafHydrationOutcome::Mismatch
            } else {
                LeafHydrationOutcome::Hydrated
            }
        );
        assert_eq!(run_json(&leaf), before_leaf);
        assert_eq!(run_json(&drain), before_drain);
        assert_eq!(pair.owner_task(&pair.tasks[0]), task);
        assert_eq!(reservations(), before_reservations);
    }
}

/// [ORB-20936] Bounded hydration traverses its whole selection by
/// continuation: with `limit=1`, a later available claim is reached after an
/// earlier absent one, and `--recheck` paging visits every claim instead of
/// only the first page forever.
fn hydration_continuation_visits_every_selected_claim_at_limit_one() {
    let pair = Pair::with_crews(&[Some("sol"), Some("sol")]);
    let leaves: Vec<String> = (0..2)
        .map(|_| {
            // A fresh drain: the previous release excluded `sol` from the old window.
            let drain = pair.run_drain();
            let leaf = pair.running_leaf(&drain, 1);
            fail_and_settle(&pair, &drain, &leaf, UNAUTHORIZED);
            leaf
        })
        .collect();
    assert_ne!(leaves[1], leaves[0]);

    let items = settlements(&pair);
    assert_eq!(items.len(), 2, "{items:?}");
    let selected: BTreeSet<String> = items.iter().map(|item| item.claim_id.clone()).collect();
    forget_leaf_evidence(&pair, 2);

    let claims = || -> Vec<Value> {
        pair.owner_claims()
            .iter()
            .map(|entry| entry["claim"].clone())
            .collect()
    };
    let statuses =
        || -> Vec<String> { pair.tasks.iter().map(|id| pair.owner_status(id)).collect() };
    let (claims_before, statuses_before) = (claims(), statuses());

    // One leaf's run is gone from its follower; the other's is available,
    // whichever order the newest-first selection visits them in.
    let absent_leaf = leaves[0].clone();
    let observer = FollowerShow::altered(&pair, move |run, answer| {
        if run == absent_leaf {
            Err(no_such_run(run))
        } else {
            Ok(answer)
        }
    });

    // Two bounded pages visit both claims exactly once, whether they hydrate
    // (`recheck` false) or, once hydrated, replay (`recheck`).
    for (recheck, kept) in [(false, "Hydrated"), (true, "Replayed")] {
        let page1 = hydrate_report(&pair, &observer, Some(1), recheck, None);
        assert_eq!((page1.rows.len(), page1.remaining), (1, 1), "{page1:?}");
        let cursor = page1
            .next_after_claim_id
            .clone()
            .expect("a continuation while claims remain");
        assert_eq!(cursor, page1.rows[0].claim_id);
        let page2 = hydrate_report(&pair, &observer, Some(1), recheck, Some(cursor));
        assert_eq!((page2.rows.len(), page2.remaining), (1, 0), "{page2:?}");
        assert_eq!(page2.next_after_claim_id, None, "{page2:?}");
        assert_ne!(page1.rows[0].claim_id, page2.rows[0].claim_id);
        let rows = || [&page1, &page2].into_iter().flat_map(|page| &page.rows);
        assert_eq!(
            rows()
                .map(|row| row.claim_id.clone())
                .collect::<BTreeSet<_>>(),
            selected,
            "every selected claim is visited"
        );
        let outcomes: BTreeSet<String> = rows().map(|row| format!("{:?}", row.outcome)).collect();
        assert_eq!(
            outcomes,
            BTreeSet::from(["Absent".to_string(), kept.to_string()]),
            "the unsuccessful outcome stays visible and the later claim is {kept}"
        );
        assert!(
            rows()
                .filter(|row| row.outcome == LeafHydrationOutcome::Absent)
                .all(|row| row.detail.is_some()),
            "the absent row says why"
        );
    }

    // A continuation outside the selection is refused, not silently restarted.
    let error = orbit_core::unit::distributed::hydrate_leaf_run_evidence(
        pair.wire.owner.stored(),
        &LeafHydrationRequest {
            limit: Some(1),
            after_claim_id: Some("claim_not_selected".into()),
            ..LeafHydrationRequest::default()
        },
        &observer,
    )
    .unwrap_err();
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error:?}");

    assert_eq!(claims(), claims_before, "no claim changes");
    assert_eq!(statuses(), statuses_before, "no task changes");
    assert_eq!(pair.leaf_runs().len(), 2, "no run changes");
}

/// [ORB-20906] A settlement whose leaf run report is not the claim's own
/// (another run, another job's identity, nothing to name) settles the claim
/// as always and records no evidence: the owner never binds a report it
/// cannot tie to the run the claim bound.
fn a_settlement_naming_another_leaf_run_records_no_evidence() {
    for another_run in [true, false] {
        let ctx = Claimed::sol();
        let report = if another_run {
            json!({"run_id": "someone-elses-leaf", "job_id": "task_claimed_pr_pipeline"})
        } else {
            json!({"run_id": ctx.leaf, "job_id": "  "})
        };
        *ctx.pair.wire.leaf_run_override.lock().unwrap() = Some(report.clone());
        ctx.fail_settle("[provider_unavailable] claude provider outage (HTTP 401)");
        assert_eq!(ctx.status(), "backlog");
        assert_eq!(ctx.phase(), "revoked", "{report}: the claim settles");
        let evidence = run_evidence_of(&ctx.pair);
        assert_eq!(evidence.provenance, None, "{report}: {evidence:?}");
        assert_eq!(evidence.build_state, "unrecorded");
        assert_eq!(evidence.job_id, None);
    }
}

/// A failure of the host itself — its validation environment, or its route
/// to the owner — releases the claim and suppresses the host for the drain's
/// window, whatever crew a task names: the drain asks the owner for nothing
/// more, and the owner holds every task from that drain even when its
/// request was built before the release reached it. Other drains may take
/// unrelated work; only an operator can requeue the held task.
fn host_failures_hold_the_task_and_suppress_the_host_for_the_window() {
    for (error, class) in [
        (
            "[validation_environment] required validation 'make ci-fast' could not run: \
             python3 lacks tomllib",
            "environment",
        ),
        (
            "[validation_route_unavailable] required check needs the owner validation lane",
            "environment",
        ),
        // An old-shape step record: no typed code field, only the
        // bracketed marker in its message. It still classifies through
        // the documented legacy fallback at this public boundary.
        (
            "[owner_route_unavailable] owner unavailable: the owner could not be reached from \
             the sandboxed worker",
            "owner_route",
        ),
    ] {
        let ctx = Claimed::completed(&[Some("sol"), Some("luna")], prepared());
        let pass = ctx.fail_settle(error);
        assert_eq!(ctx.status(), "blocked", "{class}: {pass}");
        let settlement = ctx.settlement();
        assert_eq!(settlement["Release"]["failure"]["class"], class);
        assert_eq!(ctx.phase(), "failed");
        assert_no_blocked_recovery(
            &ctx.pair,
            "operator prerequisites must not spend another recovery agent",
        );
        let operator = ToolSessionContext {
            effective_capabilities: [orbit_types::tool::McpCapability::Operator].into(),
            ..Default::default()
        };
        let attention =
            orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                &ctx.pair.wire.owner,
                "orbit.attention",
                json!({"kind": "blocked"}),
                None,
                None,
                orbit_core::adapter::command::ToolEntryPoint::Mcp,
                operator,
            )
            .map(|outcome| outcome.value)
            .expect("blocked attention");
        let item = attention["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["refs"]["task_id"] == ctx.task)
            .unwrap_or_else(|| panic!("held task needs operator attention: {attention:#}"));
        let reason = settlement["Release"]["failure"]["reason"].as_str().unwrap();
        assert!(
            item["reason"]
                .as_str()
                .is_some_and(|summary| summary.contains(reason)),
            "attention preserves the leaf reason: {item}"
        );
        let win = window(&ctx.pair, &ctx.drain);
        let suppressed = win
            .host_suppressed
            .clone()
            .unwrap_or_else(|| panic!("{class} suppresses the host: {win:?}"));
        assert!(suppressed.contains(class), "{class}: {suppressed}");
        assert!(win.runs_nothing(), "{class}");
        assert!(
            win.describe()
                .iter()
                .any(|line| line.starts_with("host suppressed:")),
            "{class}: {:?}",
            win.describe()
        );

        let requests = ctx.pair.wire.calls("orbit.task.pull").len();
        let pass = ctx.pair.pass(&ctx.drain);
        assert_eq!(pass["admitted"], 0, "{class}: {pass}");
        assert!(
            pass["refusal"]
                .as_str()
                .is_some_and(|refusal| refusal.starts_with("host_suppressed:")),
            "{class}: {pass}"
        );
        assert_eq!(
            ctx.pair.wire.calls("orbit.task.pull").len(),
            requests,
            "{class}: a suppressed host asks the owner for nothing"
        );

        // A request this drain built before the release reached it, which
        // would otherwise claim the other crew's task.
        let first = ctx.pair.wire.calls("orbit.task.pull")[0].clone();
        assert!(first["crews"].get("excluded").is_none(), "{class}: {first}");
        let same = replay_pull(
            &ctx.pair,
            &format!("built-before-the-{class}-release"),
            false,
        );
        assert!(same["receipt"]["claim"].is_null(), "{class}: {same:#}");
        assert!(
            held_entry(&same, "crew_unavailable", &ctx.pair.tasks[1])
                .and_then(|held| held["reason"].as_str())
                .is_some_and(|text| text.contains("host is suppressed")),
            "{class}: the other crew's task is held from this drain too: {same:#}"
        );
        let other = replay_pull(&ctx.pair, &format!("another-drain-{class}"), true);
        assert_eq!(
            other["receipt"]["claim"]["task_id"], ctx.pair.tasks[1],
            "{class}: another drain gets unrelated work, never the held task: {other:#}"
        );
        assert_eq!(ctx.status(), "blocked");
        task::requeue_task_as_operator(
            &ctx.pair.wire.owner,
            &ctx.task,
            "operator resolved the prerequisite",
            task::OperatorRequeueDisposition::Resume,
            None,
        )
        .expect("operator requeues the held candidate");
        let resumed = replay_pull(&ctx.pair, &format!("operator-requeued-{class}"), true);
        assert_eq!(
            resumed["receipt"]["claim"]["task_id"], ctx.task,
            "{resumed:#}"
        );
    }
}

/// A red base is not the host's crew either: the claim is released and the
/// crew keeps running. (`admission` covers the owner holding the task until
/// the base turns green.)
fn a_baseline_red_failure_releases_the_claim_without_excluding_the_crew() {
    let hold = baseline_hold("b0", "make ci-fast");
    let (pair, drain, _) = a_released_failure(
        &hold.text("`make ci-fast` fails on the base as well: rustfmt diff in listing.rs"),
        "baseline_red",
    );
    assert_calm(&pair, &drain, "baseline_red");
}

/// [ORB-15956] A leaf whose base was red when its gate ran, but whose base
/// has since passed the same command, releases without a baseline hold and
/// keeps its candidate: the task's next claim resumes it on the green base
/// instead of waiting on a hold that no longer applies.
#[test]
fn a_leaf_whose_red_base_turned_green_keeps_its_candidate_without_a_hold() {
    if !isolated(
        module_path!(),
        "a_leaf_whose_red_base_turned_green_keeps_its_candidate_without_a_hold",
    ) {
        return;
    }
    let pair = Pair::with_crews(&[Some("sol")]);
    let repo = &pair.follower_repo;
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
    let red = commit_file(repo, "Makefile", "ci-lint:\n\t@exit 2\n", "red base");
    commit_file(repo, "Makefile", "ci-lint:\n\t@echo lint-ok\n", "fix lint");
    let hold = baseline_hold(&red, "make ci-lint");
    // The host has already checked the moved base, as its hold refresh does;
    // settlement only reads that recorded result.
    assert!(matches!(
        orbit_engine::baseline_hold_status(
            &orbit_core::test_support::EngineHost::new(&pair.follower),
            repo,
            &hold
        ),
        orbit_engine::BaselineHoldStatus::Lifted(_)
    ));
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    leaf_completed(&pair, &leaf, prepared());
    let pass = fail_and_settle(
        &pair,
        &drain,
        &leaf,
        &hold.text(&format!(
            "required validation 'make ci-lint' fails on base {red} exactly as on the candidate"
        )),
    );
    assert_eq!(pair.owner_status(&task), "backlog", "{pass}");
    let release = &settlement_of(&pair, &leaf)["Release"];
    assert!(
        release["baseline_red"].is_null(),
        "a green base holds nothing: {release}"
    );
    assert_eq!(
        release["failure"]["candidate"]["head_sha"], HEAD,
        "{release}"
    );
    let owner_task = pair.owner_task(&task);
    assert!(
        !owner_task["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["event"] == BASELINE_RED_HOLD_EVENT),
        "{owner_task:#}"
    );
    assert_pull_resumes(&pair, &drain, &task, "red base turned green");
}

fn push_forge_hold(head_sha: &str, attempts: u32) -> ForgeUnavailableHold {
    let now = Utc::now();
    ForgeUnavailableHold {
        target_ref: format!("refs/heads/{BRANCH}"),
        head_sha: head_sha.into(),
        attempts,
        waited_ms: 7_190_000,
        diagnostic: "! [remote rejected] (Internal Server Error)".into(),
        step_id: "push".into(),
        held_at: now,
        held_since: now - chrono::TimeDelta::hours(2),
    }
}

/// [ORB-14617] A claimed leaf whose delivery push the forge kept refusing
/// ends held, not failed. [ORB-14634] It held its claim while its push
/// retried inside the push's window, so once that window closes the
/// settlement releases the task as `transient` naming the reviewed head it
/// kept and why. The forge refused it, not this host or the crew: the drain
/// keeps offering the crew, and the owner hands the task straight back to it
/// with the kept candidate, which only this host has.
fn a_forge_held_leaf_releases_the_claim_naming_its_head_and_keeps_the_crew() {
    let mut outputs = synchronized();
    outputs["review_gate_admit"] = json!({"applies": true});
    outputs["review_gate_settle"] = json!({"applies": true, "reviewed_head_sha": HEAD});
    outputs["validate"] = json!({"decision": "passed"});
    let ctx = Claimed::completed(&[Some("sol")], outputs);
    let pass = ctx.end_settle(
        (0, "diagnostic"),
        JobRunState::Held,
        Some(FORGE_UNAVAILABLE_ERROR_CODE),
        push_forge_hold(HEAD, 30).text("step `push` held: the forge refused the push"),
    );

    assert_eq!(ctx.status(), "backlog", "{pass}");
    let release = &ctx.settlement()["Release"];
    let failure = &release["failure"];
    assert_eq!(failure["class"], "transient", "{failure}");
    let reason = failure["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("the forge refused the push of") && reason.contains(HEAD),
        "{failure}"
    );
    assert!(!reason.contains('['), "no Orbit marker or JSON: {failure}");
    assert_eq!(release["forge_hold"]["head_sha"], HEAD, "{release}");
    assert_candidate(
        &failure["candidate"],
        Some("push"),
        None,
        None,
        "forge hold",
    );
    let comments = comments_of(&ctx.pair.owner_task(&ctx.task));
    assert!(
        comments.contains(HEAD) && comments.contains("held this claim while the forge refused"),
        "the release names the kept head and why: {comments}"
    );
    assert_calm(&ctx.pair, &ctx.drain, "forge hold");
    assert_pull_resumes(&ctx.pair, &ctx.drain, &ctx.task, "forge hold");
}

/// A held leaf's persisted hold outranks whatever its step message carries;
/// the scenario above, with no persisted hold, reads the legacy message.
fn a_persisted_forge_hold_outranks_the_hold_in_a_held_message() {
    let ctx = Claimed::completed(&[Some("sol")], prepared());
    let persisted = push_forge_hold(HEAD, 30);
    let message = push_forge_hold("legacy-message-head", 2)
        .text("step `push` held: the forge refused the push");
    edit_run_state(&ctx.pair, &ctx.leaf, |state| {
        state.pull_drain.forge_hold = Some(persisted)
    });
    ctx.end_settle(
        (0, "diagnostic"),
        JobRunState::Held,
        Some(FORGE_UNAVAILABLE_ERROR_CODE),
        message,
    );

    let release = &ctx.settlement()["Release"];
    let reason = release["failure"]["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains(HEAD) && reason.contains("30 times"),
        "{release}"
    );
    assert!(!reason.contains("legacy-message-head"), "{release}");
    assert_eq!(release["forge_hold"]["head_sha"], HEAD, "{release}");
}

/// The candidate's own failure, and a task its final recovery judged, still
/// block the task — typed, so `orbit run show` says which.
fn a_candidate_failure_still_blocks_the_task() {
    let ctx = Claimed::sol();
    let pass = ctx.fail_settle("cargo test: 3 tests failed");
    assert_eq!(ctx.status(), "blocked", "{pass}");
    let failed = &ctx.settlement()["Fail"];
    assert_eq!(failed["failure"]["class"], "candidate", "{failed}");
    assert!(failed["failure"]["review_decision_pending"].is_null());
    let legacy_failure: orbit_store::contract::ClaimFailure =
        serde_json::from_value(failed["failure"].clone()).unwrap();
    assert!(!legacy_failure.review_decision_pending);
    assert_eq!(ctx.phase(), "failed");
    let owner_record = ctx.only_settlement();
    assert_eq!(
        serde_json::to_value(&owner_record).unwrap()["review_decision_pending"],
        false,
        "the settlements JSON must distinguish markerless candidate failures"
    );
    let legacy_record: orbit_store::contract::ClaimSettlementRecord =
        serde_json::from_value(json!({
            "kind": "fail", "evidence": "failure", "failure_class": "candidate",
            "reason": "cargo test: 3 tests failed", "settled_at": owner_record.settled_at,
        }))
        .expect("settlements written before the pending-decision flag remain readable");
    assert!(!legacy_record.review_decision_pending);
    assert_eq!(
        (owner_record.kind, owner_record.evidence),
        (Some(ClaimSettlementKind::Fail), "failure"),
        "the owner keeps the failure settlement typed: {owner_record:?}"
    );
    assert_eq!(
        pull_failure_class(&ctx.pair, &ctx.leaf),
        Some(ClaimFailureClass::Candidate)
    );
    assert_eq!(
        sol_exclusion(&ctx.pair, &ctx.drain),
        None,
        "a candidate failure is no host's"
    );
    // [ORB-21840] A markerless candidate failure stays a failure.
    assert_acct(
        &owner_record,
        "failure",
        true,
        "candidate_failure",
        "markerless candidate",
    );

    // A claim settled before the owner recorded settlements keeps no typed
    // evidence: it stays explicit as unrecorded and still counts.
    let rewritten = owner_sql(
        &ctx.pair,
        "UPDATE task_coordination_rows \
         SET payload_json = json_remove(payload_json, '$.settlement') \
         WHERE kind = 'distributed-claim-lifecycle-v1' \
         AND json_extract(payload_json, '$.settlement') IS NOT NULL",
    );
    assert_eq!(rewritten, 1, "one settled claim");
    let legacy = ctx.only_settlement();
    assert_eq!((legacy.kind, legacy.evidence), (None, "unrecorded"));
    assert_acct(
        &legacy,
        "unrecorded",
        true,
        "unrecorded",
        "legacy unrecorded",
    );
    assert_eq!(ctx.status(), "blocked");
}

/// [ORB-21840] Only a failed candidate settlement can be a before-landing
/// review's designed wait: a pending-decision flag on any other settlement
/// is malformed evidence and stays a failure, with that reason.
fn a_pending_decision_flag_on_a_release_stays_a_failure() {
    let ctx = Claimed::sol();
    let claim = ctx
        .pair
        .admission(&ctx.leaf)
        .receipt
        .unwrap()
        .claim
        .unwrap();
    let settlement = ClaimMutation::Release(ClaimEvidence {
        summary: Some("released by follower drain".into()),
        failure: Some(orbit_store::contract::ClaimFailure {
            class: ClaimFailureClass::Transient,
            review_decision_pending: true,
            reason: "the pull request stays open and unmerged until a recorded decision lands it"
                .into(),
            crew: Some("sol".into()),
            candidate: None,
            provider_limit: false,
            provider_refusal: false,
            owner_busy: false,
            delivery_hold: false,
            os_requirement: None,
            upgrade_pending: false,
        }),
        ..ClaimEvidence::default()
    });
    ctx.pair
        .wire
        .call(
            "",
            "orbit.drain.claim.settle",
            json!({"claim_id": claim.claim_id, "run_id": ctx.leaf, "settlement": settlement}),
        )
        .unwrap();
    let record = ctx.only_settlement();
    assert!(record.review_decision_pending, "{record:?}");
    assert_acct(
        &record,
        "failure",
        true,
        "review_decision_pending_without_candidate_failure",
        "the reason text alone never makes a hold",
    );
}

/// [ORB-16793] The owner's task history says why a follower's leaf blocked
/// the task: its `claim_failed` entry names the leaf run, the host, the
/// settlement's evidence and failure classes and the step that failed, with
/// the reason redacted, so neither an operator nor the codebase analytics
/// need the claim settlement to read it.
fn a_failed_leaf_names_its_cause_in_owner_history() {
    let ctx = Claimed::completed(&[Some("sol")], synchronized());
    let pass =
        ctx.fail_settle("cargo test: 3 tests failed; request sent Bearer fixture-secret-token");
    assert_eq!(ctx.status(), "blocked", "{pass}");
    let failure = &ctx.settlement()["Fail"]["failure"];
    assert_eq!(failure["class"], "candidate", "{failure}");
    let failed_step = failure["candidate"]["failed_step_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the kept candidate names its failed step: {failure}"));
    let executed_on = &ctx.pair.owner_claim_for_leaf(&ctx.leaf)["claim"]["executed_on"];
    let host = executed_on["machine_name"]
        .as_str()
        .or(executed_on["machine_id"].as_str())
        .expect("the claim names its host");
    let owner = ctx.pair.owner_task(&ctx.task);
    let entry = owner["history"]
        .as_array()
        .and_then(|history| {
            history
                .iter()
                .rev()
                .find(|entry| entry["event"] == "claim_failed")
        })
        .unwrap_or_else(|| panic!("an owner claim_failed entry: {owner:#}"));
    assert_eq!(entry["to_status"], "blocked", "{entry}");
    let expected_note = format!(
        "claimed leaf failed: host={host}, run_id={}, evidence=failure, \
         failure_class=candidate, failed_step={failed_step}, error=cargo test: 3 tests \
         failed; request sent Bearer [REDACTED_AUTH]",
        ctx.leaf
    );
    assert_eq!(
        entry["note"].as_str(),
        Some(expected_note.as_str()),
        "the note carries the settlement's cause, redacted: {entry}"
    );

    // The Blocked ranking reads the cause off the note, and off the claim's
    // settlement for an entry written before the note existed.
    let run_failures = || {
        let view = orbit_core::adapter::tool_execution::run_tool(
            &ctx.pair.wire.owner,
            "orbit.codebase.analytics",
            json!({"window": "all", "min_support": 1}),
        )
        .expect("codebase analytics");
        view["blocked"]["causes"]
            .as_array()
            .and_then(|causes| causes.iter().find(|cause| cause["cause"] == "run_failure"))
            .map(|cause| (cause["tasks"].clone(), view["blocked"]["causes"].clone()))
            .expect("a run failure bucket")
    };
    let (tasks, causes) = run_failures();
    assert_eq!(tasks, 1, "a candidate failure is the work's: {causes}");
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(
            &ctx.pair.wire.owner.base().global_root(),
        ),
    )
    .unwrap();
    let events = registry
        .find_task_binding(&ctx.task)
        .unwrap()
        .expect("owner task binding")
        .canonical_path
        .join(orbit_types::task::TASK_EVENTS_FILE_NAME);
    let rows = std::fs::read_to_string(&events)
        .unwrap()
        .lines()
        .map(|line| {
            let mut row: Value = serde_json::from_str(line).unwrap();
            if row["type"] == "claim_failed" {
                row.as_object_mut().unwrap().remove("note");
            }
            format!("{row}\n")
        })
        .collect::<String>();
    std::fs::write(&events, rows).unwrap();
    assert!(
        ctx.pair.owner_task(&ctx.task)["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["event"] == "claim_failed" && entry["note"].is_null())
    );
    let (tasks, causes) = run_failures();
    assert_eq!(
        tasks, 1,
        "the settlement explains a note-less entry: {causes}"
    );
}

/// Cancelling one launched claimed leaf, as `orbit run cancel <leaf>` and the
/// dashboard's cancel do, gives its claim back with the operator's reason
/// and candidate. Only that task is suppressed for the drain window; the
/// crew stays usable for unrelated work and mandatory before-landing review.
fn cancelling_a_launched_claimed_leaf_returns_its_task_to_backlog_with_the_reason() {
    let pair = Pair::with_owner_config(
        "[review]\ntiming = \"before_landing\"\n\n[workflow.purpose_crews]\nreview = [\"sol\"]\n",
        &[Some("sol"), Some("sol")],
    );
    let drain = pair.run_drain();
    let (leaf, worker) = pair.running_leaf_with_worker(&drain, 1);
    let task = pair.claimed_task(&leaf);
    leaf_completed(&pair, &leaf, prepared());

    cancel_leaf(&pair, &leaf, "wrong crew for this task", false);
    assert!(worker.stopped(), "the leaf's worker is stopped");
    assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);

    let owner = pair.owner_task(&task);
    assert_eq!(owner["status"], "backlog", "{owner:#}");
    assert!(
        comments_of(&owner).contains("wrong crew for this task"),
        "{owner:#}"
    );
    let release = &settlement_of(&pair, &leaf)["Release"];
    assert_eq!(release["failure"]["class"], "operator_cancel", "{release}");
    // [ORB-21840] A cancellation keeps its own accounting outcome.
    assert_acct(
        &only_settlement(&pair),
        "operator_cancel",
        false,
        "operator_cancel",
        "cancel",
    );
    assert_candidate(
        &release["failure"]["candidate"],
        None,
        None,
        None,
        "operator cancel",
    );
    assert_eq!(
        pair.owner_claim_for_leaf(&leaf)["claim"]["phase"],
        "revoked"
    );
    assert_calm(&pair, &drain, "operator cancel");

    let next = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&next), pair.tasks[1]);
    let ship = pair.admission(&next).request.ship;
    assert!(ship.before_landing, "the owner's mandatory review survives");
    assert_eq!(ship.review.unwrap().crew.as_deref(), Some("sol"));

    // Replay a request built before the cancel, bypassing the follower's
    // window projection: the owner itself must suppress the original task.
    let same = replay_pull(&pair, "built-before-the-operator-cancel", false);
    assert!(same["receipt"]["claim"].is_null(), "{same:#}");
    assert!(
        held_entry(&same, "crew_unavailable", &task)
            .is_some_and(|held| held["reason"].as_str().unwrap().contains("operator_cancel")),
        "the original task stays withheld from this window: {same:#}"
    );
    assert_eq!(pair.owner_claims().len(), 2, "no immediate repull");

    // A later window can resume the candidate, with the release still in
    // owner history; the budget scenario below verifies the cancel counts.
    let later = replay_pull(&pair, "after-the-operator-cancel-window", true);
    assert_eq!(later["receipt"]["claim"]["task_id"], task.as_str());
    let resumed = &later["receipt"]["task"]["resume_candidate"];
    assert_eq!(
        (resumed["branch"].clone(), resumed["head_sha"].clone()),
        (json!(BRANCH), json!(HEAD)),
        "{later:#}"
    );
}

/// An operator who cancels a launched claimed leaf with `--block` asks for the
/// task to stay blocked: the cancel is still typed, but it fails the claim.
fn cancelling_a_launched_claimed_leaf_with_block_blocks_its_task() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let (leaf, worker) = pair.running_leaf_with_worker(&drain, 1);
    let task = pair.claimed_task(&leaf);

    cancel_leaf(&pair, &leaf, "needs a human look", true);
    assert!(worker.stopped(), "the leaf's worker is stopped");

    assert_eq!(pair.owner_status(&task), "blocked");
    let fail = &settlement_of(&pair, &leaf)["Fail"];
    assert_eq!(fail["failure"]["class"], "operator_cancel", "{fail}");
    assert!(
        fail["failure"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("needs a human look")),
        "{fail}"
    );
}

/// A task released twice within the budget window for failures that were
/// not the candidate's — here its committed candidate conflicting with a
/// moving base, which excludes nothing, so the same drain pulls it again —
/// is blocked by the third, with one comment listing every reason,
/// including an operator's cancel.
fn a_third_budgeted_release_within_a_day_blocks_the_task_with_every_reason() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let drain = pair.run_drain();
    let reasons = [
        "rebase onto main conflicted in src/f0.rs: first",
        "rebase onto main conflicted in src/f0.rs: second",
    ];

    // An operator's cancel first: released to the backlog, and counted.
    let (cancelled, worker) = pair.running_leaf_with_worker(&drain, 1);
    cancel_leaf(&pair, &cancelled, "rebalancing hosts", false);
    assert!(worker.stopped());
    assert_eq!(pair.owner_status(&task), "backlog");

    for (attempt, reason) in reasons.iter().enumerate() {
        // A cancel suppresses its task only for the drain that admitted it;
        // later drains can retry the task while the task-wide budget persists.
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        assert_eq!(
            pair.claimed_task(&leaf),
            task,
            "the same task is pulled again"
        );
        leaf_completed(&pair, &leaf, prepared());
        let pass = fail_and_settle(&pair, &drain, &leaf, reason);
        let expected = if attempt == 0 { "backlog" } else { "blocked" };
        assert_eq!(
            pair.owner_status(&task),
            expected,
            "release {attempt}: {pass}"
        );
    }

    let owner = pair.owner_task(&task);
    let budget_comments: Vec<&Value> = owner["comments"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|comment| {
            comment
                .to_string()
                .contains("released this claim 2 times within 24h")
        })
        .collect();
    assert_eq!(budget_comments.len(), 1, "{owner:#}");
    let comment = budget_comments[0].to_string();
    for reason in reasons {
        assert!(
            comment.contains(reason),
            "every reason is listed: {comment}"
        );
    }
    assert!(
        comment.contains("rebalancing hosts"),
        "the operator cancel is counted: {comment}"
    );
    let phases: Vec<String> = pair
        .owner_claims()
        .iter()
        .map(|claim| claim["claim"]["phase"].as_str().unwrap().to_string())
        .collect();
    let count = |wanted: &str| phases.iter().filter(|phase| *phase == wanted).count();
    assert_eq!((count("revoked"), count("failed")), (2, 1), "{phases:?}");
}

/// [ORB-14260] A claimed PR leaf whose committed candidate could not be
/// synchronized onto a base that moved under it releases its claim as a
/// `base_conflict`, keeping the candidate's branch and head rather than
/// blocking the task. The task's next claim carries that candidate into its
/// leaf, whose `resume_candidate` step continues it; a spec change retires
/// it, and the claim after implements fresh.
fn a_base_conflict_keeps_the_candidate_and_the_next_claim_resumes_it() {
    let ctx = Claimed::completed(&[None], prepared());
    let pass = ctx.fail_settle(
        "sync_base: rebase onto origin/main conflicted in src/f0.rs; conflict recovery could \
         not resolve it",
    );
    assert_eq!(ctx.status(), "backlog", "{pass}");
    let failure = &ctx.settlement()["Release"]["failure"];
    assert_eq!(failure["class"], "base_conflict", "{failure}");
    let candidate = &failure["candidate"];
    assert_candidate(candidate, Some("sync_base"), None, None, "base conflict");
    assert_eq!(candidate["source_run_id"], ctx.leaf.as_str(), "{candidate}");
    assert!(
        candidate.get("published").is_none(),
        "never pushed: {candidate}"
    );
    assert!(
        comments_of(&ctx.pair.owner_task(&ctx.task)).contains(BRANCH),
        "the release names the kept candidate: {}",
        ctx.pair.owner_task(&ctx.task)
    );
    assert_calm(&ctx.pair, &ctx.drain, "base conflict");

    let next = assert_pull_resumes(&ctx.pair, &ctx.drain, &ctx.task, "base conflict");
    let input = ctx
        .pair
        .follower_jobs
        .get_job_run(&next)
        .unwrap()
        .and_then(|run| run.input)
        .expect("leaf input");
    assert_eq!(input["resume_candidate"]["head_sha"], HEAD, "{input}");
    assert_eq!(
        input["resume_candidate"]["source_run_id"],
        ctx.leaf.as_str()
    );

    // The task's spec changes while its candidate waits: the candidate no
    // longer answers it.
    fail_and_settle(
        &ctx.pair,
        &ctx.drain,
        &next,
        "[transient_failure] the network dropped",
    );
    orbit_core::adapter::tool_execution::run_tool(
        &ctx.pair.wire.owner,
        "orbit.task.update",
        json!({"id": ctx.task, "description": "A different change than the candidate made."}),
    )
    .expect("change the task's spec");
    // A new drain: this one's window may have excluded the crew the
    // transient release ran on.
    let fresh = ctx.pair.running_leaf(&ctx.pair.run_drain(), 1);
    assert_eq!(ctx.pair.claimed_task(&fresh), ctx.task);
    assert_eq!(
        kept_candidate(&ctx.pair, &fresh),
        None,
        "a spec change retires the kept candidate"
    );
}

/// An operator's `orbit task update --discard-candidate` retires a kept
/// candidate: the task's next claim implements fresh.
fn a_discarded_candidate_is_not_resumed() {
    let ctx = Claimed::completed(&[None], prepared());
    ctx.fail_settle("rebase onto main conflicted in src/f0.rs");
    assert_eq!(ctx.status(), "backlog");

    task::update_task_with_identity(
        &ctx.pair.wire.owner,
        &ctx.task,
        orbit_core::app::task::TaskUpdateParams {
            discard_candidate: true,
            ..Default::default()
        },
        None,
        None,
    )
    .expect("discard the candidate");
    let next = ctx.pair.running_leaf(&ctx.drain, 1);
    assert_eq!(ctx.pair.claimed_task(&next), ctx.task);
    assert_eq!(
        kept_candidate(&ctx.pair, &next),
        None,
        "a discarded candidate is not resumed"
    );
}

#[track_caller]
fn assert_owner_route_release(ctx: &Claimed, message: &str, code: &StepFailureCode) {
    ctx.pair.leaf_fails_with_code(&ctx.leaf, message, code);
    ctx.settle();
    let failure = &ctx.settlement()["Release"]["failure"];
    assert_eq!(failure["class"], "owner_route", "{failure}");
    assert_eq!(ctx.status(), "blocked");
}

/// [ORB-14257] A worker step whose call to the owner never reached it fails
/// typed as an owner-route failure. Its `owner_route` release evidence
/// holds the task for an operator without blaming the candidate.
fn a_lost_owner_route_fails_the_step_as_owner_route() {
    let ctx = Claimed::sol();
    let bound = ctx.bound(Arc::new(Unreachable));

    let error = orbit_core::adapter::tool_execution::run_tool(
        &bound,
        "orbit.task.show",
        json!({"id": ctx.task}),
    )
    .expect_err("the owner is unreachable");
    assert!(
        matches!(error, OrbitError::UnreachableDestination(_)),
        "the variant is kept: {error:?}"
    );
    let message = error.to_string();
    assert!(
        !message.contains("[owner_route_unavailable]"),
        "no bracketed marker is stamped into new messages: {message}"
    );
    let code = error
        .step_failure_code()
        .expect("a typed step-failure code");
    assert_eq!(code, StepFailureCode::OwnerRouteUnavailable, "{message}");
    assert_eq!(
        ClaimFailureClass::of_step_failure_code(Some(&code), Some(&message)),
        Some(ClaimFailureClass::OwnerRoute),
        "{message}"
    );
    assert_owner_route_release(&ctx, &message, &code);
}

/// Envelope loading goes through the same owner route: a claimed runtime
/// whose owner is unreachable while `task_context_for_agent_input` loads the
/// task fails typed as owner-route through the real `Run` adapter,
/// not as an untyped CLI invocation failure, and settles as `owner_route`
/// without blaming the candidate. A non-owner load failure keeps the
/// existing untyped diagnostic.
fn a_lost_owner_route_during_envelope_loading_fails_as_owner_route() {
    struct Broken;
    impl OwnerCoordinator for Broken {
        fn call(&self, _: &str, _: Value, _: ToolSessionContext) -> Result<Value, OrbitError> {
            Err(OrbitError::InvalidInput("owner store unavailable".into()))
        }
    }
    let ctx = Claimed::sol();
    let bound = ctx.bound(Arc::new(Unreachable));

    let error = Dispatch::task_context_for_agent_input(
        &orbit_core::test_support::EngineHost::new(&bound),
        &ctx.leaf,
        "implement_one",
        &json!({"task_id": ctx.task}),
    )
    .expect_err("the owner is unreachable during envelope loading");
    assert!(
        matches!(error, DispatchError::OwnerRouteUnavailable { .. }),
        "envelope loading retains owner-route typing: {error:?}"
    );
    let code = error
        .step_failure_code()
        .expect("a typed step-failure code");
    assert_eq!(code, StepFailureCode::OwnerRouteUnavailable);
    assert_eq!(
        error.failure_code(),
        orbit_types::workflow::OWNER_ROUTE_UNAVAILABLE_ERROR_CODE
    );
    let message = error.to_string();
    assert!(
        message.contains(&format!("load task `{}`", ctx.task))
            && message.contains("Connection timed out")
            && !message.contains("[owner_route_unavailable]"),
        "the diagnostic is preserved without a stamped marker: {message}"
    );

    let broken = ctx.bound(Arc::new(Broken));
    let untyped = Dispatch::task_context_for_agent_input(
        &orbit_core::test_support::EngineHost::new(&broken),
        &ctx.leaf,
        "implement_one",
        &json!({"task_id": ctx.task}),
    )
    .expect_err("a non-owner load failure still fails the envelope");
    assert!(
        matches!(untyped, DispatchError::CliInvocationFailed(_)),
        "non-owner failures keep the untyped diagnostic: {untyped:?}"
    );
    assert_eq!(untyped.step_failure_code(), None, "{untyped}");
    assert_owner_route_release(&ctx, &message, &code);
}

/// [ORB-15088] An owner that times out waiting on a task lock answers
/// `lock_busy`. A bound worker's owner read — the task load behind every agent
/// envelope, a final recovery's included — retries it a bounded number of
/// times before failing; a step it still fails settles as `transient`, never
/// as a base conflict, even when the leaf stopped synchronizing its committed
/// candidate onto the base.
#[test]
fn an_owner_lock_timeout_is_retried_and_never_settles_as_a_base_conflict() {
    if !isolated(
        module_path!(),
        "an_owner_lock_timeout_is_retried_and_never_settles_as_a_base_conflict",
    ) {
        return;
    }
    /// Answers `busy` calls with the owner's lock timeout, then forwards.
    struct BusyOwner {
        owner: super::claimed_review::ToOwner,
        busy: AtomicUsize,
        calls: AtomicUsize,
    }
    impl OwnerCoordinator for BusyOwner {
        fn call(
            &self,
            name: &str,
            input: Value,
            session: ToolSessionContext,
        ) -> Result<Value, OrbitError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let busy = self.busy.load(Ordering::SeqCst);
            if busy > 0 {
                self.busy.store(busy - 1, Ordering::SeqCst);
                let message = "owner: timed out after 30000ms acquiring task commit boundary: \
                               recovery at crates/orbit-store/src/task.rs:1 lock \
                               '/state/tasks/workspaces/ws/.task-commit.lock'";
                return Err(OrbitError::RemoteTool {
                    code: orbit_common::LOCK_BUSY_ERROR_CODE.into(),
                    message: message.into(),
                    payload: json!({"code": orbit_common::LOCK_BUSY_ERROR_CODE, "message": message}),
                });
            }
            self.owner.call(name, input, session)
        }
    }

    let ctx = Claimed::sol();
    let owner = Arc::new(BusyOwner {
        owner: super::claimed_review::ToOwner(ctx.pair.wire.owner.clone()),
        busy: AtomicUsize::new(2),
        calls: AtomicUsize::new(0),
    });
    let bound = ctx.bound(owner.clone());
    let retried_read = || {
        orbit_core::test_support::with_owner_read_retry_wait(
            |_| std::thread::sleep(Duration::from_millis(1)),
            || task::get_task(bound.stored(), &ctx.task),
        )
    };

    // Two busy answers are retried through: the envelope's task load succeeds.
    assert_eq!(
        retried_read().expect("retried past the busy owner").id,
        ctx.task
    );
    assert_eq!(
        owner.calls.load(Ordering::SeqCst),
        3,
        "two retries, then the read"
    );

    // A lock that stays held exhausts the bounded retries.
    owner.calls.store(0, Ordering::SeqCst);
    owner.busy.store(usize::MAX, Ordering::SeqCst);
    let error = retried_read().expect_err("the owner stays busy");
    assert_eq!(
        owner.calls.load(Ordering::SeqCst),
        3,
        "the retries are bounded"
    );
    assert!(error.is_lock_busy(), "the code is kept: {error:?}");
    let message = error.to_string();
    assert_eq!(
        ClaimFailureClass::of_step_failure(None, Some(&message)),
        Some(ClaimFailureClass::Transient),
        "{message}"
    );

    // The leaf stopped at synchronizing its committed candidate, where an
    // untyped failure settles as a base conflict.
    leaf_completed(&ctx.pair, &ctx.leaf, prepared());
    ctx.fail_settle(&message);
    assert_eq!(ctx.settlement()["Release"]["failure"]["class"], "transient");
    assert_eq!(ctx.status(), "backlog");
}

/// [ORB-14695] A claimed leaf whose provider account hit its usage limit
/// releases the claim as a `provider` failure without spending the task's
/// release budget: three in a day leave the task in the backlog, where the
/// third release of any other kind blocks it. [ORB-14697] The release itself
/// excludes no crew: the follower's provider-limit store holds the reading
/// that does, and only until it lapses (`provider_limit/gate.rs`).
fn a_provider_limit_releases_the_claim_outside_the_release_budget() {
    let config = format!("[workflow]\ndefault_crew = \"sol\"\n\n{CODEX_CREWS}\n{CLAUDE_OPUS}");
    let pair = Pair::with_configs(&config, &config, &[Some("sol")]);
    let task = pair.tasks[0].clone();
    let limit = "[provider_limit] provider=codex resets_at=2026-10-09T22:42:00Z cli subprocess \
         exited with code 1: codex provider reported a usage limit: You've hit your usage limit. \
         Upgrade to Pro or try again at 3:42 PM.";
    for release_index in 1..=3 {
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        assert_eq!(
            pair.claimed_task(&leaf),
            task,
            "release {release_index}: pulled again"
        );
        let pass = fail_and_settle(&pair, &drain, &leaf, limit);
        assert_eq!(
            pair.owner_status(&task),
            "backlog",
            "release {release_index}: {pass}"
        );

        let failure = &settlement_of(&pair, &leaf)["Release"]["failure"];
        assert_eq!(failure["class"], "provider", "{failure}");
        assert_eq!(failure["provider_limit"], true, "{failure}");
        assert!(
            failure["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("You've hit your usage limit")
                    && !reason.contains("[provider_limit]")),
            "the reason quotes the provider without Orbit's marker: {failure}"
        );

        let excluded = window(&pair, &drain).excluded;
        assert!(
            excluded.is_empty(),
            "release {release_index}: a limit release excludes no crew for the window: {excluded:?}"
        );
    }

    let owner = pair.owner_task(&task);
    assert!(
        !comments_of(&owner).contains("released this claim 2 times"),
        "no release budget was spent: {owner:#}"
    );
    assert!(
        pair.owner_claims()
            .iter()
            .all(|claim| claim["claim"]["phase"] == "revoked"),
        "every claim was released, none failed: {:#?}",
        pair.owner_claims()
    );
}

/// [ORB-15573] A claimed leaf whose provider's content policy refused the
/// task did not judge the work. Its claim releases as a `provider` failure
/// marked as a refusal, which excludes no crew from the drain's window: the
/// provider works on this host. The owner instead returns the task to the
/// backlog under a provider hold excluding every crew of the refusing
/// provider, with the refusal in its history. Its next admission draws a
/// crew of another provider; a follower that would run it as a held crew is
/// refused it with the hold as the reason, and an owner with no other
/// provider defers it with the same reason instead of looping.
#[test]
fn a_provider_refusal_releases_the_claim_under_an_owner_provider_hold() {
    if !isolated(
        module_path!(),
        "a_provider_refusal_releases_the_claim_under_an_owner_provider_hold",
    ) {
        return;
    }
    let mixed = format!("[workflow]\ndefault_crew = \"opus\"\n\n{CODEX_CREWS}\n{CLAUDE_OPUS}");
    let codex_only = format!("[workflow]\ndefault_crew = \"sol\"\n\n{CODEX_CREWS}");
    let refusal = "[provider_refusal] provider=codex cli subprocess exited with code 1: codex \
         provider refused the request: This content was flagged for possible cybersecurity risk.";
    for (config, another_provider) in [(mixed.as_str(), true), (codex_only.as_str(), false)] {
        let pair = Pair::with_configs(config, config, &[Some("sol")]);
        let task = pair.tasks[0].clone();
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        let pass = fail_and_settle(&pair, &drain, &leaf, refusal);
        assert_eq!(pair.owner_status(&task), "backlog", "not blocked: {pass}");

        let release = &settlement_of(&pair, &leaf)["Release"];
        assert_eq!(release["failure"]["class"], "provider", "{release}");
        assert_eq!(release["failure"]["provider_refusal"], true, "{release}");
        assert!(
            release["provider_unavailable"].is_null(),
            "a refusal is no unavailability: {release}"
        );
        assert_eq!(
            sol_exclusion(&pair, &drain),
            None,
            "the provider works here, so the window keeps the crew"
        );

        let history = task::get_task_history(pair.wire.owner.stored(), &task).unwrap();
        let entry = history.last().expect("history");
        assert_eq!(entry.event, PROVIDER_FAILURE_HOLD_EVENT, "{entry:?}");
        assert_eq!(entry.to_status, Some(TaskStatus::Backlog), "{entry:?}");
        let note = entry.note.as_deref().unwrap_or_default();
        assert!(
            note.contains("flagged for possible cybersecurity risk"),
            "the history carries the refusal: {note}"
        );
        let hold = ProviderFailureHold::from_text(note).expect("the note carries the hold");
        assert_eq!(
            (hold.class, hold.provider.as_deref(), hold.run_id.as_str()),
            (ProviderFailureClass::Refusal, Some("codex"), leaf.as_str())
        );
        assert!(
            hold.excludes("sol") && hold.excludes("luna") && !hold.excludes("opus"),
            "every Codex crew: {hold:?}"
        );

        // A follower drain that would run the task as `sol` is refused it.
        let pulled = replay_pull(&pair, "after-the-refusal", true);
        assert!(pulled["receipt"]["claim"].is_null(), "{pulled:#}");
        let deferred = held_entry(&pulled, "deferred_conflicts", &task)
            .unwrap_or_else(|| panic!("the hold keeps the task from `sol`: {pulled:#}"));
        assert!(
            deferred["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("provider hold") && reason.contains(&leaf)),
            "{deferred}"
        );

        // The owner's own admission draws another provider, or waits.
        let backlog = run_det(&pair.wire.owner, "list_backlog_tasks", &json!({}));
        let admitted = backlog["task_ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == task.as_str()));
        assert_eq!(admitted, another_provider, "{backlog:#}");
        if !another_provider {
            let excluded = backlog["excluded"]
                .as_array()
                .and_then(|list| list.iter().find(|item| item["id"] == task.as_str()))
                .unwrap_or_else(|| panic!("the task waits out the hold: {backlog:#}"));
            assert_eq!(excluded["reason"], "provider_backoff", "{excluded}");
            assert!(
                excluded["detail"].as_str().is_some_and(|detail| detail
                    .contains("provider_refusal")
                    && detail.contains(&leaf)),
                "the deferral names the refusal and its run: {excluded}"
            );
        }
    }
}

fn init_origin_and_worktree_job(pair: &Pair) -> PathBuf {
    let origin = pair._root.path().join("origin.git");
    let origin_str = origin.to_str().unwrap();
    git(pair._root.path(), &["init", "--bare", "-q", origin_str]);
    std::fs::write(pair.follower_repo.join(".gitignore"), ".orbit/\n").unwrap();
    std::fs::write(pair.follower_repo.join("base.txt"), "v1\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Orbit Test"],
        &["config", "user.email", "orbit-test@example.invalid"],
        &["add", ".gitignore", "base.txt"],
        &["commit", "-q", "-m", "base v1"],
        &["remote", "add", "origin", origin_str],
        &["push", "-q", "-u", "origin", "main"],
    ] {
        git(&pair.follower_repo, args);
    }

    orbit_core::bootstrap::init::init_workspace_at_root(
        &orbit_common::Env::capture(),
        &pair.follower.base().global_root(),
        orbit_core::bootstrap::init::InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("deploy shipped activities");
    let jobs_dir = pair.follower.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::write(
        jobs_dir.join("task_claimed_pr_pipeline.yaml"),
        WORKTREE_JOB_YAML,
    )
    .unwrap();
    origin
}

fn launch_pending_leaf(pair: &Pair, drain: &str) -> (String, String, Run) {
    let leaf = pair.queued_leaf(drain, 1);
    for mutation in [
        LocalPullMutation::Bound,
        LocalPullMutation::LaunchIntent,
        LocalPullMutation::Launched,
    ] {
        pair.advance(&leaf, mutation);
    }
    let task = pair.claimed_task(&leaf);
    let bound = bound_to(
        &pair.follower,
        pair,
        &leaf,
        Arc::new(super::claimed_review::ToOwner(pair.wire.owner.clone())),
    );
    (leaf, task, bound)
}

fn seed_worktree(pair: &Pair, drain: &str, ctx: &str) -> (String, String, Run, Value) {
    let (leaf, task, bound) = launch_pending_leaf(pair, drain);
    let input = json!({
        "run_id": leaf,
        "task_ids": [task],
        "base": "main",
        "base_sync": "remote",
        "dependency_delivery": "ignore",
    });
    let seeded = det_action(&bound, "worktree_setup", &input)
        .unwrap_or_else(|error| panic!("{ctx}: {error:?}"));
    (leaf, task, bound, seeded)
}

/// Native metadata denial is a host failure all the way to the owner; the
/// worker must preserve retained work and the sandbox's separate restrictions.
#[cfg(unix)]
#[test]
fn native_metadata_denial_releases_claim_as_environment() {
    use std::os::unix::fs::PermissionsExt;

    if !isolated(
        module_path!(),
        "native_metadata_denial_releases_claim_as_environment",
    ) {
        return;
    }
    let pair = Pair::with_crews(&[Some("sol"), Some("sol")]);
    init_origin_and_worktree_job(&pair);
    let drain = pair.run_drain();
    let (leaf, task, bound, seeded) = seed_worktree(&pair, &drain, "seed retained checkout");
    let checkout = PathBuf::from(seeded["workspace_path"].as_str().unwrap());
    let git_dir = PathBuf::from(git(&checkout, &["rev-parse", "--absolute-git-dir"]).trim());
    let candidate = checkout.join("candidate.txt");
    std::fs::write(&candidate, "retained candidate\n").unwrap();
    let head = git_head(&checkout, "HEAD");
    let input = json!({
        "run_id": leaf, "task_ids": [task], "base": "main",
        "base_sync": "remote", "dependency_delivery": "ignore"
    });
    det_action(&bound, "worktree_setup", &input).expect("writable metadata proceeds");
    let original = std::fs::metadata(&git_dir).unwrap().permissions();
    std::fs::set_permissions(&git_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let probe = git_dir.join("rebase-merge");
    let denied = match std::fs::create_dir(&probe) {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => error,
        Ok(()) => {
            let cleanup = std::fs::remove_dir(&probe);
            let restore = std::fs::set_permissions(&git_dir, original);
            cleanup.expect("remove metadata capability probe");
            restore.expect("restore Git metadata permissions after capability probe");
            #[allow(
                clippy::print_stderr,
                reason = "the CI gate must see when this host skips the denial case"
            )]
            {
                eprintln!(
                    "SKIP: native Git metadata denial requires no effective DAC override (CAP_DAC_OVERRIDE)"
                );
            }
            return;
        }
        Err(error) => {
            std::fs::set_permissions(&git_dir, original)
                .expect("restore Git metadata permissions after failed capability probe");
            panic!("probe native Git metadata write denial: {error}");
        }
    };
    let result = orbit_core::app::run::execute_pipeline_run_worker(&bound, &leaf);
    std::fs::set_permissions(&git_dir, original).unwrap();
    assert_eq!(denied.kind(), std::io::ErrorKind::PermissionDenied);
    result.expect_err("metadata denial stops worker setup");
    let run = orbit_core::app::run::show_job_run(&pair.follower, &leaf).unwrap();
    let step = run.steps.last().unwrap();
    assert_eq!(
        step.typed_failure_code(),
        Some(StepFailureCode::WorktreeMetadataUnavailable)
    );
    let diagnostic = step.error_message.as_deref().unwrap();
    for text in [
        git_dir.to_str().unwrap(),
        "restore write access",
        "Git metadata restrictions are separate",
    ] {
        assert!(diagnostic.contains(text), "missing {text}: {diagnostic}");
    }
    assert_eq!(git_head(&checkout, "HEAD"), head);
    assert_eq!(
        std::fs::read_to_string(&candidate).unwrap(),
        "retained candidate\n"
    );
    settle_only(&pair, &drain);
    let settlement = settlement_of(&pair, &leaf);
    assert_eq!(
        settlement["Release"]["failure"]["class"], "environment",
        "{settlement}"
    );
    let reason = settlement["Release"]["failure"]["reason"].as_str().unwrap();
    assert!(reason.contains(git_dir.to_str().unwrap()), "{reason}");
    assert!(reason.contains("restore write access"), "{reason}");
    assert_eq!(pair.owner_status(&task), "blocked");
    assert_eq!(pair.owner_claim_for_leaf(&leaf)["claim"]["phase"], "failed");
}

/// [ORB-26784] A claimed delivery leaf whose `worktree_setup` refuses a
/// retained branch with unexplained history holds as `delivery_stale_branch`,
/// leaves the branch and checkout untouched, settles for operator inspection
/// without suppressing the drain's host or crew, and is excluded from failure
/// accounting (`delivery_hold`). A valid matching branch still proceeds on the
/// same drain, and an unrelated setup failure remains a counted failure.
#[test]
fn a_stale_branch_setup_refusal_holds_and_settles_outside_failure_accounting() {
    if !isolated(
        module_path!(),
        "a_stale_branch_setup_refusal_holds_and_settles_outside_failure_accounting",
    ) {
        return;
    }
    let pair = Pair::with_crews(&[Some("sol"), Some("sol"), Some("sol")]);
    let origin = init_origin_and_worktree_job(&pair);
    let drain = pair.run_drain();
    let assert_task_acct = |task: &str, outcome: &str, counts: bool, reason: &str| {
        let items = settlements(&pair);
        let row = items
            .iter()
            .find(|row| row.task_id == task)
            .unwrap_or_else(|| panic!("settled leaf for {task}"));
        assert_acct(row, outcome, counts, reason, task);
    };
    let run_worker =
        |bound: &Run, leaf: &str| orbit_core::app::run::execute_pipeline_run_worker(bound, leaf);

    // 1. Stale retained branch: leaf holds with `delivery_stale_branch`, keeps
    //    branch and worktree untouched, blocks owner task for operator
    //    inspection without suppressing host/crew, and settles as `delivery_hold`.
    let (leaf_stale, task_stale, bound_stale, seeded) =
        seed_worktree(&pair, &drain, "seed retained worktree at base v1");
    let stale_checkout = PathBuf::from(seeded["workspace_path"].as_str().unwrap());
    let stale_branch = seeded["head_ref"].as_str().unwrap().to_string();
    let retained_tip = commit_file(
        &stale_checkout,
        "candidate.txt",
        "inspect me\n",
        "retained candidate",
    );

    let base_v2 = commit_file(&pair.follower_repo, "base.txt", "v2\n", "base v2");
    git(&pair.follower_repo, &["push", "-q", "origin", "main"]);

    let err = run_worker(&bound_stale, &leaf_stale).expect_err("stale branch refuses setup");
    assert!(
        matches!(
            err,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::StaleBranch,
                ..
            }
        ),
        "expected typed StaleBranch delivery refusal: {err:?}"
    );
    assert_eq!(pair.run_state(&leaf_stale), JobRunState::Held);
    let run = orbit_core::app::run::show_job_run(&pair.follower, &leaf_stale).unwrap();
    let step = run.steps.last().expect("diagnostic step");
    assert_eq!(
        step.error_code.as_deref(),
        Some(DeliveryRefusal::StaleBranch.error_code()),
        "{step:?}"
    );
    let step_msg = step.error_message.as_deref().unwrap_or_default();
    for needle in [
        "worktree setup refusing stale branch",
        &stale_branch,
        &retained_tip,
        &base_v2,
        "untouched",
    ] {
        assert!(
            step_msg.contains(needle),
            "step diagnostic missing {needle}: {step_msg}"
        );
    }
    assert_eq!(
        git_head(&stale_checkout, "HEAD"),
        retained_tip,
        "retained worktree HEAD stays untouched"
    );
    assert_eq!(
        git_head(&pair.follower_repo, &format!("refs/heads/{stale_branch}")),
        retained_tip,
        "retained branch tip stays untouched"
    );
    assert_eq!(
        std::fs::read_to_string(stale_checkout.join("candidate.txt")).unwrap(),
        "inspect me\n",
        "retained candidate file stays untouched"
    );

    settle_only(&pair, &drain);
    assert_eq!(pair.owner_status(&task_stale), "blocked");
    assert_eq!(
        pair.owner_claim_for_leaf(&leaf_stale)["claim"]["phase"],
        "failed"
    );
    let settlement = settlement_of(&pair, &leaf_stale);
    assert_eq!(
        settlement["Release"]["failure"]["class"], "environment",
        "{settlement}"
    );
    assert_no_blocked_recovery(&pair, "stale-branch hold must not spawn blocked recovery");
    let task_comments = comments_of(&pair.owner_task(&task_stale));
    for needle in [
        "worktree setup refusing stale branch",
        stale_branch.as_str(),
        "Inspect the leftover",
    ] {
        assert!(
            task_comments.contains(needle),
            "owner task missing inspection evidence {needle}: {task_comments}"
        );
    }
    assert_task_acct(&task_stale, "delivery_hold", false, "delivery_stale_branch");
    assert_calm(&pair, &drain, "task-local stale branch");

    // 2. Valid matching branch on the same drain still proceeds.
    let (leaf_valid, _, bound_valid, valid_seeded) =
        seed_worktree(&pair, &drain, "seed matching branch at base v2");
    assert_eq!(valid_seeded["base_sha"], base_v2);
    run_worker(&bound_valid, &leaf_valid).expect("matching branch proceeds through worker setup");
    assert_eq!(pair.run_state(&leaf_valid), JobRunState::Success);
    let valid_state = orbit_core::app::run::read_run_state(pair.follower.stored(), &leaf_valid)
        .unwrap()
        .unwrap();
    assert_eq!(
        valid_state.pipeline["worktree"]["base_sha"], base_v2,
        "{valid_state:?}"
    );
    assert_eq!(
        valid_state.pipeline["worktree"]["head_ref"], valid_seeded["head_ref"],
        "{valid_state:?}"
    );
    settle_only(&pair, &drain);

    // 3. Unrelated setup failure remains a counted failure.
    git(&origin, &["update-ref", "-d", "refs/heads/main"]);
    let (leaf_fail, task_fail, bound_fail) = launch_pending_leaf(&pair, &drain);
    let _ = run_worker(&bound_fail, &leaf_fail).expect_err("missing base ref fails setup");
    assert_eq!(pair.run_state(&leaf_fail), JobRunState::Failed);
    settle_only(&pair, &drain);
    assert_eq!(pair.owner_status(&task_fail), "blocked");
    assert_task_acct(&task_fail, "failure", true, "candidate_failure");
}

/// A changed tagged claim holds at the real commit step and settles separately
/// from failures, keeping its worktree intact for operator correction.
#[test]
fn changed_no_diff_claim_holds_at_commit() {
    if !isolated(module_path!(), "changed_no_diff_claim_holds_at_commit") {
        return;
    }
    let pair = Pair::with_crews(&[Some("sol")]);
    init_origin_and_worktree_job(&pair);
    let task = pair.tasks[0].clone();
    task::update_task_as_human(
        &pair.wire.owner,
        &task,
        task::TaskUpdateParams {
            tags: Some(vec!["no-diff-expected".into()]),
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
    let job = pair
        .follower
        .base()
        .global_root()
        .join("resources/jobs/task_claimed_pr_pipeline.yaml");
    std::fs::write(
        job,
        format!("{WORKTREE_JOB_YAML}{}", concat!(
            "    - id: commit\n      target: activity:git_commit\n      default_input:\n",
            "        job_run_id: \"{{ steps.worktree.output.job_run_id }}\"\n        scope: all\n",
            "        workspace_path: \"{{ steps.worktree.output.workspace_path }}\"\n",
            "        base_ref: \"{{ steps.worktree.output.base_ref }}\"\n",
            "        base_sha: \"{{ steps.worktree.output.base_sha }}\"\n",
        )),
    )
    .unwrap();
    let drain = pair.run_drain();
    let (leaf, _, bound, seeded) = seed_worktree(&pair, &drain, "seed commit fixture");
    let checkout = PathBuf::from(seeded["workspace_path"].as_str().unwrap());
    let head = git_head(&checkout, "HEAD");
    std::fs::write(checkout.join("base.txt"), "retained change\n").unwrap();
    let bound = orbit_core::test_support::with_runtime_env(bound, orbit_common::Env::capture());
    let error = orbit_core::app::run::execute_pipeline_run_worker(&bound, &leaf)
        .expect_err("changed tagged claim holds");
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::NoDiffExpectedChanged,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(pair.run_state(&leaf), JobRunState::Held);
    assert_eq!(git_head(&checkout, "HEAD"), head);
    assert!(git(&checkout, &["diff", "--cached", "--name-only"]).is_empty());
    assert_eq!(
        std::fs::read_to_string(checkout.join("base.txt")).unwrap(),
        "retained change\n"
    );
    settle_only(&pair, &drain);
    let row = settlements(&pair)
        .into_iter()
        .find(|row| row.task_id == task)
        .unwrap();
    assert_acct(
        &row,
        "delivery_hold",
        false,
        "no_diff_expected_changed",
        &task,
    );
    assert_calm(&pair, &drain, "tag mismatch");
}

/// An independent commit-step error remains a counted candidate failure.
#[test]
fn unrelated_commit_error_is_a_failure() {
    if !isolated(module_path!(), "unrelated_commit_error_is_a_failure") {
        return;
    }
    let pair = Pair::with_crews(&[Some("sol")]);
    init_origin_and_worktree_job(&pair);
    let job = pair
        .follower
        .base()
        .global_root()
        .join("resources/jobs/task_claimed_pr_pipeline.yaml");
    std::fs::write(
        job,
        format!(
            "{WORKTREE_JOB_YAML}{}",
            concat!(
                "    - id: commit\n      target: activity:git_commit\n      default_input:\n",
                "        workspace_path: /nonexistent-orbit-commit-fixture\n",
            )
        ),
    )
    .unwrap();
    let drain = pair.run_drain();
    let (leaf, task, bound, _) = seed_worktree(&pair, &drain, "seed failed commit fixture");
    let error = orbit_core::app::run::execute_pipeline_run_worker(&bound, &leaf)
        .expect_err("commit must fail");
    assert!(
        !matches!(error, OrbitError::DeliveryRefused { .. }),
        "{error:?}"
    );
    assert_eq!(pair.run_state(&leaf), JobRunState::Failed);
    settle_only(&pair, &drain);
    let row = settlements(&pair)
        .into_iter()
        .find(|row| row.task_id == task)
        .unwrap();
    assert_acct(&row, "failure", true, "candidate_failure", &task);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    handoff_fetch_timeout_releases_the_owner_but_missing_ref_still_blocks_scenarios,
    handoff_fetch_timeout_releases_the_owner_but_missing_ref_still_blocks,
    crew_failures_release_the_claim_and_exclude_the_crew_for_the_window,
    a_codex_quota_failure_releases_the_claim_and_excludes_the_crew,
    an_upgrade_refused_agent_releases_the_claim_and_the_next_claim_resumes_it,
    an_upgrade_quiesced_leaf_settles_outside_the_failure_count,
    the_owner_lists_a_follower_leaf_release_with_its_evidence_class,
    the_owner_hydrates_a_legacy_leaf_settlement_from_its_follower_once,
    hydration_observes_stored_runs_without_reconciliation,
    hydration_continuation_visits_every_selected_claim_at_limit_one,
    a_settlement_naming_another_leaf_run_records_no_evidence,
    host_failures_hold_the_task_and_suppress_the_host_for_the_window,
    a_baseline_red_failure_releases_the_claim_without_excluding_the_crew
);

crate::scenario_table!(
    a_forge_held_leaf_releases_the_claim_naming_its_head_and_keeps_the_crew_scenarios,
    a_forge_held_leaf_releases_the_claim_naming_its_head_and_keeps_the_crew,
    a_persisted_forge_hold_outranks_the_hold_in_a_held_message,
    a_candidate_failure_still_blocks_the_task,
    a_pending_decision_flag_on_a_release_stays_a_failure,
    a_failed_leaf_names_its_cause_in_owner_history,
    cancelling_a_launched_claimed_leaf_returns_its_task_to_backlog_with_the_reason,
    cancelling_a_launched_claimed_leaf_with_block_blocks_its_task,
    a_third_budgeted_release_within_a_day_blocks_the_task_with_every_reason,
    a_base_conflict_keeps_the_candidate_and_the_next_claim_resumes_it,
    a_discarded_candidate_is_not_resumed,
    a_lost_owner_route_fails_the_step_as_owner_route,
    a_lost_owner_route_during_envelope_loading_fails_as_owner_route,
    a_provider_limit_releases_the_claim_outside_the_release_budget,
    provider_limit_settlement_accounting_uses_recorded_root,
    provider_unavailable_settlement_accounting_uses_typed_evidence,
    git_object_link_hold_releases_without_failure_and_suppresses_host,
    legacy_complete_no_diff_settlement_accounting_reads_owner_history
);
