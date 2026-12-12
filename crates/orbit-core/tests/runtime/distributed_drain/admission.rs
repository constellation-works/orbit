//! Pull admission: cancel-state reads, owner negotiation, the failure breaker, the crew window, `os:` tag routing, host throttling and local/claim exclusion.

use orbit_core::app::run::DrainEntryPoint;
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_core::bootstrap::init::{InitOptions, init_workspace_at_root};
use orbit_core::runtime::JobRuns;
use orbit_core::test_support::pending_pull_settlements;
use orbit_core::unit::distributed::WorkspacePullRequest;
use orbit_core::unit::distributed::{PullCrewWindow, RESOURCE_THROTTLED};
use orbit_engine::HostEnvironment;
use orbit_engine::{Dispatch, Recovery, RunLifecycle};
use orbit_store::contract::DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA;
use orbit_types::task::{HostOs, TaskStatus};
use orbit_types::workflow::{
    BASELINE_RED_HOLD_EVENT, BaselineRedHold, CONTRACT_REFUSAL_MARKER, DrainAdmissionPass,
    DrainPassCounters, DrainPassOutcome, JobRunTrigger, PullBreaker,
};

use super::*;

/// Each call owns fresh state; the starter keeps queued versus live drains explicit.
fn drain_pair(pair: Pair, start: fn(&Pair) -> String) -> (Pair, String) {
    let drain = start(&pair);
    (pair, drain)
}

fn drain_state(pair: &Pair, drain: &str) -> PipelineState {
    orbit_core::app::run::read_run_state(pair.follower.stored(), drain)
        .unwrap()
        .unwrap()
}

