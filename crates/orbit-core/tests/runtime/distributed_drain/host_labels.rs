//! A task's `requires_labels` follow the follower's declared labels through
//! owner pull admission.
//!
//! The follower's OS and labels are composed, so the same pair withholds the
//! task and then claims it whatever machine runs the test.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::Dispatch;
use orbit_types::task::HostOs;

use super::*;

/// A follower without `gpu` in its `machine.labels` sends no `labels` field
/// and is not handed the task requiring `gpu`: it claims the unlabelled task,
/// and its idle pass names `host_labels_missing` and the missing label. Once
/// it declares `gpu`, the next drain sends it and claims the labelled task.
fn labelled_claims_go_only_to_a_follower_that_carries_every_label() {
    // The owner carries `gpu`, so the requirement is servable at write.
    let mut pair = Pair::with_owner(2, |owner| {
        orbit_core::runtime::with_machine_labels(owner, vec!["gpu".to_string()])
    });
    let (labelled, plain) = (pair.tasks[0].clone(), pair.tasks[1].clone());
    orbit_core::adapter::tool_execution::run_tool(
        pair.wire.owner.run(),
        "orbit.task.update",
        json!({"id": labelled, "requires_labels": ["gpu"], "model": "codex"}),
    )
    .expect("label owner task");
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Linux));

    let drain = pair.start_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), plain);
    pair.leaf_fails_with(&leaf, "candidate validation failed");
    let idle = pair.pass(&drain);
    assert_eq!(idle["admitted"], 0, "{idle}");
    assert_eq!(pair.owner_status(&labelled), "backlog");
    assert!(
        !pair.owner_has_claim_for_task(&labelled),
        "{:#?}",
        pair.owner_claims()
    );
    let pulls = pair.wire.calls("orbit.task.pull");
    assert!(
        pulls.iter().all(|pull| pull.get("labels").is_none()),
        "{pulls:?}"
    );
    let recorded = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .expect("the idle pass is recorded");
    let wait = recorded
        .excluded
        .iter()
        .find(|entry| entry.task_id == labelled)
        .unwrap_or_else(|| panic!("{labelled} is excluded: {recorded:#?}"));
    assert_eq!(wait.reason.as_deref(), Some("host_labels_missing"));
    assert_eq!(
        wait.detail.as_deref(),
        Some("waits for a host labelled `gpu` (requires_labels); the executor lacks `gpu`"),
        "{wait:?}"
    );

    pair.follower =
        orbit_core::runtime::with_machine_labels(pair.follower.clone(), vec!["gpu".to_string()]);
    let labelled_drain = pair.start_drain();
    let labelled_leaf = pair.running_leaf(&labelled_drain, 1);
    assert_eq!(pair.claimed_task(&labelled_leaf), labelled);
    assert_eq!(
        pair.wire.calls("orbit.task.pull").last().unwrap()["labels"],
        json!(["gpu"])
    );
}

