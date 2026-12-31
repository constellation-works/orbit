use orbit_core::app::notice::run_notice_closure_tick;
use orbit_core::app::task::{self, TaskAddParams};
use orbit_core::test_support::EngineHost;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{ExternalRef, TaskStatus};
use orbit_types::tool::McpCapability;
use serde_json::{Value, json};

use super::{call, runtime_at, session};

pub(super) fn owner_sweep_closes_finished_pull_request_warnings() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    std::fs::write(root.path().join("repo/fixture.txt"), "fixture").unwrap();
    let operator = session(McpCapability::Operator);
    let add = |number: &str, status| {
        task::add_task(
            &runtime,
            TaskAddParams {
                title: format!("Delivery for PR #{number}"),
                description: "Observe the task's recorded delivery.".into(),
                acceptance_criteria: vec!["Delivery is recorded.".into()],
                plan: "Record the delivery.".into(),
                context_files: vec!["file:fixture.txt".into()],
                status: Some(status),
                external_refs: vec![
                    ExternalRef::github_pr_with_url(
                        number,
                        Some(&format!("https://github.com/example/project/pull/{number}")),
                    )
                    .unwrap(),
                ],
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    };
    let done = add("335", TaskStatus::Review);
    let archived = add("336", TaskStatus::Done);
    let rejected = add("337", TaskStatus::Rejected);
    let open = add("338", TaskStatus::Review);
    let unreadable = add("339", TaskStatus::Proposed);

    let pr = |value: &str| json!({"type":"pull_request","value":value});
    let cases = [
        (
            "finished after posting",
            json!({"linked_task":done,
                "evidence":[pr("#335"), {"type":"decision","value":"dr-fixture"}]}),
            Some(TaskStatus::Done),
        ),
        (
            "warning with linked done flag",
            json!({"linked_task":done,"close_on_linked_done":true,"evidence":[pr("335")]}),
            Some(TaskStatus::Done),
        ),
        (
            "archived",
            json!({"linked_task":archived,"evidence":[pr("example/project#336")]}),
            Some(TaskStatus::Archived),
        ),
        (
            "rejected",
            json!({"linked_task":rejected,
                "evidence":[pr("https://github.com/example/project/pull/337/files")]}),
            Some(TaskStatus::Rejected),
        ),
        ("background link only", json!({"linked_task":done}), None),
        (
            "PR without a task link",
            json!({"evidence":[pr("#335")]}),
            None,
        ),
        (
            "another task's PR",
            json!({"linked_task":done,"close_on_linked_done":true,"evidence":[pr("#336")]}),
            None,
        ),
        (
            "same number in another repository",
            json!({"linked_task":done,"evidence":[pr("other/project#335")]}),
            None,
        ),
        (
            "incident",
            json!({"kind":"incident","linked_task":done,"evidence":[pr("#335")]}),
            None,
        ),
        (
            "critical warning near expiry",
            json!({"expires_in_hours":1,"linked_task":done,
                "close_on_linked_done":true,"evidence":[pr("#335")]}),
            None,
        ),
        (
            "global warning",
            json!({"scope":"global","linked_task":done,"evidence":[pr("#335")]}),
            None,
        ),
        (
            "open task",
            json!({"linked_task":open,"evidence":[pr("#338")]}),
            None,
        ),
        (
            "unreadable task",
            json!({"linked_task":unreadable,"evidence":[pr("#339")]}),
            None,
        ),
    ];
    let notices = cases.map(|(name, fields, expected)| {
        let mut input = json!({"kind":"warn","title":name,"close_on_linked_done":false,
            "dedupe_key":name.replace([' ', '\''], "-").to_ascii_lowercase()});
        input
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let posted = call(&runtime, "orbit.notice.post", input, &operator).unwrap();
        (
            name,
            posted["notice"]["id"].clone(),
            fields["linked_task"].clone(),
            expected,
        )
    });
    let host = EngineHost::new(&runtime);
    for (id, status) in [(&done, TaskStatus::Done), (&archived, TaskStatus::Archived)] {
        host.apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                status: Some(status),
                status_note: Some("completion authorized by run jrun-notice".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    task::delete_task(runtime.stored(), &unreadable).unwrap();

    let show =
        |id: &Value| call(&runtime, "orbit.notice.show", json!({"id":id}), &operator).unwrap();
    for (name, id, _, _) in &notices {
        assert_eq!(show(id)["notice"]["status"], "open", "{name} before sweep");
    }
    run_notice_closure_tick(&runtime).unwrap();

    for (name, id, task, expected) in &notices {
        let shown = show(id);
        let notice = &shown["notice"];
        let events = shown["history"].as_array().unwrap();
        let cause = "linked_pull_request_task_finished";
        if let Some(status) = expected {
            assert_eq!(notice["status"], "closed", "{name}");
            assert_eq!(notice["closed"]["by"], json!({"class":"system"}), "{name}");
            assert_eq!(notice["closed"]["cause"], cause, "{name}");
            assert_eq!(
                notice["closed"]["task"],
                json!({"id":task,"status":status}),
                "{name}"
            );
            assert_eq!(events.len(), 2, "{name}");
            assert_eq!(events[1]["action"], cause, "{name}");
            assert_eq!(
                events[1]["detail"],
                json!({"task":task,"task_status":status}),
                "{name}"
            );
        } else {
            assert_eq!(notice["status"], "open", "{name}");
            assert!(notice.get("closed").is_none(), "{name}");
            assert_eq!(events.len(), 1, "{name}");
        }
    }

    run_notice_closure_tick(&runtime).unwrap();
    for (name, id, _, expected) in &notices {
        let shown = show(id);
        let event_count = 1 + usize::from(expected.is_some());
        assert_eq!(
            shown["history"].as_array().unwrap().len(),
            event_count,
            "{name}"
        );
    }
}
