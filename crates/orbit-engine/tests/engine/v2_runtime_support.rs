//! Shared hosts, graph setup and assertions for v2 runtime scenarios.

use super::*;

// Keep the default host capabilities together, while leaving overrides explicit.
macro_rules! default_host_parts {
    ([$($generics:tt)*] $host:ident<$arg:ident>: $capability:ident $(, $rest:ident)*) => {
        impl_test_host! { impl [$($generics)*] $capability for $host<$arg> {} }
        default_host_parts!(@generic [$($generics)*] $host<$arg>: $($rest),*);
    };
    (@generic [$($generics:tt)*] $host:ident<$arg:ident>: ) => {};
    (@generic [$($generics:tt)*] $host:ident<$arg:ident>: $capability:ident $(, $rest:ident)*) => {
        default_host_parts!([$($generics)*] $host<$arg>: $capability $(, $rest)*);
    };
    ($host:ident: $($capability:ident),+ $(,)?) => {
        $(impl_test_host! { impl $capability for $host {} })+
    };
}

pub(super) struct GraphRun {
    pub(super) host: GraphHost,
    pub(super) result: Result<JobOutcome, DispatchError>,
    pub(super) events: Vec<V2AuditEvent>,
}

impl GraphRun {
    pub(super) fn succeeded(&self) -> bool {
        matches!(&self.result, Ok(outcome) if outcome.success)
    }

    pub(super) fn outcome(&self) -> &JobOutcome {
        self.result.as_ref().expect("job ran to an outcome")
    }

    pub(super) fn loop_iteration_ends(&self) -> Vec<(u32, bool)> {
        let mut ends = Vec::new();
        for event in &self.events {
            if let V2AuditEventKind::LoopIterationEnd {
                iteration, broke, ..
            } = &event.kind
            {
                ends.push((*iteration, *broke));
            }
        }
        ends
    }

    pub(super) fn did_not_converge(&self) -> bool {
        has_event(&self.events, |kind| {
            matches!(kind, V2AuditEventKind::LoopDidNotConverge { .. })
        })
    }

    pub(super) fn step_join_outcomes(
        &self,
        step_id: &str,
        mode: &str,
    ) -> Option<Vec<(String, String)>> {
        for event in &self.events {
            if let V2AuditEventKind::StepJoin {
                step_id: id,
                mode: m,
                branch_outcomes,
            } = &event.kind
                && id == step_id
                && m == mode
            {
                let mut outcomes = Vec::new();
                for branch in branch_outcomes {
                    outcomes.push((branch.branch_id.clone(), branch.outcome.clone()));
                }
                return Some(outcomes);
            }
        }
        None
    }

    pub(super) fn fanout_dispatched(&self, step_id: &str, count: u32) -> bool {
        has_event(&self.events, |kind| {
            matches!(kind, V2AuditEventKind::FanoutDispatched { step_id: id, worker_count }
                if id == step_id && *worker_count == count)
        })
    }

    pub(super) fn fanin_joined(&self, collected: u32, failed: u32) -> bool {
        has_event(&self.events, |kind| {
            matches!(kind, V2AuditEventKind::FaninJoined { collected: c, failed: f, .. }
                if *c == collected && *f == failed)
        })
    }

    pub(super) fn step_skipped(&self, step_id: &str) -> bool {
        has_event(&self.events, |kind| {
            if let V2AuditEventKind::StepSkipped { step_id: id, .. } = kind {
                id == step_id
            } else {
                false
            }
        })
    }

    pub(super) fn has_worker_state(&self) -> bool {
        has_event(&self.events, |kind| {
            matches!(kind, V2AuditEventKind::WorkerState { .. })
        })
    }
}

/// Runs the `probe` action: sleep `sleep_ms`, then panic, fail or echo the input back.
#[derive(Default)]
pub(super) struct GraphHost {
    pub(super) calls: Mutex<Vec<Value>>,
    pub(super) checkpoints: Mutex<BTreeMap<u32, Value>>,
    pub(super) compound_outputs: Mutex<BTreeMap<u32, BTreeMap<String, Value>>>,
    pub(super) in_flight: AtomicUsize,
    pub(super) peak_in_flight: AtomicUsize,
}

