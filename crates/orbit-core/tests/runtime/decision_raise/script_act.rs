//! `script` acts: an agent raises one run of a workspace script on an
//! option; the operator's approval starts it as one run of the shipped act
//! job, which runs the script through the script step and records the run
//! and the script's output on the act's row. A missing grant is written by
//! "Grant and run", with the operator as grantor, before the run starts.

use orbit_common::OrbitError;
use orbit_common::governance::decision::DecisionVerb;
use orbit_core::app::task::{self, Command, DashboardAction, DashboardWrite, Input};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::composition::{core_for_command, core_for_session};
use orbit_core::runtime::Run;
use orbit_core::runtime::scripts::ScriptGrantOptions;
use orbit_core::test_support::with_decision_answer_checkpoint;
use orbit_types::task::{
    DecisionActRow, DecisionActState, DecisionRequest, DecisionRequestState, TaskStatus,
};
use orbit_types::workflow::activity_job::{ScriptNetwork, script_refusal};
use serde_json::{Value, json};

use super::Fixture;

const SCRIPT: &str = "greet";

const WORKER: &str = "decision_raise::script_act::script_act_worker";

/// Write the fixture script: its input names one `name`, which reaches the
/// script as `--name=<name>`, and the script prints it back as JSON.
fn write_script(fx: &Fixture, greeting: &str) {
    let scripts = fx.repo.join(".orbit/resources/scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::create_dir_all(fx.repo.join("tools")).unwrap();
    std::fs::write(
        scripts.join(format!("{SCRIPT}.yaml")),
        format!(
            "schemaVersion: 1\nkind: Script\nmetadata:\n  name: {SCRIPT}\nspec:\n  \
             description: Greets someone by name.\n  entry: tools/greet.sh\n  \
             interpreter: [sh]\n  args: [\"--name={{{{input.name}}}}\"]\n  \
             input_schema_json:\n    type: object\n    required: [name]\n    \
             properties:\n      name:\n        type: string\n    additionalProperties: false\n"
        ),
    )
    .unwrap();
    std::fs::write(
        fx.repo.join("tools/greet.sh"),
        format!("#!/bin/sh\nprintf '{{\"{greeting}\":\"%s\"}}' \"${{1#--name=}}\"\n"),
    )
    .unwrap();
}

fn grant(fx: &Fixture) {
    fx.runtime
        .stored()
        .grant_script(SCRIPT, &ScriptGrantOptions::default())
        .expect("grant the fixture script");
}

fn expire_grant(runtime: &Run, global: &std::path::Path) {
    let mut grant = runtime
        .stored()
        .verified_script_grant(SCRIPT)
        .unwrap()
        .expect("the fixture script is granted");
    let bytes = runtime
        .stored()
        .granted_script_bytes(SCRIPT)
        .unwrap()
        .expect("the grant has witnessed bytes");
    grant.expires_at = Some((chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339());
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.script_grant().put(&grant))
        .unwrap();
    orbit_core::runtime::scripts::record_script_grant_witness(
        global,
        &grant,
        &bytes.manifest,
        &bytes.entry,
    )
    .unwrap();
}

/// Run the act job's runs in a child process, as the detached worker would.
pub(super) fn install_worker(fx: &Fixture) {
    install_worker_command(fx, &[]);
}

/// Like [`install_worker`], but each worker blocks reading the FIFO `gate`
/// until a test opens it for writing and closes it, so the test can change the
/// host's config between a raise and the run's first step.
pub(super) fn install_gated_worker(fx: &Fixture, gate: &std::path::Path) {
    install_worker_command(
        fx,
        &[
            "sh".to_string(),
            "-c".to_string(),
            "read _ < \"$0\"; exec \"$@\"".to_string(),
            gate.display().to_string(),
        ],
    );
}

fn install_worker_command(fx: &Fixture, prefix: &[String]) {
    orbit_common::test_env::assert_child_test_exists(WORKER);
    orbit_core::test_support::install_substitute_pipeline_worker(
        prefix.iter().cloned().chain([
            "env".to_string(),
            format!("ORBIT_TEST_ACT_GLOBAL={}", fx.global.display()),
            format!(
                "ORBIT_TEST_ACT_WORKSPACE={}",
                fx.repo.join(".orbit").display()
            ),
            "ORBIT_TEST_ACT_RUN={run_id}".to_string(),
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            "--exact".into(),
            WORKER.into(),
            "--ignored".into(),
            "--nocapture".into(),
        ]),
    );
}

/// The act job's worker: executes one run of `decision_act_pipeline`.
#[test]
#[ignore = "entry point for the script act pipeline worker"]
fn script_act_worker() {
    let global = std::env::var_os("ORBIT_TEST_ACT_GLOBAL").unwrap();
    let workspace = std::env::var_os("ORBIT_TEST_ACT_WORKSPACE").unwrap();
    let run = std::env::var("ORBIT_TEST_ACT_RUN").unwrap();
    let runtime = orbit_core::composition::from_roots(
        std::path::Path::new(&global),
        std::path::Path::new(&workspace),
    )
    .unwrap();
    // A refused step fails the run; the row records why.
    let _ = orbit_core::app::run::execute_pipeline_run_worker(&runtime, &run);
}

fn script_act(input: Value) -> Value {
    json!({"kind": "script", "script": SCRIPT, "input": input, "reason": "Greets the new member."})
}

fn raise(fx: &Fixture, holder: &str, acts: Value) -> Result<Value, OrbitError> {
    fx.raise(
        "codex",
        json!({
            "task_id": holder,
            "question": "Greet the new member?",
            "options": [
                {"label": "Greet them", "consequence": "The script runs once.",
                    "recommended": true, "acts": acts},
                {"label": "Leave it", "consequence": "Nothing runs."},
            ],
        }),
    )
}

/// The raise, or `None` when this host has no script sandbox, which refuses
/// every script act (reported as a deferral).
fn raise_or_defer(fx: &Fixture, holder: &str, test: &str) -> Option<String> {
    match raise(fx, holder, json!([script_act(json!({"name": "ada"}))])) {
        Ok(raised) => Some(raised["id"].as_str().unwrap().to_string()),
        Err(error)
            if error
                .to_string()
                .contains(script_refusal::SANDBOX_UNAVAILABLE) =>
        {
            orbit_exec::report_bwrap_deferral(test, &error.to_string());
            None
        }
        Err(error) => panic!("{error:?}"),
    }
}

/// Seed the durable request shape the card read path consumes. Card
/// projection does not need the script sandbox, which this lane cannot nest.
fn store_script_act_request(fx: &Fixture, holder: &str, script_digest: &str) -> String {
    use orbit_core::test_support::EngineHost;
    use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
    use orbit_engine::RunLifecycle;
    use orbit_types::task::DecisionAct;
    use orbit_types::task::DecisionAnswer;
    use orbit_types::task::DecisionBinding;
    use orbit_types::task::DecisionGate;
    use orbit_types::task::ScriptAct;

    let task_record = task::get_task(fx.runtime.stored(), holder).unwrap();
    let mut approve = DecisionAnswer::plain("1", "Greet them", "The script runs once.");
    approve.acts.push(DecisionAct::Script(ScriptAct {
        script: SCRIPT.into(),
        input: json!({"name": "ada"}),
        reason: "Greet the new member.".into(),
        script_digest: script_digest.into(),
        grant_and_run: true,
        digest: "script-act-fixture".into(),
    }));
    let request = DecisionRequest::new(
        holder.into(),
        DecisionGate::ActRequest,
        vec![
            approve,
            DecisionAnswer::plain("2", "Leave it", "Nothing runs."),
        ],
        DecisionBinding::for_task(&task_record, None),
        "agent_request".into(),
        chrono::Utc::now(),
    )
    .with_summary("Greet the new member?".into(), Some("1".into()))
    .with_topic_and_filer(None, "codex".into());
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            holder,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("codex")],
                ..Default::default()
            },
        )
        .unwrap();
    request.id
}

