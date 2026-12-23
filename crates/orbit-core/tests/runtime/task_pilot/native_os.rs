//! A pilot's typed `required_os` finding routes an untagged task by the `os:`
//! tag apply adds, and otherwise holds a backlog task on a host of another OS
//! across the real drain, ship-selection, readiness and workflow admission
//! boundaries, until the matching `os:` tag, a re-scope, an evidenced
//! operator decision or a newer assessment without it clears the wait. A
//! `required_machine` finding holds every machine but the owner it names.

use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_types::task::HostOs;
use orbit_types::task::{Task, TaskComplexity, TaskStatus};
use orbit_types::workflow::{ExecutorDef, ExecutorType};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::{Workspace, runtime_at};

const NATIVE_CRITERION: &str = "A real macOS `sandbox-exec` launch of the fixture succeeds.";

fn on(workspace: &mut Workspace, os: HostOs) {
    workspace.runtime = orbit_core::runtime::with_host_os(workspace.runtime.clone(), Some(os));
}

fn backlog_task(workspace: &Workspace, criteria: &[&str], tags: &[&str]) -> Task {
    task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Native host validation work".into(),
            description: "Repair the README fixture.".into(),
            acceptance_criteria: criteria.iter().map(ToString::to_string).collect(),
            plan: "Inspect README.md.".into(),
            tags: tags.iter().map(ToString::to_string).collect(),
            status: Some(TaskStatus::Backlog),
            complexity: TaskComplexity::Low,
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap()
}

/// Apply one assessment through the routine prepare/apply actions. `required_os`
/// is the pilot's typed finding; `None` omits the field, as an older pilot
/// result does.
fn apply(workspace: &Workspace, task: &Task, required_os: Option<Value>) -> Value {
    apply_findings(
        workspace,
        task,
        required_os.map(|required_os| json!({"required_os": required_os})),
    )
}

/// [`apply`] with any typed findings, merged into the assessment.
fn apply_findings(workspace: &Workspace, task: &Task, findings: Option<Value>) -> Value {
    let prepared = workspace.prepare(&[&task.id]);
    let mut assessment = json!({
        "task_id": task.id,
        "context_files_after": ["file:README.md"],
        "disposition": "selectors", "recommended_crew": "fixture",
        "recommended_complexity": "low", "confidence": "high",
        "assessment_rationale": "README.md contains the affected material.",
        "validation_approach": "Exercise drain admission.",
        "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
        "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
        "duplicate_of": null, "already_landed": null,
    });
    for (field, finding) in findings
        .iter()
        .flat_map(|findings| findings.as_object().unwrap())
    {
        assessment[field] = finding.clone();
    }
    workspace.action(
        "apply_task_pilot_results",
        json!({
            "workspace_path": workspace.repo, "prepared": prepared,
            "results": [{"partition_index": 0, "task_ids": [task.id], "tasks": [assessment]}],
        }),
    )
}

fn assess(workspace: &Workspace, task: &Task, required_os: Option<Value>) {
    let applied = apply(workspace, task, required_os);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(applied["applied_count"], 1, "{applied}");
}

fn tags(workspace: &Workspace, task: &Task) -> Vec<String> {
    task::get_task(workspace.runtime.stored(), &task.id)
        .unwrap()
        .tags
}

fn needs_macos(criterion: usize) -> Value {
    json!([{
        "criterion": criterion, "os": "macos",
        "evidence": "The criterion requires a native macOS sandbox-exec launch.",
    }])
}

/// The reason automatic and explicit selection both give for withholding
/// `task`, with its detail, or `None` when both admit it. Readiness and the
/// drain's wave must agree.
fn exclusion(workspace: &Workspace, task: &Task) -> Option<(String, String)> {
    let mut reasons = Vec::new();
    for input in [json!({}), json!({"task_ids": [task.id]})] {
        let output = workspace.action("list_backlog_tasks", input);
        let excluded = output["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == task.id);
        assert_eq!(
            output["task_ids"]
                .as_array()
                .unwrap()
                .contains(&json!(task.id)),
            excluded.is_none(),
            "{output}"
        );
        reasons.push(excluded.map(|entry| {
            (
                entry["reason"].as_str().unwrap().to_string(),
                entry["detail"].as_str().unwrap_or_default().to_string(),
            )
        }));
    }
    assert_eq!(reasons[0], reasons[1], "automatic and explicit selection");
    let wave = workspace.action(
        "classify_workspace_auto_tasks",
        json!({"max_active_leaf_runs": 2}),
    );
    assert_eq!(
        wave["loose_task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task.id)),
        reasons[0].is_none(),
        "{wave}"
    );
    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        &workspace.runtime,
        &[],
        None,
        50,
        &[],
    )
    .unwrap();
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task.id)
        .unwrap_or_else(|| panic!("task missing from readiness: {readiness}"));
    assert_eq!(entry["eligible"], reasons[0].is_none(), "{readiness}");
    if let Some((reason, detail)) = &reasons[0] {
        assert_eq!(entry["reason"], reason.as_str(), "{readiness}");
        assert_eq!(entry["detail"], detail.as_str(), "{readiness}");
    }
    reasons.swap_remove(0)
}

fn assert_native_os_wait(workspace: &Workspace, task: &Task, criterion: usize) {
    let (reason, detail) = exclusion(workspace, task).expect("the task is held");
    assert_eq!(reason, "native_os_required");
    assert!(
        detail.contains(&format!(
            "criterion {criterion} needs native macos evidence"
        )) && detail.contains("`os:macos`"),
        "the wait names the criterion and the tag to add: {detail}"
    );
}

fn resolutions(workspace: &Workspace, task: &Task) -> Vec<String> {
    task::get_task_history(workspace.runtime.stored(), &task.id)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == "native_os_requirement_resolved")
        .map(|entry| entry.by)
        .collect()
}

