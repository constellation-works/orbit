//! The `auto_task` right through the shipped `resident_cycle` activity: the
//! policy a dispatch composes lifts exactly the add and update denials for a
//! cycle holding the right, each call ships on the leader list, and the
//! operator-only fields and every other auto-task write stay refused.

use orbit_core::app::auto_task::auto_task_show;
use orbit_types::task::{CONSENSUS_CALL_APPROVE, DecisionGate};

use super::*;

const ADD: &str = "orbit.auto_task.add";

const UPDATE: &str = "orbit.auto_task.update";

fn held_requests(fx: &Fixture) -> usize {
    task::list_decision_requests(
        fx.runtime.run(),
        Some(DecisionGate::ConsensusCall),
        None,
        true,
    )
    .unwrap()
    .len()
}

/// Approve the request a `consensus_held` refusal names, as the leader.
fn approve_named(fx: &Fixture, held: &str) {
    let start = held.find("dr-").expect("a held refusal names its request");
    let id: String = held[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .collect();
    task::answer_decision_request_as_human(
        fx.runtime.run(),
        &id,
        CONSENSUS_CALL_APPROVE,
        Some("Approved".into()),
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn the_shipped_cycle_policy_carries_the_auto_task_right_to_one_approved_edit() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::auto_task_right::the_shipped_cycle_policy_carries_the_auto_task_right_to_one_approved_edit",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.workspace_id().unwrap();
    let watched = fx.task("Auto-task subject");
    let consensus = json!({
        "reason": "maintain work",
        "evidence": "watched task",
        "undo": "restore definition",
    });
    let add_input = json!({
        "name": "resident-example",
        "schedule": {"every_minutes": 60},
        "template": {"title": "Recurring work"},
        "description": "Added by the resident",
        "workspace": workspace,
        "consensus": consensus,
    });
    let update_input = json!({
        "name": "resident-example",
        "description": "Updated by the resident",
        "workspace": workspace,
        "consensus": consensus,
    });

    // Without the right the shipped policy keeps both writes denied and
    // advertises neither.
    let mandate = fx.mandate(&watched);
    let run = fx.cycle_run(&mandate, "auto-task-shipped-without-right");
    fx.begin_cycle(&run, Utc::now());
    let policy = fx.shipped_cycle_policy(&run);
    assert!(
        policy.advertised_resident_tools.is_empty(),
        "{:?}",
        policy.advertised_resident_tools
    );
    fx.as_brokered_shipped_cycle(&mandate, &run, || {
        for (tool, input) in [(ADD, &add_input), (UPDATE, &update_input)] {
            let error = fx.agent_call(tool, input.clone()).unwrap_err();
            assert!(error.contains("disallow list"), "{tool}: {error}");
        }
    });
    assert_eq!(held_requests(&fx), 0);
    resident::finish_resident_cycle(fx.runtime.run(), &run).unwrap();

    // With the right the cycle sees both, and only both are lifted.
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["auto_task"]);
    let run = fx.cycle_run(&mandate, "auto-task-shipped-with-right");
    fx.begin_cycle(&run, Utc::now());
    let policy = fx.shipped_cycle_policy(&run);
    assert_eq!(policy.advertised_resident_tools, [ADD, UPDATE]);
    let disallow = policy.disallow_list.unwrap();
    assert!(
        !disallow
            .iter()
            .any(|entry| entry == "orbit.auto_task:add" || entry == "orbit.auto_task:update"),
        "{disallow:?}"
    );
    assert!(
        disallow.iter().any(|entry| entry == "orbit.auto_task:mint"),
        "{disallow:?}"
    );

    fx.as_brokered_shipped_cycle(&mandate, &run, || {
        // A workspace outside the mandate is refused before any request.
        for tool in [ADD, UPDATE] {
            let error = fx
                .agent_call(
                    tool,
                    json!({"workspace": "outside-the-mandate", "name": "resident-example"}),
                )
                .unwrap_err();
            assert!(error.contains("resident_scope_refused"), "{tool}: {error}");
        }
        // Operator-only fields stay operator authority whatever the right.
        let mut granting = add_input.clone();
        granting["granted_tools"] = json!(["orbit.config.set"]);
        let error = fx.agent_call(ADD, granting).unwrap_err();
        assert!(error.contains("grant_tools"), "{error}");
        let mut granting = update_input.clone();
        granting["granted_tools"] = json!([]);
        let error = fx.agent_call(UPDATE, granting).unwrap_err();
        assert!(error.contains("grant_tools"), "{error}");
        let mut toggling = update_input.clone();
        toggling["expected_enabled"] = json!(true);
        let error = fx.agent_call(UPDATE, toggling).unwrap_err();
        assert!(error.contains("routine.control"), "{error}");
        assert_eq!(held_requests(&fx), 0, "a refused field opens no request");

        // Add ships held; once approved it applies once, and a repeat of the
        // same action reports it done instead of applying it again.
        let held = fx.agent_call(ADD, add_input.clone()).unwrap_err();
        assert!(held.contains("consensus_held"), "{held}");
        assert!(
            auto_task_show(fx.runtime.base(), "resident-example")
                .unwrap()
                .is_none()
        );
        approve_named(&fx, &held);
        fx.agent_call(ADD, add_input.clone()).unwrap();
        let added = auto_task_show(fx.runtime.base(), "resident-example")
            .unwrap()
            .expect("the approved add applied");
        assert_eq!(added.description, "Added by the resident");
        let again = fx.agent_call(ADD, add_input.clone()).unwrap();
        assert_eq!(again["resident_action"], "already_done", "{again}");

        // Update likewise.
        let held = fx.agent_call(UPDATE, update_input.clone()).unwrap_err();
        assert!(held.contains("consensus_held"), "{held}");
        approve_named(&fx, &held);
        fx.agent_call(UPDATE, update_input.clone()).unwrap();
        let updated = auto_task_show(fx.runtime.base(), "resident-example")
            .unwrap()
            .unwrap();
        assert_eq!(updated.description, "Updated by the resident");
        let again = fx.agent_call(UPDATE, update_input.clone()).unwrap();
        assert_eq!(again["resident_action"], "already_done", "{again}");

        // Every other auto-task write stays refused.
        let before = held_requests(&fx);
        for (tool, input) in [
            ("orbit.auto_task.mint", json!({"name": "resident-example"})),
            (
                "orbit.auto_task.toggle",
                json!({"name": "resident-example", "enabled": false}),
            ),
            (
                "orbit.auto_task.delete",
                json!({"name": "resident-example"}),
            ),
        ] {
            assert!(fx.agent_call(tool, input).is_err(), "{tool} is refused");
        }
        assert_eq!(
            held_requests(&fx),
            before,
            "a refused write opens no request"
        );
    });
    assert!(
        auto_task_show(fx.runtime.base(), "resident-example")
            .unwrap()
            .is_some_and(|definition| definition.enabled)
    );
    resident::finish_resident_cycle(fx.runtime.run(), &run).unwrap();
}