fn current_script_digest(fx: &Fixture) -> String {
    fx.runtime
        .stored()
        .script_status(SCRIPT)
        .unwrap()
        .unwrap()
        .asset
        .unwrap()
        .digest
}

/// The operator's `orbit decision answer <id> 1`.
pub(super) fn approve(fx: &Fixture, request_id: &str) -> Result<DecisionRequest, OrbitError> {
    let fields = json!({"id": request_id, "answer": "1"})
        .as_object()
        .unwrap()
        .clone();
    task::exec(
        &core_for_command(fx.operator()),
        Command::Decision(DecisionVerb::Answer, Input::new(fields)),
    )
    .and_then(|outcome| outcome.into_decision_request())
    .map(|request| *request)
}

/// The operator's approval is refused with `why`, and the request stays open.
pub(super) fn assert_press_refused(fx: &Fixture, request_id: &str, why: &str) {
    let error = approve(fx, request_id).unwrap_err().to_string();
    assert!(
        error.contains(why) && error.contains("Nothing was applied"),
        "{error}"
    );
    let request = task::get_decision_request(&fx.runtime, request_id)
        .unwrap()
        .unwrap();
    assert_eq!(request.state, DecisionRequestState::Open, "{request:?}");
    assert!(request.resolution.is_none(), "{request:?}");
}