fn recorded_pass(runtime: &OrbitRuntime, drain: &str) -> DrainAdmissionPass {
    orbit_core::app::run::read_run_state(runtime.stored(), drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .expect("the pass is recorded")
}

fn job_store(owner: &OrbitRuntime) -> Arc<JobRuns> {
    orbit_core::runtime::JobRuns::shared(
        owner.sqlite_store().unwrap(),
        owner.workspace_id().unwrap(),
    )
}

fn crew_window(pair: &Pair, drain: &str) -> PullCrewWindow {
    orbit_core::unit::distributed::pull_drain_crew_window(pair.follower.run(), drain)
        .unwrap()
        .expect("a pull drain has a crew window")
}

fn action(
    runtime: &OrbitRuntime,
    name: &str,
    input: &Value,
) -> Result<Value, orbit_engine::DispatchError> {
    orbit_core::test_support::EngineHost::new(runtime.run()).run_deterministic(
        name,
        &json!({}),
        input,
        ToolContext::default(),
    )
}

#[track_caller]
fn classify(owner: &OrbitRuntime, input: Value) -> Value {
    action(owner, "classify_workspace_auto_tasks", &input).expect("classify")
}

/// Start a drain and wait for its first running leaf without sharing state.
fn drain_with_leaf(pair: &Pair, start: fn(&Pair) -> String) -> (String, String) {
    let drain = start(pair);
    let leaf = pair.running_leaf(&drain, 1);
    (drain, leaf)
}

fn owner_call(pair: &Pair, name: &str, input: Value) -> Result<Value, OrbitError> {
    pair.wire.call("", name, input)
}

fn pulls(pair: &Pair) -> usize {
    pair.wire.calls("orbit.task.pull").len()
}

fn fail_candidate(pair: &Pair, drain: &str) -> Value {
    let leaf = pair.running_leaf(drain, 1);
    pair.leaf_fails_with(&leaf, "candidate validation failed");
    pair.pass_with(drain, 0)
}

/// Commit an owner claim while dropping its reply, leaving it live and unbound.
#[track_caller]
fn start_with_lost_pull(pair: &Pair) {
    let drain = pair.start_drain();
    pair.wire.lose_next_reply("orbit.task.pull");
    let lost = pair.pass(&drain);
    assert!(error_of(&lost).contains("dropped"), "{lost}");
}

#[track_caller]
fn assert_throttled(pass: &Value, resource: &str) {
    assert_eq!(pass["admitting"], false, "{pass}");
    assert_eq!(pass["admitted"], 0, "{pass}");
    assert_eq!(
        pass["resource_throttle"]["resources"][0]["resource"], resource,
        "{pass}"
    );
}

#[track_caller]
fn assert_idle_pass(pass: &Value) {
    assert!(error_of(pass).is_empty(), "{pass}");
    assert_eq!(pass["admitted"], 0, "{pass}");
}

#[track_caller]
fn assert_owner_untouched(pair: &Pair) {
    assert!(pair.owner_claims().is_empty());
    assert_eq!(pair.owner_status(&pair.tasks[0]), "backlog");
}

#[track_caller]
fn assert_no_admission(pair: &Pair) {
    assert_owner_untouched(pair);
    assert!(pair.leaf_runs().is_empty());
}

#[track_caller]
fn assert_no_calls(pair: &Pair, tools: &[&str]) {
    for tool in tools {
        assert!(pair.wire.calls(tool).is_empty(), "unexpected {tool} call");
    }
}

#[track_caller]
fn assert_prefix(actual: Option<&str>, prefix: &str) {
    assert!(
        actual.is_some_and(|text| text.starts_with(prefix)),
        "{actual:?} must start with {prefix}"
    );
}

/// A configured follower name survives the refill request, owner admission,
/// claimed leaf insertion, task binding and pulled-by history. Legacy callers
/// without a name keep their machine id and unknown display name.
fn pull_admission_preserves_execution_machine_name() {
    for name in [Some("Daniels-Mac-mini.local"), None] {
        let mut pair = Pair::new(1);
        let location = orbit_types::task::ExecutionLocation {
            machine_id: FOLLOWER.into(),
            machine_name: name.map(ToOwned::to_owned),
        };
        pair.follower = orbit_core::runtime::with_automation_execution_location(
            pair.follower,
            Some(location.clone()),
        );
        let drain = pair.run_drain();
        // The existing lost-bind-reply fixture stops after real admission and
        // insertion, before this non-worker test binary would launch a leaf.
        let leaf_id = pair.queued_leaf(&drain, 1);
        let leaf = pair.follower_jobs.get_job_run(&leaf_id).unwrap().unwrap();
        assert_eq!(leaf.executed_on, Some(location.clone()));
        let task = pair.owner_task(&pair.tasks[0]);
        assert_eq!(task["job_run_machine"], json!(location));
        let history = task::get_task_history(pair.wire.owner.stored(), &pair.tasks[0]).unwrap();
        let pulled = history
            .iter()
            .find(|entry| entry.event == "pulled_by")
            .unwrap();
        let evidence: Value = serde_json::from_str(pulled.note.as_deref().unwrap()).unwrap();
        assert_eq!(evidence["machine_id"], FOLLOWER);
        assert_eq!(evidence["run_context"]["machine_name"], json!(name));
        assert_eq!(evidence["run_context"]["run_id"], drain);
    }
}

/// Exercise the owner's actual tool/redaction boundary with the incident's
/// inherited session metadata, then the follower's real refill action.
fn session_metadata_does_not_corrupt_owner_probe_or_pull_pass() {
    let (pair, drain) = drain_pair(Pair::new(0), Pair::run_drain);
    let _env = orbit_common::test_env::scoped([
        ("XDG_SESSION_ID", Some("35912")),
        (
            "DBUS_SESSION_BUS_ADDRESS",
            Some("unix:path=/run/user/1000/bus"),
        ),
        ("SESSION_MANAGER", Some("local/host:@/tmp/.ICE-unix/35912")),
        (
            "TERM_SESSION_ID",
            Some("35912AB0-0000-4000-8000-123456789ABC"),
        ),
        ("MY_SESSION_TOKEN", Some("35912")),
    ]);
    let reply = owner_call(&pair, "orbit.drain.probe", json!({})).unwrap();
    assert_eq!(
        reply["protocol_fingerprint"],
        orbit_store::contract::distributed_drain_protocol_fingerprint()
    );
    // Also cover the exact incident substring even if the generated request
    // shape changes its fingerprint in a later build.
    let incident = "3531880b5359125003d9ff82a4666593a2fc93756c67758714a336aadcb0a658";
    assert_eq!(
        orbit_common::security::redaction::redact_sensitive_env_text(incident),
        incident
    );
    let pass = pair.pass(&drain);
    assert!(pass["error"].is_null(), "{pass}");
    assert_eq!(pass["degraded"], false, "{pass}");
    assert_eq!(pair.run_state(&drain), JobRunState::Running);
}

/// Both a current owner's typed redaction refusal and an older owner's
/// corrupted fingerprint must leave the window alive for the next pass.
fn redacted_owner_identity_retries_without_protocol_skew() {
    let pair = Pair::new(0);
    let fingerprint = orbit_store::contract::distributed_drain_protocol_fingerprint();
    let drain = pair.run_drain();
    {
        // A realistic mixed hex credential can overlap a legitimate hash.
        // It must remain secret: reject the corrupted reply rather than
        // allowlisting hash-shaped output from redaction.
        let _env = orbit_common::test_env::scoped([("MY_SESSION_TOKEN", Some(&fingerprint[..16]))]);
        let error = owner_call(&pair, "orbit.drain.probe", json!({})).unwrap_err();
        assert!(matches!(error, OrbitError::OwnerNegotiation(_)), "{error}");
        let pass = pair.pass(&drain);
        assert!(error_of(&pass).contains("redaction artefact"), "{pass}");
        assert_eq!(pass["degraded"], false);
        assert_eq!(pass["done"], false);
    }
    let recovered = pair.pass(&drain);
    assert!(recovered["error"].is_null(), "{recovered}");
    assert_eq!(recovered["consecutive_pass_failures"], 0);

    let pulls_before_corrupted_probe = pulls(&pair);
    *pair.wire.fingerprint.lock().unwrap() = Some(json!(
        "3531880b5[REDACTED_ENV]5003d9ff82a4666593a2fc93756c67758714a336aadcb0a658"
    ));
    let pass = pair.pass(&drain);
    assert!(
        error_of(&pass).contains("owner negotiation failed"),
        "{pass}"
    );
    assert_eq!(pass["degraded"], false);
    assert_eq!(pass["done"], false);
    assert_eq!(pair.run_state(&drain), JobRunState::Running);
    assert_eq!(
        pulls(&pair),
        pulls_before_corrupted_probe,
        "a corrupted probe must not send a new pull"
    );
    *pair.wire.fingerprint.lock().unwrap() = None;
    let recovered = pair.pass(&drain);
    assert!(recovered["error"].is_null(), "{recovered}");
    assert_eq!(recovered["consecutive_pass_failures"], 0);
}

/// A redacted negotiation error is durable and terminal when a windowless
/// drain's one admission pass fails before admitting work.
fn a_single_pass_redacted_owner_identity_fails_with_its_recorded_cause() {
    let pair = Pair::new(0);
    let drain = pair.run_drain();
    *pair.wire.fingerprint.lock().unwrap() = Some(json!(
        "3531880b5[REDACTED_ENV]5003d9ff82a4666593a2fc93756c67758714a336aadcb0a658"
    ));

    let failure = orbit_core::test_support::EngineHost::new(pair.follower.run())
        .run_deterministic(
            "pull_refill",
            &json!({}),
            &json!({
                "run_id": drain,
                "destination": pair.destination,
                "for_seconds": 0,
                "window_expired": true,
                "max_active_leaf_runs": 1,
            }),
            ToolContext::default(),
        )
        .expect_err("a failed single admission pass must fail the drain");
    let failure = failure.to_string();
    assert!(
        failure.contains("single-pass pull drain failed without admitting work"),
        "{failure}"
    );
    assert!(failure.contains("redaction artefact"), "{failure}");
    assert!(!failure.contains("retry next pass"), "{failure}");

    let recorded = recorded_pass(&pair.follower, &drain);
    let cause = recorded
        .last_pass_error
        .expect("recorded negotiation cause");
    assert!(cause.contains("redaction artefact"), "{cause}");
    assert!(!cause.contains("retry next pass"), "{cause}");
    assert_eq!(recorded.consecutive_pass_failures, 1);
}

/// A scrubbed mutation reply must not imply that admission failed: replaying
/// its durable request returns the receipt the owner already stored.
fn redacted_pull_receipt_reports_unknown_outcome_and_replays_same_request() {
    let pair = Pair::new(1);
    let probe = owner_call(&pair, "orbit.drain.probe", json!({})).unwrap();
    let fingerprint = orbit_store::contract::distributed_drain_protocol_fingerprint();
    let request = json!({
        "request_id": "redacted-receipt-request", "caller_version": probe["binary_version"],
        "caller_schema": DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA, "caller_fingerprint": fingerprint,
        "caller_before_pr": false, "review_gate": true, "ship": probe["ship"],
        "run_context": {"run_id": "receipt-drain", "job_name": "workspace_pull_pipeline"},
    });
    {
        let _env = orbit_common::test_env::scoped([("MY_SESSION_TOKEN", Some(&fingerprint[..16]))]);
        let error = owner_call(&pair, "orbit.task.pull", request.clone()).unwrap_err();
        assert!(
            matches!(error, OrbitError::OutcomeUnknown { .. }),
            "{error}"
        );
    }
    let reply = owner_call(&pair, "orbit.task.pull", request).unwrap();
    assert_eq!(
        reply["receipt"]["request"]["request_id"],
        "redacted-receipt-request"
    );
    assert_eq!(
        reply["receipt"]["request"]["caller_fingerprint"],
        fingerprint
    );
    assert_eq!(reply["receipt"]["claim"]["task_id"], pair.tasks[0]);
    assert_eq!(
        pair.owner_claims().len(),
        1,
        "replay must not admit a second claim"
    );
}

/// An unanswered request from before both hosts upgraded must not fail the
/// current drain after its probe matches; receipt lookup releases the old slot.
fn obsolete_persisted_request_skew_does_not_fail_a_matching_drain() {
    let current = orbit_store::contract::distributed_drain_protocol_fingerprint();
    for (old_fingerprint, schema) in [
        (
            Some("older-request-shape"),
            DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
        ),
        (None, 1),
        (Some(current), 1),
    ] {
        let pair = Pair::new(0);
        let previous = pair.run_drain();
        let probe = owner_call(&pair, "orbit.drain.probe", json!({})).unwrap();
        assert_eq!(probe["protocol_fingerprint"], current);
        let destination = serde_json::from_value(pair.destination.clone()).unwrap();
        let request = serde_json::from_value(json!({
            "request_id": "unanswered-before-upgrade", "caller_version": probe["binary_version"],
            "caller_schema": schema,
            "caller_fingerprint": old_fingerprint,
            "caller_before_pr": false, "review_gate": true, "ship": probe["ship"],
            "run_context": {"run_id": previous, "job_name": "workspace_pull_pipeline"},
        }))
        .unwrap();
        let persisted = pair
            .follower_jobs
            .allocate_pull_request(&destination, &request, 1)
            .unwrap()
            .expect("persist the old unanswered request before sending it");
        assert_eq!(persisted.phase, LocalPullPhase::Requested);
        pair.follower_jobs
            .finalize_job_run(&previous, JobRunState::Failed, Utc::now(), None)
            .unwrap();

        let drain = pair.run_drain();
        if old_fingerprint == Some(current) {
            let failure = action(
                &pair.follower,
                "pull_refill",
                &json!({"run_id": drain, "destination": pair.destination, "window_expired": false}),
            )
            .expect_err("skew on a current-build fingerprint remains fatal");
            assert!(
                matches!(failure, orbit_engine::DispatchError::ProtocolSkew(_)),
                "{failure}"
            );
            assert_eq!(pulls(&pair), 1);
            continue;
        }
        let pass = pair.pass(&drain);
        assert!(pass["error"].is_null(), "{old_fingerprint:?}: {pass}");
        assert_eq!(pass["degraded"], false, "{pass}");
        assert_eq!(pass["done"], false, "{pass}");
        assert_eq!(pair.run_state(&drain), JobRunState::Running);
        let records = pair.follower_jobs.local_pull_admissions().unwrap();
        let closed = records
            .iter()
            .find(|record| record.request.request_id == request.request_id)
            .unwrap();
        assert_eq!(closed.phase, LocalPullPhase::Refused);
        assert_eq!(
            closed.request, request,
            "the persisted request remains immutable"
        );
        assert!(closed.refusal.is_some());
        assert!(closed.receipt.is_none());
        assert!(!closed.holds_capacity());
        assert_eq!(pair.wire.calls("orbit.drain.receipt.lookup").len(), 1);
        let pulls = pair.wire.calls("orbit.task.pull");
        assert_eq!(pulls.len(), 2, "the same pass can send a fresh request");
        assert_eq!(pulls[0]["request_id"], request.request_id);
        assert_eq!(pulls[1]["caller_fingerprint"], current);
        assert_ne!(pulls[1]["request_id"], request.request_id);
        assert!(records.iter().any(|record| {
            record.request.run_context.run_id == drain && record.phase == LocalPullPhase::Idle
        }));
        assert!(pair.owner_claims().is_empty());
        assert!(pair.leaf_runs().is_empty());
    }
}

/// Owner admission hands selector-free implementation work to a follower on
/// its first pass with an empty lock footprint; tagged no-diff work is
/// claimable by the follower too [ORB-14474].
fn owner_pull_admits_empty_context_without_locks_and_claims_no_diff_work() {
    let pair = Pair::new(2);
    for (index, id) in pair.tasks.iter().enumerate() {
        task::update_task_as_human(
            pair.wire.owner.run(),
            id,
            TaskUpdateParams {
                context_files: Some(vec![]),
                tags: (index == 0).then(|| vec!["no-diff-expected".into()]),
                ..Default::default()
            },
            "fixture operator".into(),
        )
        .unwrap();
    }
    let drain = pair.start_drain();
    let first = pair.pass(&drain);
    assert!(launch_refused(&first), "{first}");
    let claims = pair.owner_claims();
    assert_eq!(claims.len(), 1, "{claims:#?}");
    assert_eq!(
        claims[0]["claim"]["task_id"], pair.tasks[0],
        "the tagged task is the oldest candidate and the follower claims it: {claims:#?}"
    );
    assert_eq!(claims[0]["claim"]["footprint"], json!([]), "{claims:#?}");
    let receipts = pair.follower_jobs.local_pull_admissions().unwrap();
    let receipt = receipts
        .iter()
        .filter_map(|record| record.receipt.as_ref())
        .find(|receipt| receipt.claim.is_some())
        .expect("first pass claimed selector-free work");
    assert!(receipt.invalid_candidates.is_empty(), "{receipt:#?}");
    assert!(receipt.task.as_ref().unwrap().context_files.is_empty());
    assert!(
        receipt
            .deferred_conflicts
            .iter()
            .all(|entry| !entry.reason.contains("no-diff-expected")),
        "an executor with the NoDiff handoff is not refused tagged work: {receipt:#?}"
    );
}

/// A replica that declares no `workflow.required_validation_commands` starts
/// its pull drain: an empty list means no required check, as it does for an
/// owner's own delivery, so submission notes it rather than refusing. This
/// fixture deploys no job asset, so a submission past every preflight — the
/// owner probe included — reaches the job catalog and stops there.
fn a_follower_without_required_validation_commands_starts_a_pull_drain() {
    let pair = Pair::new(1);
    let follower = orbit_core::runtime::with_drain_owner_transport(
        orbit_core::runtime::with_coordination_write_owner(
            orbit_core::runtime::with_automation_machine_identity(
                orbit_core::composition::in_memory().expect("replica runtime"),
                Some(FOLLOWER.into()),
            ),
            Some(OWNER.into()),
        ),
        pair.wire.clone(),
    );
    assert!(follower.workflow_required_validation_commands().is_empty());
    assert!(follower.required_validation_note().is_some());
    let logical = follower
        .workspace_runtime_binding()
        .expect("registered replica")
        .logical_workspace_id
        .clone();

    let probes_before = pair.wire.calls("orbit.drain.probe").len();
    for seconds in [86_401, 172_800, u64::MAX] {
        let before =
            orbit_core::app::run::list_job_runs(follower.run(), Default::default()).unwrap();
        let error = orbit_core::unit::distributed::submit_workspace_pull_run(
            follower.run(),
            WorkspacePullRequest {
                selector: &format!("{OWNER}/{logical}"),
                for_seconds: Some(seconds),
                ..Default::default()
            },
            JobRunTrigger::cli(),
        )
        .unwrap_err();
        assert!(
            matches!(error, OrbitError::InvalidInput(ref message)
            if message == "for_seconds must be a whole number from 1 to 86400 (24 hours)"),
            "{error}"
        );
        assert_eq!(
            orbit_core::app::run::list_job_runs(follower.run(), Default::default()).unwrap(),
            before
        );
        assert_eq!(
            pair.wire.calls("orbit.drain.probe").len(),
            probes_before,
            "invalid input never probes the owner"
        );
    }

    for for_seconds in [Some(60), None, Some(0), Some(86_400)] {
        let submitted = orbit_core::unit::distributed::submit_workspace_pull_run(
            follower.run(),
            WorkspacePullRequest {
                selector: &format!("{OWNER}/{logical}"),
                for_seconds,
                max_active_leaf_runs: Some(1),
                allowed_crews: &[],
                actor: None,
            },
            JobRunTrigger::cli(),
        )
        .expect_err("a fixture without job assets never submits a run");

        assert!(
            matches!(
                submitted,
                OrbitError::NotFound { ref id, .. } if id == "workspace_pull_pipeline"
            ),
            "an empty requirement list must not refuse a pull drain: {submitted}"
        );
    }
    assert_eq!(pair.wire.calls("orbit.drain.probe").len(), 8);
}

/// An unreadable persisted cancel request fails the whole pass visibly; it
/// cannot probe, request or launch work without readable control state.
fn unreadable_cancel_state_fails_visibly_without_admission() {
    let (pair, drain) = drain_pair(Pair::new(1), Pair::run_drain);
    orbit_core::app::run::cancel_job_run_with_options(
        pair.follower.run(),
        &drain,
        "operator",
        "cli",
        None,
        false,
    )
    .expect("persist graceful cancellation");
    let state = drain_state(&pair, &drain);
    assert!(state.drain_cancelling());
    let store = pair.follower.sqlite_store().unwrap();
    let workspace = pair.follower.workspace_id().unwrap();
    store
        .with_transaction(|tx| {
            let changed = tx.connection().execute(
                "UPDATE job_run_states SET pipeline_state_json = '{' WHERE workspace_id = ?1 AND run_id = ?2",
                [workspace.as_str(), drain.as_str()],
            ).unwrap();
            assert_eq!(changed, 1);
            Ok(())
        })
        .unwrap();
    let read_error = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap_err()
        .to_string();

    for expired in [false, true] {
        let failure = action(
            &pair.follower,
            "pull_refill",
            &json!({"run_id": drain, "destination": pair.destination,
                "window_expired": expired}),
        )
        .expect_err("unreadable pass health fails visibly, without touching admissions");
        assert!(failure.to_string().contains(&read_error), "{failure}");
    }
    assert_no_calls(&pair, &["orbit.drain.probe", "orbit.task.pull"]);
    assert_no_admission(&pair);

    orbit_core::app::run::write_run_state(pair.follower.stored(), &drain, &state).unwrap();
    let recovered = pair.pass(&drain);
    assert!(recovered["error"].is_null(), "{recovered}");
    assert_eq!(recovered["cancelling"], true, "{recovered}");
    assert_eq!(recovered["done"], true, "{recovered}");
    assert_eq!(pair.run_state(&drain), JobRunState::Cancelled);
    assert_no_calls(&pair, &["orbit.drain.probe", "orbit.task.pull"]);
}

/// Older owners reject additive fields (`crews`, `os`) despite equal binary
/// versions. Negotiation must stop the newer follower before it sends them.
fn an_older_owner_is_refused_before_a_newer_request_is_sent() {
    let pair = Pair::new(1);
    *pair.wire.protocol.lock().unwrap() = Some(1);
    let drain = pair.start_drain();
    let failure = action(
        &pair.follower,
        "pull_refill",
        &json!({"run_id": drain, "destination": pair.destination, "window_expired": false}),
    )
    .unwrap_err();
    assert!(
        matches!(&failure, orbit_engine::DispatchError::ProtocolSkew(_)),
        "{failure}"
    );
    assert!(
        failure.to_string().contains(&format!(
            "caller revision {DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA}; owner revision 1"
        )),
        "{failure}"
    );
    assert_no_calls(&pair, &["orbit.task.pull"]);
    assert_owner_untouched(&pair);

    // A newer owner's boundary likewise refuses an older follower by type.
    *pair.wire.protocol.lock().unwrap() = None;
    let probe = owner_call(
        &pair,
        "orbit.drain.probe",
        json!({
            "caller_version": orbit_core::unit::distributed::owner_binary_version(),
            "caller_schema": 1, "caller_review_policy": "none",
        }),
    )
    .unwrap();
    assert_eq!(probe["refusal"], "protocol_mismatch");
    assert!(probe["diagnostics"].to_string().contains(&format!(
        "caller revision 1; owner revision {DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA}"
    )));
}

/// A pre-fingerprint follower pulls with an older `caller_schema` and no
/// fingerprint. Its build closes a request only on `invalid_input`, so the
/// owner must keep that code for it; a fingerprinted older build is skew.
fn fingerprintless_older_revision_pull_keeps_the_invalid_input_refusal() {
    let pair = Pair::new(1);
    let probe = owner_call(&pair, "orbit.drain.probe", json!({})).unwrap();
    let pull = |request_id: &str, caller_fingerprint: Option<&str>| {
        let mut request = json!({"request_id": request_id, "caller_version": probe["binary_version"],
            "caller_schema": 1, "caller_review_policy": "none", "ship": probe["ship"],
            "run_context": {"run_id": "old-drain", "job_name": "workspace_pull_pipeline"}});
        if let Some(fingerprint) = caller_fingerprint {
            request["caller_fingerprint"] = json!(fingerprint);
        }
        owner_call(&pair, "orbit.task.pull", request).unwrap_err()
    };

    let legacy = pull("old-request", None);
    assert!(
        matches!(
            &legacy,
            OrbitError::InvalidInput(message)
                if message == &format!(
                    "protocol_mismatch: caller revision 1; owner revision {DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA}"
                )
        ),
        "a fingerprint-less older revision must keep the invalid_input refusal: {legacy}"
    );

    let current = orbit_store::contract::distributed_drain_protocol_fingerprint();
    let fingerprinted = pull("old-fingerprinted-request", Some(current));
    assert!(
        matches!(fingerprinted, OrbitError::ProtocolSkew(_)),
        "a fingerprinted older revision is a different build and stays skew: {fingerprinted}"
    );
    assert_owner_untouched(&pair);
}

/// The incident's same-version builds must differ as soon as an admission or
/// strict settlement/handoff field changes, including a nested field. This
/// checks the live probe against the generated wire contract schema instead of
/// pinning a manually bumped hash.
fn probe_fingerprint_tracks_request_types_and_refuses_changed_shapes() {
    let pair = Pair::new(1);
    let probe = owner_call(&pair, "orbit.drain.probe", json!({})).unwrap();
    let request_only_fingerprint = sha256_hex(
        orbit_store::contract::admission_request_schema()
            .to_string()
            .as_bytes(),
    );
    assert_ne!(
        probe["protocol_fingerprint"], request_only_fingerprint,
        "protocol_fingerprint must cover handoff/settlement shapes, not AdmissionRequest alone"
    );
    let schema = orbit_store::contract::distributed_drain_protocol_schema();
    let fingerprint = sha256_hex(schema.to_string().as_bytes());
    assert_eq!(
        probe["protocol_fingerprint"], fingerprint,
        "the failed-pull incident requires the live fingerprint to change with the derived wire types"
    );
    for (section, name, field) in [
        ("properties", "future_field", json!({"type": "string"})),
        (
            "definitions",
            "AdmissionRunContext",
            json!({"type": "object", "properties": {"future_field": {"type": "boolean"}}}),
        ),
        (
            "definitions",
            "TaskHandoff",
            json!({"type": "object", "properties": {"future_handoff_field": {"type": "string"}}}),
        ),
        (
            "definitions",
            "HandoffValidationLog",
            json!({"type": "object", "properties": {"future_log_field": {"type": "string"}}}),
        ),
    ] {
        let mut changed = schema.clone();
        changed[section][name] = field;
        let changed_fingerprint = sha256_hex(changed.to_string().as_bytes());
        assert_ne!(changed_fingerprint, fingerprint);
        let error = owner_call(
            &pair,
            "orbit.drain.probe",
            json!({
                "caller_fingerprint": changed_fingerprint,
                "caller_version": probe["binary_version"],
                "caller_schema": DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
            }),
        )
        .unwrap_err();
        assert!(matches!(error, OrbitError::ProtocolSkew(_)), "{error}");
    }
    assert_owner_untouched(&pair);
    assert_no_calls(&pair, &["orbit.task.pull"]);
}

/// The owner can upgrade after preflight: skew is checked before unknown
/// request fields or malformed nested values can hide it as invalid input.
fn owner_checks_fingerprint_before_deserializing_an_incompatible_pull() {
    let pair = Pair::new(1);
    let error = owner_call(
        &pair,
        "orbit.task.pull",
        json!({
            "caller_fingerprint": "skewed", "unknown_new_field": true,
            "ship": "cannot deserialize this request on the owner",
        }),
    )
    .unwrap_err();
    assert!(matches!(error, OrbitError::ProtocolSkew(_)), "{error}");
    let matching = orbit_store::contract::distributed_drain_protocol_fingerprint();
    for input in [
        json!({"caller_fingerprint": matching, "unknown_new_field": true}),
        json!({"caller_fingerprint": matching, "ship": "malformed"}),
    ] {
        let error = owner_call(&pair, "orbit.task.pull", input).unwrap_err();
        assert!(
            matches!(
                error,
                OrbitError::InvalidInput(_) | OrbitError::InvalidInputDiagnostic { .. }
            ),
            "{error}"
        );
    }
    assert_owner_untouched(&pair);
}

/// The real pull job ends failed on same-release wire skew, even with an open
/// window; neither stop nor cancellation can turn the failed pass into success.
fn same_version_skew_ends_the_pull_job_failed_before_any_pull() {
    let mut pair = Pair::new(1);
    init_workspace_at_root(
        &pair.follower.global_root(),
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .unwrap();
    pair.follower = calm_host(orbit_core::runtime::with_drain_owner_transport(
        orbit_core::runtime::with_coordination_write_owner(
            orbit_core::runtime::with_automation_machine_identity(
                orbit_core::composition::from_roots(
                    &pair.follower.global_root(),
                    &pair.follower_repo.join(".orbit"),
                )
                .unwrap(),
                Some(FOLLOWER.into()),
            ),
            Some(OWNER.into()),
        ),
        pair.wire.clone(),
    ));
    let job = orbit_core::app::run::show_job_catalog_entry(
        pair.follower.host(),
        "workspace_pull_pipeline",
    )
    .unwrap();
    // No fingerprint covers a legacy owner; a different hash covers wire skew
    // between two builds with the same version and manual revision.
    for fingerprint in [Value::Null, json!("different-request-shape")] {
        *pair.wire.fingerprint.lock().unwrap() = Some(fingerprint);
        let error = orbit_core::app::run::run_job_v2_from_yaml(
            pair.follower.run(),
            &job.path,
            json!({"for_seconds": 3600, "destination": pair.destination}),
        )
        .unwrap_err();
        assert!(matches!(error, OrbitError::ProtocolSkew(_)), "{error}");
        let runs = orbit_core::app::run::list_job_runs(
            pair.follower.run(),
            orbit_core::app::run::JobRunListParams {
                job_id: Some("workspace_pull_pipeline".into()),
                limit: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        let run = &runs[0];
        assert_eq!(run.state, JobRunState::Failed);
        assert!(
            run.steps
                .iter()
                .any(|step| step.error_code.as_deref() == Some("protocol_skew")),
            "{run:#?}"
        );
        let pass = recorded_pass(&pair.follower, &run.run_id);
        assert!(pass.degraded);
        assert_eq!(pass.last_pass_error_code.as_deref(), Some("protocol_skew"));
        assert_eq!(pass.consecutive_pass_failures, 1);
    }
    assert_no_calls(&pair, &["orbit.task.pull"]);
    assert_no_admission(&pair);
}

/// Transport errors persist, a successful pass resets a transient streak,
/// and three failures latch a warning instead of idling invisibly forever.
fn repeated_pass_failures_degrade_the_drain_and_a_new_drain_resets_it() {
    let (pair, drain) = drain_pair(Pair::new(0), Pair::start_drain);
    *pair.wire.unreachable.lock().unwrap() = true;
    assert_eq!(pair.pass(&drain)["consecutive_pass_failures"], 1);
    *pair.wire.unreachable.lock().unwrap() = false;
    let recovered = pair.pass(&drain);
    assert_eq!(recovered["consecutive_pass_failures"], 0);
    assert!(recovered["last_pass_error"].is_null());
    *pair.wire.unreachable.lock().unwrap() = true;
    for count in 1..=3 {
        let pass = pair.pass(&drain);
        assert_eq!(pass["consecutive_pass_failures"], count);
        assert_eq!(pass["degraded"], count == 3);
        let health = recorded_pass(&pair.follower, &drain);
        assert_eq!(health.consecutive_pass_failures, count);
        assert!(
            health
                .last_pass_error
                .unwrap()
                .contains("Connection timed out")
        );
    }
    *pair.wire.unreachable.lock().unwrap() = false;
    let before = pair.wire.calls("orbit.drain.probe").len();
    let held = pair.pass(&drain);
    assert_eq!(held["admitting"], false);
    assert_eq!(held["degraded"], true);
    assert_prefix(held["refusal"].as_str(), "pass_failures:");
    assert_eq!(pair.wire.calls("orbit.drain.probe").len(), before);
    let fresh = pair.pass(&pair.start_drain());
    assert_eq!(fresh["degraded"], false);
    assert_eq!(fresh["consecutive_pass_failures"], 0);
}

/// A graceful cancel persisted while orphan reconciliation runs is observed
/// before this pass probes, requests, or launches anything.
fn cancel_recorded_during_orphan_reconciliation_admits_nothing() {
    let (pair, drain) = drain_pair(Pair::new(1), Pair::run_drain);
    assert!(!drain_state(&pair, &drain).drain_cancelling());
    let follower = pair.follower.clone();
    let drain_id = drain.clone();
    pair.follower.install_orphan_reconcile_hook(move || {
        orbit_core::app::run::cancel_job_run_with_options(
            follower.run(),
            &drain_id,
            "operator",
            "cli",
            None,
            false,
        )
        .expect("persist graceful cancellation during reconciliation");
    });

    let pass = pair.pass(&drain);
    assert_eq!(pass["cancelling"], true, "{pass}");
    assert_eq!(pass["admitted"], 0, "{pass}");
    assert!(pass["error"].is_null(), "{pass}");
    assert_no_calls(&pair, &["orbit.drain.probe", "orbit.task.pull"]);
    assert_no_admission(&pair);
    assert!(drain_state(&pair, &drain).drain_cancelling());
}

/// A readable run state with no cancellation still probes and admits work.
fn readable_state_without_cancel_permits_refill() {
    let (pair, drain) = drain_pair(Pair::new(1), Pair::start_drain);
    assert!(!drain_state(&pair, &drain).drain_cancelling());

    let pass = pair.pass(&drain);
    assert!(
        launch_refused(&pass),
        "the admitted leaf reaches launch: {pass}"
    );
    assert_eq!(pass["cancelling"], false, "{pass}");
    assert_eq!(pair.wire.calls("orbit.drain.probe").len(), 2);
    assert_eq!(pulls(&pair), 1);
    assert_eq!(pair.owner_claims().len(), 1);
    assert_eq!(pair.leaf_runs().len(), 1);
}

/// Three claims in a row that this drain settled as failures open its
/// breaker: the next pass requests nothing and reports why. A new drain
/// starts with a closed breaker and pulls again.
fn three_failed_claims_open_the_breaker_and_a_new_drain_resets_it() {
    let (pair, drain) = drain_pair(Pair::new(4), Pair::start_drain);

    for failed in 1..=3 {
        let pass = fail_candidate(&pair, &drain);
        assert!(error_of(&pass).is_empty(), "{pass}");
        assert_eq!(pass["consecutive_failures"], failed, "{pass}");
    }
    let opened = pair.pass(&drain);
    assert_eq!(opened["admitting"], false, "{opened}");
    assert_prefix(opened["refusal"].as_str(), "circuit_open");
    assert_eq!(pulls(&pair), 3);
    // [ORB-15637] The open breaker is recorded on the pass, so run show and
    // readiness name it instead of reading like an idle owner.
    let recorded = recorded_pass(&pair.follower, &drain);
    assert_prefix(recorded.admission_refusal.as_deref(), "circuit_open");
    assert_eq!(recorded.resource_throttle, None, "{recorded:?}");
    // Every pass counts once: each pass that queued a leaf lost its bind
    // reply and failed; of the passes that sent no request, the first two
    // found no slot under their zero ceiling, and the breaker held the next
    // two, the first of them because the failure it settled opened it.
    let counters = pass_counters(&pair, &drain);
    assert_eq!(counters.passes, 7, "{counters:?}");
    assert_eq!(
        counters.outcome(DrainPassOutcome::Failed),
        3,
        "{counters:?}"
    );
    assert_eq!(
        counters.outcome(DrainPassOutcome::CeilingFull),
        2,
        "{counters:?}"
    );
    assert_eq!(counters.outcome(DrainPassOutcome::Held), 2, "{counters:?}");
    assert_eq!(
        counters.held_by_reason,
        BTreeMap::from([("circuit_open".to_string(), 2)]),
        "{counters:?}"
    );
    pair.follower_jobs
        .mark_job_run_running(&drain, Utc::now(), std::process::id())
        .expect("running drain");
    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        pair.follower.run(),
        &[],
        None,
        50,
        &[],
    )
    .expect("follower readiness");
    assert_eq!(readiness["capacity"]["pull_drain_run_id"], drain.as_str());
    assert_prefix(
        readiness["capacity"]["pull_drain_refusal"].as_str(),
        "circuit_open",
    );
    let backlog = |pair: &Pair| {
        pair.tasks
            .iter()
            .filter(|id| pair.owner_status(id) == "backlog")
            .count()
    };
    assert_eq!(backlog(&pair), 1, "the fourth task is left on the owner");

    let restarted = pair.start_drain();
    let reset = pair.pass(&restarted);
    assert!(launch_refused(&reset), "{reset}");
    assert_eq!(
        reset["consecutive_failures"], 0,
        "launch failures release instead of counting toward the breaker: {reset}"
    );
    let cleared = recorded_pass(&pair.follower, &restarted);
    assert_eq!(cleared.admission_refusal, None, "{cleared:?}");
    assert_eq!(pulls(&pair), 4);
    assert_eq!(
        backlog(&pair),
        0,
        "the launch prerequisite holds the final task"
    );
    assert_eq!(pair.owner_claims().len(), 4);
}

/// The drain's admission pass counters.
fn pass_counters(pair: &Pair, drain: &str) -> DrainPassCounters {
    drain_state(pair, drain)
        .pull_drain
        .drain_pass_counters
        .expect("the drain counts its passes")
}

/// The drain's recorded failure breaker, which a pass leaves open or
/// half-open.
fn breaker(pair: &Pair, drain: &str) -> PullBreaker {
    drain_state(pair, drain)
        .pull_drain
        .pull_breaker
        .expect("the breaker is recorded")
}

/// Let the breaker's cooldown pass, as the clock would.
fn cooldown_passes(pair: &Pair, drain: &str) {
    let mut state = orbit_core::app::run::read_run_state(pair.follower.stored(), drain)
        .unwrap()
        .unwrap();
    let breaker = state
        .pull_drain
        .pull_breaker
        .as_mut()
        .expect("an open breaker");
    breaker.half_open_at = Utc::now() - chrono::Duration::seconds(1);
    orbit_core::app::run::write_run_state(pair.follower.stored(), drain, &state).unwrap();
}

/// [ORB-15639] An open breaker does not latch for the drain's life: once its
/// cooldown has passed it half-opens and admits a single probe claim, and no
/// other while that probe runs, however many slots are free. A probe that
/// fails opens it again with twice the wait; one that hands off closes it,
/// and the drain admits again.
fn an_open_breaker_half_opens_for_one_probe_and_reopens_or_closes_on_its_outcome() {
    let (pair, drain) = drain_pair(Pair::new(6), Pair::start_drain);
    for _ in 0..3 {
        fail_candidate(&pair, &drain);
    }
    let opened = pair.pass_with(&drain, 4);
    assert_eq!(opened["breaker_state"], "open", "{opened}");
    assert_eq!(opened["admitting"], false, "{opened}");
    assert_eq!(pulls(&pair), 3);
    let first = breaker(&pair, &drain);
    assert_eq!(first.failures, 3);
    assert_eq!(first.failure_classes, vec!["candidate"; 3]);
    assert_eq!(
        first.half_open_at - first.opened_at,
        chrono::Duration::minutes(15),
        "the default cooldown"
    );
    assert!(
        opened["refusal"].as_str().is_some_and(
            |refusal| refusal.starts_with("circuit_open") && refusal.contains("half-opens at")
        ),
        "{opened}"
    );

    cooldown_passes(&pair, &drain);
    let probe = pair.running_leaf(&drain, 4);
    assert_eq!(pulls(&pair), 4, "the half-open breaker admits a probe");
    let waiting = pair.pass_with(&drain, 4);
    assert_eq!(waiting["breaker_state"], "half_open", "{waiting}");
    assert_eq!(waiting["admitted"], 0, "{waiting}");
    assert_prefix(waiting["refusal"].as_str(), "circuit_half_open");
    assert_eq!(pulls(&pair), 4, "no second claim while the probe runs");

    pair.leaf_fails_with(&probe, "candidate validation failed");
    let reopened = pair.pass_with(&drain, 4);
    assert_eq!(reopened["breaker_state"], "open", "{reopened}");
    assert_eq!(reopened["consecutive_failures"], 4, "{reopened}");
    assert_eq!(pulls(&pair), 4);
    let second = breaker(&pair, &drain);
    assert_eq!(second.failures, 4);
    assert_eq!(
        second.half_open_at - second.opened_at,
        chrono::Duration::minutes(30),
        "a failed probe doubles the wait"
    );

    cooldown_passes(&pair, &drain);
    let probe = pair.running_leaf(&drain, 4);
    assert_eq!(pulls(&pair), 5);
    pair.leaf_hands_off(&probe);
    let closed = pair.pass_with(&drain, 0);
    assert_eq!(closed["breaker_state"], "closed", "{closed}");
    assert_eq!(closed["consecutive_failures"], 0, "{closed}");
    assert!(closed["refusal"].is_null(), "{closed}");
    let state = drain_state(&pair, &drain);
    assert_eq!(state.pull_drain.pull_breaker, None);
    pair.running_leaf(&drain, 4);
    assert_eq!(pulls(&pair), 6, "a closed breaker admits again");
}

/// [ORB-15639] Orbit's refusal of an implementer's handoff (a deferral
/// naming a command outside the owner's gate list, say) blocks the task for
/// an operator to requeue, but says nothing about the host: it neither
/// extends nor resets the breaker's streak. Three genuine failures in a row
/// still open it.
fn contract_refusals_do_not_trip_the_breaker_but_genuine_failures_still_do() {
    let (pair, drain) = drain_pair(Pair::new(6), Pair::start_drain);
    let refusal = format!(
        "{CONTRACT_REFUSAL_MARKER}: `deferred_sandbox_validation` names the gate summary \
         `.orbit/tmp/gate.json`, which names `make ci-test-affected`, which is not one of the \
         owner's validation gates"
    );
    let mut refused_task = None;
    for (error, streak) in [
        (refusal.as_str(), 0),
        ("candidate validation failed", 1),
        (refusal.as_str(), 1),
        ("candidate validation failed", 2),
        (refusal.as_str(), 2),
        ("candidate validation failed", 3),
    ] {
        let leaf = pair.running_leaf(&drain, 1);
        refused_task.get_or_insert_with(|| pair.claimed_task(&leaf));
        pair.leaf_fails_with(&leaf, error);
        let pass = pair.pass_with(&drain, 0);
        assert!(error_of(&pass).is_empty(), "{pass}");
        assert_eq!(pass["consecutive_failures"], streak, "{error}: {pass}");
    }
    assert_eq!(
        pair.owner_status(&refused_task.unwrap()),
        "blocked",
        "a refused handoff still blocks its task"
    );
    let opened = pair.pass(&drain);
    assert_eq!(opened["breaker_state"], "open", "{opened}");
    assert_eq!(breaker(&pair, &drain).failure_classes, vec!["candidate"; 3]);
}

fn excluded(pass: &Value, crew: &str) -> Value {
    pass["crews"]["excluded"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|exclusion| exclusion["crew"] == crew)
        .cloned()
        .unwrap_or(Value::Null)
}

/// A `no-drain` backlog task is claimed by no pull follower.
fn no_drain_task_is_never_claimed_by_a_pull_follower() {
    let mut pair = Pair::new(0);
    let task = backlog_task_with_input(
        &pair.wire.owner,
        &pair.owner_repo,
        "src/no_drain.rs",
        None,
        json!({"tags": ["no-drain"]}),
    );
    pair.tasks.push(task.clone());
    let drain = pair.start_drain();
    let pass = pair.pass(&drain);
    assert_idle_pass(&pass);
    assert_no_admission(&pair);
    assert_eq!(pair.owner_status(&task), "backlog");
}

/// Read-only audit requirements are admitted through the closed owner bridge.
fn claimed_workspace_reads_are_satisfiable_before_a_leaf_is_created() {
    for tool in ["orbit.search", "orbit.task.list"] {
        let mut pair = Pair::new(0);
        let task = backlog_task_with_input(
            &pair.wire.owner,
            &pair.owner_repo,
            "src/audit.rs",
            None,
            json!({"required_tools": [tool]}),
        );
        pair.tasks.push(task.clone());
        let drain = pair.start_drain();
        let _leaf = pair.queued_leaf(&drain, 1);
        assert_eq!(pair.owner_claims().len(), 1, "{tool} must be claimable");
        assert_eq!(pair.owner_claims()[0]["claim"]["task_id"], task);
    }
}

/// A task requiring an owner-only tool that is not a coordination tool —
/// the codebase analytics of the ORB-23443 incident — is skipped by a
/// follower with the skip recorded, stays in the backlog for the owner, and
/// does not block a follower claim on a task whose tools all cross the
/// coordinator.
fn owner_only_required_tools_stay_in_backlog_for_the_owner() {
    let pair = Pair::new(0);
    let owner = &pair.wire.owner;
    let held = backlog_task_with_input(
        owner,
        &pair.owner_repo,
        "src/owner_only.rs",
        None,
        json!({"required_tools": ["orbit.codebase:analytics", "orbit.codebase:show"]}),
    );
    let drain = pair.start_drain();
    let idle = pair.pass(&drain);
    assert_idle_pass(&idle);
    assert!(
        pair.owner_claims().is_empty(),
        "no claim for an owner-only tool"
    );
    assert!(
        pair.leaf_runs().is_empty(),
        "no leaf for an owner-only tool"
    );
    assert_eq!(pair.owner_status(&held), "backlog");

    let request = pair.wire.calls("orbit.task.pull").pop().unwrap();
    let receipt = owner_call(&pair, "orbit.task.pull", request).unwrap();
    assert!(receipt["receipt"]["claim"].is_null(), "{receipt}");
    let reason = receipt["receipt"]["deferred_conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == held)
        .expect("the skip is recorded for the held task")["reason"]
        .as_str()
        .unwrap();
    assert!(reason.contains("orbit.codebase:analytics"), "{reason}");
    assert!(reason.contains("owner-only"), "{reason}");
    assert!(
        reason.contains("outside the closed claimed-owner bridge"),
        "{reason}"
    );
    assert_eq!(pair.owner_status(&held), "backlog");

    // The owner itself still admits the skipped task: owner-local dispatch
    // lists it and its implementer grant keeps the required tool.
    let local = action(owner, "list_backlog_tasks", &json!({})).unwrap();
    assert!(
        local["task_ids"].as_array().unwrap().contains(&json!(held)),
        "owner-local dispatch remains eligible: {local}"
    );
    let grant = orbit_core::test_support::EngineHost::new(owner.run())
        .resolve_activity_tool_denials(None, std::slice::from_ref(&held), "agent_implement", &[])
        .unwrap();
    assert!(
        orbit_types::workflow::tool_allowed("orbit.codebase:analytics", &grant.effective_tools),
        "{grant:?}"
    );

    // A task whose required tools all cross the coordinator is claimed.
    let supported = backlog_task_with_input(
        owner,
        &pair.owner_repo,
        "src/crossing.rs",
        None,
        json!({"required_tools": [
            "orbit.task.show", "orbit.search", "orbit.task.artifact:put", "proc.spawn",
        ]}),
    );
    let leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), supported);
    assert_eq!(pair.owner_claims().len(), 1);
    assert!(!pair.owner_has_claim_for_task(&held));
    assert_eq!(pair.owner_status(&held), "backlog");
}

/// Required tools must be satisfiable before a follower creates any claim or
/// leaf (F2026-10-352/353/354). Provenance never changes that authority.
fn unsatisfiable_claimed_requirements_stay_in_backlog_before_any_leaf() {
    let pair = Pair::new(0);
    let owner = &pair.wire.owner;
    let mut held = Vec::new();
    for tool in ["orbit.task.update", "orbit.task.recover:requeue"] {
        for automated in [false, true] {
            let file = format!("src/requirement{}.rs", held.len());
            let task = if automated {
                std::fs::write(pair.owner_repo.join(&file), "fn work() {}\n").unwrap();
                let definition = orbit_core::app::auto_task::auto_task_add(
                    owner.run(),
                    orbit_core::app::auto_task::AutoTaskAddParams {
                        name: format!("tool-routing-{}", held.len()),
                        description: "Preclaim requirement regression".into(),
                        schedule: orbit_types::workflow::AutoTaskSchedule::every_minutes(60),
                        template: serde_json::from_value(json!({
                            "title": "Automated tool requirement",
                            "description": "Same requirements as hand-authored work.",
                            "acceptance_criteria": ["Requirements remain satisfiable."],
                            "required_tools": [tool],
                            "context_files": [format!("file:{file}")],
                            "complexity": "low", "status": "backlog",
                        }))
                        .unwrap(),
                        dedupe: orbit_types::workflow::DedupePolicy::SkipIfOpen,
                    },
                )
                .unwrap();
                let task =
                    orbit_core::app::auto_task::auto_task_mint(owner.run(), &definition.name)
                        .unwrap();
                orbit_core::adapter::tool_execution::run_tool(
                    owner.run(),
                    "orbit.task.update",
                    json!({
                        "id": task.id, "plan": "1. Implement the requirement.", "model": "codex",
                    }),
                )
                .unwrap();
                // Minted implementation tasks await approval. Approve this one
                // so owner-local backlog dispatch sees the requirement.
                task::update_task_as_human(
                    owner.run(),
                    &task.id,
                    TaskUpdateParams {
                        status: Some(orbit_types::task::TaskStatus::Backlog),
                        ..Default::default()
                    },
                    "fixture-operator".into(),
                )
                .unwrap();
                task.id
            } else {
                backlog_task_with_input(
                    owner,
                    &pair.owner_repo,
                    &file,
                    None,
                    json!({"required_tools": [tool]}),
                )
            };
            held.push((task, tool));
        }
    }
    let local = action(owner, "list_backlog_tasks", &json!({})).unwrap();
    for (task, _) in &held {
        assert!(
            local["task_ids"].as_array().unwrap().contains(&json!(task)),
            "owner-local dispatch remains eligible: {local}"
        );
    }
    let drain = pair.start_drain();
    let idle = pair.pass(&drain);
    assert_idle_pass(&idle);
    assert!(
        pair.owner_claims().is_empty(),
        "no claim for unsatisfiable tools"
    );
    assert!(
        pair.leaf_runs().is_empty(),
        "no worktree setup or failed leaf"
    );
    let request = pair.wire.calls("orbit.task.pull").pop().unwrap();
    let receipt = owner_call(&pair, "orbit.task.pull", request.clone()).unwrap();
    assert!(receipt["receipt"]["claim"].is_null(), "{receipt}");
    assert_eq!(
        owner_call(&pair, "orbit.task.pull", request.clone()).unwrap(),
        receipt,
        "idle replay preserves the original exclusions"
    );
    let exclusions = receipt["receipt"]["deferred_conflicts"].as_array().unwrap();
    assert_eq!(exclusions.len(), held.len(), "{receipt}");
    for (task, tool) in &held {
        let reason = exclusions
            .iter()
            .find(|entry| entry["task_id"] == *task)
            .unwrap()["reason"]
            .as_str()
            .unwrap();
        assert!(reason.contains(tool), "{reason}");
        assert!(
            reason.contains(if *tool == "orbit.task.update" {
                "denied in claimed mode"
            } else {
                "outside the closed claimed-owner bridge"
            }),
            "{reason}"
        );
        assert_eq!(pair.owner_status(task), "backlog");
        assert_eq!(pair.owner_task(task)["required_tools"], json!([tool]));
        let mutation = orbit_core::adapter::tool_execution::run_tool(
            owner.run(),
            "orbit.task.update",
            json!({
                "id": task, "required_tools": [], "model": "codex",
            }),
        );
        assert!(mutation.is_err(), "requirements remain immutable");
        // The owner-local implementer keeps its existing activity admission.
        let grant = orbit_core::test_support::EngineHost::new(owner.run())
            .resolve_activity_tool_denials(None, std::slice::from_ref(task), "agent_implement", &[])
            .unwrap();
        assert_eq!(grant.requested_tools, vec![tool.to_string()]);
        assert!(orbit_types::workflow::tool_allowed(
            tool,
            &grant.effective_tools
        ));
    }
    for peers in held.as_chunks::<2>().0 {
        let reason = |task: &str| {
            exclusions
                .iter()
                .find(|entry| entry["task_id"] == task)
                .unwrap()["reason"]
                .clone()
        };
        assert_eq!(
            reason(&peers[0].0),
            reason(&peers[1].0),
            "hand-authored and auto-task records obey the same policy"
        );
    }

    let supported = backlog_task_with_input(
        owner,
        &pair.owner_repo,
        "src/supported.rs",
        None,
        json!({"required_tools": [
            "orbit.task.show", "orbit.task.add", "orbit.friction:add",
            "orbit.task.artifact:get", "orbit.task.artifact:put", "proc.spawn",
        ]}),
    );
    assert_eq!(
        owner_call(&pair, "orbit.task.pull", request).unwrap(),
        receipt,
        "adding eligible work does not alter a stored idle receipt"
    );
    let leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), supported);
    assert_eq!(pair.owner_claims().len(), 1);
    assert_eq!(pair.leaf_runs(), vec![leaf]);
    for (task, tool) in &held {
        assert!(!pair.owner_has_claim_for_task(task));
        assert_eq!(pair.owner_task(task)["required_tools"], json!([tool]));
    }
}

