//! A dashboard answers a decision request with the operator session it was
//! started with, whatever the request's gate.

use orbit_core::app::task::{
    Command, DashboardAction, DashboardWrite, dashboard_answer_operation,
    has_resolvable_pilot_admission_hold,
};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::composition::core_for_session;
use orbit_types::task::PilotAdmissionVerdict;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::telemetry::incident::{FailureClass, classify_failure};

use super::*;

const CONFIG: &str = "[decision_channel]\nenabled = true\n\n\
     [workflow]\ndefault_crew = \"sol\"\n\n\
     [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [crews.dk]\nkind = \"human\"\ndescription = \"The operator's own work\"\n";

const CASES: [Case; 6] = [
    Case {
        gate: BlockTriage,
        raise: |fx| fx.blocked().request,
        answer: "1",
        applied: |fx, task| fx.status(task) == Backlog,
    },
    Case {
        gate: DecisionGate::PilotAdmission,
        raise: |fx| {
            let task = fx.task();
            fx.prepare_footprint(&task);
            fx.seed_pilot_duplicate_hold(&task);
            let request = DecisionRequest::new(
                task.clone(),
                DecisionGate::PilotAdmission,
                PilotAdmissionVerdict::decision_answers(),
                DecisionBinding::PilotOperation {
                    operation_id: "a".repeat(64),
                },
                "task_pilot".into(),
                chrono::Utc::now(),
            );
            fx.append_req(&task, &request)
        },
        answer: "approve_anyway",
        applied: |fx, task| !has_resolvable_pilot_admission_hold(&fx.runtime, task).unwrap(),
    },
    Case {
        gate: ProposedApproval,
        raise: |fx| {
            let task = fx.proposed("Waits for approval");
            fx.prepare_footprint(&task);
            fx.raise_for(&task)
        },
        answer: "approve",
        applied: |fx, task| fx.status(task) == Backlog,
    },
    Case {
        gate: ReviewApproval,
        raise: |fx| {
            let task = fx.task();
            fx.set_status(&task, "in_progress");
            fx.set_status(&task, "review");
            fx.raise_for(&task)
        },
        answer: "approve",
        applied: |fx, task| fx.status(task) == TaskStatus::Done,
    },
    Case {
        gate: ReviewApproval,
        raise: |fx| {
            let task = fx.task();
            fx.set_status(&task, "in_progress");
            fx.set_status(&task, "review");
            fx.raise_for(&task)
        },
        answer: "reject",
        applied: |fx, task| fx.status(task) != Review,
    },
    Case {
        gate: DecisionGate::AgentRequest,
        raise: |fx| {
            let task = fx.task();
            fx.update(json!({"id": task, "crew": "dk"}));
            let input = json!({
                "model": "codex",
                "task_id": task,
                "question": "Which price ships?",
                "options": [
                    {"label": "Keep it", "consequence": "Nothing changes.", "recommended": true},
                    {"label": "Raise it", "consequence": "The price rises."},
                ],
            });
            run_tool(&fx.runtime, "orbit.decision.raise", input).unwrap();
            fx.requests(&task).remove(0)
        },
        answer: "1",
        applied: |fx, task| fx.status(task) == TaskStatus::Done,
    },
];

/// One gate's open request, the answer a person gives it, and what that
/// answer leaves behind.
struct Case {
    gate: DecisionGate,
    raise: fn(&Fixture) -> DecisionRequest,
    answer: &'static str,
    applied: fn(&Fixture, &str) -> bool,
}

/// Everything an answer could write on `task`.
fn record(fx: &Fixture, task: &str) -> (Task, Vec<TaskHistoryEntry>, usize) {
    (fx.get_task(task), fx.history(task), fx.comments(task))
}

/// The dashboard's answer, from a session that holds the operator capability
/// when `operator` is set.
fn press(
    runtime: &Run,
    request: &str,
    answer: &str,
    operator: bool,
) -> Result<DecisionRequest, OrbitError> {
    task::exec(
        &core_for_session(runtime.clone(), Session::new(operator)),
        Command::dashboard(DashboardWrite {
            verb: "decision_answer",
            target_id: None,
            caller: None,
            role: Some(HUMAN.into()),
            model: None,
            detail: json!({"decision_id": request, "answer": answer}),
            origin: DashboardOrigin::default(),
            action: DashboardAction::AnswerDecision {
                id: request.into(),
                answer: answer.into(),
                note: None,
                author: HUMAN.into(),
            },
        }),
    )
    .and_then(|outcome| outcome.into_decision_request())
    .map(|request| *request)
}

/// The refusal names the gate's operation and the way to answer.
fn assert_needs_operator(refused: OrbitError, gate: DecisionGate) {
    let OrbitError::AuthorizationDenied(denial) = refused else {
        panic!("{gate:?}: {refused}");
    };
    assert_eq!(
        denial.operation.id,
        dashboard_answer_operation(gate).id,
        "{gate:?}"
    );
    assert!(
        denial.to_string().contains("orbit web serve --operator"),
        "{gate:?}: {denial}"
    );
}

