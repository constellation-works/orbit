//! A resident cycle never writes an auto-task definition itself: it raises
//! the add or update as an `orbit` act. Through the shipped `resident_cycle`
//! activity a direct add or update is refused naming that route, with or
//! without the retired `auto_task` right, which advertises no tool; every
//! other auto-task write stays refused.

use orbit_core::app::auto_task::auto_task_show;

use super::*;

const ADD: &str = "orbit.auto_task.add";

const UPDATE: &str = "orbit.auto_task.update";

#[cfg(unix)]
#[test]
fn a_direct_auto_task_write_is_refused_naming_the_act_route() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::auto_task_right::a_direct_auto_task_write_is_refused_naming_the_act_route",
    ) {
        return;
    }
    let fx = fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Auto-task subject");
    let add_input = json!({
        "name": "resident-example",
        "schedule": {"every_minutes": 60},
        "template": {"title": "Recurring work"},
        "description": "Added by the resident",
        "workspace": workspace,
    });
    let update_input = json!({
        "name": "resident-example",
        "description": "Updated by the resident",
        "workspace": workspace,
    });
    let requests = || {
        task::list_decision_requests(&fx.runtime, None, None, true)
            .unwrap()
            .len()
    };
    let before = requests();

    for rights in [&[][..], &["auto_task"][..]] {
        let mandate = fx.mandate(&watched);
        if !rights.is_empty() {
            fx.grant(&mandate, rights);
        }
        let run = fx.cycle_run(&mandate, &format!("auto-task-shipped-{}", rights.len()));
        fx.begin_cycle(&run, Utc::now());
        let policy = fx.shipped_cycle_policy(&run);
        assert!(
            policy.advertised_resident_tools.is_empty(),
            "{rights:?}: {:?}",
            policy.advertised_resident_tools
        );
        fx.as_brokered_shipped_cycle(&mandate, &run, || {
            for (tool, input) in [(ADD, &add_input), (UPDATE, &update_input)] {
                let error = fx.agent_call(tool, input.clone()).unwrap_err();
                assert!(
                    error.contains("resident_act_route"),
                    "{rights:?} {tool}: {error}"
                );
                assert!(error.contains("orbit.decision"), "{error}");
            }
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
        });
        resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    }
    assert_eq!(requests(), before, "a refused write raises no request");
    assert!(
        auto_task_show(fx.runtime.base(), "resident-example")
            .unwrap()
            .is_none(),
        "a refused write applies nothing"
    );
}
