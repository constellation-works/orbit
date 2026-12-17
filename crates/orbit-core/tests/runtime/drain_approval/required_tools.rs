//! The approval drain's pilot consumes the implementer's required-tool contract
//! without granting tools its shipped policy disallows. The real pilot job and
//! runtime run against a scripted provider in an isolated fixture [ORB-15207].

use orbit_core::app::task;
use orbit_engine::activity_job::{load_activity_asset, load_job_asset};
use orbit_engine::{
    V2AuditWriter, execute_job_with_resume, resolve_job_catalog_refs_for_execution,
};
use orbit_types::resource::ExecutorResource;
use orbit_types::workflow::activity_job::{ActivityV2Spec, MUTATING_TOOLS, V2AuditEventKind};
use orbit_types::workflow::{ExecutorSandboxKind, tool_allowed, tools_allowed_by_disallow_list};
use std::os::unix::fs::PermissionsExt;

use super::*;

#[test]
fn approval_drain_runs_a_pilot_with_a_disallowed_implementer_requirement() {
    if !crate::dispatch_admission::isolated(
        "drain_approval::required_tools::approval_drain_runs_a_pilot_with_a_disallowed_implementer_requirement",
    ) {
        return;
    }
    let workspace = Workspace::new();
    // Positive control derived from the shipped pilot policy, not a
    // hard-coded tool name: every registered tool the loaded `task_pilot`
    // activity leaves callable. In deny mode that is the registered set
    // minus its `tool_disallow_list`; in allow mode it is its `tools` list
    // expanded against the registry.
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let pilot_asset = load_activity_asset(
        &std::fs::read_to_string(assets.join("activities/task_pilot.yaml")).unwrap(),
    )
    .unwrap();
    assert_eq!(pilot_asset.name, "task_pilot");
    let ActivityV2Spec::AgentLoop(pilot_spec) = &pilot_asset.spec.spec else {
        panic!("task_pilot must run an agent");
    };
    let pilot_disallow_list = pilot_spec.tool_disallow_list.clone();
    let registered_tools = workspace.runtime.host().allowlist_known_tool_names();
    let mut permitted_tools: Vec<String> = match &pilot_disallow_list {
        Some(disallow_list) => tools_allowed_by_disallow_list(
            disallow_list,
            registered_tools.iter().map(String::as_str),
        ),
        None => registered_tools
            .iter()
            .filter(|tool| tool_allowed(tool, &pilot_spec.tools))
            .cloned()
            .collect(),
    };
    permitted_tools.sort();
    permitted_tools.dedup();
    assert!(
        !permitted_tools.is_empty(),
        "the shipped task_pilot activity must leave at least one registered tool callable"
    );
    assert!(
        !permitted_tools.iter().any(|tool| tool == "orbit.task.add"),
        "orbit.task.add must stay outside the pilot's permitted tools: {permitted_tools:?}"
    );
    // The smallest permitted name is a deterministic legitimate pilot tool
    // to require alongside the disallowed one.
    let positive_tool = permitted_tools.first().unwrap().clone();
    let mut expected_required_tools = vec!["orbit.task.add".to_string(), positive_tool.clone()];
    expected_required_tools.sort();
    expected_required_tools.dedup();
    let task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Review requiring task creation".into(),
            description: "The implementer files review findings as tasks.".into(),
            acceptance_criteria: vec!["Review findings are filed.".into()],
            plan: "Review README.md and file findings.".into(),
            context_files: vec!["file:README.md".into()],
            complexity: TaskComplexity::Low,
            required_tools: vec!["orbit.task.add".into(), positive_tool.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    let drain = workspace.running("workspace_auto_pipeline", json!({"approve_proposed": true}));
    let selection = workspace.select(&drain);
    assert_eq!(selection["task_ids"], json!([task.id]));
    let pilot = workspace.pilot_child(&drain, &selection["task_ids"]);

    // Only the provider response is scripted: admission, preparation, fan-out,
    // result application and drain promotion use the shipped job and runtime.
    let provider = workspace._root.path().join("codex");
    // The scripted pilot read its checkout: its static answer carries the
    // observed-revision proof of the revision prepare pins (the fixture's
    // `main` HEAD, which nothing moves during the run).
    let revision = workspace.git(&["rev-parse", "HEAD"]);
    let tree = workspace.git(&["rev-parse", "HEAD^{tree}"]);
    let response = json!({
        "schemaVersion": 1, "status": "success", "error": null,
        "result": {
            "partition_index": 0, "observed_revision": revision, "observed_tree": tree,
            "task_ids": [task.id], "tasks": [assessment(&task)],
        },
    });
    std::fs::write(
        &provider,
        format!("#!/bin/sh\ncat > /dev/null\ncat <<'RESPONSE'\n{response}\nRESPONSE\n"),
    )
    .unwrap();
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut executor: ExecutorResource = serde_yaml::from_str(
        &std::fs::read_to_string(assets.join("executors/codex.yaml")).unwrap(),
    )
    .unwrap();
    executor.spec.command = Some(provider.display().to_string());
    // This disposable provider tests admission, independently of OS confinement.
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    workspace
        .runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    let mut catalog = workspace.runtime.host().v2_activity_catalog().unwrap();
    let guard = load_activity_asset(
        &std::fs::read_to_string(assets.join("activities/pipeline_success_guard.yaml")).unwrap(),
    )
    .unwrap();
    catalog.insert(guard.name, guard.spec);
    let mut job = load_job_asset(
        &std::fs::read_to_string(assets.join("jobs/task_pilot_pipeline.yaml")).unwrap(),
    )
    .unwrap()
    .spec;
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    let audit = V2AuditWriter::with_disk_sinks(
        &workspace._root.path().join("audit"),
        workspace.runtime.stored().stores().host_store().clone(),
        workspace.runtime.base().workspace_id().unwrap(),
        &pilot,
        "codex",
        Some(&workspace.repo),
    )
    .unwrap();
    let outcome = execute_job_with_resume(
        &job,
        json!({
            "task_ids": selection["task_ids"], "workspace_path": workspace.repo,
            "base_branch": "main", "promotion_authorized": true,
            "drain_promotion": selection["drain_promotion"],
        }),
        &pilot,
        audit.clone(),
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        None,
    )
    .expect("ORB-15207: the approval drain's pilot must admit implementer tool requirements");
    assert!(outcome.success, "the pilot job succeeds: {outcome:?}");
    assert_eq!(outcome.pipeline["prepare"]["task_count"], 1);
    assert_eq!(outcome.pipeline["apply"]["status"], "succeeded");
    assert_eq!(workspace.status(&task), TaskStatus::Backlog);
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .required_tools,
        expected_required_tools,
        "piloting preserves the implementer's contract"
    );

    let events = audit.events_snapshot().unwrap();
    let (requested, effective, notes, event_disallow_list) = events
        .iter()
        .find_map(|event| match &event.kind {
            V2AuditEventKind::ToolAllowlistHarnessDelegated {
                task_ids,
                requested_tools,
                tools,
                omitted_requirement_notes,
                tool_disallow_list,
                ..
            } if task_ids == std::slice::from_ref(&task.id) => Some((
                requested_tools,
                tools,
                omitted_requirement_notes,
                tool_disallow_list,
            )),
            _ => None,
        })
        .expect("the pilot reached the provider with its admitted tool policy");
    // The event must carry the shipped pilot's own policy, so the positive
    // control below is checked against the policy that actually ran. Dispatch
    // appends each MUTATING_TOOLS entry the pilot list does not already cover
    // [ORB-24639], so the expected list is the pilot list plus those entries in
    // table order. Exact equality also rejects an omitted pilot entry and a
    // tool that is in neither list.
    let expected_disallow_list = pilot_disallow_list.clone().map(|mut disallow_list| {
        for tool in MUTATING_TOOLS {
            if !tool_allowed(tool, &disallow_list) {
                disallow_list.push((*tool).to_string());
            }
        }
        disallow_list
    });
    assert_eq!(
        event_disallow_list.as_ref(),
        expected_disallow_list.as_ref(),
        "the pilot event must carry the loaded task_pilot disallow list plus the MUTATING_TOOLS entries dispatch appends"
    );
    assert!(!requested.iter().any(|tool| tool == "orbit.task.add"));
    assert!(!effective.iter().any(|tool| tool == "orbit.task.add"));
    // Positive control: an empty policy would satisfy the absence checks
    // above, so both lists must retain a tool the shipped pilot permits.
    assert!(
        !requested.is_empty(),
        "requested_tools must retain the permitted requirement {positive_tool}: {requested:?}"
    );
    assert!(
        !effective.is_empty(),
        "effective_tools must retain permitted pilot tools {permitted_tools:?}: {effective:?}"
    );
    assert!(
        requested.iter().any(|tool| tool == &positive_tool),
        "requested_tools must contain permitted pilot tool {positive_tool} derived from the shipped task_pilot policy: {requested:?}"
    );
    assert!(
        effective.iter().any(|tool| tool == &positive_tool),
        "effective_tools must contain permitted pilot tool {positive_tool} derived from the shipped task_pilot policy: {effective:?}"
    );
    assert!(
        permitted_tools.iter().any(|tool| requested
            .iter()
            .any(|requested_tool| requested_tool == tool)),
        "requested_tools must intersect the shipped pilot's permitted tools: {requested:?}"
    );
    assert!(
        permitted_tools.iter().any(|tool| effective
            .iter()
            .any(|effective_tool| effective_tool == tool)),
        "effective_tools must intersect the shipped pilot's permitted tools: {effective:?}"
    );
    assert!(
        notes.iter().any(|note| {
            note.contains(&task.id)
                && note.contains("orbit.task.add")
                && note.contains("task_pilot")
        }),
        "the omitted pilot requirement is recorded: {notes:?}"
    );
    let jobs = orbit_core::runtime::JobRuns::shared(
        workspace.runtime.stored().sqlite_store().unwrap(),
        workspace.runtime.base().workspace_id().unwrap(),
    );
    jobs.finalize_job_run(&pilot, JobRunState::Success, Utc::now(), None)
        .unwrap();
}