/// A dashboard press on option 1.
pub(super) fn press(
    fx: &Fixture,
    request_id: &str,
    operator: bool,
) -> Result<DecisionRequest, OrbitError> {
    task::exec(
        &core_for_session(fx.operator(), Session::new(operator)),
        Command::dashboard(DashboardWrite {
            verb: "decision_answer",
            target_id: None,
            caller: None,
            role: Some("human:operator".into()),
            model: None,
            detail: json!({ "decision_id": request_id, "answer": "1" }),
            origin: DashboardOrigin::default(),
            action: DashboardAction::AnswerDecision {
                id: request_id.to_string(),
                answer: "1".into(),
                note: None,
                author: "human:operator".into(),
            },
        }),
    )
    .and_then(|outcome| outcome.into_decision_request())
    .map(|request| *request)
}

pub(super) fn only_row(request: &DecisionRequest) -> DecisionActRow {
    let rows = &request
        .resolution
        .as_ref()
        .unwrap()
        .act_apply
        .as_ref()
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows[0].clone()
}

/// Wait for the run the press started, then the request as it reads after.
pub(super) fn settled(fx: &Fixture, holder: &str, run_id: &str) -> DecisionRequest {
    orbit_core::app::run::wait_pipeline_runs(&fx.runtime, &[run_id.to_string()], 120, 1, None)
        .unwrap();
    task::get_task_decision_requests(&fx.runtime, holder)
        .unwrap()
        .remove(0)
}

fn executions(runtime: &Run) -> usize {
    runtime
        .stored()
        .script_execution_history(SCRIPT, 20)
        .unwrap()
        .into_iter()
        .filter(|execution| execution.record.refusal_code.is_none())
        .count()
}

pub(super) fn status(fx: &Fixture, task_id: &str) -> TaskStatus {
    task::get_task(fx.runtime.stored(), task_id).unwrap().status
}

fn a_granted_script_act_runs_once_and_records_its_output() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    grant(&fx);
    install_worker(&fx);
    let holder = fx.task("Welcome the new member", "dk");
    let Some(request_id) = raise_or_defer(
        &fx,
        &holder,
        "a_granted_script_act_runs_once_and_records_its_output",
    ) else {
        return;
    };

    let shown = task::decision_request_shown(&fx.runtime, &request_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["kind"], "script", "{card}");
    assert_eq!(card["description"], "Greets someone by name.", "{card}");
    assert_eq!(card["grant"]["state"], "granted", "{card}");
    assert!(card["grant"]["grantor"].is_string(), "{card}");
    assert_eq!(card["args"], json!(["--name=ada"]), "{card}");
    assert_eq!(card["grant_and_run"], false, "{card}");
    assert!(card.get("diff").is_none(), "{card}");

    let answered = approve(&fx, &request_id).unwrap();
    let row = only_row(&answered);
    // The press returns while the run goes on; a fast run may have recorded
    // its outcome already.
    assert!(
        matches!(
            row.state,
            DecisionActState::Pending | DecisionActState::Applied
        ),
        "{row:?}"
    );
    assert_eq!(row.tool, format!("script:{SCRIPT}"));
    let run_id = row.run_id.clone().expect("the press returns the run id");

    let request = settled(&fx, &holder, &run_id);
    let row = only_row(&request);
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert_eq!(row.run_id.as_deref(), Some(run_id.as_str()));
    assert_eq!(row.output, Some(json!({"greeted": "ada"})), "{row:?}");
    assert_eq!(executions(&fx.runtime), 1);
    assert_eq!(status(&fx, &holder), TaskStatus::Done);
    // The press is final: another answer runs nothing again.
    assert!(approve(&fx, &request_id).is_err());
    assert_eq!(executions(&fx.runtime), 1);
}