fn a_native_os_finding_tags_an_untagged_task_for_that_os() {
    let mut workspace = Workspace::new();
    on(&mut workspace, HostOs::Linux);
    let task = backlog_task(
        &workspace,
        &["The README fixture is repaired.", NATIVE_CRITERION],
        &["ci", "macos"],
    );
    assert_eq!(exclusion(&workspace, &task), None);
    assess(&workspace, &task, Some(needs_macos(2)));
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit: Value = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    assert_eq!(
        audit["native_os_hold"]["requirements"],
        json!([{"criterion": 2, "os": "macos"}]),
        "{audit}"
    );
    assert_eq!(
        tags(&workspace, &task),
        ["ci", "macos", "os:macos"],
        "the finding's OS is added to an untagged task"
    );

    // Tag routing now refuses a Linux host in selection and readiness.
    let (reason, detail) = exclusion(&workspace, &task).unwrap();
    assert_eq!(reason, "host_os_mismatch");
    assert!(
        detail.contains("waits for a macos host (os:macos)"),
        "{detail}"
    );

    // A macOS host can produce the evidence and starts the task.
    on(&mut workspace, HostOs::Macos);
    assert_eq!(exclusion(&workspace, &task), None);

    // Removing the tag restores the pilot's wait rather than admitting the
    // Linux host.
    task::update_task_as_human(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            tags: Some(vec!["ci".into(), "macos".into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    on(&mut workspace, HostOs::Linux);
    assert_native_os_wait(&workspace, &task, 2);
    assert!(resolutions(&workspace, &task).is_empty());
}

fn a_native_os_wait_clears_on_a_decision_a_rescope_or_a_newer_assessment() {
    for clearing in ["approve-anyway", "clear", "rescope", "reassessed"] {
        let mut workspace = Workspace::new();
        on(&mut workspace, HostOs::Linux);
        // The operator routed the task to Linux; the pilot keeps that tag, so
        // its finding holds the Linux host instead.
        let task = backlog_task(&workspace, &[NATIVE_CRITERION], &["os:linux"]);
        let decision = format!(
            "task-pilot-admission: {clearing}\nThe operator ran the macOS launch on their own host."
        );
        let required_os = json!([
            {"criterion": 1, "os": "macos", "evidence": "A native sandbox-exec launch."},
            {"criterion": 1, "os": "linux", "evidence": "A native Bubblewrap launch."},
        ]);
        // A decision made before the assessment cannot approve it.
        task::update_task_as_human(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                comment: Some(decision.clone()),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap();
        assess(&workspace, &task, Some(required_os.clone()));
        assert_eq!(tags(&workspace, &task), ["os:linux"], "{clearing}");
        assert_native_os_wait(&workspace, &task, 1);
        // Agent provenance cannot mint the decision, and a decision without
        // evidence is refused.
        task::update_task_with_identity(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                comment: Some(decision.clone()),
                ..Default::default()
            },
            Some("codex".into()),
            Some("gpt-6.1-sol".into()),
        )
        .unwrap();
        task::update_task_as_human(
            &workspace.runtime,
            &task.id,
            TaskUpdateParams {
                comment: Some("task-pilot-admission: clear".into()),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap_err();
        assert_native_os_wait(&workspace, &task, 1);
        assert!(resolutions(&workspace, &task).is_empty());

        match clearing {
            "rescope" => {
                task::update_task_as_human(
                    &workspace.runtime,
                    &task.id,
                    TaskUpdateParams {
                        acceptance_criteria: Some(vec![
                            "A mocked macOS sandbox probe reports the launch.".into(),
                        ]),
                        ..Default::default()
                    },
                    "human:fixture".into(),
                )
                .unwrap();
            }
            "reassessed" => assess(&workspace, &task, Some(json!([]))),
            _ => {
                task::update_task_as_human(
                    &workspace.runtime,
                    &task.id,
                    TaskUpdateParams {
                        comment: Some(decision),
                        ..Default::default()
                    },
                    "human:fixture".into(),
                )
                .unwrap();
            }
        }
        if clearing == "rescope" {
            let (reason, _) = exclusion(&workspace, &task).unwrap();
            assert_eq!(reason, "pilot_assessment_stale");
            // The rescope releases the native finding, but changed criteria
            // need an explicitly requested current assessment before dispatch.
            assess(&workspace, &task, Some(json!([])));
        }
        assert_eq!(exclusion(&workspace, &task), None, "{clearing}");
        assert_eq!(
            resolutions(&workspace, &task),
            if matches!(clearing, "approve-anyway" | "clear" | "rescope") {
                vec!["human:fixture".to_string()]
            } else {
                Vec::new()
            },
            "{clearing}"
        );
        if clearing != "rescope" {
            // A new pass with the same requirement set preserves a trusted
            // decision even if the pilot emits it in a different order.
            let mut reordered = required_os.as_array().unwrap().clone();
            reordered.reverse();
            reordered.push(reordered[0].clone());
            assess(&workspace, &task, Some(json!(reordered)));
            if clearing == "reassessed" {
                assert_native_os_wait(&workspace, &task, 1);
            } else {
                assert_eq!(exclusion(&workspace, &task), None, "{clearing}");
                assert_eq!(resolutions(&workspace, &task), ["human:fixture"]);
            }
        }
    }
}

fn a_native_os_decision_is_superseded_by_changed_findings() {
    for decision in ["approve-anyway", "clear"] {
        for change in ["criteria", "os", "criterion", "machine"] {
            let mut workspace = Workspace::new();
            on(&mut workspace, HostOs::Linux);
            let task = backlog_task(
                &workspace,
                &[NATIVE_CRITERION, "A native Windows launch succeeds."],
                &["os:linux"],
            );
            assess(&workspace, &task, Some(needs_macos(1)));
            assert_native_os_wait(&workspace, &task, 1);
            task::update_task_as_human(
                &workspace.runtime,
                &task.id,
                TaskUpdateParams {
                    comment: Some(format!(
                        "task-pilot-admission: {decision}\nThe operator recorded the native launch."
                    )),
                    ..Default::default()
                },
                "human:fixture".into(),
            )
            .unwrap();
            assert_eq!(exclusion(&workspace, &task), None);

            match change {
                "criteria" => {
                    task::update_task_as_human(
                        &workspace.runtime,
                        &task.id,
                        TaskUpdateParams {
                            acceptance_criteria: Some(vec![
                                "A real macOS sandbox-exec launch of the revised fixture succeeds."
                                    .into(),
                                "A native Windows launch succeeds.".into(),
                            ]),
                            ..Default::default()
                        },
                        "human:fixture".into(),
                    )
                    .unwrap();
                    assess(&workspace, &task, Some(needs_macos(1)));
                    assert_native_os_wait(&workspace, &task, 1);
                }
                "os" => {
                    assess(
                        &workspace,
                        &task,
                        Some(json!([{
                            "criterion": 1, "os": "windows", "evidence": "A native Windows launch.",
                        }])),
                    );
                    let (reason, detail) =
                        exclusion(&workspace, &task).expect("changed OS is held");
                    assert_eq!(reason, "native_os_required");
                    assert!(detail.contains("native windows evidence"), "{detail}");
                }
                "criterion" => {
                    assess(&workspace, &task, Some(needs_macos(2)));
                    assert_native_os_wait(&workspace, &task, 2);
                }
                "machine" => {
                    let applied = apply_findings(
                        &workspace,
                        &task,
                        Some(json!({
                            "required_os": needs_macos(1),
                            "required_machine": [{
                                "criterion": 1, "machine": "fixture-machine",
                                "evidence": "The owner's live store is also needed.",
                            }],
                        })),
                    );
                    assert_eq!(applied["applied_count"], 1, "{applied}");
                    workspace.runtime = orbit_core::runtime::with_automation_machine_identity(
                        workspace.runtime.clone(),
                        Some("other-machine".into()),
                    );
                    let (reason, detail) =
                        exclusion(&workspace, &task).expect("changed machine is held");
                    assert_eq!(reason, "native_os_required");
                    assert!(detail.starts_with("Machine requirement:"), "{detail}");
                }
                _ => unreachable!(),
            }
            assert_eq!(resolutions(&workspace, &task), ["human:fixture"]);
        }
    }
}

fn tagged_unfounded_and_other_os_tasks_keep_their_admission() {
    // Each case has its own workspace: the fixture tasks share one file, and
    // the drain's wave would defer all but the first.
    let workspace_on = |os| {
        let mut workspace = Workspace::new();
        on(&mut workspace, os);
        workspace
    };
    let workspace = workspace_on(HostOs::Macos);
    let tagged = backlog_task(&workspace, &[NATIVE_CRITERION], &["os:macos"]);
    assess(&workspace, &tagged, Some(needs_macos(1)));
    assert_eq!(tags(&workspace, &tagged), ["os:macos"]);
    assert_eq!(exclusion(&workspace, &tagged), None);

    // An OS or host mentioned only as a mock, a cross-compilation target,
    // another host's expected refusal or prose is no finding, so the pilot
    // records none and routing is unchanged.
    for criterion in [
        "A mocked macOS platform probe reports the sandbox launch.",
        "`cargo build --target aarch64-apple-darwin` cross-compiles the fixture.",
        "A Linux host refuses an `os:macos` task with `host_os_mismatch`.",
    ] {
        let workspace = workspace_on(HostOs::Linux);
        let task = backlog_task(&workspace, &[criterion], &[]);
        assess(&workspace, &task, None);
        assert_eq!(exclusion(&workspace, &task), None, "{criterion}");
        let applied = apply_findings(
            &workspace,
            &task,
            Some(json!({
                "required_os": [], "required_machine": [],
                "utility_warnings": [format!("Criterion 1 mentions macOS: {criterion}")],
            })),
        );
        assert_eq!(applied["applied_count"], 1, "{applied}");
        assert!(tags(&workspace, &task).is_empty(), "{criterion}");
        assert_eq!(exclusion(&workspace, &task), None, "{criterion}");
    }

    // Requirements on several OSes name no single host: no tag is added,
    // and every host that misses one of them is held.
    let workspace = workspace_on(HostOs::Linux);
    let both = backlog_task(
        &workspace,
        &["A Linux Bubblewrap launch succeeds.", NATIVE_CRITERION],
        &[],
    );
    assess(
        &workspace,
        &both,
        Some(json!([
            {"criterion": 1, "os": "linux", "evidence": "A native Bubblewrap launch."},
            {"criterion": 2, "os": "macos", "evidence": "A native sandbox-exec launch."},
        ])),
    );
    assert!(tags(&workspace, &both).is_empty());
    assert_native_os_wait(&workspace, &both, 2);

    // A task tagged for a different OS is still refused by its tags.
    for finding in [None, Some(needs_macos(1))] {
        let workspace = workspace_on(HostOs::Linux);
        let windows = backlog_task(&workspace, &[NATIVE_CRITERION], &["os:windows"]);
        assess(&workspace, &windows, finding);
        assert_eq!(tags(&workspace, &windows), ["os:windows"]);
        let (reason, detail) = exclusion(&workspace, &windows).unwrap();
        assert_eq!(reason, "host_os_mismatch");
        assert!(
            detail.contains("waits for a windows host (os:windows)"),
            "{detail}"
        );
    }
}

fn a_malformed_native_os_finding_is_refused_at_apply() {
    let workspace = Workspace::new();
    let task = backlog_task(&workspace, &[NATIVE_CRITERION], &[]);
    for (required_os, expected) in [
        (needs_macos(2), "criterion must be a 1-based index"),
        (needs_macos(0), "criterion must be a 1-based index"),
        (
            json!([{"criterion": 1, "os": "mac", "evidence": "native launch"}]),
            "os must be linux, macos, or windows",
        ),
        (
            json!([{"criterion": 1, "os": "macos", "evidence": " "}]),
            "evidence must be a non-empty string",
        ),
        (
            json!([{"criterion": 1.5, "os": "macos", "evidence": "native launch"}]),
            "criterion must be a 1-based index",
        ),
        (
            json!([{"criterion": "1", "os": "macos", "evidence": "native launch"}]),
            "criterion must be a 1-based index",
        ),
        (json!({"criterion": 1}), "must be an array or null"),
    ] {
        let applied = apply(&workspace, &task, Some(required_os));
        assert_eq!(applied["applied_count"], 0, "{applied}");
        let outcome = &applied["task_outcomes"][0];
        assert_eq!(outcome["outcome"], "invalid", "{applied}");
        assert!(
            outcome.to_string().contains(expected),
            "{expected}: {applied}"
        );
    }
    assert_eq!(exclusion(&workspace, &task), None);
}

/// A portable criterion names no OS or native facility. Citing it in
/// `required_os` is invalid at apply, and the rejection tells the repair
/// pilot to leave the finding empty. macOS, Seatbelt and Bubblewrap still
/// apply (ORB-16630, ORB-16384, ORB-16402).
fn a_required_os_finding_on_a_portable_criterion_is_refused_at_apply() {
    let workspace = Workspace::new();
    let task = backlog_task(
        &workspace,
        &[
            "The README fixture is repaired.",
            "The owner's machine records the timing.",
        ],
        &[],
    );
    let applied = apply(
        &workspace,
        &task,
        Some(json!([
            {"criterion": 1, "os": "macos", "evidence": "Native macOS evidence."},
            {"criterion": 2, "os": "linux", "evidence": "Native Linux evidence."},
        ])),
    );
    assert_eq!(applied["applied_count"], 0, "{applied}");
    assert_eq!(applied["repair_count"], 1, "{applied}");
    let outcome = &applied["task_outcomes"][0];
    assert_eq!(outcome["outcome"], "invalid", "{applied}");
    let error = outcome["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("names no OS or native facility")
            && error.contains("leave required_os empty for portable criteria"),
        "a portable criterion must not hold a native host (ORB-16630): {applied}"
    );
    let repair_errors = applied["repair_partitions"][0]["validation_errors"]
        .as_array()
        .unwrap();
    assert!(
        repair_errors.iter().any(|entry| {
            entry.as_str().is_some_and(|message| {
                message.contains("leave required_os empty for portable criteria")
            })
        }),
        "{applied}"
    );
    assert!(tags(&workspace, &task).is_empty(), "{applied}");
    assert_eq!(exclusion(&workspace, &task), None);

    for (criterion, os) in [
        ("A macOS launch of the fixture succeeds.", "macos"),
        ("A Seatbelt profile confines the fixture.", "macos"),
        ("A Bubblewrap launch of the fixture succeeds.", "linux"),
    ] {
        let workspace = Workspace::new();
        let task = backlog_task(&workspace, &[criterion], &[]);
        assess(
            &workspace,
            &task,
            Some(json!([{
                "criterion": 1,
                "os": os,
                "evidence": "Only that native host can produce the evidence.",
            }])),
        );
        assert_eq!(
            tags(&workspace, &task),
            vec![format!("os:{os}")],
            "{criterion}"
        );
    }
}

fn a_machine_finding_holds_every_machine_but_the_owner() {
    let mut workspace = Workspace::new();
    let task = backlog_task(
        &workspace,
        &[
            "Scan the authoritative workspace audit after the completed predecessor's cursor, preserving the cursor when its evidence is unavailable.",
        ],
        &[],
    );
    let needs_owner = |machine: &str| {
        Some(json!({"required_machine": [{
            "criterion": 1, "machine": machine,
            "evidence": "The owner holds the authoritative audit and predecessor cursor; the task-scoped bridge cannot supply those reads.",
        }]}))
    };
    // The finding must name this owner: a pilot cannot route work to a
    // machine the owner does not know, and a malformed entry is refused.
    for (finding, expected) in [
        (
            needs_owner("dk-server-9"),
            "must name this owner, fixture-machine",
        ),
        (
            Some(
                json!({"required_machine": [{"criterion": 2, "machine": "fixture-machine", "evidence": "e"}]}),
            ),
            "criterion must be a 1-based index",
        ),
        (
            Some(
                json!({"required_machine": [{"criterion": 1, "machine": "fixture-machine", "evidence": ""}]}),
            ),
            "evidence must be a non-empty string",
        ),
    ] {
        let applied = apply_findings(&workspace, &task, finding);
        assert_eq!(applied["applied_count"], 0, "{applied}");
        assert!(
            applied.to_string().contains(expected),
            "{expected}: {applied}"
        );
    }

    let applied = apply_findings(&workspace, &task, needs_owner("FIXTURE-MACHINE"));
    assert_eq!(applied["applied_count"], 1, "{applied}");
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit: Value = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    assert_eq!(
        audit["native_os_hold"]["machine"],
        json!({"criteria": [1], "machine_id": "fixture-machine"}),
        "{audit}"
    );
    assert!(tags(&workspace, &task).is_empty(), "a machine has no tag");
    // The owner itself may start the task.
    assert_eq!(exclusion(&workspace, &task), None);

    // Any other machine is held, with the machine named.
    workspace.runtime = orbit_core::runtime::with_automation_machine_identity(
        workspace.runtime.clone(),
        Some("other-machine".into()),
    );
    let (reason, detail) = exclusion(&workspace, &task).expect("another machine is held");
    assert_eq!(reason, "native_os_required");
    assert!(
        detail.starts_with("Machine requirement: criterion 1")
            && detail.contains("only machine fixture-machine")
            && detail.contains("machine other-machine cannot satisfy it"),
        "{detail}"
    );

    // An evidenced operator decision releases it.
    task::update_task_as_human(&workspace
        .runtime,
            &task.id,
            TaskUpdateParams {
                comment: Some(
                    "task-pilot-admission: clear\nThe operator completed the audit on the owner and attached its cursor evidence."
                        .into(),
                ),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap();
    assert_eq!(exclusion(&workspace, &task), None);
    assert_eq!(resolutions(&workspace, &task), ["human:fixture"]);
}

fn an_explicit_owner_host_criterion_requires_machine_while_bridge_and_post_deploy_stay_clear() {
    let workspace = Workspace::new();
    let owner_criterion = "The paired timing protocol (cli, `task list`) is run on the \
        ws_orbit owner host and its verdict and artifacts are attached; the timing is \
        informational, not gating.";
    let task = backlog_task(
        &workspace,
        &[
            "A store test counts bundle reads for a single disagreeing index row.",
            owner_criterion,
        ],
        &[],
    );

    // An empty or absent `required_machine` is refused at apply when a criterion
    // explicitly requires execution or measurement on the workspace owner.
    for findings in [Some(json!({"required_machine": []})), None] {
        let applied = apply_findings(&workspace, &task, findings);
        assert_eq!(applied["applied_count"], 0, "{applied}");
        assert_eq!(applied["repair_count"], 1, "{applied}");
        let outcome = &applied["task_outcomes"][0];
        assert_eq!(outcome["outcome"], "invalid", "{applied}");
        let error = outcome["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("required_machine")
                && error.contains("criterion 2")
                && error.contains("fixture-machine"),
            "explicit owner-host refusal must name required_machine, criterion, and owner: \
             {applied}"
        );
    }

    // Recording the evidenced machine requirement lets the owner run while
    // withholding every other machine.
    let owner_evidence = "Criterion 2 runs the paired timing protocol on the ws_orbit owner host.";
    let applied = apply_findings(
        &workspace,
        &task,
        Some(json!({
            "required_machine": [{
                "criterion": 2,
                "machine": "fixture-machine",
                "evidence": owner_evidence,
            }]
        })),
    );
    assert_eq!(applied["applied_count"], 1, "{applied}");
    assert_eq!(exclusion(&workspace, &task), None);

    let non_owner = Workspace {
        workers: None,
        root: std::sync::Arc::new(
            tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap(),
        ),
        runtime: orbit_core::runtime::with_automation_machine_identity(
            workspace.runtime.clone(),
            Some("other-machine".into()),
        ),
        repo: workspace.repo.clone(),
        jobs: workspace.jobs.clone(),
    };
    let (reason, detail) = exclusion(&non_owner, &task).expect("non-owner is held");
    assert_eq!(reason, "native_os_required");
    assert!(
        detail.starts_with("Machine requirement: criterion 2"),
        "{detail}"
    );

    // Portable bridge-capable criteria and external post-handoff/sign-off wording
    // are not forced to the owner merely for mentioning it.
    let portable_criteria = [
        "A unit test verifies that task reconciliation runs on the workspace owner host.",
        "List owner tasks and read only this task's artifacts.",
        "Read this task from the workspace owner through the claimed-workspace bridge.",
        "Query `orbit.task.list` and `orbit.task.show` on the workspace owner for counts.",
        "Fetch predecessor artifacts from the workspace owner via `orbit.task.artifact:get`.",
        "Linux CodeQL evidence is supplied as owner external evidence after handoff; the leaf records the run not_run.",
        "The owner signs off the retry policy before the task merges.",
    ];
    for criterion in portable_criteria {
        let portable_ws = Workspace::new();
        let portable = backlog_task(&portable_ws, &[criterion], &[]);
        let applied = apply_findings(
            &portable_ws,
            &portable,
            Some(json!({"required_machine": []})),
        );
        assert_eq!(applied["applied_count"], 1, "{criterion}: {applied}");
        let comments = task::get_task_comments(portable_ws.runtime.stored(), &portable.id).unwrap();
        let audit =
            super::pilot_audit(&portable_ws.runtime, &portable.id, comments.last().unwrap());
        assert!(audit["native_os_hold"].is_null(), "{criterion}: {audit}");
        let follower_ws = Workspace {
            workers: None,
            root: std::sync::Arc::new(
                tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap(),
            ),
            runtime: orbit_core::runtime::with_automation_machine_identity(
                portable_ws.runtime.clone(),
                Some("other-machine".into()),
            ),
            repo: portable_ws.repo.clone(),
            jobs: portable_ws.jobs.clone(),
        };
        assert_eq!(exclusion(&follower_ws, &portable), None, "{criterion}");
    }

    // A deployed release named only as the comparison baseline still needs the
    // candidate to run on the owner before merge, so an empty finding is refused,
    // with or without a comparison keyword before `deployed`.
    for criterion in [
        "Run the unit test on the workspace owner host that verifies task reconciliation.",
        "Run the candidate timing protocol on the workspace owner host against the deployed release as the baseline.",
        "Run the candidate timing protocol on the workspace owner host with the deployed release as the baseline.",
        "Using the deployed release as the baseline, run the candidate timing protocol on the workspace owner host.",
        "Measure candidate latency on the owner host and compare it with the deployed release.",
    ] {
        let baseline_ws = Workspace::new();
        let baseline_task = backlog_task(&baseline_ws, &[criterion], &[]);
        let refused = apply_findings(
            &baseline_ws,
            &baseline_task,
            Some(json!({"required_machine": []})),
        );
        assert_eq!(refused["applied_count"], 0, "{criterion}: {refused}");
        let error = refused["task_outcomes"][0]["error"]
            .as_str()
            .unwrap_or_default();
        assert!(
            error.contains("required_machine") && error.contains("criterion 1"),
            "{criterion}: {refused}"
        );
    }

    // Measuring the deployed candidate itself is not an owner-host comparison, so an
    // empty finding applies; the widened baseline window must not capture it.
    let measured_ws = Workspace::new();
    let measured_task = backlog_task(
        &measured_ws,
        &["Measure the deployed candidate's readiness p95 latency on the workspace owner host."],
        &[],
    );
    let applied = apply_findings(
        &measured_ws,
        &measured_task,
        Some(json!({"required_machine": []})),
    );
    assert_eq!(applied["applied_count"], 1, "{applied}");

    // Measuring the deployed candidate itself stays a typed post-deploy handoff.
    let deployed_ws = Workspace::new();
    let deployed_task = backlog_task(
        &deployed_ws,
        &["Measure the deployed candidate's readiness p95 latency on the workspace owner host."],
        &[],
    );
    let applied = apply_findings(
        &deployed_ws,
        &deployed_task,
        Some(json!({
            "required_machine": [],
            "post_deploy": [{
                "criterion": 1,
                "host": "fixture-machine",
                "command": "orbit-latency --samples 20 /api/readiness",
                "evidence": "Only the deployed service on the owner serves live readiness.",
            }]
        })),
    );
    assert_eq!(applied["applied_count"], 1, "{applied}");

    // Genuine post-deploy criteria mentioning the owner host stay in `post_deploy`
    // and are not forced into `required_machine`.
    let post_deploy_ws = Workspace::new();
    let owed_task = backlog_task(
        &post_deploy_ws,
        &["After deployment to the workspace owner host, measure live readiness p95 latency."],
        &[],
    );
    let applied = apply_findings(
        &post_deploy_ws,
        &owed_task,
        Some(json!({
            "required_machine": [],
            "post_deploy": [{
                "criterion": 1,
                "host": "fixture-machine",
                "command": "orbit-latency --samples 20 /api/readiness",
                "evidence": "Only the deployed service on the owner serves live readiness.",
            }]
        })),
    );
    assert_eq!(applied["applied_count"], 1, "{applied}");
    let comments = task::get_task_comments(post_deploy_ws.runtime.stored(), &owed_task.id).unwrap();
    let audit = super::pilot_audit(
        &post_deploy_ws.runtime,
        &owed_task.id,
        comments.last().unwrap(),
    );
    assert!(audit["native_os_hold"].is_null(), "{audit}");
    assert_eq!(
        audit["post_deploy"]["requirements"],
        json!([{
            "criterion": 1,
            "host": "fixture-machine",
            "command": "orbit-latency --samples 20 /api/readiness",
        }]),
        "{audit}"
    );

    // Missing owner identity remains an explicit refusal rather than a guessed machine.
    let mut headless_ws = Workspace::new();
    headless_ws.runtime =
        orbit_core::runtime::with_automation_machine_identity(headless_ws.runtime.clone(), None);
    let headless_task = backlog_task(&headless_ws, &[owner_criterion], &[]);
    let refused_missing_owner = apply_findings(
        &headless_ws,
        &headless_task,
        Some(json!({
            "required_machine": [{
                "criterion": 1,
                "machine": "fixture-machine",
                "evidence": "Run on owner.",
            }]
        })),
    );
    assert_eq!(
        refused_missing_owner["applied_count"], 0,
        "{refused_missing_owner}"
    );
    assert!(
        refused_missing_owner
            .to_string()
            .contains("needs this owner's machine identity, and it has none"),
        "{refused_missing_owner}"
    );
    let empty_missing_owner = apply_findings(
        &headless_ws,
        &headless_task,
        Some(json!({"required_machine": []})),
    );
    assert_eq!(
        empty_missing_owner["applied_count"], 1,
        "{empty_missing_owner}"
    );
    let comments =
        task::get_task_comments(headless_ws.runtime.stored(), &headless_task.id).unwrap();
    let audit = super::pilot_audit(
        &headless_ws.runtime,
        &headless_task.id,
        comments.last().unwrap(),
    );
    assert!(
        audit["native_os_hold"].is_null(),
        "missing owner identity must never synthesize a guessed machine: {audit}"
    );
}

/// A workspace whose `muse-wonder` crew is backed by the macOS-only `muse`
/// executor, while `fixture` is unrestricted. The medium pool holds only
/// `muse-wonder`, so a low-to-medium rerate redraws onto it.
fn macos_only_workspace() -> Workspace {
    let mut workspace = Workspace::new();
    std::fs::write(
        workspace.repo.join(".orbit/config.toml"),
        r#"
[workflow]
default_crew = "fixture"
low_complexity_crews = ["fixture"]
medium_complexity_crews = ["muse-wonder"]
[crews.fixture]
provider = "codex"
model = "fixture-model"
[crews.muse-wonder]
provider = "muse"
model = "muse-spark-1.3"
"#,
    )
    .unwrap();
    workspace.runtime = runtime_at(
        &workspace.runtime.base().global_root(),
        &workspace.repo.join(".orbit"),
    );
    workspace
        .runtime
        .stored()
        .upsert_executor_def(&ExecutorDef {
            name: "muse".to_string(),
            executor_type: ExecutorType::DirectAgent,
            command: Some("muse".to_string()),
            args: Vec::new(),
            inspection_args: None,
            image_input: None,
            stdout_format: None,
            model_pair_override: None,
            model_flag: None,
            timeout_seconds: None,
            auth_probe: None,
            env: Default::default(),
            sandbox: None,
            allow_fallback: false,
            host_os: Some(BTreeSet::from([HostOs::Macos])),
            created_at: None,
            updated_at: None,
        })
        .unwrap();
    workspace
}

fn muse_task(workspace: &Workspace, tags: &[&str]) -> Task {
    task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Native host validation work".into(),
            description: "Repair the README fixture.".into(),
            acceptance_criteria: vec![
                "A native Linux Bubblewrap launch succeeds.".into(),
                "The README fixture is repaired.".into(),
            ],
            plan: "Inspect README.md.".into(),
            tags: tags.iter().map(ToString::to_string).collect(),
            status: Some(TaskStatus::Backlog),
            complexity: TaskComplexity::Low,
            context_files: vec!["file:README.md".into()],
            crew: Some("muse-wonder".into()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn needs_linux(criterion: usize) -> Value {
    json!([{
        "criterion": criterion, "os": "linux",
        "evidence": "The criterion requires a native Linux Bubblewrap launch.",
    }])
}

const OS_CREW_CONFLICT: &str = "crew `muse-wonder` (executor `muse`, host_os: macos) \
    does not intersect the task's tags `os:linux`; no host can run it";

fn assert_unapplied_conflict(workspace: &Workspace, task: &Task, before: &Task, applied: &Value) {
    assert_eq!(applied["applied_count"], 0, "{applied}");
    let outcome = &applied["task_outcomes"][0];
    assert_eq!(outcome["outcome"], "invalid", "{applied}");
    assert!(
        outcome["error"]
            .as_str()
            .unwrap()
            .contains(OS_CREW_CONFLICT),
        "{applied}"
    );
    assert_eq!(
        applied["tasks"],
        json!([]),
        "no assessment is recorded: {applied}"
    );
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id).unwrap(),
        *before,
        "tags, crew, complexity and status are unchanged"
    );
    assert!(
        task::get_task_history(workspace.runtime.stored(), &task.id)
            .unwrap()
            .iter()
            .all(|entry| entry.event != "task_pilot_applied"),
        "the contradictory write is not marked applied"
    );
}

fn a_pilot_os_tag_conflicting_with_the_explicit_crew_is_refused_unapplied() {
    let mut workspace = macos_only_workspace();
    on(&mut workspace, HostOs::Macos);
    let task = muse_task(&workspace, &[]);
    assert_eq!(task.crew.as_deref(), Some("muse-wonder"));
    let before = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    let history_len = task::get_task_history(workspace.runtime.stored(), &task.id)
        .unwrap()
        .len();
    let comments_len = task::get_task_comments(workspace.runtime.stored(), &task.id)
        .unwrap()
        .len();

    let applied = apply(&workspace, &task, Some(needs_linux(1)));

    assert_unapplied_conflict(&workspace, &task, &before, &applied);
    assert_eq!(
        task::get_task_history(workspace.runtime.stored(), &task.id)
            .unwrap()
            .len(),
        history_len
    );
    assert_eq!(
        task::get_task_comments(workspace.runtime.stored(), &task.id)
            .unwrap()
            .len(),
        comments_len,
        "no pilot audit or approval comment is written"
    );
}

fn a_pilot_complexity_rerate_falls_back_from_an_incompatible_crew() {
    let mut workspace = macos_only_workspace();
    on(&mut workspace, HostOs::Macos);
    let task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Native host validation work".into(),
            description: "Repair the README fixture.".into(),
            acceptance_criteria: vec!["A native Linux Bubblewrap launch succeeds.".into()],
            plan: "Inspect README.md.".into(),
            tags: vec!["os:linux".into()],
            status: Some(TaskStatus::Backlog),
            complexity: TaskComplexity::Low,
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        task.crew.as_deref(),
        Some("fixture"),
        "the low pool draw assigns the unrestricted crew"
    );
    let before = task::get_task(workspace.runtime.stored(), &task.id).unwrap();

    // A medium assessment redraws from the medium pool, whose only member
    // is the macOS-only crew. The existing `os:linux` tag filters it before
    // the draw, so the compatible default remains usable.
    let applied = apply_findings(
        &workspace,
        &task,
        Some(json!({"recommended_complexity": "medium"})),
    );

    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(applied["applied_count"], 1, "{applied}");
    assert_eq!(
        applied["task_outcomes"][0]["outcome"], "applied",
        "{applied}"
    );
    let kept = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    assert_eq!(kept.crew.as_deref(), Some("fixture"));
    assert_eq!(
        kept.crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("default")
    );
    assert_eq!(kept.complexity, Some(TaskComplexity::Medium));
    assert_eq!(kept.tags, ["os:linux"]);
    assert_ne!(kept, before);
}

fn compatible_and_unrestricted_pilot_assignments_still_apply() {
    let mut workspace = macos_only_workspace();
    on(&mut workspace, HostOs::Macos);

    // The macOS-only crew intersects the tag the finding adds.
    let muse = muse_task(&workspace, &[]);
    assess(&workspace, &muse, Some(needs_macos(1)));
    let kept = task::get_task(workspace.runtime.stored(), &muse.id).unwrap();
    assert_eq!(kept.tags, ["os:macos"]);
    assert_eq!(kept.crew.as_deref(), Some("muse-wonder"));

    // An unrestricted crew takes any native-OS tag.
    let fixture = backlog_task(
        &workspace,
        &["A native Linux Bubblewrap launch succeeds."],
        &[],
    );
    assess(&workspace, &fixture, Some(needs_linux(1)));
    let kept = task::get_task(workspace.runtime.stored(), &fixture.id).unwrap();
    assert_eq!(kept.tags, ["os:linux"]);
    assert_eq!(kept.crew.as_deref(), Some("fixture"));
}

const GATED_FN: &str = "native_tree_attributes_a_build_like_workload";

const GATE_PATH: &str = "crates/fixture/tree.rs";

const GATED_SOURCE: &str = "\
#[cfg(target_os = \"macos\")]
#[test]
fn native_tree_attributes_a_build_like_workload() {}

#[cfg(unix)]
fn portable_unix_probe() {}

#[cfg(not(windows))]
fn not_windows_probe() {}
";

fn source_line(needle: &str) -> usize {
    GATED_SOURCE
        .lines()
        .position(|line| line.contains(needle))
        .unwrap()
        + 1
}

fn cite(attribute: &str, path: &str, line: usize, item: &str) -> String {
    format!("Verified `{attribute}` at `{path}:{line}` on `{item}`.")
}

fn refused(applied: &Value, expected: &str) {
    assert_eq!(applied["applied_count"], 0, "{applied}");
    let error = applied["task_outcomes"][0]["error"]
        .as_str()
        .unwrap_or_default();
    assert!(error.contains(expected), "{expected}: {error}");
}

/// A criterion that names a cfg-gated test, and no OS token, routes to that
/// OS when apply confirms the gate in the pinned source.
fn a_verified_cfg_gate_on_a_named_test_routes_to_that_os() {
    let mut workspace = Workspace::new();
    on(&mut workspace, HostOs::Linux);
    workspace.commit_file(GATE_PATH, GATED_SOURCE, "add cfg-gated test");
    let criterion = format!(
        "cargo test --list reports exactly one test, app::run::pipeline::worker::tests::usage::tree::{GATED_FN}"
    );
    let task = backlog_task(&workspace, &[&criterion], &[]);
    let evidence = cite(
        "#[cfg(target_os = \"macos\")]",
        GATE_PATH,
        source_line("target_os = \"macos\""),
        GATED_FN,
    );
    assess(
        &workspace,
        &task,
        Some(json!([{
            "criterion": 1,
            "os": "macos",
            "evidence": evidence,
        }])),
    );
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit: Value = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    assert_eq!(
        audit["native_os_hold"]["requirements"],
        json!([{"criterion": 1, "os": "macos"}]),
        "{audit}"
    );
    assert_eq!(tags(&workspace, &task), ["os:macos"]);
    let (reason, detail) = exclusion(&workspace, &task).expect("a linux host waits");
    assert_eq!(reason, "host_os_mismatch");
    assert!(
        detail.contains("waits for a macos host (os:macos)"),
        "{detail}"
    );
    on(&mut workspace, HostOs::Macos);
    assert_eq!(exclusion(&workspace, &task), None);
}

/// An edit that is not in the pinned commit is not a verified gate.
fn an_uncommitted_cfg_gate_is_not_verified() {
    let workspace = Workspace::new();
    workspace.commit_file(
        GATE_PATH,
        &format!("fn {GATED_FN}() {{}}\n"),
        "ungated test",
    );
    std::fs::write(workspace.repo.join(GATE_PATH), GATED_SOURCE).unwrap();
    let criterion = format!("Run {GATED_FN}.");
    let task = backlog_task(&workspace, &[&criterion], &[]);
    let applied = apply(
        &workspace,
        &task,
        Some(json!([{
            "criterion": 1,
            "os": "macos",
            "evidence": cite(
                "#[cfg(target_os = \"macos\")]",
                GATE_PATH,
                source_line("target_os = \"macos\""),
                GATED_FN,
            ),
        }])),
    );
    refused(&applied, "pinned source does not have that gate");
    assert!(tags(&workspace, &task).is_empty(), "{applied}");
    assert_eq!(exclusion(&workspace, &task), None);
}

/// Neighbouring citations stay refused: another item, the wrong OS, a cfg
/// that does not determine one OS, and a path the pin does not contain.
fn a_cfg_gate_citation_is_refused_for_each_neighbouring_miss() {
    let macos_line = source_line("target_os = \"macos\"");
    let unix_line = source_line("cfg(unix)");
    let not_windows_line = source_line("not(windows)");
    let macos_gate = "#[cfg(target_os = \"macos\")]";
    let named = format!("Run {GATED_FN} once.");
    let cases = [
        (
            "Run ordinary_probe once.",
            json!([{
                "criterion": 1,
                "os": "macos",
                "evidence": cite(macos_gate, GATE_PATH, macos_line, GATED_FN),
            }]),
            "does not name the item",
        ),
        (
            named.as_str(),
            json!([{
                "criterion": 1,
                "os": "linux",
                "evidence": cite(macos_gate, GATE_PATH, macos_line, GATED_FN),
            }]),
            "os is linux but the cited gate is target_os = \"macos\"",
        ),
        (
            "Run portable_unix_probe once.",
            json!([{
                "criterion": 1,
                "os": "linux",
                "evidence": cite("#[cfg(unix)]", GATE_PATH, unix_line, "portable_unix_probe"),
            }]),
            "does not determine one of linux, macos, or windows",
        ),
        (
            "Run not_windows_probe once.",
            json!([{
                "criterion": 1,
                "os": "linux",
                "evidence": cite(
                    "#[cfg(not(windows))]",
                    GATE_PATH,
                    not_windows_line,
                    "not_windows_probe",
                ),
            }]),
            "does not determine one of linux, macos, or windows",
        ),
        (
            named.as_str(),
            json!([{
                "criterion": 1,
                "os": "macos",
                "evidence": cite(macos_gate, GATE_PATH, unix_line, GATED_FN),
            }]),
            "pinned source does not have that gate",
        ),
        (
            named.as_str(),
            json!([{
                "criterion": 1,
                "os": "macos",
                "evidence": cite(macos_gate, "crates/fixture/missing.rs", 1, GATED_FN),
            }]),
            "pinned source has no file",
        ),
    ];
    // Each case has its own workspace. The tasks share one fixture file, and
    // one drain wave would defer every task after the first.
    for (criterion, finding, expected) in cases {
        let workspace = Workspace::new();
        workspace.commit_file(GATE_PATH, GATED_SOURCE, "add cfg-gated tests");
        let task = backlog_task(&workspace, &[criterion], &[]);
        let applied = apply(&workspace, &task, Some(finding));
        refused(&applied, expected);
        assert!(tags(&workspace, &task).is_empty(), "{expected}: {applied}");
        assert_eq!(exclusion(&workspace, &task), None, "{expected}");
    }
}

const GUIDE_PATH: &str = "CLAUDE.md";

const GUIDE_SOURCE: &str = "\
# Fixture guide
Run a local CodeQL run when a task is tagged `security` or `security-review`.
Only Linux extracts every module; elsewhere the script exits 3.
";

fn guide_evidence() -> String {
    format!(
        "Repository-required CodeQL validation for the `security` tag: \
         {GUIDE_PATH}:2 ties the tag to the CodeQL run and {GUIDE_PATH}:3 \
         states only Linux extracts every module."
    )
}

/// A security-tagged task whose criteria name no OS is routed to Linux when
/// the pilot cites the repository guide's tag-triggered CodeQL rule and
/// apply confirms both cited lines in the pinned source.
fn a_security_task_with_a_guide_cited_codeql_rule_routes_to_linux() {
    let mut workspace = Workspace::new();
    on(&mut workspace, HostOs::Macos);
    workspace.commit_file(GUIDE_PATH, GUIDE_SOURCE, "add repository guide");
    let task = backlog_task(
        &workspace,
        &[
            "Bump the fixture dependency to a non-vulnerable version.",
            "The repository's documented pre-handoff checks pass.",
        ],
        &["security"],
    );
    assess(
        &workspace,
        &task,
        Some(json!([{
            "criterion": 2, "os": "linux", "evidence": guide_evidence(),
        }])),
    );
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit: Value = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    assert_eq!(
        audit["native_os_hold"]["requirements"],
        json!([{"criterion": 2, "os": "linux"}]),
        "{audit}"
    );
    assert_eq!(tags(&workspace, &task), ["security", "os:linux"]);
    let (reason, detail) = exclusion(&workspace, &task).expect("a macOS host waits");
    assert_eq!(reason, "host_os_mismatch");
    assert!(
        detail.contains("waits for a linux host (os:linux)"),
        "{detail}"
    );
    on(&mut workspace, HostOs::Linux);
    assert_eq!(exclusion(&workspace, &task), None);
}

/// Neighbouring guide citations stay refused: no triggering tag on the
/// task, the wrong OS, or no cited only-Linux line.
fn a_guide_cited_codeql_finding_is_refused_for_each_neighbouring_miss() {
    for (task_tags, os, evidence, expected) in [
        (
            Vec::new(),
            "linux",
            guide_evidence(),
            "names CodeQL together with a tag this task carries",
        ),
        (
            vec!["security"],
            "macos",
            guide_evidence(),
            "must name os linux",
        ),
        (
            vec!["security"],
            "linux",
            format!("CodeQL for the `security` tag at {GUIDE_PATH}:2 and {GUIDE_PATH}:1."),
            "states that only Linux can produce",
        ),
    ] {
        let workspace = Workspace::new();
        workspace.commit_file(GUIDE_PATH, GUIDE_SOURCE, "add repository guide");
        let task = backlog_task(
            &workspace,
            &["The repository's documented pre-handoff checks pass."],
            &task_tags,
        );
        let applied = apply(
            &workspace,
            &task,
            Some(json!([{"criterion": 1, "os": os, "evidence": evidence}])),
        );
        refused(&applied, expected);
        assert!(
            tags(&workspace, &task)
                .iter()
                .all(|tag| !tag.starts_with("os:")),
            "{expected}: {applied}"
        );
        assert_eq!(exclusion(&workspace, &task), None, "{expected}");
    }
}

const WORDY_GUIDE_SOURCE: &str = "\
# Fixture guide
A docs-only github push on a rust main branch skips the CodeQL run; a task tagged `security` or `security-review` runs it locally.
Only Linux extracts every module; elsewhere the script exits 3.
";

/// The guide line's other words (`docs`, `github`, `rust`, `main`) name no
/// trigger, so a task carrying one of them gets no OS lock. A task tagged
/// with a backtick-quoted trigger on the same line is still admitted.
fn a_guide_codeql_line_triggers_only_on_the_tags_it_names() {
    for task_tags in [["docs"], ["github"], ["rust"], ["main"]] {
        let workspace = Workspace::new();
        workspace.commit_file(GUIDE_PATH, WORDY_GUIDE_SOURCE, "add repository guide");
        let task = backlog_task(
            &workspace,
            &["The repository's documented pre-handoff checks pass."],
            &task_tags,
        );
        let applied = apply(
            &workspace,
            &task,
            Some(json!([{
                "criterion": 1, "os": "linux", "evidence": guide_evidence(),
            }])),
        );
        refused(
            &applied,
            "names CodeQL together with a tag this task carries",
        );
        assert!(
            tags(&workspace, &task)
                .iter()
                .all(|tag| !tag.starts_with("os:")),
            "{task_tags:?}: {applied}"
        );
        assert_eq!(exclusion(&workspace, &task), None, "{task_tags:?}");
    }

    let workspace = Workspace::new();
    workspace.commit_file(GUIDE_PATH, WORDY_GUIDE_SOURCE, "add repository guide");
    let task = backlog_task(
        &workspace,
        &["The repository's documented pre-handoff checks pass."],
        &["security-review"],
    );
    assess(
        &workspace,
        &task,
        Some(json!([{
            "criterion": 1, "os": "linux", "evidence": guide_evidence(),
        }])),
    );
    assert_eq!(tags(&workspace, &task), ["security-review", "os:linux"]);
}

/// A security task whose check is explicitly routed to owner external
/// evidence, and portable platform criteria, get no OS lock: the pilot
/// records no guide finding for them and admission stays unchanged.
fn a_security_task_with_an_external_evidence_route_is_not_pinned() {
    let mut workspace = Workspace::new();
    on(&mut workspace, HostOs::Macos);
    workspace.commit_file(GUIDE_PATH, GUIDE_SOURCE, "add repository guide");
    let routed = backlog_task(
        &workspace,
        &[
            "Bump the fixture dependency to a non-vulnerable version.",
            "Linux CodeQL evidence is supplied as owner external evidence \
             after handoff; the leaf records the run not_run.",
        ],
        &["security"],
    );
    assess(&workspace, &routed, None);
    assert_eq!(tags(&workspace, &routed), ["security"]);
    assert_eq!(exclusion(&workspace, &routed), None);

    let workspace = Workspace::new();
    let portable = backlog_task(
        &workspace,
        &["`cargo build --target aarch64-apple-darwin` cross-compiles the fixture."],
        &["security"],
    );
    assess(&workspace, &portable, None);
    assert_eq!(tags(&workspace, &portable), ["security"]);
    assert_eq!(exclusion(&workspace, &portable), None);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_native_os_finding_tags_an_untagged_task_for_that_os_scenarios,
    a_native_os_finding_tags_an_untagged_task_for_that_os,
    a_native_os_wait_clears_on_a_decision_a_rescope_or_a_newer_assessment,
    a_native_os_decision_is_superseded_by_changed_findings
);

crate::scenario_table!(
    tagged_unfounded_and_other_os_tasks_keep_their_admission_scenarios,
    tagged_unfounded_and_other_os_tasks_keep_their_admission,
    a_malformed_native_os_finding_is_refused_at_apply,
    a_required_os_finding_on_a_portable_criterion_is_refused_at_apply,
    a_machine_finding_holds_every_machine_but_the_owner,
    an_explicit_owner_host_criterion_requires_machine_while_bridge_and_post_deploy_stay_clear
);

crate::scenario_table!(
    pilot_os_crew_intersection_scenarios,
    a_pilot_os_tag_conflicting_with_the_explicit_crew_is_refused_unapplied,
    a_pilot_complexity_rerate_falls_back_from_an_incompatible_crew,
    compatible_and_unrestricted_pilot_assignments_still_apply
);

crate::scenario_table!(
    cfg_gated_criterion_routes_by_verified_gate_scenarios,
    a_verified_cfg_gate_on_a_named_test_routes_to_that_os,
    an_uncommitted_cfg_gate_is_not_verified,
    a_cfg_gate_citation_is_refused_for_each_neighbouring_miss
);

crate::scenario_table!(
    guide_cited_codeql_routes_to_linux_scenarios,
    a_security_task_with_a_guide_cited_codeql_rule_routes_to_linux,
    a_guide_cited_codeql_finding_is_refused_for_each_neighbouring_miss,
    a_guide_codeql_line_triggers_only_on_the_tags_it_names,
    a_security_task_with_an_external_evidence_route_is_not_pinned
);