impl GraphHost {
    pub(super) fn calls(&self) -> Vec<Value> {
        self.calls.lock().expect("call log").clone()
    }

    pub(super) fn labels(&self) -> Vec<String> {
        let mut labels = Vec::new();
        for input in self.calls() {
            labels.push(input["label"].as_str().unwrap_or_default().to_string());
        }
        labels
    }

    pub(super) fn peak_in_flight(&self) -> usize {
        self.peak_in_flight.load(Ordering::SeqCst)
    }
}

impl_test_host! {
    impl Dispatch for GraphHost {
        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            assert_eq!(action, "probe", "graph fixtures dispatch only `probe`");
            self.calls.lock().expect("call log").push(input.clone());
            let in_flight = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak_in_flight.fetch_max(in_flight, Ordering::SeqCst);
            let flag = |name: &str| input[name] == json!(true) || input[name] == json!("true");
            let sleep_ms = input["sleep_ms"]
                .as_u64()
                .or_else(|| input["sleep_ms"].as_str().and_then(|ms| ms.parse().ok()))
                .unwrap_or(0);
            std::thread::sleep(Duration::from_millis(sleep_ms));
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            assert!(!flag("panic"), "probe panicked for {}", input["label"]);
            if flag("fail") {
                return Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: format!("probe failed for {}", input["label"]),
                });
            }
            Ok(input.clone())
        }
    }
}

default_host_parts!(GraphHost: HostEnvironment, RuntimeHostRunSettings, RunLifecycle);

impl_test_host! {
    impl Recovery for GraphHost {
        fn checkpoint_step(
            &self,
            _run_id: &str,
            step_index: u32,
            _step_id: &str,
            output: &Value,
            compound_outputs: &BTreeMap<String, Value>,
            _: &std::collections::BTreeMap<
                String,
                orbit_types::workflow::activity_job::ScriptOutputSet,
            >,
        ) -> Result<(), DispatchError> {
            let mut compounds = self.compound_outputs.lock().unwrap();
            compounds.insert(step_index, compound_outputs.clone());
            let mut checkpoints = self.checkpoints.lock().expect("checkpoints");
            checkpoints.insert(step_index, output.clone());
            Ok(())
        }
    }
}

default_host_parts!(GraphHost: ReviewGate, RuntimeHostProcessEnvironment);

/// A host that records every action and answers with `respond`.
pub(super) struct StubHost<F: Fn(&str, &Value) -> Result<Value, DispatchError> + Send + Sync> {
    pub(super) calls: Mutex<Vec<String>>,
    pub(super) respond: F,
}

impl_test_host! {
    impl [
        <F: Fn(&str, &Value) -> Result<Value, DispatchError> + Send + Sync>
    ] Dispatch for StubHost<F> {
        fn run_deterministic(
            &self,
            action: &str,
            _: &Value,
            input: &Value,
            _: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            self.calls.lock().unwrap().push(action.to_string());
            (self.respond)(action, input)
        }
    }
}

default_host_parts!(
    [<F: Fn(&str, &Value) -> Result<Value, DispatchError> + Send + Sync>] StubHost<F>:
    HostEnvironment, RuntimeHostRunSettings, RunLifecycle, Recovery, ReviewGate,
    RuntimeHostProcessEnvironment
);

pub(super) struct ScriptedHost {
    pub(super) implement_output: Value,
    pub(super) calls: Mutex<Vec<(String, Value)>>,
}

impl ScriptedHost {
    pub(super) fn new(implement_output: Value) -> Self {
        Self {
            implement_output,
            calls: Mutex::new(Vec::new()),
        }
    }

    pub(super) fn preserve_call(&self) -> Value {
        for (action, input) in self.calls.lock().expect("call log").iter() {
            if action == "preserve_candidate" {
                return input.clone();
            }
        }
        panic!("failure activity ran")
    }

    pub(super) fn expect_actions(&self, expected: &[&str], case: &str) {
        let actions = self.actions();
        let refs: Vec<&str> = actions.iter().map(String::as_str).collect();
        assert_eq!(refs, expected, "{case}: dispatch sequence");
    }