/// A follower carrying only one of two required labels is a partial carrier:
/// the pull it sends names that one label, yet the owner withholds the task and
/// the idle pass names the label it lacks. Only a follower carrying both is
/// handed the task, so admission needs every label, never any one of them.
fn a_follower_carrying_one_of_two_required_labels_is_not_handed_the_task() {
    let mut pair = Pair::with_owner(2, |owner| {
        orbit_core::runtime::with_machine_labels(
            owner,
            vec!["gpu".to_string(), "xcode".to_string()],
        )
    });
    let (labelled, plain) = (pair.tasks[0].clone(), pair.tasks[1].clone());
    orbit_core::adapter::tool_execution::run_tool(
        pair.wire.owner.run(),
        "orbit.task.update",
        json!({"id": labelled, "requires_labels": ["gpu", "xcode"], "model": "codex"}),
    )
    .expect("label owner task");
    pair.follower = orbit_core::runtime::with_machine_labels(
        orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Linux)),
        vec!["gpu".to_string()],
    );

    let drain = pair.start_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), plain);
    pair.leaf_fails_with(&leaf, "candidate validation failed");
    let idle = pair.pass(&drain);
    assert_eq!(idle["admitted"], 0, "{idle}");
    assert_eq!(pair.owner_status(&labelled), "backlog");
    assert!(
        !pair.owner_has_claim_for_task(&labelled),
        "{:#?}",
        pair.owner_claims()
    );
    assert_eq!(
        pair.wire.calls("orbit.task.pull").last().unwrap()["labels"],
        json!(["gpu"]),
        "the partial carrier declares only the label it has"
    );
    let recorded = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .expect("the idle pass is recorded");
    let wait = recorded
        .excluded
        .iter()
        .find(|entry| entry.task_id == labelled)
        .unwrap_or_else(|| panic!("{labelled} is excluded: {recorded:#?}"));
    assert_eq!(wait.reason.as_deref(), Some("host_labels_missing"));
    assert!(
        wait.detail
            .as_deref()
            .is_some_and(|detail| detail.contains("`xcode`")),
        "the idle pass names the label the follower lacks: {wait:?}"
    );

    pair.follower = orbit_core::runtime::with_machine_labels(
        pair.follower.clone(),
        vec!["gpu".to_string(), "xcode".to_string()],
    );
    let full_drain = pair.start_drain();
    let full_leaf = pair.running_leaf(&full_drain, 1);
    assert_eq!(pair.claimed_task(&full_leaf), labelled);
}

crate::scenario_table!(
    labelled_claims_go_only_to_a_follower_that_carries_every_label_scenarios,
    labelled_claims_go_only_to_a_follower_that_carries_every_label,
    a_follower_carrying_one_of_two_required_labels_is_not_handed_the_task
);

/// Grants used to reach claimed implementers despite their closed owner
/// bridge. Even a grant for an ordinary process tool must stay owner-local.
fn granted_tasks_stay_on_the_owner_before_any_claim_or_leaf() {
    let pair = Pair::new(2);
    let owner = &pair.wire.owner;
    let grants = [
        vec![
            "orbit.auto_task:update".to_string(),
            "proc.spawn".to_string(),
        ],
        vec!["proc.spawn".to_string()],
    ];
    for (task, granted) in pair.tasks.iter().zip(&grants) {
        task::update_task_as_human(
            owner.run(),
            task,
            TaskUpdateParams {
                granted_tools: Some(granted.clone()),
                ..Default::default()
            },
            "human:fixture".to_string(),
        )
        .unwrap();
    }
    let local = orbit_core::test_support::EngineHost::new(owner.run())
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .unwrap();
    for task in &pair.tasks {
        assert!(
            local["task_ids"].as_array().unwrap().contains(&json!(task)),
            "{local}"
        );
    }
    let drain = pair.start_drain();
    let idle = pair.pass(&drain);
    assert_eq!(idle["admitted"], 0, "grants must stay on the owner: {idle}");
    assert!(pair.owner_claims().is_empty());
    assert!(pair.leaf_runs().is_empty());
    let request = pair.wire.calls("orbit.task.pull").pop().unwrap();
    let receipt = pair.wire.call("", "orbit.task.pull", request).unwrap();
    for (task, granted) in pair.tasks.iter().zip(&grants) {
        let reason = receipt["receipt"]["deferred_conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == *task)
            .unwrap()["reason"]
            .as_str()
            .unwrap();
        assert!(reason.contains("owner host"), "{reason}");
        for tool in granted {
            assert!(reason.contains(tool), "{reason}");
        }
        assert_eq!(pair.owner_status(task), "backlog");
        assert_eq!(
            task::get_task(owner.stored(), task).unwrap().granted_tools,
            *granted
        );
    }
    task::update_task_as_human(
        owner.run(),
        &pair.tasks[0],
        TaskUpdateParams {
            granted_tools: Some(Vec::new()),
            ..Default::default()
        },
        "human:fixture".to_string(),
    )
    .unwrap();
    let leaf = pair.queued_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), pair.tasks[0]);
    assert!(!pair.owner_has_claim_for_task(&pair.tasks[1]));
}