/// A follower whose window preflight cannot find crew `neon`'s CLI is
/// never handed a `neon` task [ORB-13941]. The owner admits the next
/// task it can run instead and, once only the unrunnable one is left, answers
/// idle and names it, so the task stays in the backlog for the owner or
/// another follower rather than being claimed and failed here.
fn a_follower_never_receives_a_claim_for_a_crew_its_window_cannot_run() {
    let pair = Pair::with_crews(&[Some("neon"), Some("sol")]);
    pair.follower_cli("antigravity", "orbit-test-no-such-provider-cli");
    let (unrunnable, runnable) = (&pair.tasks[0], &pair.tasks[1]);
    let (drain, leaf) = drain_with_leaf(&pair, Pair::start_drain);
    let first = pair.pass(&drain);
    let exclusion = excluded(&first, "neon");
    assert_eq!(exclusion["source"], "preflight", "{first}");
    assert!(
        exclusion["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("orbit-test-no-such-provider-cli")),
        "{first}"
    );
    pair.leaf_fails_with(&leaf, "candidate validation failed");
    let idle = pair.pass(&drain);
    assert_eq!(idle["admitted"], 0, "{idle}");

    let claims = pair.owner_claims();
    assert_eq!(claims.len(), 1, "{claims:#?}");
    assert_eq!(claims[0]["claim"]["task_id"], runnable.as_str());
    assert_eq!(pair.owner_status(unrunnable), "backlog");
    let pulls = pair.wire.calls("orbit.task.pull");
    assert_eq!(pulls.len(), 2, "{pulls:?}");
    for pull in &pulls {
        let runnable = pull["crews"]["runnable"]
            .as_array()
            .expect("declared crews");
        assert!(runnable.iter().any(|crew| crew == "sol"), "{pull}");
        assert!(runnable.iter().all(|crew| crew != "neon"), "{pull}");
    }
    let idle_receipt = pair
        .follower_jobs
        .local_pull_admissions()
        .unwrap()
        .into_iter()
        .find(|record| record.phase == LocalPullPhase::Idle)
        .and_then(|record| record.receipt)
        .expect("the owner answered idle");
    assert!(
        idle_receipt
            .crew_unavailable
            .iter()
            .any(|skipped| &skipped.task_id == unrunnable && skipped.reason.contains("antigravity")),
        "{idle_receipt:#?}"
    );

    let window = crew_window(&pair, &drain);
    assert!(window.checked_at.is_some());
    assert!(
        window
            .excluded
            .iter()
            .any(|exclusion| exclusion.crew == "neon"),
        "{window:#?}"
    );
}

/// The owner hands a follower only tasks whose `os:` tags its declared OS
/// satisfies [ORB-14005]. A Linux follower takes a task tagged for both OSes
/// and an untagged one, never the `os:macos` task, which the idle receipt
/// names and which stays in the owner's backlog until a macOS follower pulls
/// it.
fn a_follower_is_handed_only_tasks_its_os_satisfies() {
    let mut pair = Pair::new(3);
    let (mac, either, anywhere) = (
        pair.tasks[0].clone(),
        pair.tasks[1].clone(),
        pair.tasks[2].clone(),
    );
    for (task, tags) in [
        (&mac, json!(["os:macos"])),
        (&either, json!(["os:linux", "os:macos"])),
    ] {
        orbit_core::adapter::tool_execution::run_tool(
            pair.wire.owner.run(),
            "orbit.task.update",
            json!({"id": task, "tags": tags, "model": "codex"}),
        )
        .expect("tag owner task");
    }
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Linux));
    let drain = pair.start_drain();

    for _ in 0..2 {
        let leaf = pair.running_leaf(&drain, 1);
        pair.leaf_fails_with(&leaf, "candidate validation failed");
    }
    pair.pass(&drain);
    let claimed = |pair: &Pair| {
        pair.owner_claims()
            .iter()
            .map(|claim| claim["claim"]["task_id"].as_str().unwrap().to_string())
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        claimed(&pair),
        BTreeSet::from([either.clone(), anywhere.clone()])
    );
    assert_eq!(pair.owner_status(&mac), "backlog");
    let pulls = pair.wire.calls("orbit.task.pull");
    assert!(pulls.iter().all(|pull| pull["os"] == "linux"), "{pulls:?}");
    let idle = pair
        .follower_jobs
        .local_pull_admissions()
        .unwrap()
        .into_iter()
        .rev()
        .filter(|record| record.phase == LocalPullPhase::Idle)
        .find_map(|record| record.receipt)
        .expect("the owner answered idle");
    assert!(
        idle.os_unavailable
            .iter()
            .any(|skipped| skipped.task_id == mac
                && skipped
                    .reason
                    .contains("waits for a macos host (os:macos); the executor runs linux")),
        "{idle:#?}"
    );

    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Macos));
    let mac_drain = pair.start_drain();
    pair.pass(&mac_drain);
    assert_eq!(claimed(&pair), BTreeSet::from([mac, either, anywhere]));
    assert_eq!(
        pair.wire.calls("orbit.task.pull").last().unwrap()["os"],
        "macos"
    );
}