fn a_script_changed_after_the_raise_fails_as_grant_stale() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    grant(&fx);
    install_worker(&fx);
    let holder = fx.task("Welcome the new member", "dk");
    let Some(request_id) = raise_or_defer(
        &fx,
        &holder,
        "a_script_changed_after_the_raise_fails_as_grant_stale",
    ) else {
        return;
    };
    write_script(&fx, "changed");

    let shown = task::decision_request_shown(&fx.runtime, &request_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["bytes_changed"], true, "{card}");
    assert_eq!(card["grant_and_run"], false, "{card}");
    assert!(card.get("diff").is_none(), "{card}");

    // The press says why, records nothing and leaves the request open.
    assert_press_refused(&fx, &request_id, "the script changed since it was asked");

    // Bytes that change only after the press was checked fail the act's row.
    write_script(&fx, "greeted");
    let entry = fx.repo.join("tools/greet.sh");
    let answered = with_decision_answer_checkpoint(
        move || std::fs::write(entry, "#!/bin/sh\nexit 0\n").unwrap(),
        || approve(&fx, &request_id),
    )
    .unwrap();
    let row = only_row(&answered);
    assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
    assert_eq!(
        row.code.as_deref(),
        Some(script_refusal::GRANT_STALE),
        "{row:?}"
    );
    assert!(row.run_id.is_none(), "{row:?}");
    assert_eq!(executions(&fx.runtime), 0, "nothing ran");
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_ne!(status(&fx, &holder), TaskStatus::Done);
}

fn a_granted_card_cannot_renew_a_revoked_or_expired_grant() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    for revoke in [true, false] {
        let fx = Fixture::new();
        write_script(&fx, "greeted");
        grant(&fx);
        install_worker(&fx);
        let holder = fx.task("Welcome the new member", "dk");
        let Some(id) = raise_or_defer(
            &fx,
            &holder,
            "a_granted_card_cannot_renew_a_revoked_or_expired_grant",
        ) else {
            return;
        };
        let shown = task::decision_request_shown(&fx.runtime, &id, None).unwrap();
        assert_eq!(
            shown["answers"][0]["acts"][0]["card"]["grant_and_run"],
            false
        );
        if revoke {
            assert!(fx.runtime.stored().revoke_script(SCRIPT).unwrap());
        } else {
            expire_grant(&fx.runtime, &fx.global);
        }
        let before = fx.runtime.stored().verified_script_grant(SCRIPT).unwrap();
        let refreshed = task::decision_request_shown(&fx.runtime, &id, None).unwrap();
        let card = &refreshed["answers"][0]["acts"][0]["card"];
        assert_eq!(card["unavailable"]["code"], "grant_changed", "{card}");
        assert_press_refused(&fx, &id, "the grant for script `greet` changed");
        assert_eq!(
            fx.runtime.stored().verified_script_grant(SCRIPT).unwrap(),
            before
        );

        // The same change after the press was checked fails the act's row.
        grant(&fx);
        let (runtime, global) = (fx.runtime.clone(), fx.global.clone());
        let answered = with_decision_answer_checkpoint(
            move || {
                if revoke {
                    assert!(runtime.stored().revoke_script(SCRIPT).unwrap());
                } else {
                    expire_grant(&runtime, &global);
                }
            },
            || press(&fx, &id, true),
        )
        .unwrap();
        let row = only_row(&answered);
        assert_eq!(row.state, DecisionActState::Failed, "{row:?}");
        assert_eq!(row.code.as_deref(), Some("grant_changed"));
        assert!(row.run_id.is_none());
        assert_eq!(executions(&fx.runtime), 0);
    }
}