/// A live labelled follower cannot satisfy an owner's grant/label conflict.
/// Readiness, dispatch and pull must name the intersection and keep ownership.
fn grants_and_labels_require_the_owner_to_carry_every_label() {
    let mut pair = Pair::new(0);
    pair.follower =
        orbit_core::runtime::with_machine_labels(pair.follower.clone(), vec!["gpu".to_string()]);
    let drain = pair.start_drain();
    assert_eq!(pair.pass(&drain)["admitted"], 0);
    let owner = &pair.wire.owner;
    let task = backlog_task_with_input(
        owner,
        &pair.owner_repo,
        "src/granted.rs",
        None,
        json!({"requires_labels": ["gpu"]}),
    );
    task::update_task_as_human(
        owner.run(),
        &task,
        TaskUpdateParams {
            granted_tools: Some(vec!["orbit.auto_task:update".to_string()]),
            ..Default::default()
        },
        "human:fixture".to_string(),
    )
    .unwrap();

    let shown = orbit_core::adapter::tool_execution::run_tool(
        owner.run(),
        "orbit.task.show",
        json!({"id": task}),
    )
    .unwrap();
    let wait = shown["placement_wait"]
        .as_str()
        .expect("the owner cannot satisfy both constraints");
    for detail in [
        "owner host",
        "orbit.auto_task:update",
        "gpu",
        "requires_labels",
    ] {
        assert!(wait.contains(detail), "{wait}");
    }
    let local = orbit_core::test_support::EngineHost::new(owner.run())
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .unwrap();
    assert!(local["task_ids"].as_array().unwrap().is_empty(), "{local}");
    let exclusion = local["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task)
        .unwrap();
    assert_eq!(exclusion["reason"], "host_labels_missing");
    assert_eq!(exclusion["detail"], wait);
    let ready =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(owner.run(), &[], None, 50, &[])
            .unwrap();
    let row = ready["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task)
        .unwrap();
    assert_eq!(row["eligible"], false, "{ready}");
    assert_eq!(row["detail"], wait);
    assert_eq!(row["placement_wait"], wait);

    let idle = pair.pass(&drain);
    assert_eq!(
        idle["admitted"], 0,
        "labels must never override ownership: {idle}"
    );
    assert!(pair.owner_claims().is_empty());
    assert!(pair.leaf_runs().is_empty());
    let request = pair.wire.calls("orbit.task.pull").pop().unwrap();
    let receipt = pair.wire.call("", "orbit.task.pull", request).unwrap();
    let held = receipt["receipt"]["deferred_conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task)
        .unwrap();
    assert_eq!(held["reason"], wait, "{receipt}");

    let matching_owner =
        orbit_core::runtime::with_machine_labels(owner.clone(), vec!["gpu".to_string()]);
    assert!(
        orbit_core::unit::host_label::task_placement_wait(
            matching_owner.stored(),
            &task::get_task(owner.stored(), &task).unwrap()
        )
        .is_none()
    );
    let eligible = orbit_core::test_support::EngineHost::new(matching_owner.run())
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .unwrap();
    assert!(
        eligible["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task)),
        "{eligible}"
    );
    assert_eq!(pair.owner_status(&task), "backlog");
    assert_eq!(
        task::get_task(owner.stored(), &task)
            .unwrap()
            .requires_labels,
        vec!["gpu"]
    );
}

/// An operator grant arriving after the initial hold snapshot still fences
/// the transaction that would otherwise create a follower claim.
fn a_grant_added_during_admission_is_rechecked_before_claim() {
    let pair = Pair::new(1);
    let owner = pair.wire.owner.clone();
    let task = pair.tasks[0].clone();
    let drain = pair.start_drain();
    let idle = orbit_core::test_support::with_pull_admission_checkpoint(
        move || {
            task::update_task_as_human(
                owner.run(),
                &task,
                TaskUpdateParams {
                    granted_tools: Some(vec!["proc.spawn".to_string()]),
                    ..Default::default()
                },
                "human:fixture".to_string(),
            )
            .unwrap();
        },
        || pair.pass(&drain),
    );
    assert_eq!(
        idle["admitted"], 0,
        "the transaction must recheck the grant: {idle}"
    );
    assert!(pair.owner_claims().is_empty());
    assert!(pair.leaf_runs().is_empty());
    assert_eq!(pair.owner_status(&pair.tasks[0]), "backlog");
}

crate::scenario_table!(
    granted_tasks_stay_on_the_owner_scenarios,
    granted_tasks_stay_on_the_owner_before_any_claim_or_leaf,
    grants_and_labels_require_the_owner_to_carry_every_label,
    a_grant_added_during_admission_is_rechecked_before_claim
);

/// A verified browser alone does not make a worker able to run a workspace's
/// fixture backend. The owner's mapping also governs existing tasks without
/// persisting derived labels on those tasks.
fn configured_fixture_labels_gate_ui_claims_and_local_admission() {
    let mut pair = Pair::with_owner_host(
        "[workflow.tag_requires_labels]\n\" UI \" = [\" FIXTURE-BACKEND \", \"fixture-backend\"]\n",
        "",
        &[None],
        |owner| {
            orbit_core::runtime::with_machine_labels(
                owner,
                vec!["fixture-backend".into(), "image-export".into()],
            )
        },
    );
    let ui = pair.tasks[0].clone();
    orbit_core::adapter::tool_execution::run_tool(
        pair.wire.owner.run(),
        "orbit.task.update",
        json!({"id": ui, "tags": ["UI"], "requires_labels": ["image-export"], "model": "codex"}),
    )
    .unwrap();
    let kit_home = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    crate::host_ui_routing::write_kit(kit_home.path(), true);
    pair.follower = orbit_core::runtime::with_machine_labels(
        orbit_core::runtime::with_browser_kit_home(
            orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Macos)),
            kit_home.path(),
        ),
        vec!["image-export".into()],
    );
    let drain = pair.start_drain();
    let idle = pair.pass(&drain);
    assert_eq!(
        idle["admitted"], 0,
        "a browser cannot run the fixture: {idle}"
    );
    assert!(!pair.owner_has_claim_for_task(&ui));
    let recorded = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .unwrap();
    let wait = recorded
        .excluded
        .iter()
        .find(|row| row.task_id == ui)
        .unwrap();
    assert_eq!(wait.reason.as_deref(), Some("host_labels_missing"));
    assert!(wait.detail.as_deref().unwrap().contains("fixture-backend"));

    let plain_owner = orbit_core::runtime::with_machine_labels(
        orbit_core::runtime::with_browser_kit_home(pair.wire.owner.clone(), kit_home.path()),
        vec!["image-export".into()],
    );
    let discovered = orbit_core::test_support::EngineHost::new(plain_owner.run())
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            ToolContext::default(),
        )
        .unwrap();
    assert!(
        discovered["task_ids"].as_array().unwrap().is_empty(),
        "{discovered}"
    );
    assert_eq!(discovered["excluded"][0]["reason"], "host_labels_missing");
    let shown = orbit_core::adapter::tool_execution::run_tool(
        plain_owner.run(),
        "orbit.task.show",
        json!({"id": ui}),
    )
    .unwrap();
    assert!(
        shown["placement_wait"]
            .as_str()
            .unwrap()
            .contains("fixture-backend")
    );
    assert_eq!(shown["requires_labels"], json!(["image-export"]));

    // The tag rule adds requirements; it cannot erase the task's own label.
    pair.follower = orbit_core::runtime::with_machine_labels(
        pair.follower.clone(),
        vec!["fixture-backend".into()],
    );
    let still_waiting = pair.pass(&drain);
    assert_eq!(still_waiting["admitted"], 0, "{still_waiting}");
    assert!(!pair.owner_has_claim_for_task(&ui));

    // Capability, not OS, decides: the same Mac worker may claim it after
    // the operator verifies its fixture runtime and declares the label.
    pair.follower = orbit_core::runtime::with_machine_labels(
        pair.follower.clone(),
        vec!["fixture-backend".into(), "image-export".into()],
    );
    let ready_drain = pair.start_drain();
    let leaf = pair.running_leaf(&ready_drain, 1);
    assert_eq!(pair.claimed_task(&leaf), ui);
}

crate::scenario_table!(
    configured_fixture_labels_gate_ui_scenarios,
    configured_fixture_labels_gate_ui_claims_and_local_admission
);

/// Follower readiness evidence judges a follower's labels under the owner's
/// `workflow.tag_requires_labels`, as pull admission does. The owner is on
/// another OS, so the `ui` tasks are excluded there by `os:macos`, and
/// readiness asks the macOS follower whether it could run them. The follower
/// carries the tasks' explicit label and a browser kit, so only the tag-derived
/// `visual-fixture` decides: until it declares that label the follower is not
/// compatible, and once it does readiness names it as the pending follower.
fn tag_derived_labels_judge_follower_readiness_evidence() {
    let mut pair = Pair::with_owner_host(
        "[workflow.tag_requires_labels]\nui = [\"visual-fixture\"]\n",
        "",
        &[None, None],
        |owner| {
            orbit_core::runtime::with_machine_labels(
                orbit_core::runtime::with_host_os(owner, Some(HostOs::Macos)),
                vec!["image-export".into(), "visual-fixture".into()],
            )
        },
    );
    for ui in pair.tasks.clone() {
        orbit_core::adapter::tool_execution::run_tool(
            pair.wire.owner.run(),
            "orbit.task.update",
            json!({
                "id": ui,
                "tags": ["ui", "os:macos"],
                "requires_labels": ["image-export"],
                "model": "codex",
            }),
        )
        .expect("the macOS owner carries every label the task requires");
    }
    // The owner reads readiness as a Linux host, so its OS excludes the tasks.
    let linux_owner = orbit_core::runtime::with_machine_labels(
        orbit_core::runtime::with_host_os(pair.wire.owner.clone(), Some(HostOs::Linux)),
        vec!["image-export".into()],
    );
    let kit_home = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    crate::host_ui_routing::write_kit(kit_home.path(), true);
    pair.follower = orbit_core::runtime::with_machine_labels(
        orbit_core::runtime::with_browser_kit_home(
            orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Macos)),
            kit_home.path(),
        ),
        vec!["image-export".into()],
    );
    let readiness_row = |task: &str| -> Value {
        let ready = orbit_core::unit::workspace_auto::workspace_auto_readiness(
            linux_owner.run(),
            &[],
            None,
            50,
            &[],
        )
        .unwrap();
        ready["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == task)
            .unwrap_or_else(|| panic!("{task} is listed: {ready}"))
            .clone()
    };

    let drain = pair.start_drain();
    let idle = pair.pass(&drain);
    assert_eq!(idle["admitted"], 0, "{idle}");
    for task in pair.tasks.clone() {
        let row = readiness_row(&task);
        assert_eq!(
            row["executor_evidence"]["status"], "no_compatible_recent",
            "{row}"
        );
        let executors = row["executor_evidence"]["executors"].as_array().unwrap();
        assert!(
            executors
                .iter()
                .any(|executor| executor["compatible"] == false
                    && executor["refusal"]
                        .as_str()
                        .is_some_and(|refusal| refusal.contains("visual-fixture"))),
            "the follower lacks the tag-derived label: {row}"
        );
        assert_ne!(row["reason"], "follower_admission_pending", "{row}");
    }

    // Declaring the tag-derived label claims one task; the other stays in
    // backlog for readiness to read against the now-compatible follower.
    pair.follower = orbit_core::runtime::with_machine_labels(
        pair.follower.clone(),
        vec!["image-export".into(), "visual-fixture".into()],
    );
    let claiming = pair.start_drain();
    let leaf = pair.running_leaf(&claiming, 1);
    let claimed = pair.claimed_task(&leaf);
    let remaining = pair
        .tasks
        .iter()
        .find(|task| **task != claimed)
        .expect("one task stays in backlog")
        .clone();
    assert_eq!(pair.owner_status(&remaining), "backlog");
    let row = readiness_row(&remaining);
    assert_eq!(
        row["executor_evidence"]["status"], "compatible_recent",
        "{row}"
    );
    assert_eq!(row["reason"], "follower_admission_pending", "{row}");
}

crate::scenario_table!(
    tag_derived_labels_judge_follower_readiness_evidence_scenarios,
    tag_derived_labels_judge_follower_readiness_evidence
);