    pub(super) fn actions(&self) -> Vec<String> {
        let mut actions = Vec::new();
        for (action, _) in self.calls.lock().expect("call log").iter() {
            actions.push(action.clone());
        }
        actions
    }
}

impl_test_host! {
    impl Dispatch for ScriptedHost {
        fn run_deterministic(
            &self,
            action: &str,
            _: &Value,
            input: &Value,
            _: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            self.calls
                .lock()
                .expect("call log")
                .push((action.to_string(), input.clone()));
            if action == "implement" {
                Ok(self.implement_output.clone())
            } else {
                Ok(json!({}))
            }
        }
    }
}

default_host_parts!(ScriptedHost: HostEnvironment, RuntimeHostRunSettings, RunLifecycle,
    Recovery, ReviewGate, RuntimeHostProcessEnvironment);

/// Reports a terminal run at the first lifecycle check after retry backoff.
pub(super) struct TerminalDuringRetryHost {
    pub(super) calls: AtomicUsize,
    pub(super) lifecycle_reads: AtomicUsize,
}

impl_test_host! {
    impl Dispatch for TerminalDuringRetryHost {
        fn run_deterministic(
            &self,
            action: &str,
            _: &Value,
            _: &Value,
            _: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(DispatchError::action_failed(action, "retryable failure"))
            } else {
                Ok(json!({}))
            }
        }
    }
}

default_host_parts!(TerminalDuringRetryHost: HostEnvironment, RuntimeHostRunSettings);

impl_test_host! {
    impl RunLifecycle for TerminalDuringRetryHost {
        fn job_run_state(
            &self,
            _: &str,
        ) -> Result<Option<JobRunState>, OrbitError> {
            let read = self.lifecycle_reads.fetch_add(1, Ordering::SeqCst);
            // The first three reads are the job, step, and pre-sleep fences;
            // terminalization is observed on the post-sleep fence.
            Ok((read >= 3).then_some(JobRunState::Failed))
        }
    }
}

default_host_parts!(TerminalDuringRetryHost: Recovery, ReviewGate, RuntimeHostProcessEnvironment);

/// Serves the stub gate steps, a reviewer that fails its first `failures`
/// dispatches like an unavailable provider, and a recovery that succeeds.
pub(super) struct ReviewerHost {
    pub(super) failures_left: Mutex<usize>,
    pub(super) calls: Mutex<Vec<&'static str>>,
    pub(super) invocations: Mutex<Vec<ReviewerInvocationRequest>>,
}

impl ReviewerHost {
    pub(super) fn failing(failures: usize) -> Self {
        Self {
            failures_left: Mutex::new(failures),
            calls: Mutex::default(),
            invocations: Mutex::default(),
        }
    }

    pub(super) fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().expect("call log").clone()
    }

    pub(super) fn invocations(&self) -> Vec<ReviewerInvocationRequest> {
        self.invocations.lock().expect("invocations").clone()
    }
}

impl_test_host! {
    impl Dispatch for ReviewerHost {
        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            _input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            match action {
                "worktree" => Ok(
                    json!({"job_run_id": "review-run", "workspace_path": "/worktrees/review-run"}),
                ),
                "review_gate_admit" => Ok(
                    json!({
                        "applies": true,
                        "decision": "admitted",
                        "first_task_id": "T-1",
                        "attempt_id": "rvw-1",
                        "lineage_key": "lineage-1",
                        "manifest_artifact": "review-manifest.json",
                        "report_artifact": "review-report.json",
                        "reviewer": {"crew": "reviewers"},
                    }),
                ),
                REVIEWER => {
                    self.calls.lock().expect("call log").push(REVIEWER);
                    let mut failures_left = self.failures_left.lock().expect("failures");
                    if *failures_left == 0 {
                        return Ok(json!({ "summary": "reviewed", "verdict": "accept" }));
                    }
                    *failures_left = failures_left.saturating_sub(1);
                    Err(DispatchError::CliInvocationFailed(
                        "provider overloaded".to_string(),
                    ))
                }
                RECOVERY => {
                    self.calls.lock().expect("call log").push(RECOVERY);
                    Ok(json!({ "recovered": true }))
                }
                other => panic!("unexpected action `{other}`"),
            }
        }
    }
}

default_host_parts!(ReviewerHost: HostEnvironment, RuntimeHostRunSettings, RunLifecycle);