fn grant_and_run_grants_as_the_operator_then_runs_once() {
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    install_worker(&fx);
    let holder = fx.task("Welcome the new member", "dk");
    let Some(request_id) = raise_or_defer(
        &fx,
        &holder,
        "grant_and_run_grants_as_the_operator_then_runs_once",
    ) else {
        return;
    };

    let shown = task::decision_request_shown(&fx.runtime, &request_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["grant"]["state"], "missing", "{card}");
    assert_eq!(card["bytes_changed"], false, "{card}");
    assert_eq!(card["grant_and_run"], true, "{card}");
    assert!(card["granted"].is_null(), "{card}");
    assert_eq!(card["requested"]["network"], "none", "{card}");
    assert!(
        card["diff"]
            .as_str()
            .is_some_and(|diff| diff.contains("tools/greet.sh")),
        "{card}"
    );

    // A dashboard without the operator session cannot press it.
    let error = press(&fx, &request_id, false).unwrap_err();
    let OrbitError::AuthorizationDenied(denial) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(denial.operation.id, "decision.act_approve");
    assert!(
        fx.runtime
            .stored()
            .verified_script_grant(SCRIPT)
            .unwrap()
            .is_none()
    );

    let answered = press(&fx, &request_id, true).unwrap();
    let grant = fx
        .runtime
        .stored()
        .verified_script_grant(SCRIPT)
        .unwrap()
        .expect("Grant and run writes the grant");
    assert_eq!(grant.grantor, "human:operator");
    assert_eq!(grant.provenance, "dashboard");
    let run_id = only_row(&answered)
        .run_id
        .expect("the press returns the run id");

    let row = only_row(&settled(&fx, &holder, &run_id));
    assert_eq!(row.state, DecisionActState::Applied, "{row:?}");
    assert_eq!(row.output, Some(json!({"greeted": "ada"})), "{row:?}");
    assert_eq!(executions(&fx.runtime), 1);
    assert_eq!(status(&fx, &holder), TaskStatus::Done);
}