/// A claimed leaf whose provider refused to authenticate gives its claim
/// back [ORB-13941]: the owner's task returns to the backlog rather than
/// `blocked`, the failure breaker does not count it, and the drain offers
/// that crew no more for the rest of its window, so the same task is not
/// pulled straight back to fail the same way.
fn a_provider_auth_failure_releases_the_claim_and_excludes_the_crew_for_the_window() {
    a_provider_failure_releases_the_claim(
        "[provider_unavailable] claude provider authentication failure (HTTP 401): \
         Failed to authenticate: OAuth token revoked. Please log in again or contact your administrator.",
        "OAuth token revoked",
    );
}

/// [ORB-14149] Likewise a claimed leaf whose provider said its selected model
/// was at capacity: recovery could not change that and an immediate rerun
/// would use the same model, so the claim goes back to the owner's backlog.
fn a_provider_capacity_failure_releases_the_claim_and_excludes_the_crew_for_the_window() {
    a_provider_failure_releases_the_claim(
        "[provider_capacity] cli subprocess exited with code 1: codex provider reported the \
         selected model at capacity: Selected model is at capacity. Please try a different model.",
        "Selected model is at capacity",
    );
}

/// The settlement of a claimed `sol` leaf that ended on `diagnostic`, a typed
/// provider failure whose provider text includes `reason`.
fn a_provider_failure_releases_the_claim(diagnostic: &str, reason: &str) {
    let pair = Pair::with_crews(&[Some("sol")]);
    let (drain, leaf) = drain_with_leaf(&pair, Pair::run_drain);
    let task = pair.claimed_task(&leaf);
    pair.leaf_fails_with(&leaf, diagnostic);

    let pass = pair.pass(&drain);
    assert_eq!(pair.owner_status(&task), "backlog", "{pass}");
    assert_eq!(pass["consecutive_failures"], 0, "{pass}");
    assert_eq!(pass["admitted"], 0, "{pass}");
    let exclusion = excluded(&pass, "sol");
    assert_eq!(exclusion["source"], "provider_unavailable", "{pass}");
    assert!(
        exclusion["reason"]
            .as_str()
            .is_some_and(|text| text.contains(task.as_str())
                && text.contains(reason)
                && !text.contains("[provider_")),
        "the reason quotes the provider without Orbit's marker: {pass}"
    );

    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    let release = &settles[0]["settlement"]["Release"];
    assert_eq!(
        release["provider_unavailable"]["crew"], "sol",
        "{settles:?}"
    );
    let claims = pair.owner_claims();
    assert_eq!(
        claims.len(),
        1,
        "the released task is not pulled back: {claims:#?}"
    );
    assert_eq!(claims[0]["claim"]["phase"], "revoked");
    assert!(
        comments_of(&pair.owner_task(&task)).contains("could not use the provider of crew `sol`"),
        "{}",
        pair.owner_task(&task)
    );
    let pulls = pair.wire.calls("orbit.task.pull");
    let last = pulls.last().expect("the pass asked again");
    assert!(
        last["crews"]["excluded"]
            .as_array()
            .is_some_and(|excluded| excluded.iter().any(|exclusion| exclusion["crew"] == "sol")),
        "{last}"
    );

    let window = crew_window(&pair, &drain);
    assert!(
        window
            .runnable
            .as_ref()
            .is_some_and(|runnable| !runnable.iter().any(|crew| crew == "sol")),
        "{window:#?}"
    );
}

