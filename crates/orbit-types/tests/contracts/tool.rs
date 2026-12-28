use orbit_types::task::ExecutionLocation;
use orbit_types::tool::{
    McpRole, McpToolset, McpToolsetSelection, WorkerInvocation, tool_requirement_name,
};

fn binding() -> WorkerInvocation {
    WorkerInvocation {
        owner_machine_id: "owner".into(),
        owner_workspace_id: "workspace".into(),
        owner_destination: "owner/workspace".into(),
        task_id: "task".into(),
        claim_id: "claim".into(),
        execution: ExecutionLocation {
            machine_id: "executor".into(),
            machine_name: None,
        },
        bound_run_id: "run".into(),
    }
}

#[test]
fn arguments_cannot_erase_or_replace_bound_identity() {
    let binding = binding();
    assert!(binding.validate_arguments(&serde_json::json!({})).is_ok());
    for key in ["task_id", "during_task", "claim_id", "bound_run_id"] {
        for value in [
            serde_json::Value::Null,
            serde_json::json!("other"),
            serde_json::json!(42),
        ] {
            assert!(
                binding
                    .validate_arguments(&serde_json::json!({key: value}))
                    .is_err()
            );
        }
    }
}

#[test]
fn ordinary_session_json_cannot_introduce_worker_authority() {
    let session: orbit_types::tool::ToolSessionContext = serde_json::from_value(
        serde_json::json!({"worker_invocation": binding(), "worker_host_call": true}),
    )
    .unwrap();
    assert!(session.worker_invocation.is_none());
    assert!(!session.worker_host_call);
}

#[test]
fn a_requirement_stored_before_tool_families_reads_as_its_family_action() {
    // Tasks minted and auto-task definitions written before ORB-23280 name
    // the operation; admission reads it as the family action.
    assert_eq!(
        tool_requirement_name("orbit.task.artifact.put"),
        "orbit.task.artifact:put"
    );
    assert_eq!(
        tool_requirement_name("orbit.task.artifact.get"),
        "orbit.task.artifact:get"
    );
    for unchanged in ["orbit.task.artifact:put", "orbit.task.show", "orbit.search"] {
        assert_eq!(tool_requirement_name(unchanged), unchanged);
    }
}

/// `FromStr` trims like `McpRole::from_str` and `is_retired_toolset_name`,
/// so a padded toolset or role name parses to the same value as its bare one.
#[test]
fn toolset_and_role_from_str_trim_surrounding_whitespace() {
    assert_eq!(" runs ".parse::<McpToolset>().unwrap(), McpToolset::Runs);
    assert_eq!(
        "\tlocal\n".parse::<McpToolset>().unwrap(),
        McpToolset::Local
    );
    assert_eq!(" reader ".parse::<McpRole>().unwrap(), McpRole::Reader);

    let retired = " agent-invoke ".parse::<McpToolset>().expect_err("retired");
    assert!(
        retired.to_string().contains("was removed"),
        "a padded retired name still names the removal: {retired}"
    );
    let unknown = " runz ".parse::<McpToolset>().expect_err("unknown");
    assert!(
        unknown
            .to_string()
            .starts_with("unknown MCP toolset 'runz'"),
        "the refusal names the trimmed toolset: {unknown}"
    );
}

/// `Local` names tools no MCP server advertises. Naming it in a selection
/// must not enable it or advertise it, however the selection was built.
#[test]
fn a_selection_never_enables_the_local_toolset() {
    for selection in [
        McpToolsetSelection::all(),
        McpToolsetSelection::from_names(["local"]).expect("local is a valid name"),
        McpToolsetSelection::default_only()
            .with_names(["all"])
            .expect("all is a valid name"),
    ] {
        assert!(!selection.enables(McpToolset::Local));
        assert!(!selection.enables_tool(McpToolset::Local, "orbit.task.show"));
        assert!(
            selection
                .toolsets()
                .all(|toolset| toolset != McpToolset::Local)
        );
        let list = selection.to_list().unwrap_or_default();
        assert!(
            list.split(',').all(|entry| entry != "local"),
            "--toolset must not forward local: {list}"
        );
    }
}

/// `local` stays a valid selection name for existing configs, but the
/// selection drops it and keeps the toolsets named beside it.
#[test]
fn local_is_accepted_as_a_name_and_dropped_from_the_selection() {
    let selection = McpToolsetSelection::from_names(["local", "runs"])
        .expect("local is accepted as a selection name");
    assert!(selection.enables(McpToolset::Runs));
    assert_eq!(selection.to_list().as_deref(), Some("runs"));
}