impl_test_host! {
    impl Recovery for ReviewerHost {
        fn final_recovery_log_tail(&self, _run_id: &str) -> Result<Option<String>, OrbitError> {
            Ok(None)
        }
    }
}

impl_test_host! {
    impl ReviewGate for ReviewerHost {
        fn record_reviewer_invocation(
            &self,
            request: &ReviewerInvocationRequest,
        ) -> Result<Option<u64>, OrbitError> {
            self.invocations
                .lock()
                .expect("invocations")
                .push(request.clone());
            Ok(None)
        }
    }
}

default_host_parts!(ReviewerHost: RuntimeHostProcessEnvironment);

pub(crate) fn build_writer_and_sinks(
    audit_root: &std::path::Path,
    run_id: &str,
) -> (Arc<V2AuditWriter>, Arc<V2SqliteSink>, Arc<InMemorySink>) {
    let blob_dir = audit_root.join("blobs");
    let _ = std::fs::create_dir_all(&blob_dir);
    let inner = Arc::new(InMemorySink::new(blob_dir));
    let envelope = Arc::new(V2SqliteSink::for_audit_root(
        orbit_store::Store::open_in_memory().expect("open sqlite sink"),
        "ws_smoke",
        run_id,
        audit_root,
    ));
    let writer = Arc::new(
        V2AuditWriter::new(run_id, "smoke-agent", inner.clone())
            .with_envelope_sink(envelope.clone()),
    );
    (writer, envelope, inner)
}

pub(crate) fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("workspace root")
        .to_path_buf()
}

pub(super) fn join(mode: &str, n: Option<u32>) -> Value {
    match n {
        Some(n) => json!({"mode": mode, "n": n}),
        None => json!({"mode": mode}),
    }
}

/// One kind character per branch, worker or iteration: `+` succeeds, `-`
/// fails, `!` panics.
pub(super) fn probe_input(kind: char, index: usize) -> Value {
    json!({"label": format!("item-{index}"), "fail": kind == '-',
        "panic": kind == '!', "sleep_ms": 0})
}

pub(super) fn probe_step(id: &str, default_input: Value) -> Value {
    json!({"id": id, "default_input": default_input,
        "spec": {"type": "deterministic", "action": "probe", "config": {}}})
}

pub(super) fn echo_item_step(id: &str) -> Value {
    probe_step(id, json!({ "value": "{{ item }}" }))
}

pub(super) fn echo_fan_out_job() -> orbit_types::workflow::JobV2 {
    job_asset(
        json!([{"id": "scatter", "fan_in": {"join": join("all", None)},
        "fan_out": {"items": "{{ input.list }}", "max_workers": 2,
            "worker": echo_item_step("worker")}}]),
    )
}

pub(super) fn echo_loop_job() -> orbit_types::workflow::JobV2 {
    job_asset(json!([{"id": "spin", "loop": {"items": "{{ input.list }}",
            "max_iterations": 8, "steps": [echo_item_step("body")]}}]))
}

pub(super) fn fan_out_step(max_workers: u32, join: Value) -> Value {
    json!({"id": "scatter", "fan_in": {"join": join, "collect": "results"},
        "fan_out": {"items": "{{ input.items }}", "max_workers": max_workers,
            "worker": probe_step("worker", item_fields())}})
}

pub(super) fn loop_job(max_iterations: u32) -> orbit_types::workflow::JobV2 {
    let mut body = item_fields();
    body["stop"] = json!("{{ item.stop }}");
    job_asset(json!([{"id": "spin", "loop": {"items": "{{ input.items }}",
            "max_iterations": max_iterations, "break_when": "{{ steps.body.output.stop }} == true",
            "steps": [probe_step("body", body)]}}]))
}

pub(super) fn item_fields() -> Value {
    json!({"label": "{{ item.label }}", "fail": "{{ item.fail }}",
        "panic": "{{ item.panic }}", "sleep_ms": "{{ item.sleep_ms }}"})
}