/// [ORB-14262] One provider's authentication failure closes every crew that
/// resolves to it. `sonnet` is configured as the `anthropic` alias of
/// `claude`, so a 401 on `opus` must keep `sonnet` out of the window while
/// `sol`, on codex, is still admitted.
fn a_provider_auth_failure_excludes_every_crew_of_that_provider() {
    let config = "\
[workflow]
default_crew = \"sol\"

[crews.opus]
provider = \"claude\"
model = \"claude-opus\"

[crews.sonnet]
provider = \"anthropic\"
model = \"claude-sonnet\"

[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"
";
    // Oldest first, which is admission order: opus fails, then sonnet would
    // be next if the alias were still runnable, and sol is the other provider.
    let pair = Pair::with_configs(config, config, &[Some("opus"), Some("sonnet"), Some("sol")]);
    let (opus, sonnet, sol) = (
        pair.tasks[0].clone(),
        pair.tasks[1].clone(),
        pair.tasks[2].clone(),
    );
    let (drain, leaf) = drain_with_leaf(&pair, Pair::run_drain);
    assert_eq!(pair.claimed_task(&leaf), opus);

    pair.leaf_fails_with(
        &leaf,
        "[provider_unavailable] claude provider authentication failure (HTTP 401): \
         Failed to authenticate: OAuth token revoked. Please log in again or contact your administrator.",
    );
    let pass = pair.pass(&drain);

    for crew in ["opus", "sonnet"] {
        let exclusion = excluded(&pass, crew);
        assert_eq!(
            exclusion["source"], "provider_unavailable",
            "{crew}: {pass}"
        );
        assert!(
            exclusion["reason"].as_str().is_some_and(
                |text| text.contains(opus.as_str()) && text.contains("OAuth token revoked")
            ),
            "{crew}: {pass}"
        );
    }
    assert!(excluded(&pass, "sol").is_null(), "{pass}");

    let claims = pair.owner_claims();
    let phase = |task: &str| {
        claims.iter().find_map(|claim| {
            (claim["claim"]["task_id"] == task).then(|| claim["claim"]["phase"].as_str().unwrap())
        })
    };
    assert_eq!(phase(&opus), Some("revoked"), "{claims:#?}");
    assert_eq!(
        phase(&sonnet),
        None,
        "the alias crew is not admitted: {claims:#?}"
    );
    // This test binary cannot re-exec a worker, so the admitted sol leaf's
    // launch fails and the owner holds that task. The claim phase is the
    // launch failure, which is how an admitted crew shows up here.
    assert!(
        launch_refused(&pass),
        "sol was admitted far enough to launch: {pass}"
    );
    assert_eq!(
        phase(&sol),
        Some("failed"),
        "the other provider is admitted, then its launch prerequisite holds it: {claims:#?}"
    );
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert!(
        settles.iter().any(|call| {
            call["settlement"]["Release"]["failure"]["reason"]
                .as_str()
                .is_some_and(|summary| summary.starts_with("leaf launch failed"))
        }),
        "sol's admission reached launch: {settles:?}"
    );
    assert_eq!(pair.owner_status(&sonnet), "backlog");
    assert_eq!(pair.owner_status(&opus), "backlog");
    assert_eq!(
        pair.owner_status(&sol),
        "blocked",
        "the launch prerequisite holds the admitted task"
    );

    let window = crew_window(&pair, &drain);
    let runnable = window.runnable.as_ref().expect("preflight ran");
    assert!(
        window.host_suppressed.is_some(),
        "launch failure suppresses the follower: {window:#?}"
    );
    assert!(
        runnable
            .iter()
            .all(|crew| crew != "opus" && crew != "sonnet"),
        "{window:#?}"
    );
}

/// [ORB-20400] A crew window matches by crew family. `opus@medium` shares
/// `opus`'s model and account, so it is runnable while `opus` is, and an
/// authentication failure on `opus` keeps it out of the window too, for
/// delivery and for review.
fn a_provider_auth_failure_excludes_the_crews_effort_references_too() {
    let config = "\
[workflow]
default_crew = \"sol\"

[crews.opus]
provider = \"claude\"
model = \"claude-opus\"

[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"
";
    let pair = Pair::with_configs(config, config, &[Some("opus"), Some("sol")]);
    let (drain, leaf) = drain_with_leaf(&pair, Pair::run_drain);
    assert_eq!(pair.claimed_task(&leaf), pair.tasks[0]);
    let healthy = crew_window(&pair, &drain).capability();
    assert_eq!(
        healthy.unrunnable_reason(Some("opus@medium")),
        None,
        "an effort reference is runnable while its crew is: {healthy:#?}"
    );

    pair.leaf_fails_with(
        &leaf,
        "[provider_unavailable] claude provider authentication failure (HTTP 401): \
         Failed to authenticate: OAuth token revoked. Please log in again or contact your administrator.",
    );
    pair.pass(&drain);

    let window = crew_window(&pair, &drain);
    let capability = window.capability();
    for crew in ["opus", "opus@medium", "opus@high"] {
        assert!(
            capability
                .unrunnable_reason(Some(crew))
                .is_some_and(|reason| reason.contains("is excluded on the executor")
                    && reason.contains("OAuth token revoked")),
            "{crew}: {window:#?}"
        );
        assert!(
            window.reviewer_unrunnable_reason(crew).is_some(),
            "{crew} cannot review either: {window:#?}"
        );
    }
}

/// [ORB-14258] A claimed leaf whose required validation failed on its base
/// exactly as on the candidate releases its claim with the hold. The owner's
/// task returns to the backlog under that hold, and the failure breaker does
/// not count it. The owner's admission withholds the task while the base still
/// points at the red commit and after it moves to another failing tip, then
/// offers it once the owner's clock tick records that the required command
/// passes on the new base. Pull admission never re-checks it [ORB-14739].
fn a_red_base_failure_releases_the_claim_until_the_command_passes() {
    let pair = Pair::new(1);
    let repo = &pair.owner_repo;
    git(repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
    std::fs::write(
        repo.join("Makefile"),
        "ci-lint:\n\t@echo lint is red >&2; exit 2\n",
    )
    .unwrap();
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "red base"]);
    let red = git(repo, &["rev-parse", "HEAD"]).trim().to_string();
    let hold = BaselineRedHold {
        base_ref: "main".into(),
        base_sha: red.clone(),
        command: "make ci-lint".into(),
        run_id: String::new(),
        selection: None,
        failures: Default::default(),
    };
    let (drain, leaf) = drain_with_leaf(&pair, Pair::run_drain);
    let task = pair.claimed_task(&leaf);
    pair.leaf_fails_with(
        &leaf,
        &hold.text(&format!(
            "required validation 'make ci-lint' fails on base {red} exactly as on the candidate"
        )),
    );

    let pass = pair.pass(&drain);
    assert_eq!(pair.owner_status(&task), "backlog", "{pass}");
    assert_eq!(pass["consecutive_failures"], 0, "{pass}");
    assert_eq!(
        pass["admitted"], 0,
        "the held task is not pulled back: {pass}"
    );
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    let released = &settles[0]["settlement"]["Release"]["baseline_red"];
    assert_eq!(released["base_sha"], red.as_str(), "{settles:?}");
    assert_eq!(released["command"], "make ci-lint", "{settles:?}");
    assert_eq!(
        settles[0]["settlement"]["Release"]["failure"]["class"], "baseline_red",
        "[ORB-14257] the release is typed: {settles:?}"
    );
    let owner_task = pair.owner_task(&task);
    let latest = owner_task["history"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|entry| !entry["to_status"].is_null())
        .cloned()
        .unwrap();
    assert_eq!(latest["event"], BASELINE_RED_HOLD_EVENT, "{owner_task:#}");
    assert_eq!(
        latest["note"].as_str().and_then(BaselineRedHold::from_text),
        Some(BaselineRedHold {
            run_id: leaf.clone(),
            selection: None,
            ..hold.clone()
        }),
        "{owner_task:#}"
    );
    assert!(
        comments_of(&owner_task).contains("no pull request was opened"),
        "{owner_task:#}"
    );

    let leaves = pair.leaf_runs();
    let still_red = pair.pass(&drain);
    assert_eq!(still_red["admitted"], 0, "{still_red}");
    assert_eq!(
        pair.leaf_runs(),
        leaves,
        "no leaf is created for the held task"
    );
    assert_eq!(pair.owner_status(&task), "backlog");

    std::fs::write(
        repo.join("Makefile"),
        "ci-lint:\n\t@echo lint is still red >&2; exit 2\n",
    )
    .unwrap();
    git(repo, &["add", "Makefile"]);
    git(repo, &["commit", "-q", "-m", "still red"]);
    let refresh = task::refresh_baseline_holds(pair.wire.owner.run(), None).unwrap();
    assert_eq!(refresh.held, vec![task.clone()], "{refresh:?}");
    let moved_red = pair.pass(&drain);
    assert_eq!(
        moved_red["admitted"], 0,
        "the new tip is still red: {moved_red}"
    );
    assert_eq!(pair.leaf_runs(), leaves, "a still-red base is not pulled");

    std::fs::write(repo.join("Makefile"), "ci-lint:\n\t@echo lint-ok\n").unwrap();
    git(repo, &["add", "Makefile"]);
    git(repo, &["commit", "-q", "-m", "fix lint"]);
    let unchecked = pair.pass(&drain);
    assert_eq!(
        unchecked["admitted"], 0,
        "admission waits for the tick's verdict on the green tip: {unchecked}"
    );
    assert_eq!(pair.leaf_runs(), leaves);
    let refresh = task::refresh_baseline_holds(pair.wire.owner.run(), None).unwrap();
    assert_eq!(refresh.lifted, vec![task.clone()], "{refresh:?}");
    let next = pair.queued_leaf(&drain, 1);
    assert_eq!(
        pair.claimed_task(&next),
        task,
        "the required command passes on the new base, so the task is offered again"
    );
}

/// [ORB-13901] While sustained host pressure throttles the follower, its
/// drain requests no claim but still delivers a settlement it owes; once
/// memory is back below its resume mark the next pass pulls again.
fn a_throttled_pull_drain_keeps_settling_and_pulls_again_below_resume() {
    let mut pair = Pair::new(2);
    let probe = crate::dispatch_admission::PressureProbe::calm();
    pair.follower =
        orbit_core::runtime::with_host_resource_probe(pair.follower.clone(), probe.clone());
    let drain = pair.start_drain();

    // A launched candidate fails and its settlement reply is lost, so
    // the drain owes the owner that settlement.
    let leaf = pair.running_leaf(&drain, 1);
    pair.leaf_fails_with(&leaf, "candidate validation failed");
    pair.wire.lose_next_reply("orbit.drain.claim.settle");
    let owed = pair.pass(&drain);
    assert!(error_of(&owed).contains("dropped"), "{owed}");
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        1
    );

    probe.sustain_memory(&pair.follower, 96.0);
    let held = pair.pass(&drain);
    assert_throttled(&held, "memory");
    assert_eq!(held["sleep_seconds"], 30, "a throttled drain polls: {held}");
    assert_eq!(pulls(&pair), 1, "no new claim");
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0,
        "the owed settlement is delivered while throttled"
    );
    assert_eq!(pair.wire.calls("orbit.drain.claim.settle").len(), 2);
    let unclaimed = pair
        .tasks
        .iter()
        .filter(|id| pair.owner_status(id) == "backlog")
        .count();
    assert_eq!(unclaimed, 1, "the second task stays on the owner");
    let recorded = drain_state(&pair, &drain)
        .pull_drain
        .drain_last_pass
        .and_then(|pass| pass.resource_throttle)
        .expect("the pull pass records the throttle");
    assert_eq!(recorded.resources[0].percent, 96.0);
    let counters = pass_counters(&pair, &drain);
    assert_eq!(
        counters.outcome(DrainPassOutcome::Throttle),
        1,
        "{counters:?}"
    );
    assert_eq!(
        counters.throttle_by_resource,
        BTreeMap::from([("memory".to_string(), 1)]),
        "{counters:?}"
    );

    probe.memory(70.0, Utc::now());
    let resumed = pair.pass(&drain);
    assert!(launch_refused(&resumed), "{resumed}");
    assert_eq!(resumed["resource_throttle"], Value::Null, "{resumed}");
    assert_eq!(pulls(&pair), 2);
}

/// [ORB-15637] A pull claim runs on the follower, so only the follower's own
/// host pressure gates it. With the owner held on CPU, the owner's own
/// discovery stands down, yet a calm follower still claims. With
/// the follower held on CPU and the owner calm, the follower requests nothing
/// and reports its own throttle, not an admission refusal.
fn a_pull_claim_is_gated_by_the_follower_host_never_the_owner() {
    let owner_probe = crate::dispatch_admission::PressureProbe::calm();
    let mut pair = Pair::with_owner(2, |owner| {
        orbit_core::runtime::with_host_resource_probe(owner, owner_probe.clone())
    });
    let follower_probe = crate::dispatch_admission::PressureProbe::calm();
    pair.follower = orbit_core::runtime::with_host_resource_probe(
        pair.follower.clone(),
        follower_probe.clone(),
    );
    let drain = pair.start_drain();

    owner_probe.sustain(&pair.wire.owner, |probe| probe.cpu(Some(231.0)));
    let owner_hold = pair
        .wire
        .owner
        .resource_admission()
        .throttle
        .expect("the owner is throttled on CPU");
    assert_eq!(owner_hold.resources[0].resource, "cpu", "{owner_hold:?}");
    let discovery = orbit_core::unit::distributed::drain_entry_admission(
        pair.wire.owner.host(),
        DrainEntryPoint::ExplicitShip,
        &[],
    )
    .unwrap();
    assert_eq!(
        discovery.refusal.map(|refusal| refusal.code()),
        Some(RESOURCE_THROTTLED),
        "the owner's own discovery stands down"
    );

    // The fixture cannot launch the claimed leaf, so the pass ends at that
    // launch: the claim itself is what the owner's throttle never stopped.
    let claimed = pair.pass(&drain);
    assert!(launch_refused(&claimed), "{claimed}");
    assert_eq!(claimed["resource_throttle"], Value::Null, "{claimed}");
    assert!(
        !claimed.to_string().contains(RESOURCE_THROTTLED),
        "no throttle held the claim: {claimed}"
    );
    assert_eq!(
        pulls(&pair),
        1,
        "the calm follower requests a claim while the owner is throttled"
    );
    assert_eq!(pair.owner_claims().len(), 1, "the owner admitted it");

    // The owner calms; the follower is now the one under pressure. A new
    // drain, because the refused launch suppressed this host for the first
    // drain's window.
    owner_probe.cpu(Some(10.0));
    owner_probe.memory(10.0, Utc::now());
    assert!(pair.wire.owner.resource_admission().throttle.is_none());
    let drain = pair.start_drain();
    follower_probe.sustain(&pair.follower, |probe| probe.cpu(Some(195.0)));
    let held = pair.pass(&drain);
    assert_throttled(&held, "cpu");
    assert_eq!(held["refusal"], Value::Null, "{held}");
    assert_eq!(pulls(&pair), 1, "no new claim");
    let recorded = recorded_pass(&pair.follower, &drain);
    assert_eq!(
        recorded
            .resource_throttle
            .as_ref()
            .map(|throttle| throttle.resources[0].resource.as_str()),
        Some("cpu"),
        "the follower's own throttle is what held it: {recorded:?}"
    );
    assert_eq!(recorded.admission_refusal, None, "{recorded:?}");
}

