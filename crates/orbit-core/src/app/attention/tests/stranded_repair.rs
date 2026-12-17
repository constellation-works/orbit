use chrono::{DateTime, Duration, Utc};
use orbit_types::task::{HostOs, Task, TaskPriority, TaskStatus, TaskType};
use std::collections::BTreeSet;

use crate::app::attention::stranded_repair::{STRANDED_OS_WAIT, stranded_repair};
use crate::unit::host_label::FleetLabelHost;

fn repair(status: TaskStatus, tags: &[&str], created_at: DateTime<Utc>) -> Task {
    Task {
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        id: "ORB-1".to_string(),
        title: "Repair CI".to_string(),
        description: String::new(),
        acceptance_criteria: Vec::new(),
        tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
        required_tools: Vec::new(),
        plan: String::new(),
        execution_summary: String::new(),
        context_files: Vec::new(),
        created_by: None,
        planned_by: None,
        implemented_by: None,
        status,
        priority: TaskPriority::Medium,
        complexity: None,
        task_type: TaskType::Bug,
        pr_status: None,
        external_refs: Vec::new(),
        relations: Vec::new(),
        job_run_id: None,
        job_run_machine: None,
        crew: None,
        crew_source: None,
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        created_by_model: None,
        origin: None,
        rule_fingerprint: None,
        created_at,
        updated_at: created_at,
        context_creation_sealed_at: None,
        hold: None,
        not_before: None,
    }
}

fn host(os: HostOs, live: bool) -> FleetLabelHost {
    FleetLabelHost {
        machine: format!("{os}-host"),
        local: false,
        os: Some(os),
        labels: BTreeSet::new(),
        live,
        seen_at: None,
    }
}

/// An `os:` CI repair waiting in backlog is reported exactly while no live
/// host of its OS exists; every other state stays silent.
#[test]
fn os_stranded_repair_reported_only_without_a_live_matching_host() {
    let now = Utc::now();
    let old = now - STRANDED_OS_WAIT - Duration::minutes(1);
    let young = now - STRANDED_OS_WAIT + Duration::minutes(1);
    let sweep = ["ci-failure-sweep", "os:macos"];
    let linux_only = || vec![host(HostOs::Linux, true)];
    // (name, task, fleet, stranded)
    let cases: Vec<(&str, Task, Vec<FleetLabelHost>, bool)> = vec![
        (
            "macos repair, linux-only fleet",
            repair(TaskStatus::Backlog, &sweep, old),
            linux_only(),
            true,
        ),
        (
            "macos repair, macos host known but not live",
            repair(TaskStatus::Backlog, &sweep, old),
            vec![host(HostOs::Linux, true), host(HostOs::Macos, false)],
            true,
        ),
        (
            "macos repair, live macos host",
            repair(TaskStatus::Backlog, &sweep, old),
            vec![host(HostOs::Linux, true), host(HostOs::Macos, true)],
            false,
        ),
        (
            "macos repair within the bounded wait",
            repair(TaskStatus::Backlog, &sweep, young),
            linux_only(),
            false,
        ),
        (
            "in-progress repair",
            repair(TaskStatus::InProgress, &sweep, old),
            linux_only(),
            false,
        ),
        (
            "done repair",
            repair(TaskStatus::Done, &sweep, old),
            linux_only(),
            false,
        ),
        (
            "archived repair",
            repair(TaskStatus::Archived, &sweep, old),
            linux_only(),
            false,
        ),
        (
            "repair with no os tag",
            repair(TaskStatus::Backlog, &["ci-failure-sweep"], old),
            linux_only(),
            false,
        ),
        (
            "os-tagged task that is not a ci-failure-sweep repair",
            repair(TaskStatus::Backlog, &["os:macos"], old),
            linux_only(),
            false,
        ),
        (
            "linux repair served by the live linux host",
            repair(TaskStatus::Backlog, &["ci-failure-sweep", "os:linux"], old),
            linux_only(),
            false,
        ),
    ];
    for (name, task, fleet, stranded) in cases {
        let got = stranded_repair(&task, || fleet, now);
        assert_eq!(got.is_some(), stranded, "{name}");
        if let Some(got) = got {
            // The report names the task, its OS and how long it has waited.
            assert_eq!(got.task_id, "ORB-1", "{name}");
            assert_eq!(got.required_os, vec![HostOs::Macos], "{name}");
            assert_eq!(got.required_os_label(), "macos", "{name}");
            assert_eq!(got.waits_for, "a macos host (os:macos)", "{name}");
            assert_eq!(
                got.age_seconds,
                (STRANDED_OS_WAIT + Duration::minutes(1)).num_seconds() as u64,
                "{name}"
            );
        }
    }
}