/// Load steps as a job asset (JSON is valid YAML, so the loader reads it unchanged).
pub(crate) fn job_asset(steps: Value) -> orbit_types::workflow::JobV2 {
    let asset = json!({"schemaVersion": 2, "kind": "Job", "metadata": {"name": "graph_fixture"},
        "spec": {"state": "enabled", "kind": "workflow", "steps": steps}});
    load_job_asset(&asset.to_string())
        .expect("fixture job asset loads")
        .spec
}

/// A catalog mapping each name to a scripted deterministic action (`name -> action`).
pub(super) fn catalog_with(entries: &[(&str, &str)]) -> V2ActivityCatalog {
    let mut catalog = V2ActivityCatalog::new();
    for (name, action) in entries {
        catalog.insert(name.to_string(), scripted_activity(action));
    }
    catalog
}

pub(super) fn shipped_pipeline() -> orbit_types::workflow::JobV2 {
    let path = workspace_root().join("crates/orbit-core/assets/jobs/task_pr_pipeline.yaml");
    let shipped = std::fs::read_to_string(path).expect("read the shipped PR pipeline");
    load_job_asset(&shipped)
        .expect("the shipped PR pipeline loads")
        .spec
}

/// Resume state carrying every checkpointed step of `run` as succeeded.
pub(super) fn checkpoint_resume(run: &GraphRun, input: &Value) -> PipelineState {
    let mut resume = PipelineState::new("graph-run".into(), "graph_fixture".into(), input.clone());
    resume.step_outputs = run.host.checkpoints.lock().expect("checkpoints").clone();
    let compounds = run.host.compound_outputs.lock().expect("compound outputs");
    resume.compound_outputs = compounds.clone();
    for index in resume.step_outputs.keys() {
        resume.step_states.insert(*index, JobRunState::Success);
    }
    resume
}

pub(super) fn resumed_graph(
    job: &orbit_types::workflow::JobV2,
    input: &Value,
    run: &GraphRun,
) -> GraphRun {
    run_graph_job_with_resume(job, input.clone(), Some(&checkpoint_resume(run, input)))
}

/// A join gate: the block outcome and whether the following step ran.
pub(super) fn assert_join_gate(run: &GraphRun, case: &str, expect_success: bool) {
    assert_eq!(run.succeeded(), expect_success, "{case}: {:?}", run.result);
    let after_ran = run.host.labels().iter().any(|label| label == "after");
    assert_eq!(after_ran, expect_success, "{case}: next step on success");
}

pub(super) fn has_event(events: &[V2AuditEvent], pred: impl Fn(&V2AuditEventKind) -> bool) -> bool {
    events.iter().any(|event| pred(&event.kind))
}

pub(super) fn det_job(ids: &[&str]) -> orbit_types::workflow::JobV2 {
    job_asset(json!(ids
        .iter()
        .map(|id| json!({"id": id, "spec": {"type": "deterministic", "action": id, "config": {}}}))
        .collect::<Vec<_>>()))
}

pub(super) fn assert_empty_block(run: &GraphRun, case: &str, step_id: &str, success: bool) {
    assert_eq!(run.outcome().pipeline[step_id], json!([]), "{case}");
    assert_eq!(run.host.calls().len(), usize::from(success), "{case}");
}

pub(super) fn assert_no_retry_or_recovery(events: &[V2AuditEvent], case: &str) {
    assert!(
        !has_event(events, |kind| matches!(
            kind,
            V2AuditEventKind::StepRetry { .. } | V2AuditEventKind::StepRecoveryAttempted { .. }
        )),
        "{case}: no retry or step recovery: {events:?}"
    );
}

pub(super) fn run_graph_job(job: &orbit_types::workflow::JobV2, input: Value) -> GraphRun {
    run_graph_job_with_resume(job, input, None)
}

pub(super) fn run_graph_job_with_resume(
    job: &orbit_types::workflow::JobV2,
    input: Value,
    resume: Option<&PipelineState>,
) -> GraphRun {
    let host = GraphHost::default();
    let (result, events) = run_job_resume(job, input, "graph-run", &host, resume);
    GraphRun {
        host,
        result,
        events,
    }
}