/// A local drain's admission of `task` on the owner, as its gate leaves it
/// while waiting for context locks: the wrapper and gate carry the task, and
/// the task is still `backlog` with nothing reserved.
pub(super) fn local_drain_admission(owner: &OrbitRuntime, task: &str) -> Vec<String> {
    let jobs = job_store(owner);
    ["task_auto_pipeline", "task_gate_pipeline"]
        .into_iter()
        .map(|job| {
            jobs.insert_job_run(job, 1, Utc::now(), Some(json!({"task_ids": [task]})), None)
                .expect("local run")
                .run_id
        })
        .collect()
}

/// [ORB-13918] A task the owner's local drain admitted is not pulled while
/// that admission is live, even though its gate has not yet moved it out of
/// `backlog` or reserved its footprint; once the local runs end, it is.
fn a_task_a_local_drain_admitted_is_not_pulled_until_that_admission_ends() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    let local = local_drain_admission(&pair.wire.owner, &task);
    for run in &local {
        set_run_state(&pair.wire.owner, run, "retrying");
    }
    let drain = pair.start_drain();

    let held = pair.pass(&drain);
    assert!(error_of(&held).is_empty(), "{held}");
    assert!(pair.owner_claims().is_empty(), "{:#?}", pair.owner_claims());
    assert_eq!(pair.owner_status(&task), "backlog");
    assert!(pair.leaf_runs().is_empty());

    let owner_jobs = job_store(&pair.wire.owner);
    for run in &local {
        set_run_state(&pair.wire.owner, run, "running");
        owner_jobs
            .finalize_job_run(run, JobRunState::Cancelled, Utc::now(), None)
            .unwrap();
    }
    let released = pair.pass(&drain);
    assert!(launch_refused(&released), "{released}");
    let claims = pair.owner_claims();
    assert_eq!(claims.len(), 1, "{claims:#?}");
    assert_eq!(claims[0]["claim"]["task_id"], task.as_str());
}

fn gate_input(task: &str) -> Value {
    json!({
        "job_name": "task_pr_pipeline",
        "run_input": {"task_ids": [task]},
        "admission_task_ids": [task],
        "admission_workflow": "worktree_setup",
        "timeout_seconds": 5,
    })
}

/// [ORB-13918] While a follower's claim on a task is live, the owner's local
/// drain neither selects it nor lets a gate that queued it before the claim
/// landed dispatch it: the gate's pre-dispatch admission stops as a no-op and
/// no delivery run starts.
fn a_task_under_a_live_claim_is_never_admitted_by_the_local_drain() {
    let pair = Pair::new(1);
    let task = pair.tasks[0].clone();
    start_with_lost_pull(&pair);
    let claims = pair.owner_claims();
    assert_eq!(claims.len(), 1, "{claims:#?}");
    assert_eq!(claims[0]["claim"]["phase"], "claimed");
    let owner = &pair.wire.owner;

    let wave = classify(owner, json!({"max_active_leaf_runs": 4}));
    assert_eq!(wave["loose_task_ids"], json!([]), "{wave}");

    let gate = action(owner, "invoke_and_wait", &gate_input(&task)).expect("gate dispatch");
    assert_eq!(gate["skipped"], true, "{gate}");
    assert_eq!(gate["status"], "success", "{gate}");
    assert!(gate.get("error").is_none(), "{gate}");
    let owner_jobs = job_store(owner);
    assert!(
        owner_jobs
            .list_job_runs("task_pr_pipeline")
            .unwrap()
            .is_empty(),
        "no local delivery run starts beside the claim"
    );
    assert_eq!(pair.only_owner_claim()["claim"]["phase"], "claimed");

    // Replay is a fresh admission too, including older singular task input.
    for input in [json!({"task_ids": [task]}), json!({"task_id": task})] {
        let source = owner_jobs
            .insert_job_run("replay_fixture", 1, Utc::now(), Some(input), None)
            .unwrap();
        let before = orbit_core::app::run::list_job_runs(owner.run(), Default::default()).unwrap();
        let foreground =
            orbit_core::app::run::replay_job_run(owner.run(), &source.run_id).unwrap_err();
        let detached = orbit_core::app::run::submit_replay_run(
            owner.run(),
            &source.run_id,
            None,
            None,
            JobRunTrigger::dashboard(),
        )
        .unwrap_err();
        for error in [foreground, detached] {
            assert!(matches!(error, OrbitError::PolicyDenied(_)), "{error:?}");
        }
        assert_eq!(
            orbit_core::app::run::list_job_runs(owner.run(), Default::default()).unwrap(),
            before,
            "a replay cannot admit beside the live claim"
        );
    }
}

/// [ORB-15514] The owner's drain admits its wave through the pull admission
/// section, so a follower pulling after the wave, but before the wave's gate
/// has reserved anything, is handed neither the admitted task nor a task
/// overlapping its footprint.
fn a_pull_after_an_owner_wave_cannot_take_the_footprint_it_admitted() {
    let pair = Pair::new(1);
    let owner = &pair.wire.owner;
    let admitted = pair.tasks[0].clone();
    let overlapping = backlog_task(owner, &pair.owner_repo, "src/f0.rs", None);

    let wave = classify(owner, json!({"max_active_leaf_runs": 4}));
    assert_eq!(wave["loose_task_ids"], json!([admitted]), "{wave}");

    // Nothing has reserved the footprint or carries the task in a live run
    // yet: only the wave's admission stands between the pull and a claim.
    let drain = pair.start_drain();
    let pass = pair.pass(&drain);
    assert!(error_of(&pass).is_empty(), "{pass}");
    assert!(pair.owner_claims().is_empty(), "{:#?}", pair.owner_claims());
    assert_eq!(pair.owner_status(&admitted), "backlog");
    assert_eq!(pair.owner_status(&overlapping), "backlog");
}

/// [ORB-15514] A follower's live claim on a footprint is named wherever the
/// owner waits on it: the drain's recorded hold reason, readiness, and a gate
/// whose wait budget runs out, which defers its task to the backlog and ends
/// its run successfully instead of failing it.
fn a_wait_on_a_claimed_footprint_names_the_claim_and_a_starved_gate_defers() {
    let pair = Pair::new(1);
    let claimed = pair.tasks[0].clone();
    start_with_lost_pull(&pair);
    let claim = pair.only_owner_claim();
    let claim_id = claim["claim"]["claim_id"].as_str().unwrap().to_string();
    let owner = &pair.wire.owner;
    let waiting = backlog_task(owner, &pair.owner_repo, "src/f0.rs", None);

    // The drain's hold reason.
    let owner_jobs = job_store(owner);
    let local_drain = owner_jobs
        .insert_job_run("workspace_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    orbit_core::app::run::write_run_state(
        owner.stored(),
        &local_drain.run_id,
        &PipelineState::new(local_drain.run_id.clone(), local_drain.job_id, json!({})),
    )
    .unwrap();
    let local_drain = local_drain.run_id;
    let wave = classify(
        owner,
        json!({"run_id": local_drain, "max_active_leaf_runs": 4}),
    );
    assert_eq!(wave["loose_task_ids"], json!([]), "{wave}");
    let pass = recorded_pass(owner, &local_drain);
    let held = pass
        .excluded
        .iter()
        .chain(&pass.deferred)
        .find(|task| task.task_id == waiting)
        .unwrap_or_else(|| panic!("the pass records the waiting task: {pass:#?}"));
    assert_eq!(held.blocked_by, vec![claimed.clone()], "{held:?}");
    let detail = held.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains(&claim_id) && detail.contains(FOLLOWER),
        "the hold names the claim and its machine: {held:?}"
    );

    // Readiness.
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(owner.run(), &[], None, 50, &[])
            .unwrap();
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == waiting.as_str())
        .unwrap_or_else(|| panic!("readiness lists the waiting task: {readiness:#}"));
    assert_eq!(entry["eligible"], false, "{entry}");
    let claims = entry["blocking_claims"]
        .as_array()
        .expect("blocking claims");
    assert_eq!(claims.len(), 1, "{entry}");
    assert_eq!(claims[0]["task_id"], claimed.as_str(), "{entry}");
    assert_eq!(claims[0]["claim_id"], claim_id.as_str(), "{entry}");
    assert_eq!(claims[0]["machine_id"], FOLLOWER, "{entry}");

    // A gate whose wait budget runs out while the claim holds the footprint,
    // run from the shipped job and activities.
    init_workspace_at_root(
        &owner.global_root(),
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("seed shipped gate job and activities");
    let owner = calm_host(orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(&owner.global_root(), &pair.owner_repo.join(".orbit"))
            .unwrap(),
        Some(OWNER.into()),
    ));
    let gate_job =
        orbit_core::app::run::show_job_catalog_entry(owner.host(), "task_gate_pipeline").unwrap();
    let dependent = backlog_task(&owner, &pair.owner_repo, "src/dependent.rs", None);
    orbit_core::adapter::tool_execution::run_tool(
        owner.run(),
        "orbit.task.update",
        json!({"id": dependent, "dependencies": [claimed], "model": "codex"}),
    )
    .unwrap();
    // Fake only the loop's monotonic clock and sleeper. Real shipped actions,
    // reservation conflicts, deferral audit and child admission still execute.
    for (budget, interval, iterations, sleeps) in [
        (0, 30, 0, vec![]),
        (1, 30, 1, vec![1]),
        (3, 1, 3, vec![1, 1, 1]),
        (3, 2, 2, vec![2, 1]),
    ] {
        for target in [&waiting, &dependent] {
            let elapsed = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
            let observed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let clock_elapsed = elapsed.clone();
            let sleep_elapsed = elapsed.clone();
            let sleep_observed = observed.clone();
            let epoch = std::time::Instant::now();
            let gate = orbit_engine::test_support::with_loop_clock(
                move || epoch + clock_elapsed.get(),
                move |delay| {
                    sleep_observed.borrow_mut().push(delay);
                    sleep_elapsed.set(sleep_elapsed.get() + delay);
                },
                || {
                    orbit_core::app::run::run_job_v2_from_yaml(
                        owner.run(),
                        &gate_job.path,
                        json!({
                            "task_ids": [target],
                            "mode": "local",
                            "max_wait_seconds": budget,
                            "poll_interval_seconds": interval,
                        }),
                    )
                    .expect("gate run")
                },
            );
            assert_eq!(elapsed.get(), Duration::from_secs(budget));
            assert_eq!(
                *observed.borrow(),
                sleeps
                    .iter()
                    .copied()
                    .map(Duration::from_secs)
                    .collect::<Vec<_>>()
            );
            assert_eq!(gate.pipeline["wait_for_window"]["iterations"], iterations);
            assert_eq!(gate.pipeline["wait_for_window"]["timed_out"], true);
            if budget == 0 {
                assert!(
                    gate.pipeline.get("reserve").is_none(),
                    "zero budget must never reserve"
                );
            }

            assert!(
                gate.success,
                "a starved gate defers, never fails: {gate:#?}"
            );
            let deferral = &gate.pipeline["starvation_check"];
            assert_eq!(deferral["deferred"], true, "{deferral}");
            assert_eq!(deferral["max_wait_seconds"], budget as f64);
            assert_eq!(
                deferral["blocking_task_ids"],
                json!([claimed]),
                "{deferral}"
            );
            assert_eq!(
                deferral["blocking_claims"][0]["claim_id"],
                claim_id.as_str(),
                "{deferral}"
            );
            let dispatch = &gate.pipeline["dispatch_child"];
            assert_eq!(dispatch["skipped"], true, "{dispatch}");
            assert_eq!(dispatch["status"], "success", "{dispatch}");
            assert_eq!(dispatch["deferral"], *deferral, "{dispatch}");
            assert!(
                owner_jobs
                    .list_job_runs("task_local_pipeline")
                    .unwrap()
                    .is_empty(),
                "a deferred gate dispatches no delivery run"
            );
            assert_eq!(pair.owner_status(target), "backlog");
            if target == &dependent {
                assert_eq!(deferral["waiting_on_deps"], json!([claimed]));
            }
            assert_eq!(pair.only_owner_claim()["claim"]["phase"], "claimed");
        }
    }
    // Exercise late-grant cleanup through the real public action boundary.
    let free = backlog_task(&owner, &pair.owner_repo, "src/late.rs", None);
    let reservation = action(
        &owner,
        "reserve_locks",
        &json!({"task_ids": [free], "ttl_seconds": 60}),
    )
    .unwrap();
    assert_eq!(reservation["reserved"], true);
    let deferred = action(&owner, "gate_starvation_defer", &json!({"task_ids": [free], "max_wait_seconds": 1, "expired": true, "reservation": reservation})).unwrap();
    assert_eq!(deferred["deferred"], true);
    assert_eq!(deferred["reservation"]["reserved"], false);
    let mut released = reservation.clone();
    released["reserved"] = json!(false);
    assert_eq!(
        deferred["reservation"], released,
        "late release preserves all grant metadata"
    );
    for reserved in [json!(true), json!(" true ")] {
        let legacy = action(
            &owner,
            "gate_starvation_defer",
            &json!({"task_ids": [free], "reserved": reserved}),
        )
        .unwrap();
        assert_eq!(legacy, json!({"deferred": false, "reservation": {}}));
    }
    let locks =
        orbit_core::adapter::tool_execution::run_tool(owner.run(), "orbit.task.locks", json!({}))
            .unwrap();
    assert!(
        locks["by_reservation"]
            .as_array()
            .unwrap()
            .iter()
            .all(|held| held["reservation_id"] != reservation["reservation_id"]),
        "a late grant must be released: {locks}"
    );
    assert_eq!(pair.owner_status(&free), "backlog");
}