fn script_act_card_offers_grant_and_run_only_for_matching_bytes() {
    // A stored act raised at the original bytes must not offer a grant for
    // edits made afterwards.
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    let holder = fx.task("Welcome the new member", "dk");
    let digest = current_script_digest(&fx);
    let request_id = store_script_act_request(&fx, &holder, &digest);
    write_script(&fx, "changed");

    let shown = task::decision_request_shown(&fx.runtime, &request_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["bytes_changed"], true, "{card}");
    assert_eq!(card["grant_and_run"], false, "{card}");
    assert!(card.get("diff").is_none(), "{card}");

    // Matching bytes still offer the action when no grant exists.
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    let holder = fx.task("Welcome the new member", "dk");
    let digest = current_script_digest(&fx);
    let request_id = store_script_act_request(&fx, &holder, &digest);
    let shown = task::decision_request_shown(&fx.runtime, &request_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["bytes_changed"], false, "{card}");
    assert_eq!(card["grant"]["state"], "missing", "{card}");
    assert_eq!(card["grant_and_run"], true, "{card}");
    assert!(card["diff"].is_string(), "{card}");

    // A grant for older bytes is stale, but the act can still grant the
    // currently raised bytes when those bytes have not moved.
    let fx = Fixture::new();
    write_script(&fx, "before");
    grant(&fx);
    write_script(&fx, "after");
    let holder = fx.task("Welcome the new member", "dk");
    let digest = current_script_digest(&fx);
    let request_id = store_script_act_request(&fx, &holder, &digest);
    let shown = task::decision_request_shown(&fx.runtime, &request_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["bytes_changed"], false, "{card}");
    assert_eq!(card["grant"]["state"], "stale", "{card}");
    assert_eq!(card["grant_and_run"], true, "{card}");
    assert!(card["diff"].is_string(), "{card}");

    // Expiry does not prevent renewing a grant for the same raised bytes.
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    grant(&fx);
    expire_grant(&fx.runtime, &fx.global);
    let holder = fx.task("Welcome the new member", "dk");
    let digest = current_script_digest(&fx);
    let request_id = store_script_act_request(&fx, &holder, &digest);
    let shown = task::decision_request_shown(&fx.runtime, &request_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["bytes_changed"], false, "{card}");
    assert_eq!(card["grant"]["state"], "expired", "{card}");
    assert_eq!(card["grant_and_run"], true, "{card}");
    assert!(card["diff"].is_string(), "{card}");

    // A matching-digest grant can be short of the manifest's capabilities.
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    let manifest_path = fx
        .repo
        .join(format!(".orbit/resources/scripts/{SCRIPT}.yaml"));
    let manifest = std::fs::read_to_string(&manifest_path).unwrap();
    std::fs::write(
        &manifest_path,
        manifest.replace("  args:", "  requests:\n    network: https\n  args:"),
    )
    .unwrap();
    fx.runtime
        .stored()
        .grant_script(
            SCRIPT,
            &ScriptGrantOptions {
                network: Some(ScriptNetwork::None),
                ..Default::default()
            },
        )
        .expect("grant only the fixture's current capabilities");
    let holder = fx.task("Welcome the new member", "dk");
    let digest = current_script_digest(&fx);
    let request_id = store_script_act_request(&fx, &holder, &digest);

    let shown = task::decision_request_shown(&fx.runtime, &request_id, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"];
    assert_eq!(card["bytes_changed"], false, "{card}");
    assert_eq!(card["grant"]["state"], "short", "{card}");
    assert_eq!(card["grant_and_run"], true, "{card}");
    assert!(card["diff"].is_string(), "{card}");
}

fn a_raise_refuses_a_script_act_that_cannot_run_as_written() {
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    grant(&fx);
    let holder = fx.task("Welcome the new member", "dk");
    let target = fx.task("Old welcome", "sol");
    let other = json!({"kind": "orbit", "tool": "orbit.task.update",
        "input": {"id": target, "status": "rejected"}, "reason": "Then retire the old one."});
    for (case, acts, why) in [
        (
            "an input the schema refuses",
            json!([script_act(json!({"name": 5}))]),
            script_refusal::INPUT_INVALID,
        ),
        (
            "an input field the schema does not take",
            json!([script_act(json!({"name": "ada", "extra": true}))]),
            script_refusal::INPUT_INVALID,
        ),
        (
            "a script not in the catalogue",
            json!([{"kind": "script", "script": "absent", "input": {},
                "reason": "No such script."}]),
            "no script named `absent`",
        ),
        (
            "an act after the script act",
            json!([script_act(json!({"name": "ada"})), other]),
            "must be the option's last act",
        ),
    ] {
        let error = raise(&fx, &holder, acts).unwrap_err();
        let message = error.to_string();
        if message.contains(script_refusal::SANDBOX_UNAVAILABLE) {
            orbit_exec::report_bwrap_deferral(
                "a_raise_refuses_a_script_act_that_cannot_run_as_written",
                &message,
            );
            return;
        }
        assert!(message.contains(why), "{case}: {message}");
        assert!(
            task::get_task_decision_requests(&fx.runtime, &holder)
                .unwrap()
                .is_empty(),
            "{case} raised a request"
        );
    }
}

/// Only an approval binds a run of the act job to an act: a run submitted by
/// hand is refused before anything runs, whatever request it names.
fn a_hand_submitted_act_run_runs_nothing() {
    let fx = Fixture::new();
    write_script(&fx, "greeted");
    grant(&fx);
    install_worker(&fx);
    let submitted = orbit_core::app::run::submit_job_run(
        &fx.operator(),
        // The shipped asset, as a hand-written submission would name it.
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/assets/jobs/decision_act_pipeline.yaml"
        ),
        json!({"request_id": "D-not-approved"}),
        Some("human:operator"),
    )
    .unwrap();
    orbit_core::app::run::wait_pipeline_runs(
        &fx.runtime,
        std::slice::from_ref(&submitted.run_id),
        120,
        1,
        None,
    )
    .unwrap();
    let run = fx
        .runtime
        .stored()
        .stores()
        .jobs()
        .get_job_run(&submitted.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        run.state,
        orbit_types::workflow::JobRunState::Failed,
        "{run:?}"
    );
    let shown = format!("{run:?}");
    assert!(shown.contains(script_refusal::ACT_UNAVAILABLE), "{shown}");
    assert_eq!(executions(&fx.runtime), 0, "nothing ran");
}

crate::scenario_table!(
    mutable_scenarios,
    a_granted_card_cannot_renew_a_revoked_or_expired_grant,
    a_granted_script_act_runs_once_and_records_its_output,
    a_script_changed_after_the_raise_fails_as_grant_stale,
    grant_and_run_grants_as_the_operator_then_runs_once,
    script_act_card_offers_grant_and_run_only_for_matching_bytes,
    a_raise_refuses_a_script_act_that_cannot_run_as_written,
    a_hand_submitted_act_run_runs_nothing,
);