fn an_answer_needs_the_operator_session_and_then_applies() {
    for case in &CASES {
        let fx = fixture_with_config(CONFIG);
        fx.register();
        let request = (case.raise)(&fx);
        assert_eq!(request.gate, case.gate);
        let task = request.task_id.as_str();
        let label = format!("{:?} {}", case.gate, case.answer);
        assert!(!(case.applied)(&fx, task), "{label} starts unanswered");
        let before = record(&fx, task);

        let refused = press(&fx.runtime, &request.id, case.answer, false)
            .expect_err("the session is not the operator's");
        assert_needs_operator(refused, case.gate);
        assert_eq!(record(&fx, task), before, "{label}");
        fx.is_state(task, &request.id, Open);
        assert!(!(case.applied)(&fx, task), "{label}");

        let answered = press(&fx.runtime, &request.id, case.answer, true).unwrap();
        assert_human_answered(answered, &label);
        assert!((case.applied)(&fx, task), "{label}");
        assert!(
            fx.history(task)
                .iter()
                .any(|entry| entry.event == DECISION_ANSWERED_EVENT),
            "{label}"
        );
    }
}

/// Nothing raises this gate any more, but a stored request still reads.
fn a_retired_review_request_also_needs_the_operator_session() {
    let fx = registered_fixture();
    let task = fx.task();
    let gate = DecisionGate::ModelAnswerReview;
    let request = DecisionRequest::new(
        task.clone(),
        gate,
        vec![decision_answer("confirm", "Confirm", "The answer stands.")],
        DecisionBinding::for_task(&fx.get_task(&task), None),
        "decision_model".into(),
        chrono::Utc::now(),
    );
    let request = fx.append_req(&task, &request);
    let before = record(&fx, &task);
    let refused = press(&fx.runtime, &request.id, "confirm", false)
        .expect_err("the session is not the operator's");
    assert_needs_operator(refused, gate);
    assert_eq!(record(&fx, &task), before);
}

/// The press's row holds the refusal's code and a fixed sentence, and the
/// incident classifier puts that text where it puts the message itself.
fn a_refused_press_keeps_the_class_of_its_error() {
    use FailureClass::{Denied, Expected, Unexpected};
    let fx = registered_fixture();
    let request = fx.blocked().request;
    let task = request.task_id.clone();
    let answer = |id: &str, answer: &str, author: &str| {
        (
            "decision_answer",
            DashboardAction::AnswerDecision {
                id: id.into(),
                answer: answer.into(),
                note: None,
                author: author.into(),
            },
        )
    };
    let comment = DashboardAction::Comment {
        id: "ORB-99999".into(),
        message: "sent-words".into(),
        author: HUMAN.into(),
    };
    let step = DashboardAction::RunNextStep {
        id: task.clone(),
        step: "sent-words".into(),
        tool: "sent-words".into(),
        input: json!({}),
        values: Default::default(),
    };
    let open = request.id.as_str();
    let (answered, unoffered) = (answer(open, "1", HUMAN), answer(open, "sent-words", HUMAN));
    for ((verb, action), code, expected) in [
        (
            answer("sent-words", "1", HUMAN),
            "request_not_found",
            Expected,
        ),
        (unoffered, "answer_not_allowed", Unexpected),
        (
            answer(open, "1", "hm_sent-words"),
            "caller_not_allowed",
            Denied,
        ),
        (("comment", comment), "not_found", Expected),
        (("next_step_run", step), "invalid_input", Expected),
        (answered, "", Expected),
        (answer(open, "1", HUMAN), "request_superseded", Expected),
    ] {
        let pressed = task::exec(
            &core_for_session(fx.runtime.clone(), Session::new(true)),
            Command::dashboard(DashboardWrite {
                verb,
                target_id: None,
                caller: None,
                role: Some(HUMAN.into()),
                model: None,
                detail: json!({}),
                origin: DashboardOrigin::default(),
                action,
            }),
        );
        let row = orbit_core::app::audit::list_audit_events(
            fx.runtime.stored(),
            None,
            Some("task.mutation".into()),
            None,
            None,
            100,
        )
        .unwrap()
        .into_iter()
        .max_by_key(|row| row.id)
        .unwrap();
        let Err(error) = pressed else {
            assert_eq!(row.status, AuditEventStatus::Success);
            continue;
        };
        let text = row.error_message.unwrap();
        assert!(text.starts_with(&format!("{code}: ")), "{text}");
        assert!(!text.contains("sent-words"), "{text}");
        let class = |text: &str| classify_failure("task.mutation", row.status, Some(text));
        assert_eq!(class(&error.to_string()), expected, "{error}");
        assert_eq!(class(&text), expected, "{text}");
    }
}

crate::scenario_table!(
    dashboard_answers,
    an_answer_needs_the_operator_session_and_then_applies,
    a_retired_review_request_also_needs_the_operator_session,
    a_refused_press_keeps_the_class_of_its_error,
);