/// A task that keeps an admissible status but is refused at dispatch (a pilot
/// hold, or a pilot receipt that cannot be decoded) stops the gate as a failed
/// child whose reason and audit record carry the admission error, never a
/// claim that its status changed. A status that really left the admissible set
/// still reports a withdrawal.
fn a_held_backlog_task_reports_the_hold_at_dispatch_not_a_status_change() {
    let pair = Pair::new(3);
    let owner = &pair.wire.owner;
    let gate = |task: &str| {
        orbit_core::test_support::EngineHost::new(owner.run())
            .run_deterministic(
                "invoke_and_wait",
                &json!({"run_id": "parent-run"}),
                &gate_input(task),
                ToolContext::default(),
            )
            .expect("gate dispatch")
    };
    let audit_reason = |command: &str| {
        let events =
            orbit_core::app::audit::list_audit_events(owner.stored(), None, None, None, None, 1000)
                .expect("audit events");
        let event = events
            .iter()
            .find(|event| event.command == command)
            .unwrap_or_else(|| panic!("no {command} audit event"));
        let payload: Value =
            serde_json::from_str(event.arguments_json.as_deref().unwrap()).unwrap();
        assert_eq!(payload["outcome"], command.trim_start_matches("gate."));
        payload["reason"].as_str().unwrap().to_string()
    };

    // A host-operational pilot hold recorded after the gate was admitted.
    let held = pair.tasks[0].clone();
    super::pilot::apply_assessment(
        &pair,
        "The owner-side repair is observable.",
        json!({
            "disposition": "host_operational", "context_files_after": [],
            "evidence": "Only the operator can repair the owner-side definition.",
        }),
    );
    let output = gate(&held);
    assert_eq!(output["skipped"], true, "{output}");
    assert_eq!(output["status"], "failed", "{output}");
    let error = output["error"].as_str().unwrap();
    assert!(
        error.contains("Only the operator can repair the owner-side definition."),
        "{output}"
    );
    assert!(!error.contains("no longer admissible"), "{output}");
    assert!(!error.contains("status changed"), "{output}");
    assert_eq!(output["task_statuses"][0]["status"], "backlog", "{output}");
    assert!(
        audit_reason("gate.admission_refused")
            .contains("Only the operator can repair the owner-side definition.")
    );

    // A malformed pilot receipt is surfaced instead of discarded.
    let malformed = pair.tasks[1].clone();
    // The write persists the comment, then its own admission read refuses it.
    let _ = task::update_task_as_human(
        owner.run(),
        &malformed,
        TaskUpdateParams {
            comment: Some("operation_id=fixture\n{not json".into()),
            ..Default::default()
        },
        "task-pilot".into(),
    );
    assert_eq!(
        task::get_task_comments(owner.stored(), &malformed)
            .unwrap()
            .len(),
        1,
        "the malformed receipt must be recorded"
    );
    let output = gate(&malformed);
    assert_eq!(output["status"], "failed", "{output}");
    let error = output["error"].as_str().unwrap();
    assert!(error.contains("decode pilot assessment"), "{output}");
    assert!(!error.contains("no longer admissible"), "{output}");

    // A task a human moved out of the admissible set is still a withdrawal.
    let withdrawn = pair.tasks[2].clone();
    task::update_task_as_human(
        owner.run(),
        &withdrawn,
        TaskUpdateParams {
            status: Some(orbit_types::task::TaskStatus::Someday),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let output = gate(&withdrawn);
    assert_eq!(output["status"], "failed", "{output}");
    assert!(
        output["error"]
            .as_str()
            .unwrap()
            .contains("no longer admissible"),
        "{output}"
    );
    assert!(audit_reason("gate.withdrawn").contains("someday"));
}

/// Ask `owner`'s probe, as the routed follower does, whether a pull with
/// `caller_before_pr` would be admitted.
fn probe_owner(owner: &OrbitRuntime, caller_before_pr: bool) -> Value {
    orbit_core::test_support::EngineHost::new(owner.run())
        .run_tool_with_context(
            "orbit.drain.probe",
            json!({
                "caller_version": orbit_core::unit::distributed::owner_binary_version(),
                "caller_schema": DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
                "caller_before_pr": caller_before_pr,
            }),
            ToolContext {
                session_context: ToolSessionContext {
                    caller_machine_id: Some(FOLLOWER.to_string()),
                    process_machine_id: Some(OWNER.to_string()),
                    transport: Some(McpTransport::SshMcp),
                    effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                    ..ToolSessionContext::default()
                },
                ..ToolContext::default()
            },
        )
        .expect("probe")
}

/// An owner opened over `config` and, when `after_landing` is set, an
/// enabled `delivery-code-review` auto-task.
fn owner_with(root: &Path, config: &str, after_landing: bool) -> OrbitRuntime {
    let orbit = root.join(OWNER).join("repo/.orbit");
    std::fs::create_dir_all(orbit.join("auto_tasks")).unwrap();
    std::fs::write(orbit.join("config.toml"), config).unwrap();
    if after_landing {
        let seed = include_str!("../../../assets/auto_tasks/delivery-code-review.yaml")
            .replace("__ORBIT_BASE_BRANCH__", "main")
            .replace("enabled: false", "enabled: true")
            .replace("updated_by: system", "updated_by: human:operator");
        std::fs::write(orbit.join("auto_tasks/delivery-code-review.yaml"), seed).unwrap();
    }
    open_runtime(root, OWNER).0
}

/// [ORB-13992] [ORB-13908] Review never refuses a PR-route pull from an
/// executor of this binary. After-landing review — the `delivery-code-review`
/// auto-task — runs on the owner after landing; the owner's
/// `review.before_pr` is captured on the claim for the leaf's gate; and the
/// executor's own switch decides nothing.
fn review_settings_never_refuse_a_pull_and_the_owner_captures_before_pr() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();

    let after_landing = owner_with(&root.path().join("auto-task"), "", true);
    let probe = probe_owner(&after_landing, false);
    assert_eq!(probe["review"]["after_landing"]["enabled"], true);
    assert_eq!(probe["review"]["before_pr"]["enabled"], false);
    assert_eq!(probe["admits"], true, "{probe}");
    assert_eq!(probe["ship"]["before_pr"], false);
    assert!(probe["ship"].get("review").is_none(), "{probe}");

    let follower_before_pr = probe_owner(&after_landing, true);
    assert_eq!(follower_before_pr["admits"], true, "{follower_before_pr}");
    assert_eq!(follower_before_pr["ship"]["before_pr"], false);

    // The review crew is one the owner defines: a load refuses one it does
    // not [ORB-15195].
    for (index, config) in [
        "[review]\nbefore_pr = true\n[operation]\nreview_crew = \"sol\"\n",
        "[operation]\nreview_policy = \"before-pr\"\nreview_crew = \"sol\"\n",
    ]
    .into_iter()
    .enumerate()
    {
        let owner = owner_with(
            &root.path().join(format!("review-crew-{index}")),
            config,
            false,
        );
        let probe = probe_owner(&owner, false);
        assert_eq!(probe["review"]["before_pr"]["enabled"], true, "{config}");
        assert_eq!(probe["ship"]["before_pr"], true, "{config}");
        assert_eq!(probe["ship"]["review"]["crew"], "sol", "{config}");
        assert_eq!(probe["admits"], true, "{config}: {probe}");
    }
}

/// A host whose Git protection would refuse every sandboxed leaf must not
/// turn the tasks it claims into `blocked` one by one [ORB-14928]. The drain
/// stops at submission with the scan's diagnostic: no owner call, no run, no
/// task touched.
#[cfg(unix)]
#[test]
fn a_pull_drain_on_a_host_that_fails_the_git_scan_claims_nothing() {
    if !isolated(
        module_path!(),
        "a_pull_drain_on_a_host_that_fails_the_git_scan_claims_nothing",
    ) {
        return;
    }
    let pair = Pair::new(2);
    let sandbox = if cfg!(target_os = "linux") {
        orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap
    } else {
        orbit_types::workflow::ExecutorSandboxKind::MacosSandboxExec
    };
    pair.follower
        .upsert_executor_def(&ExecutorDef {
            name: "codex".to_string(),
            executor_type: ExecutorType::DirectAgent,
            command: Some("codex".to_string()),
            args: vec![],
            inspection_args: None,
            image_input: None,
            stdout_format: None,
            model_pair_override: None,
            model_flag: None,
            timeout_seconds: None,
            auth_probe: None,
            env: Default::default(),
            sandbox: Some(sandbox),
            allow_fallback: false,
            host_os: None,
            created_at: None,
            updated_at: None,
        })
        .expect("sandboxed executor");
    let outside = pair.follower_repo.parent().unwrap().join("outside-hook");
    std::fs::write(&outside, "#!/bin/sh\n").unwrap();
    let hook = pair.follower_repo.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::hard_link(&outside, &hook).unwrap();
    let before: Vec<String> = pair.tasks.iter().map(|id| pair.owner_status(id)).collect();
    let selector = pair.destination["selector"].as_str().unwrap().to_string();

    let error = orbit_core::unit::distributed::submit_workspace_pull_run(
        pair.follower.run(),
        WorkspacePullRequest {
            selector: &selector,
            for_seconds: Some(60),
            max_active_leaf_runs: Some(1),
            allowed_crews: &[],
            actor: None,
        },
        JobRunTrigger::cli(),
    )
    .expect_err("a failing scan refuses admission");

    let message = error.to_string();
    assert!(
        matches!(error, OrbitError::PolicyDenied(_))
            && message.contains(&hook.display().to_string()),
        "the scan's diagnostic names the entry: {message}"
    );
    assert!(pair.wire.calls("orbit.drain.probe").is_empty());
    assert!(pair.leaf_runs().is_empty());
    let after: Vec<String> = pair.tasks.iter().map(|id| pair.owner_status(id)).collect();
    assert_eq!(before, after, "no task changed status");
}

/// A reboot inside the hold horizon requests nothing and records why. One
/// strictly later requests a claim. The near side is scheduled `hold_minutes`
/// out when installed, so the pass (a moment later) sees it strictly inside
/// the horizon; the far side is one minute past that. Equality with the
/// horizon is pinned at a fixed clock by the `holds_admission` unit test.
fn a_shutdown_inside_the_hold_horizon_refuses_pull_claims_and_one_beyond_it_requests_one() {
    let (mut pair, drain) = drain_pair(Pair::new(1), Pair::start_drain);
    let schedule = |minutes: i64| orbit_core::runtime::host_signal::ScheduledShutdown {
        mode: "reboot".into(),
        scheduled_at: Utc::now() + chrono::Duration::minutes(minutes),
        source: "fixture".into(),
    };
    let install = |pair: &mut Pair, minutes: i64| {
        pair.follower = orbit_core::runtime::with_host_signal_probe(
            orbit_core::runtime::with_host_shutdown_hold_minutes(pair.follower.clone(), 30),
            Arc::new(
                orbit_core::runtime::host_signal::FixedHostSignals::scheduled(schedule(minutes)),
            ),
        );
    };

    install(&mut pair, 30);
    let held = pair.pass(&drain);
    assert_eq!(held["admitting"], false, "{held}");
    assert_eq!(held["admitted"], 0, "{held}");
    assert_prefix(held["refusal"].as_str(), "host_shutdown_scheduled");
    assert!(
        held["host_shutdown"]
            .as_str()
            .is_some_and(|text| text.contains("reboot")),
        "{held}"
    );
    assert!(
        pair.wire.calls("orbit.task.pull").is_empty(),
        "a hold must not request a claim: {held}"
    );
    let recorded = recorded_pass(&pair.follower, &drain);
    assert_prefix(
        recorded.admission_refusal.as_deref(),
        "host_shutdown_scheduled",
    );

    install(&mut pair, 31);
    let _leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(pulls(&pair), 1, "a schedule past the horizon is admitted");
}

/// A dependency on another workspace's task, on the same owner: update
/// accepts it, show resolves it, and the claim-side dependency lookup that
/// `worktree_setup` uses resolves it through its registered owner instead
/// of failing with `task not found`. A dangling dependency reads as absent,
/// not as an error.
fn cross_workspace_dependency_resolves_through_claim_lookup() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    std::fs::create_dir_all(&global).unwrap();
    let open = |name: &str| {
        let repo = root.path().join(name);
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        (
            orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap(),
            repo,
        )
    };
    let (owner_b, repo_b) = open("repo_b");
    let (owner_a, repo_a) = open("repo_a");
    assert_ne!(
        owner_a.workspace_id().unwrap(),
        owner_b.workspace_id().unwrap()
    );

    let prerequisite = backlog_task(&owner_b, &repo_b, "src/dep.rs", None);
    for status in [
        orbit_types::task::TaskStatus::InProgress,
        orbit_types::task::TaskStatus::Review,
        orbit_types::task::TaskStatus::Done,
    ] {
        task::update_task_as_human(
            owner_b.run(),
            &prerequisite,
            TaskUpdateParams {
                status: Some(status),
                execution_summary: Some("Prerequisite complete.".into()),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .expect("prerequisite moves toward done in its own workspace");
    }

    let dependent = backlog_task(&owner_a, &repo_a, "src/main.rs", None);
    orbit_core::adapter::tool_execution::run_tool(
        owner_a.run(),
        "orbit.task.update",
        json!({"id": dependent, "dependencies": [prerequisite], "model": "codex"}),
    )
    .expect("cross-workspace dependency is accepted at update time");
    let shown = orbit_core::adapter::tool_execution::run_tool(
        owner_a.run(),
        "orbit.task.show",
        json!({"id": dependent}),
    )
    .expect("show dependent");
    assert_eq!(
        shown["resolved_dependencies"],
        json!([format!("{prerequisite} [done]")]),
        "{shown}"
    );

    // The workspace-local read the claim used before cannot see it; the
    // owner-qualified dependency lookup can.
    assert!(
        task::get_task(owner_a.stored(), &prerequisite).is_err(),
        "the prerequisite is not in the dependent's workspace"
    );
    let resolved = RunLifecycle::get_dependency_task(
        &orbit_core::test_support::EngineHost::new(owner_a.run()),
        &prerequisite,
    )
    .expect("dependency lookup")
    .expect("cross-workspace dependency resolves through its owner");
    assert_eq!(resolved.id, prerequisite);
    assert_eq!(resolved.status, orbit_types::task::TaskStatus::Done);
    let history = RunLifecycle::get_dependency_history(
        &orbit_core::test_support::EngineHost::new(owner_a.run()),
        &prerequisite,
    )
    .expect("dependency history")
    .expect("cross-workspace dependency history resolves");
    assert!(!history.is_empty(), "history is read from the owner");

    // A dangling dependency is absent, not a `not_found` failure.
    assert_eq!(
        RunLifecycle::get_dependency_task(
            &orbit_core::test_support::EngineHost::new(owner_a.run()),
            "ORB-999999"
        )
        .unwrap(),
        None
    );
}

/// A holder, a second perf task and a plain task, on disjoint files, ranked
/// so a pull examines the waiting perf task before the plain one.
fn perf_and_plain(pair: &Pair) -> (String, String, String) {
    let owner = &pair.wire.owner;
    let holder = backlog_task_with_input(
        owner,
        &pair.owner_repo,
        "src/holder.rs",
        None,
        json!({"tags": ["performance"], "priority": "high"}),
    );
    let waiting = backlog_task_with_input(
        owner,
        &pair.owner_repo,
        "src/waiting.rs",
        None,
        json!({"tags": ["perf-review"], "priority": "medium"}),
    );
    let plain = backlog_task_with_input(
        owner,
        &pair.owner_repo,
        "src/plain.rs",
        None,
        json!({"priority": "low"}),
    );
    (holder, waiting, plain)
}

/// The deferred-conflict entry a pull receipt recorded for `task_id`.
fn pull_deferred(pair: &Pair, task_id: &str) -> Value {
    let requests = pair.wire.calls("orbit.task.pull");
    for request in requests {
        let receipt = owner_call(pair, "orbit.task.pull", request).expect("replay pull");
        if let Some(entry) = receipt["receipt"]["deferred_conflicts"]
            .as_array()
            .and_then(|entries| entries.iter().find(|entry| entry["task_id"] == task_id))
        {
            return entry.clone();
        }
    }
    panic!("no pull receipt deferred {task_id}")
}

/// A follower whose pull is attributed to the owner host.
fn owner_host_follower(pair: &Pair) -> Pair {
    let local = Pair::follower_of(
        pair._root.clone(),
        pair.wire.owner.clone(),
        pair.owner_repo.clone(),
        pair.tasks.clone(),
        OWNER,
    );
    *local.wire.local.lock().unwrap() = true;
    local
}

/// A pull on a host that already holds a perf claim admits other work and
/// leaves the next perf task in the backlog.
fn a_pull_drain_admits_one_perf_task_per_host_and_still_admits_other_work() {
    let pair = Pair::new(0);
    let (holder, waiting, plain) = perf_and_plain(&pair);
    let drain = pair.start_drain();
    // A launched leaf keeps the claim. A pass that only drops the bind reply
    // reconciles that leaf as a failed run and blocks the holder.
    let holder_leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&holder_leaf), holder);
    assert_eq!(pair.owner_status(&holder), "in-progress");
    assert!(pair.owner_has_claim_for_task(&holder));
    assert_eq!(pair.owner_status(&waiting), "backlog");
    assert_eq!(pair.owner_status(&plain), "backlog");

    // The live leaf fills one slot. The free slot must take the plain task,
    // not the second perf task.
    let plain_leaf = pair.running_leaf(&drain, 2);
    assert_eq!(pair.claimed_task(&plain_leaf), plain);
    assert_eq!(pair.owner_status(&holder), "in-progress");
    assert_eq!(pair.owner_status(&waiting), "backlog");
    assert_eq!(pair.owner_status(&plain), "in-progress");
    assert!(pair.owner_has_claim_for_task(&plain));
    assert!(!pair.owner_has_claim_for_task(&waiting));
    let deferred = pull_deferred(&pair, &waiting);
    let reason = deferred["reason"].as_str().unwrap_or_default();
    assert!(
        reason.starts_with("perf_lane_busy"),
        "the pull names the lane: {deferred}"
    );
    assert!(
        reason.contains(&holder),
        "the lane names its holder: {deferred}"
    );
    assert!(
        deferred["blocked_by"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(holder.as_str()))),
        "{deferred}"
    );
}