/// Empty successful joins checkpoint their outputs; unsuccessful ones are re-evaluated on resume.
pub(super) fn assert_empty_join_resume(
    job: &orbit_types::workflow::JobV2,
    input: Value,
    run: &GraphRun,
    step_id: &str,
    success: bool,
) {
    let checkpoints = run.host.checkpoints.lock().expect("checkpoints");
    let checkpointed = checkpoints.contains_key(&0);
    assert_eq!(checkpointed, success, "{step_id}: join checkpoint");
    let mut resume = PipelineState::new("graph-run".into(), "graph_fixture".into(), input.clone());
    if let Some(output) = checkpoints.get(&0) {
        resume.step_outputs.insert(0, output.clone());
        resume.step_states.insert(0, JobRunState::Success);
    }
    drop(checkpoints);
    let resumed = run_graph_job_with_resume(job, input, Some(&resume));
    assert_eq!(resumed.succeeded(), success, "{step_id}: resumed outcome");
    assert_eq!(resumed.outcome().pipeline[step_id], json!([]));
    let alias_ok = step_id != "scatter" || resumed.outcome().pipeline["results"] == json!([]);
    assert!(alias_ok, "scatter resume keeps an empty results alias");
    assert_eq!(resumed.host.calls().len(), usize::from(success));
    let skipped = resumed.step_skipped(step_id);
    assert_eq!(skipped, success, "{step_id}: resume skip");
}

/// One retrying, recovering `implement` step, optionally resolved under a
/// catalog activity name (as the shipped resolver sets for
/// `target: activity:agent_implement`).
pub(super) fn run_retry_step(
    host: &ScriptedHost,
    id: &str,
    run_id: &str,
    activity: Option<&str>,
) -> JobOutcome {
    let mut job = job_asset(json!([{"id": id, "recovery_activity": "step_recovery",
        "retry": {"max_attempts": 3, "initial_backoff_ms": 1, "backoff_cap_ms": 1},
        "spec": {"type": "deterministic", "action": "implement", "config": {}}} ]));
    resolve_job_catalog_refs_for_execution(&mut job, &blocker_catalog()).expect("resolve recovery");
    if let Some(name) = activity
        && let orbit_types::workflow::activity_job::JobV2StepBody::Target(target) =
            &mut job.steps[0].body
    {
        target.activity_name = Some(name.to_string());
    }
    run_job_resume(&job, json!({}), run_id, host, None)
        .0
        .expect("the step runs to an outcome")
}

pub(super) fn blocker_catalog() -> V2ActivityCatalog {
    catalog_with(&[
        ("step_recovery", "step_recovery"),
        ("preserve_candidate", "preserve_candidate"),
        ("final_look", "final_look"),
    ])
}

pub(super) fn scripted_activity(action: &str) -> ActivityV2 {
    ActivityV2 {
        description: String::new(),
        input_schema_json: Value::Null,
        output_schema_json: Value::Null,
        fs_profile: None,
        spec: ActivityV2Spec::Deterministic(DeterministicSpec {
            action: action.to_string(),
            config: Value::Null,
        }),
    }
}

/// Run a job on a fresh audit writer; return its outcome and persisted events.
pub(super) fn run_job_resume(
    job: &orbit_types::workflow::JobV2,
    input: Value,
    run_id: &str,
    host: &impl orbit_engine::RuntimeHost,
    resume: Option<&PipelineState>,
) -> (Result<JobOutcome, DispatchError>, Vec<V2AuditEvent>) {
    let audit = tempfile::tempdir().expect("audit tempdir");
    let (writer, _, _) = build_writer_and_sinks(audit.path(), run_id);
    let outcome = execute_job_with_resume(job, input, run_id, writer.clone(), host, resume);
    let events = writer.events_snapshot().expect("persisted audit events");
    (outcome, events)
}

/// A blocker output ends the bundle: one implementer dispatch, then the
/// failure activity, with no retry, recovery, commit, or final look.
pub(super) fn run_blocker_case(
    case: &str,
    output: Value,
) -> (JobOutcome, Vec<V2AuditEvent>, ScriptedHost) {
    let host = ScriptedHost::new(output);
    let (outcome, events) = run_blocker_job(&host, json!({ "tasks": ["one", "two"] }));
    assert!(!outcome.success, "{case}: {outcome:?}");
    host.expect_actions(&["implement", "preserve_candidate"], case);
    assert_no_retry_or_recovery(&events, case);
    (outcome, events, host)
}