/// An owner-wave perf task that is still backlog holds the lane for a pull
/// on that host. Other work on a disjoint file is still admitted.
fn an_owner_wave_perf_task_holds_the_lane_for_a_pull_on_that_host() {
    let pair = Pair::new(0);
    let owner = &pair.wire.owner;
    let (holder, waiting, plain) = perf_and_plain(&pair);
    let wave = classify(owner, json!({"max_active_leaf_runs": 1}));
    assert_eq!(wave["loose_task_ids"], json!([holder]), "{wave}");
    assert_eq!(pair.owner_status(&holder), "backlog");

    // A pull whose execution machine is the owner host. Flipping only the
    // transport on a follower drain stamps the receipt with the owner machine
    // and the drain refuses it.
    let local = owner_host_follower(&pair);
    let (_drain, leaf) = drain_with_leaf(&local, Pair::start_drain);
    assert_eq!(local.claimed_task(&leaf), plain);
    assert_eq!(pair.owner_status(&holder), "backlog");
    assert_eq!(pair.owner_status(&waiting), "backlog");
    assert_eq!(pair.owner_status(&plain), "in-progress");
    assert!(pair.owner_has_claim_for_task(&plain));
    assert!(!pair.owner_has_claim_for_task(&waiting));
    assert!(!pair.owner_has_claim_for_task(&holder));
    let deferred = pull_deferred(&local, &waiting);
    let reason = deferred["reason"].as_str().unwrap_or_default();
    assert!(reason.starts_with("perf_lane_busy"), "{deferred}");
    assert!(reason.contains(&holder), "{deferred}");
    assert!(
        deferred["blocked_by"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(holder.as_str()))),
        "{deferred}"
    );
}

/// Moves a backlog fixture task to `review` through the human update path,
/// leaving it with no claim and no live run.
fn move_to_review(owner: &OrbitRuntime, task: &str) {
    for status in [TaskStatus::InProgress, TaskStatus::Review] {
        task::update_task_as_human(
            owner.run(),
            task,
            TaskUpdateParams {
                status: Some(status),
                plan: Some("Verify completion evidence".into()),
                execution_summary: Some(String::new()),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap();
    }
}

/// A perf task in `review` with no claim, no live run and no backlog wave no
/// longer holds the lane: a pull on the owner host admits the disjoint perf
/// task waiting in the backlog.
fn a_review_perf_task_without_a_claim_releases_the_lane_to_an_owner_pull() {
    let pair = Pair::new(0);
    let (holder, waiting, _plain) = perf_and_plain(&pair);
    move_to_review(&pair.wire.owner, &holder);
    let local = owner_host_follower(&pair);
    let (_drain, leaf) = drain_with_leaf(&local, Pair::start_drain);
    assert_eq!(
        local.claimed_task(&leaf),
        waiting,
        "the waiting perf task takes the lane the review task no longer holds"
    );
    assert_eq!(pair.owner_status(&holder), "review");
    assert!(pair.owner_has_claim_for_task(&waiting));
    assert!(!pair.owner_has_claim_for_task(&holder));
}

/// The owner-wave twin of the pull case: a perf task in `review` with no
/// claim does not stop the disjoint perf task waiting in the backlog from
/// joining the wave.
fn a_review_perf_task_without_a_claim_releases_the_lane_to_an_owner_wave() {
    let pair = Pair::new(0);
    let owner = &pair.wire.owner;
    let (holder, waiting, _plain) = perf_and_plain(&pair);
    move_to_review(owner, &holder);
    let wave = classify(owner, json!({"max_active_leaf_runs": 1}));
    assert_eq!(wave["loose_task_ids"], json!([waiting]), "{wave}");
    assert_eq!(pair.owner_status(&holder), "review");
}

/// A second workspace partition sharing `pair`'s owner global root (`state.sqlite`
/// and `task-registry.sqlite`), modeling two repos served by one owner host.
fn second_owner_workspace(pair: &Pair) -> (OrbitRuntime, PathBuf) {
    let repo = pair._root.path().join("owner_b_repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_boundary().write(&repo.join(".git"));
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    let owner_b = calm_host(orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(&pair.wire.owner.global_root(), &repo.join(".orbit"))
            .expect("second owner runtime"),
        Some(OWNER.to_string()),
    ));
    assert_ne!(
        owner_b.workspace_id().unwrap(),
        pair.wire.owner.workspace_id().unwrap()
    );
    (owner_b, repo)
}

/// Call `orbit.task.pull` directly on `owner` as `caller_machine`, matching the
/// session shape `Wire` builds for follower or local owner pulls.
fn pull_from_owner(
    owner: &OrbitRuntime,
    caller_machine: &str,
    request_id: &str,
    local: bool,
) -> Value {
    let session = ToolSessionContext {
        caller_machine_id: Some(caller_machine.to_string()),
        process_machine_id: Some(OWNER.to_string()),
        transport: Some(if local {
            McpTransport::Local
        } else {
            McpTransport::SshMcp
        }),
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    };
    let probe = orbit_core::test_support::EngineHost::new(owner.run())
        .run_tool_with_context(
            "orbit.drain.probe",
            json!({}),
            ToolContext {
                session_context: session.clone(),
                ..ToolContext::default()
            },
        )
        .expect("probe owner");
    let fingerprint = orbit_store::contract::distributed_drain_protocol_fingerprint();
    orbit_core::test_support::EngineHost::new(owner.run())
        .run_tool_with_context(
            "orbit.task.pull",
            json!({
                "request_id": request_id,
                "caller_version": probe["binary_version"],
                "caller_schema": DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
                "caller_fingerprint": fingerprint,
                "caller_before_pr": false,
                "review_gate": true,
                "ship": probe["ship"],
                "run_context": {"run_id": format!("drain-{request_id}"), "job_name": "workspace_pull_pipeline"},
            }),
            ToolContext {
                session_context: session,
                ..ToolContext::default()
            },
        )
        .expect("pull from owner")
}

fn partition_holder(pair: &Pair) -> String {
    backlog_task_with_input(
        &pair.wire.owner,
        &pair.owner_repo,
        "src/holder_a.rs",
        None,
        json!({"tags": ["performance"], "priority": "high"}),
    )
}

fn partition_waiting_tasks(pair: &Pair) -> (OrbitRuntime, PathBuf, String, String) {
    let (owner, repo) = second_owner_workspace(pair);
    let waiting = backlog_task_with_input(
        &owner,
        &repo,
        "src/waiting_b.rs",
        None,
        json!({"tags": ["perf-review"], "priority": "high"}),
    );
    let plain = backlog_task_with_input(
        &owner,
        &repo,
        "src/plain_b.rs",
        None,
        json!({"priority": "low"}),
    );
    (owner, repo, waiting, plain)
}

/// Two workspace partitions on one owner host share the perf lane per
/// execution machine: a perf claim granted from workspace A blocks a second
/// perf pull from workspace B onto that same machine, while plain work in
/// workspace B and perf work on a distinct execution machine remain eligible.
fn a_perf_claim_in_one_workspace_blocks_another_workspaces_perf_pull_on_the_same_machine() {
    let pair = Pair::new(0);
    let holder_a = partition_holder(&pair);
    let drain_a = pair.start_drain();
    let leaf_a = pair.running_leaf(&drain_a, 1);
    assert_eq!(pair.claimed_task(&leaf_a), holder_a);

    let (owner_b, repo_b, waiting_b, plain_b) = partition_waiting_tasks(&pair);

    // Same execution machine pulling from workspace B skips waiting_b for the
    // perf lane and admits plain_b instead.
    let pull_plain = pull_from_owner(&owner_b, FOLLOWER, "ws-b-plain", false);
    assert_eq!(
        pull_plain["receipt"]["claim"]["task_id"], plain_b,
        "{pull_plain}"
    );
    let deferred = pull_plain["receipt"]["deferred_conflicts"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["task_id"] == waiting_b))
        .unwrap_or_else(|| panic!("waiting_b deferred: {pull_plain}"));
    let reason = deferred["reason"].as_str().unwrap_or_default();
    assert!(reason.starts_with("perf_lane_busy"), "{deferred}");
    assert!(reason.contains(&holder_a), "{deferred}");
    assert!(
        deferred["blocked_by"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(holder_a.as_str()))),
        "{deferred}"
    );

    // A follow-up pull on the same machine with only waiting_b left returns idle.
    let pull_idle = pull_from_owner(&owner_b, FOLLOWER, "ws-b-idle", false);
    assert!(
        pull_idle["receipt"]["claim"].is_null(),
        "must not grant overlapping perf claim on {FOLLOWER}: {pull_idle}"
    );
    assert_eq!(
        task::get_task(owner_b.stored(), &waiting_b).unwrap().status,
        TaskStatus::Backlog
    );

    // A distinct execution machine pulling from workspace B remains eligible.
    let other_machine = Pair::follower_of(
        pair._root.clone(),
        owner_b.clone(),
        repo_b,
        vec![waiting_b.clone()],
        "hm_follower_2",
    );
    let drain_b = other_machine.start_drain();
    let leaf_b = other_machine.running_leaf(&drain_b, 1);
    assert_eq!(other_machine.claimed_task(&leaf_b), waiting_b);
    assert!(other_machine.owner_has_claim_for_task(&waiting_b));
}

/// An owner-local perf wave in workspace A also holds the owner machine's perf
/// lane across workspace B for both owner pulls and owner-local waves, while
/// plain work in workspace B remains eligible.
fn an_owner_wave_perf_task_holds_the_lane_across_workspace_partitions() {
    let pair = Pair::new(0);
    let holder_a = partition_holder(&pair);
    let wave_a = classify(&pair.wire.owner, json!({"max_active_leaf_runs": 1}));
    assert_eq!(wave_a["loose_task_ids"], json!([holder_a]), "{wave_a}");

    let (owner_b, repo_b, waiting_b, plain_b) = partition_waiting_tasks(&pair);

    let wave_b = classify(&owner_b, json!({"max_active_leaf_runs": 2}));
    assert_eq!(wave_b["loose_task_ids"], json!([plain_b]), "{wave_b}");
    let deferred_b = wave_b["deferred_conflicts"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["task_id"] == waiting_b))
        .unwrap_or_else(|| panic!("waiting_b deferred in wave B: {wave_b}"));
    assert_eq!(deferred_b["reason"], "perf_lane_busy", "{deferred_b}");
    assert_eq!(
        deferred_b["blocking_task_ids"],
        json!([holder_a]),
        "{deferred_b}"
    );

    let plain_b_pull = backlog_task_with_input(
        &owner_b,
        &repo_b,
        "src/plain_b_pull.rs",
        None,
        json!({"priority": "low"}),
    );
    let owner_pull_b = pull_from_owner(&owner_b, OWNER, "ws-b-owner-pull", true);
    assert_eq!(
        owner_pull_b["receipt"]["claim"]["task_id"], plain_b_pull,
        "{owner_pull_b}"
    );
    let pull_deferred_b = owner_pull_b["receipt"]["deferred_conflicts"]
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["task_id"] == waiting_b))
        .unwrap_or_else(|| panic!("waiting_b deferred on owner pull B: {owner_pull_b}"));
    assert!(
        pull_deferred_b["reason"]
            .as_str()
            .unwrap_or_default()
            .starts_with("perf_lane_busy"),
        "{pull_deferred_b}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    pull_admission_preserves_execution_machine_name_scenarios,
    pull_admission_preserves_execution_machine_name,
    session_metadata_does_not_corrupt_owner_probe_or_pull_pass,
    redacted_owner_identity_retries_without_protocol_skew,
    a_single_pass_redacted_owner_identity_fails_with_its_recorded_cause,
    redacted_pull_receipt_reports_unknown_outcome_and_replays_same_request,
    obsolete_persisted_request_skew_does_not_fail_a_matching_drain,
    owner_pull_admits_empty_context_without_locks_and_claims_no_diff_work,
    a_follower_without_required_validation_commands_starts_a_pull_drain,
    unreadable_cancel_state_fails_visibly_without_admission,
    an_older_owner_is_refused_before_a_newer_request_is_sent,
    fingerprintless_older_revision_pull_keeps_the_invalid_input_refusal,
    probe_fingerprint_tracks_request_types_and_refuses_changed_shapes,
    owner_checks_fingerprint_before_deserializing_an_incompatible_pull,
    cross_workspace_dependency_resolves_through_claim_lookup
);

crate::scenario_table!(
    same_version_skew_ends_the_pull_job_failed_before_any_pull_scenarios,
    same_version_skew_ends_the_pull_job_failed_before_any_pull,
    repeated_pass_failures_degrade_the_drain_and_a_new_drain_resets_it,
    cancel_recorded_during_orphan_reconciliation_admits_nothing,
    readable_state_without_cancel_permits_refill,
    three_failed_claims_open_the_breaker_and_a_new_drain_resets_it,
    an_open_breaker_half_opens_for_one_probe_and_reopens_or_closes_on_its_outcome,
    contract_refusals_do_not_trip_the_breaker_but_genuine_failures_still_do,
    a_follower_never_receives_a_claim_for_a_crew_its_window_cannot_run,
    unsatisfiable_claimed_requirements_stay_in_backlog_before_any_leaf,
    owner_only_required_tools_stay_in_backlog_for_the_owner,
    no_drain_task_is_never_claimed_by_a_pull_follower,
    claimed_workspace_reads_are_satisfiable_before_a_leaf_is_created,
    a_follower_is_handed_only_tasks_its_os_satisfies,
    a_provider_auth_failure_releases_the_claim_and_excludes_the_crew_for_the_window
);

crate::scenario_table!(
    a_provider_capacity_failure_releases_the_claim_and_excludes_the_crew_for_the_window_scenarios,
    a_provider_capacity_failure_releases_the_claim_and_excludes_the_crew_for_the_window,
    a_provider_auth_failure_excludes_every_crew_of_that_provider,
    a_provider_auth_failure_excludes_the_crews_effort_references_too,
    a_red_base_failure_releases_the_claim_until_the_command_passes,
    a_throttled_pull_drain_keeps_settling_and_pulls_again_below_resume,
    a_pull_claim_is_gated_by_the_follower_host_never_the_owner,
    a_task_a_local_drain_admitted_is_not_pulled_until_that_admission_ends,
    a_task_under_a_live_claim_is_never_admitted_by_the_local_drain,
    a_pull_after_an_owner_wave_cannot_take_the_footprint_it_admitted,
    a_wait_on_a_claimed_footprint_names_the_claim_and_a_starved_gate_defers,
    a_held_backlog_task_reports_the_hold_at_dispatch_not_a_status_change
);

crate::scenario_table!(
    review_settings_never_refuse_a_pull_and_the_owner_captures_before_pr_scenarios,
    review_settings_never_refuse_a_pull_and_the_owner_captures_before_pr,
    a_shutdown_inside_the_hold_horizon_refuses_pull_claims_and_one_beyond_it_requests_one
);

crate::scenario_table!(
    pull_perf_lane_scenarios,
    a_pull_drain_admits_one_perf_task_per_host_and_still_admits_other_work,
    an_owner_wave_perf_task_holds_the_lane_for_a_pull_on_that_host,
    a_review_perf_task_without_a_claim_releases_the_lane_to_an_owner_pull,
    a_review_perf_task_without_a_claim_releases_the_lane_to_an_owner_wave,
    a_perf_claim_in_one_workspace_blocks_another_workspaces_perf_pull_on_the_same_machine,
    an_owner_wave_perf_task_holds_the_lane_across_workspace_partitions
);