pub(super) fn run_blocker_job(
    host: &ScriptedHost,
    input: Value,
) -> (JobOutcome, Vec<V2AuditEvent>) {
    let (outcome, events) = try_run_blocker_job(host, input);
    (outcome.expect("the blocker job runs to an outcome"), events)
}

pub(super) fn try_run_blocker_job(
    host: &ScriptedHost,
    input: Value,
) -> (Result<JobOutcome, DispatchError>, Vec<V2AuditEvent>) {
    let asset = json!({"schemaVersion": 2, "kind": "Job", "metadata": {"name": "blocker_fixture"},
        "spec": {"state": "enabled", "kind": "workflow", "failure_activity": "preserve_candidate",
            "final_recovery_activity": "final_look", "steps": [
                {"id": "implement_bundle", "loop": {"items": "{{ input.tasks }}",
                    "max_iterations": 4, "steps": [
                    {"id": "implement_one", "recovery_activity": "step_recovery",
                     "retry": {"max_attempts": 3, "initial_backoff_ms": 1, "backoff_cap_ms": 1},
                     "spec": {"type": "deterministic", "action": "implement", "config": {}}}]}},
                {"id": "commit", "spec": {"type": "deterministic",
                    "action": "commit", "config": {}}}]}});
    let mut job = load_job_asset(&asset.to_string())
        .expect("blocker fixture loads")
        .spec;
    resolve_job_catalog_refs_for_execution(&mut job, &blocker_catalog()).expect("resolve hooks");
    run_job_resume(&job, input, "blocker-run", host, None)
}

/// A malformed implementer field fails at `implement_one` before delivery;
/// returns the failure text for field-specific wording checks. The step
/// fails, retries and recovers like any failed step; the job ends in error
/// once those are spent.
pub(super) fn assert_malformed_field_fails(case: &str, output: Value, field: &str) -> String {
    let host = ScriptedHost::new(output);
    let (outcome, events) = try_run_blocker_job(&host, json!({ "tasks": ["one", "two"] }));
    let failure = match outcome {
        Ok(outcome) => {
            let delivered = outcome.success;
            assert!(!delivered, "{case}: malformed {field} does not deliver");
            outcome.message.unwrap_or_default()
        }
        Err(error) => error.to_string(),
    };
    let names_field = failure.contains(field);
    assert!(names_field, "{case}: failure names {field}: {failure}");
    let committed = host.actions().iter().any(|action| action == "commit");
    assert!(
        !committed,
        "{case}: no delivery step runs: {:?}",
        host.actions()
    );
    let implement_failed = has_event(&events, |kind| {
        matches!(
            kind,
            V2AuditEventKind::StepFinished { step_id, outcome, .. }
                if step_id == "implement_one" && outcome == "error"
        )
    });
    assert!(
        implement_failed,
        "{case}: implement_one itself ends in error"
    );
    failure
}

pub(super) fn assert_valid_output_delivers(output: Value) {
    let host = ScriptedHost::new(output.clone());
    let (outcome, _) = run_blocker_job(&host, json!({ "tasks": ["one", "two"] }));
    assert!(
        outcome.success,
        "{output}: a valid output delivers: {outcome:?}"
    );
    assert!(host.actions().iter().any(|action| action == "commit"));
}

/// Stub worktree and admission steps followed by the shipped `review` step,
/// whose reviewer and recovery activities resolve to scripted actions. Only
/// the backoff sleep is shortened; attempts and recovery stay as shipped.
pub(super) fn shipped_review_step_job() -> orbit_types::workflow::JobV2 {
    let shipped = shipped_pipeline();
    let found = shipped.steps.iter().find(|step| step.id == "review");
    let mut review = found
        .cloned()
        .expect("the shipped PR pipeline has a review step");
    let retry_option = review.retry.as_mut();
    let retry = retry_option.expect("the review step declares retry");
    retry.initial_backoff_ms = 1;
    retry.backoff_cap_ms = 1;
    let mut job = det_job(&["worktree", "review_gate_admit"]);
    job.steps.push(review);
    let catalog = catalog_with(&[(REVIEWER, REVIEWER), (RECOVERY, RECOVERY)]);
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).expect("resolve the review step");
    job
}
