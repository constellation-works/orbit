//! Fail-closed federated routing through the exported mux.
//!
//! `FederatedMcpHost` and `DestinationProbe` are the public seams. The
//! scripted probe supplies destination answers without SSH.

mod workspace_route {
    use orbit_tools::OwnerCoordinator;
    use orbit_types::task::ExecutionLocation;
    use orbit_types::tool::WorkerInvocation;

    use super::*;

    fn destinations() -> Vec<Destination> {
        vec![
            destination("orbit-owner", OWNER_MACHINE),
            destination("operator@orbit-replica", REPLICA_MACHINE),
            destination("orbit-down", "hm_down"),
        ]
    }

    fn owner_snapshot() -> DestinationSnapshot {
        DestinationSnapshot {
            crews: Default::default(),
            machine_id: OWNER_MACHINE.to_string(),
            workspaces: vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
            host: Default::default(),
        }
    }

    fn replica_snapshot() -> DestinationSnapshot {
        DestinationSnapshot {
            crews: Default::default(),
            machine_id: REPLICA_MACHINE.to_string(),
            workspaces: vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
            host: Default::default(),
        }
    }

    fn three_destination_probe() -> ScriptedProbe {
        ScriptedProbe::new()
            .answering(OWNER_MACHINE, owner_snapshot())
            .answering(REPLICA_MACHINE, replica_snapshot())
            .refusing(
                "hm_down",
                OrbitError::UnreachableDestination("hm_down: could not start SSH".to_string()),
            )
    }

    fn routed_mux() -> (FederatedMcpHost, crate::scripted_destination::CallLog) {
        let probe = three_destination_probe();
        let log = probe.call_log();
        (FederatedMcpHost::new(destinations(), Arc::new(probe)), log)
    }

    fn call(host: &FederatedMcpHost, tool: &str, selector: &str) -> Result<Value, OrbitError> {
        host.call_tool(
            tool,
            json!({ "workspace": selector }),
            ToolSessionContext::default(),
        )
    }

    fn call_err(host: &FederatedMcpHost, tool: &str, selector: &str) -> OrbitError {
        call(host, tool, selector).expect_err("expected a routing failure")
    }

    #[test]
    fn unknown_selectors_fail_before_any_destination() {
        let (host, log) = routed_mux();

        for selector in ["ws_orbit", "orbit-linux/ws_orbit", "hm_unknown/ws_orbit"] {
            let error = call_err(&host, "orbit.workflow.run.list", selector);
            assert!(
                matches!(error, OrbitError::UnknownSelector(_)),
                "{selector}: {error}"
            );
        }
        assert!(
            log.calls().is_empty(),
            "a token that is not a configured hm_*/ws_* must not touch a destination"
        );
    }

    #[test]
    fn a_malformed_explicit_selector_is_refused_instead_of_using_the_session_default() {
        let (host, log) = routed_mux();
        let context = ToolSessionContext {
            workspace: Some("hm_owner/ws_orbit".to_string()),
            ..ToolSessionContext::default()
        };

        for malformed in [
            json!(42),
            json!(true),
            json!(["hm_owner/ws_orbit"]),
            json!({}),
        ] {
            let error = host
                .call_tool(
                    "orbit.task.update",
                    json!({ "id": "ORB-1", "workspace": malformed, "comment": "hi" }),
                    context.clone(),
                )
                .expect_err("a non-string workspace must be refused");
            assert!(
                matches!(error, OrbitError::InvalidInput(_)),
                "{malformed}: {error:?}"
            );
        }
        assert!(
            log.calls().is_empty(),
            "a malformed selector must neither contact a destination nor dispatch a mutation"
        );

        for omitted in [
            json!({ "id": "ORB-1" }),
            json!({ "id": "ORB-1", "workspace": null }),
        ] {
            host.call_tool("orbit.task.update", omitted, context.clone())
                .expect("an omitted or null workspace uses the session default");
        }
        assert_eq!(log.calls().len(), 2, "the defaults still dispatch");
    }

    #[test]
    fn a_dispatched_call_whose_answer_is_lost_is_outcome_unknown_not_unreachable() {
        let probe = three_destination_probe().on_call(
            OWNER_MACHINE,
            "orbit.task.add",
            ScriptedToolResult::PostDispatchTimeout,
        );
        let log = probe.call_log();
        let host = FederatedMcpHost::new(destinations(), Arc::new(probe));

        let error = call_err(&host, "orbit.task.add", "hm_owner/ws_orbit");
        assert!(
            matches!(error, OrbitError::OutcomeUnknown { .. }),
            "the mux must not fold a possibly-committed remote write into the delivery-miss class \
             a caller retries: {error}"
        );
        let calls = log.calls();
        assert_eq!(
            calls.len(),
            1,
            "the call was delivered once and is not retried here: {calls:?}"
        );
    }

    fn set_trigger_input() -> Value {
        json!({
            "workspace": "hm_owner/ws_orbit",
            "action": "set_trigger",
            "trigger": { "kind": "interval", "every": "1h" },
            "expected_trigger": null,
        })
    }

    /// The gate reads the destination's advertised schema for every argument
    /// the call carries, not a fixed list: `trigger` was never on one.
    #[test]
    fn an_argument_the_destination_schema_omits_is_refused_before_delivery() {
        let probe = three_destination_probe().without_argument(
            OWNER_MACHINE,
            "orbit.routine.control",
            "trigger",
        );
        let log = probe.call_log();
        let host = FederatedMcpHost::new(destinations(), Arc::new(probe));

        let error = host
            .call_tool(
                "orbit.routine.control",
                set_trigger_input(),
                ToolSessionContext::default(),
            )
            .expect_err("an undeclared argument is refused");

        match error {
            OrbitError::ToolNotOnThisHost(message) => {
                assert!(message.contains("'trigger'"), "{message}");
                assert!(message.contains(OWNER_MACHINE), "{message}");
            }
            other => panic!("expected tool_not_on_this_host, got {other}"),
        }
        assert!(log.calls().is_empty(), "nothing is delivered");
    }

    #[test]
    fn arguments_the_destination_schema_declares_are_delivered() {
        let probe = three_destination_probe();
        let log = probe.call_log();
        let host = FederatedMcpHost::new(destinations(), Arc::new(probe));

        host.call_tool(
            "orbit.routine.control",
            set_trigger_input(),
            ToolSessionContext::default(),
        )
        .expect("declared arguments pass through");

        let calls = log.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].2.get("trigger").is_some(), "{calls:?}");
    }

    /// Host-owned projections and the spoke broker's path-free artifact
    /// payload are undeclared by design; the destination authenticates them.
    #[test]
    fn host_owned_undeclared_arguments_are_delivered() {
        let probe = three_destination_probe();
        let log = probe.call_log();
        let host = FederatedMcpHost::new(destinations(), Arc::new(probe));

        for (tool, input) in [
            (
                "orbit.task.show",
                json!({"workspace": "hm_owner/ws_orbit", "id": "OWN-7", "_worker_read": "tasks"}),
            ),
            (
                "orbit.task.update",
                json!({"workspace": "hm_owner/ws_orbit", "id": "OWN-7", "_worker_update": {}}),
            ),
            (
                "orbit.task.update",
                json!({"workspace": "hm_owner/ws_orbit", "id": "OWN-7", "_worker_steering": {}}),
            ),
            (
                "orbit.task.artifact.put",
                json!({"workspace": "hm_owner/ws_orbit", "id": "OWN-7", "artifacts": []}),
            ),
        ] {
            host.call_tool(tool, input, ToolSessionContext::default())
                .unwrap_or_else(|error| panic!("{tool} is delivered: {error}"));
        }
        assert_eq!(log.calls().len(), 4);
    }

    #[test]
    fn worker_read_projection_arguments_cross_the_surface_gate() {
        let response = json!({
            "schema_version": 1, "scan_id": "a".repeat(64), "total": 0,
            "remaining": 0, "complete": true, "next": null, "items": []
        });
        let probe = three_destination_probe().on_call(
            OWNER_MACHINE,
            "orbit.task.show",
            ScriptedToolResult::Answer(response.clone()),
        );
        let log = probe.call_log();
        let host = FederatedMcpHost::new(destinations(), Arc::new(probe));
        let session = ToolSessionContext {
            worker_host_call: true,
            worker_invocation: Some(WorkerInvocation {
                owner_machine_id: OWNER_MACHINE.into(),
                owner_workspace_id: "ws_orbit".into(),
                owner_destination: format!("{OWNER_MACHINE}/ws_orbit"),
                task_id: "OWN-7".into(),
                claim_id: "claim-1".into(),
                execution: ExecutionLocation {
                    machine_id: REPLICA_MACHINE.into(),
                    machine_name: None,
                },
                bound_run_id: "run-1".into(),
            }),
            ..Default::default()
        };
        let page = json!({
            "schema_version": 1, "ids": null, "scan_id": null, "cursor": null,
            "max_rows": 128, "max_bytes": 1048576
        });
        let input = json!({
            "workspace": "hm_owner/ws_orbit", "_worker_read": "task_metadata", "metadata_page": page
        });
        assert_eq!(
            OwnerCoordinator::call(&host, "orbit.task.show", input.clone(), session.clone())
                .unwrap(),
            response
        );
        assert_eq!(log.calls()[0].2["metadata_page"], page);

        for (projection, args) in [
            ("comments", json!({"pilot_artifacts": true})),
            ("terminal_transitions", json!({"since": null})),
            ("defect_filings", json!({"since": null})),
            ("tags", json!({"tags": ["bug"]})),
            ("search", json!({"query": "x", "tags": []})),
            (
                "filtered",
                json!({
                    "status": null, "priority": null, "parent_id": null, "job_run_id": null,
                    "external_ref": null, "has_external_ref_system": null
                }),
            ),
        ] {
            let mut request = args;
            request["workspace"] = json!("hm_owner/ws_orbit");
            request["_worker_read"] = json!(projection);
            OwnerCoordinator::call(&host, "orbit.task.show", request, session.clone()).unwrap();
        }
        let delivered = log.calls().len();
        for (request, context) in [
            (input.clone(), ToolSessionContext::default()),
            (
                input.clone(),
                ToolSessionContext {
                    worker_host_call: false,
                    ..session.clone()
                },
            ),
            (
                json!({
                    "workspace": "hm_owner/ws_orbit", "_worker_read": "tags", "metadata_page": page
                }),
                session.clone(),
            ),
            (
                json!({
                    "workspace": "hm_owner/ws_orbit", "_worker_read": "task_metadata",
                    "metadata_page": page, "unknown": true
                }),
                session.clone(),
            ),
            (
                json!({
                    "workspace": "hm_owner/ws_orbit", "_worker_read": "task_metadata",
                    "metadata_page": page, "_unrelated": true
                }),
                session,
            ),
        ] {
            assert!(matches!(
                host.call_tool("orbit.task.show", request, context),
                Err(OrbitError::ToolNotOnThisHost(_))
            ));
        }
        assert_eq!(log.calls().len(), delivered);
    }

    /// `_meta` is a transport wrapper, not a worker projection: it stays
    /// exempt itself, but an undeclared sibling is still refused before
    /// delivery.
    #[test]
    fn meta_does_not_bypass_the_argument_gate() {
        let probe = three_destination_probe().without_argument(
            OWNER_MACHINE,
            "orbit.routine.control",
            "trigger",
        );
        let log = probe.call_log();
        let host = FederatedMcpHost::new(destinations(), Arc::new(probe));

        let mut input = set_trigger_input();
        input["_meta"] = json!({});
        let error = host
            .call_tool(
                "orbit.routine.control",
                input,
                ToolSessionContext::default(),
            )
            .expect_err("an undeclared argument beside _meta is refused");

        match error {
            OrbitError::ToolNotOnThisHost(message) => {
                assert!(message.contains("'trigger'"), "{message}");
                assert!(message.contains(OWNER_MACHINE), "{message}");
            }
            other => panic!("expected tool_not_on_this_host, got {other}"),
        }
        assert!(log.calls().is_empty(), "nothing is delivered");
    }

    /// Only `_worker_read`, `_worker_update` and `_worker_steering` are
    /// host-owned projections. Any other `_`-prefixed key is checked like
    /// any other argument, and a projection key exempts only itself: an
    /// undeclared sibling is still refused.
    #[test]
    fn arbitrary_underscore_keys_do_not_bypass_the_argument_gate() {
        let probe = three_destination_probe().without_argument(
            OWNER_MACHINE,
            "orbit.task.update",
            "comment",
        );
        let log = probe.call_log();
        let host = FederatedMcpHost::new(destinations(), Arc::new(probe));

        for (input, refused) in [
            (
                json!({
                    "workspace": "hm_owner/ws_orbit",
                    "id": "OWN-7",
                    "_not_a_projection": {},
                }),
                "_not_a_projection",
            ),
            (
                json!({
                    "workspace": "hm_owner/ws_orbit",
                    "id": "OWN-7",
                    "comment": "hi",
                    "_worker_update": {},
                }),
                "comment",
            ),
        ] {
            let error = host
                .call_tool("orbit.task.update", input, ToolSessionContext::default())
                .expect_err("undeclared underscore input is refused");
            match error {
                OrbitError::ToolNotOnThisHost(message) => {
                    assert!(message.contains(refused), "{message}");
                    assert!(message.contains(OWNER_MACHINE), "{message}");
                }
                other => panic!("expected tool_not_on_this_host, got {other}"),
            }
        }
        assert!(log.calls().is_empty(), "nothing is delivered");
    }

    /// A destination reached whose store stayed locked decided nothing; it
    /// is not a host the caller lost. The mux keeps its `lock_busy` class, so
    /// a bound worker retries the read and a follower drain backs off rather
    /// than suppressing its own host.
    #[test]
    fn a_destination_whose_store_stayed_locked_is_lock_busy_through_the_mux() {
        let probe = three_destination_probe().store_locked(OWNER_MACHINE);
        let log = probe.call_log();
        let host = FederatedMcpHost::new(destinations(), Arc::new(probe));

        let error = call_err(&host, "orbit.task.show", "hm_owner/ws_orbit");
        assert!(error.is_lock_busy(), "{error:?}");
        assert!(
            !matches!(error, OrbitError::UnreachableDestination(_)),
            "{error:?}"
        );
        assert!(log.calls().is_empty(), "nothing was dispatched");
    }
}

mod task_route {
    use super::*;

    const LOCAL_MACHINE: &str = "hm_local";

    const DOWN_MACHINE: &str = "hm_down";

    fn snapshot(machine_id: &str, workspaces: &[(&str, &str)]) -> DestinationSnapshot {
        DestinationSnapshot {
            crews: Default::default(),
            machine_id: machine_id.to_string(),
            workspaces: workspaces
                .iter()
                .map(|(id, name)| {
                    let mut row = workspace(id, Some(machine_id));
                    row.name = name.to_string();
                    row
                })
                .collect(),
            host: Default::default(),
        }
    }

    fn entry(name: &str, machine_id: &str, prefix: &str) -> HostEntry {
        HostEntry {
            name: name.to_string(),
            machine_id: machine_id.to_string(),
            ssh: name.to_string(),
            task_prefix: prefix.to_string(),
            host_os: None,
            offline: None,
        }
    }

    fn destinations() -> Vec<Destination> {
        vec![
            Destination::local(LOCAL_MACHINE, "local-box"),
            destination("owner", OWNER_MACHINE),
            destination("down", DOWN_MACHINE),
        ]
    }

    fn table() -> TaskPrefixTable {
        TaskPrefixTable::new(
            Some("LB".to_string()),
            vec![
                entry("owner", OWNER_MACHINE, "OWN"),
                entry("down", DOWN_MACHINE, "DWN"),
            ],
        )
    }

    fn probe() -> ScriptedProbe {
        ScriptedProbe::new()
            .answering(
                LOCAL_MACHINE,
                snapshot(LOCAL_MACHINE, &[("ws_local", "local")]),
            )
            .answering(
                OWNER_MACHINE,
                snapshot(
                    OWNER_MACHINE,
                    &[
                        ("ws_orbit", "orbit"),
                        ("ws_twin1", "twin"),
                        ("ws_twin2", "twin"),
                    ],
                ),
            )
            .refusing(
                DOWN_MACHINE,
                OrbitError::UnreachableDestination("hm_down: could not start SSH".into()),
            )
    }

    fn routed(
        mirror: Option<&'static str>,
    ) -> (FederatedMcpHost, crate::scripted_destination::CallLog) {
        let probe = probe();
        let log = probe.call_log();
        let mut host = FederatedMcpHost::new(destinations(), Arc::new(probe))
            .with_task_prefix_routing(table());
        if let Some(workspace) = mirror {
            host = host.with_local_mirror_hint(Arc::new(move |_| Some(workspace.to_string())));
        }
        (host, log)
    }

    fn call(host: &FederatedMcpHost, tool: &str, input: Value) -> Result<Value, OrbitError> {
        host.call_tool(tool, input, ToolSessionContext::default())
    }

    #[test]
    fn an_id_only_repilot_routes_to_the_owner_and_refuses_unknown_prefixes() {
        use orbit_types::tool::McpCapability;
        let (host, log) = routed(None);
        let mut operator = ToolSessionContext::default();
        operator
            .effective_capabilities
            .insert(McpCapability::Operator);
        let response = host
            .call_tool(
                "orbit.task.recover",
                json!({"action": "repilot", "id": "OWN-7"}),
                operator.clone(),
            )
            .expect("repilot must reach the owner without a workspace selector");
        assert_eq!(response["id"], "OWN-7");
        assert_eq!(
            log.calls(),
            vec![(
                OWNER_MACHINE.to_string(),
                "orbit.task.recover".to_string(),
                json!({"action": "repilot", "id": "OWN-7"})
            )]
        );
        let error = host
            .call_tool(
                "orbit.task.recover",
                json!({"action": "repilot", "id": "ZZZ-1"}),
                operator,
            )
            .expect_err("an unknown prefix must not search or fall back to another host");
        assert_eq!(
            error.host_registry_code(),
            Some(HostRegistryCode::UnknownTaskPrefix)
        );
        assert_eq!(
            log.calls().len(),
            1,
            "refusal reaches no additional destination"
        );
    }

    #[test]
    fn an_id_only_call_goes_to_the_host_its_prefix_names_without_a_selector() {
        let (host, log) = routed(None);

        let remote = call(
            &host,
            "orbit.task.update",
            json!({"id": "OWN-7", "comment": "hi"}),
        )
        .expect("remote prefix delivered");
        let local = call(&host, "orbit.task.show", json!({"id": "LB-3"})).expect("local prefix");

        assert_eq!(
            log.calls(),
            vec![
                (
                    OWNER_MACHINE.to_string(),
                    "orbit.task.update".to_string(),
                    json!({"id": "OWN-7", "comment": "hi"}),
                ),
                (
                    LOCAL_MACHINE.to_string(),
                    "orbit.task.show".to_string(),
                    json!({"id": "LB-3"}),
                ),
            ],
            "each id reaches only its prefix's host, and the destination resolves it itself"
        );
        assert_eq!(remote["id"], "OWN-7");
        assert_eq!(local["id"], "LB-3");
    }

    #[test]
    fn an_explicit_selector_wins_over_the_prefix() {
        let (host, log) = routed(None);

        call(
            &host,
            "orbit.task.show",
            json!({"id": "OWN-7", "workspace": format!("{LOCAL_MACHINE}/ws_local")}),
        )
        .expect("selector route");

        let calls = log.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(
            calls[0].0, LOCAL_MACHINE,
            "the selector's host, not the prefix's"
        );
        assert_eq!(calls[0].2["workspace"], "ws_local");
    }

    #[test]
    fn an_unregistered_prefix_is_refused_before_any_destination() {
        let (host, log) = routed(None);

        let error = call(&host, "orbit.task.show", json!({"id": "ZZZ-1"})).expect_err("refused");

        assert_eq!(
            error.host_registry_code(),
            Some(HostRegistryCode::UnknownTaskPrefix),
            "{error}"
        );
        assert!(log.calls().is_empty(), "routing never searches hosts");
    }

    #[test]
    fn an_unreachable_holder_is_owner_unreachable_and_names_the_local_mirror() {
        let (host, log) = routed(Some("orbit-mirror"));

        let error = call(&host, "orbit.task.show", json!({"id": "DWN-4"})).expect_err("refused");

        assert_eq!(
            error.host_registry_code(),
            Some(HostRegistryCode::OwnerUnreachable),
            "{error}"
        );
        assert!(
            error.to_string().contains("--workspace orbit-mirror"),
            "the error says how to read the mirror explicitly: {error}"
        );
        assert!(
            log.calls().is_empty(),
            "no mirror fallback: {:?}",
            log.calls()
        );
    }

    #[test]
    fn host_workspace_selector_copies_the_listed_selector() {
        let (host, _) = routed(None);

        assert_eq!(
            host.host_workspace_selector(OWNER_MACHINE, "orbit")
                .expect("by name")
                .selector,
            format!("{OWNER_MACHINE}/ws_orbit")
        );
        assert_eq!(
            host.host_workspace_selector(OWNER_MACHINE, "ws_orbit")
                .expect("by id")
                .selector,
            format!("{OWNER_MACHINE}/ws_orbit")
        );

        let stale = host
            .host_workspace_selector(OWNER_MACHINE, "missing")
            .expect_err("not listed");
        assert!(matches!(stale, OrbitError::StaleRoute(_)), "{stale}");
        assert!(
            stale.to_string().contains("orbit (ws_orbit)"),
            "stale_route lists what the host does list: {stale}"
        );
        let ambiguous = host
            .host_workspace_selector(OWNER_MACHINE, "twin")
            .expect_err("two matches");
        assert!(
            matches!(ambiguous, OrbitError::UnknownSelector(_)),
            "{ambiguous}"
        );
        let down = host
            .host_workspace_selector(DOWN_MACHINE, "orbit")
            .expect_err("no answer");
        assert!(
            matches!(down, OrbitError::UnreachableDestination(_)),
            "{down}"
        );
    }

    #[test]
    fn host_workspace_selector_forwards_retired_workspace_names() {
        let mut renamed = workspace("ws_boson", Some(OWNER_MACHINE));
        renamed.name = "limbus".to_string();
        renamed.retired_names = vec!["boson".to_string()];
        let probe = Arc::new(ScriptedProbe::new().answering(
            OWNER_MACHINE,
            DestinationSnapshot {
                crews: Default::default(),
                machine_id: OWNER_MACHINE.to_string(),
                workspaces: vec![renamed],
                host: Default::default(),
            },
        ));
        let host = FederatedMcpHost::new(vec![destination("owner", OWNER_MACHINE)], probe);

        let forwarded = host
            .host_workspace_selector(OWNER_MACHINE, "boson")
            .expect("retired name forwards");
        assert_eq!(forwarded.selector, format!("{OWNER_MACHINE}/ws_boson"));
        assert_eq!(
            forwarded.forward_warning.as_deref(),
            Some(
                "host 'owner': workspace 'boson' was renamed to 'limbus' (ws_boson); forwarding \
                 to 'limbus' — update references to use 'limbus'"
            ),
            "the retired-name forward returns the standard warning naming the host"
        );
        for live in ["limbus", "ws_boson"] {
            let resolved = host
                .host_workspace_selector(OWNER_MACHINE, live)
                .expect("live name and stable id resolve");
            assert_eq!(resolved.selector, format!("{OWNER_MACHINE}/ws_boson"));
            assert_eq!(resolved.forward_warning, None, "{live} does not forward");
        }
    }

    #[test]
    fn host_workspace_selector_prefers_live_names_and_refuses_ambiguous_retired_names() {
        let mut live = workspace("ws_live", Some(OWNER_MACHINE));
        live.name = "boson".to_string();
        let mut renamed = workspace("ws_renamed", Some(OWNER_MACHINE));
        renamed.name = "limbus".to_string();
        renamed.retired_names = vec!["boson".to_string(), "shared".to_string()];
        let mut other = workspace("ws_other", Some(OWNER_MACHINE));
        other.name = "quark".to_string();
        other.retired_names = vec!["shared".to_string()];
        let probe = Arc::new(ScriptedProbe::new().answering(
            OWNER_MACHINE,
            DestinationSnapshot {
                crews: Default::default(),
                machine_id: OWNER_MACHINE.to_string(),
                workspaces: vec![live, renamed, other],
                host: Default::default(),
            },
        ));
        let host = FederatedMcpHost::new(vec![destination("owner", OWNER_MACHINE)], probe);

        let live = host
            .host_workspace_selector(OWNER_MACHINE, "boson")
            .expect("a live name wins over another workspace's retired name");
        assert_eq!(live.selector, format!("{OWNER_MACHINE}/ws_live"));
        assert_eq!(live.forward_warning, None);

        let ambiguous = host
            .host_workspace_selector(OWNER_MACHINE, "shared")
            .expect_err("two workspaces retired the same name");
        assert!(
            matches!(ambiguous, OrbitError::UnknownSelector(_)),
            "{ambiguous}"
        );
        assert!(
            ambiguous.to_string().contains("(ws_renamed, ws_other)"),
            "the refusal names every match: {ambiguous}"
        );
    }

    #[test]
    fn task_id_alias_canonicalizes_to_id_and_refuses_conflict() {
        let (host, log) = routed(None);

        let remote = call(
            &host,
            "orbit.task.update",
            json!({"task_id": "OWN-7", "comment": "hi"}),
        )
        .expect("remote prefix delivered via task_id");
        let local =
            call(&host, "orbit.task.show", json!({"task_id": "LB-3"})).expect("local prefix");
        let artifact = call(
            &host,
            "orbit.task.artifact",
            json!({"action": "get", "task_id": "OWN-7", "path": "a.txt"}),
        )
        .expect("artifact get via task_id");
        let workspace_routed = call(
            &host,
            "orbit.task.show",
            json!({"workspace": format!("{OWNER_MACHINE}/ws_orbit"), "task_id": "OWN-7"}),
        )
        .expect("workspace-selected call canonicalizes task_id to id");
        // A tool without the alias is not canonicalized: `task_id` stays
        // `task_id`, which its schema does not declare, so it is refused.
        let non_aliased = call(
            &host,
            "orbit.task.eligible",
            json!({"workspace": format!("{OWNER_MACHINE}/ws_orbit"), "task_id": "OWN-7"}),
        )
        .expect_err("non-aliased tool keeps task_id, which its schema omits");

        assert_eq!(remote["id"], "OWN-7");
        assert!(remote.get("task_id").is_none(), "{remote}");
        assert_eq!(local["id"], "LB-3");
        assert!(local.get("task_id").is_none(), "{local}");
        assert_eq!(artifact["id"], "OWN-7");
        assert!(artifact.get("task_id").is_none(), "{artifact}");
        assert_eq!(workspace_routed["id"], "OWN-7");
        assert!(
            workspace_routed.get("task_id").is_none(),
            "{workspace_routed}"
        );
        let OrbitError::ToolNotOnThisHost(message) = &non_aliased else {
            panic!("expected tool_not_on_this_host: {non_aliased}");
        };
        assert!(message.contains("'task_id'"), "{message}");
        assert_eq!(
            log.calls(),
            vec![
                (
                    OWNER_MACHINE.to_string(),
                    "orbit.task.update".to_string(),
                    json!({"id": "OWN-7", "comment": "hi"}),
                ),
                (
                    LOCAL_MACHINE.to_string(),
                    "orbit.task.show".to_string(),
                    json!({"id": "LB-3"}),
                ),
                (
                    OWNER_MACHINE.to_string(),
                    "orbit.task.artifact".to_string(),
                    json!({"action": "get", "id": "OWN-7", "path": "a.txt"}),
                ),
                (
                    OWNER_MACHINE.to_string(),
                    "orbit.task.show".to_string(),
                    json!({"workspace": "ws_orbit", "id": "OWN-7"}),
                ),
            ]
        );

        let calls_before = log.calls().len();
        for conflicting in [
            json!({"id": "OWN-7", "task_id": "LB-3"}),
            json!({"id": "OWN-7", "task_id": "OWN-7"}),
            json!({"workspace": format!("{OWNER_MACHINE}/ws_orbit"), "id": "OWN-7", "task_id": "OWN-7"}),
        ] {
            let error = call(&host, "orbit.task.show", conflicting.clone())
                .expect_err("conflicting id and task_id must be refused");
            let message = error.to_string();
            assert!(
                message.contains("id") && message.contains("task_id"),
                "conflict refusal must name both `id` and `task_id` for {conflicting}: {message}"
            );
        }
        assert_eq!(
            log.calls().len(),
            calls_before,
            "conflicting id and task_id must not dispatch to a destination"
        );
    }

    #[test]
    fn id_only_owner_serves_federated_task_reads_for_id_and_task_id() {
        use std::sync::Mutex;

        use orbit_mcp::federated::{DestinationProbe, RoutedSession};
        use orbit_tools::OwnerCoordinator;
        use orbit_types::task::ExecutionLocation;
        use orbit_types::tool::{WorkerInvocation, mcp_advertised_tool_name};

        struct IdOnlyOwnerProbe {
            snapshot: DestinationSnapshot,
            calls: Arc<Mutex<Vec<(String, Value)>>>,
        }

        struct IdOnlyOwnerSession {
            snapshot: DestinationSnapshot,
            calls: Arc<Mutex<Vec<(String, Value)>>>,
        }

        impl DestinationProbe for IdOnlyOwnerProbe {
            fn probe(&self, _destination: &Destination) -> Result<DestinationSnapshot, OrbitError> {
                Ok(self.snapshot.clone())
            }

            fn open_route(
                &self,
                _destination: &Destination,
            ) -> Result<Box<dyn RoutedSession>, OrbitError> {
                Ok(Box::new(IdOnlyOwnerSession {
                    snapshot: self.snapshot.clone(),
                    calls: Arc::clone(&self.calls),
                }))
            }
        }

        impl RoutedSession for IdOnlyOwnerSession {
            fn snapshot(&mut self) -> Result<DestinationSnapshot, OrbitError> {
                Ok(self.snapshot.clone())
            }

            fn advertised_tools(&mut self) -> Result<Vec<String>, OrbitError> {
                Ok(orbit_mcp::canonical_mcp_tool_definitions()
                    .expect("canonical tools")
                    .into_iter()
                    .map(|definition| mcp_advertised_tool_name(&definition.schema.name))
                    .collect())
            }

            fn supports_tool_argument(
                &mut self,
                name: &str,
                argument: &str,
            ) -> Result<bool, OrbitError> {
                Ok(orbit_mcp::canonical_mcp_tool_definitions()
                    .expect("canonical tools")
                    .into_iter()
                    .any(|definition| {
                        definition.schema.name == name
                            && definition
                                .schema
                                .parameters
                                .iter()
                                .any(|parameter| parameter.name == argument)
                    }))
            }

            fn call_tool(
                &mut self,
                name: &str,
                arguments: Value,
                _session_context: ToolSessionContext,
            ) -> Result<Value, OrbitError> {
                self.calls
                    .lock()
                    .expect("calls")
                    .push((name.to_string(), arguments.clone()));
                if arguments.get("task_id").is_some() {
                    return Err(OrbitError::InvalidInput(
                        "unknown parameter `task_id` on preceding id-only owner".into(),
                    ));
                }
                let id = arguments
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| {
                        OrbitError::InvalidInput("missing required parameter `id`".into())
                    })?;
                Ok(json!({ "id": id, "title": "Owner task", "status": "backlog" }))
            }
        }

        let calls = Arc::new(Mutex::new(Vec::new()));
        let probe = IdOnlyOwnerProbe {
            snapshot: snapshot(OWNER_MACHINE, &[("ws_orbit", "orbit")]),
            calls: Arc::clone(&calls),
        };
        let host =
            FederatedMcpHost::new(vec![destination("owner", OWNER_MACHINE)], Arc::new(probe))
                .with_task_prefix_routing(TaskPrefixTable::new(
                    None,
                    vec![entry("owner", OWNER_MACHINE, "OWN")],
                ));

        // 1. Operator tools/list remains unchanged (never advertises `task_id`).
        let definitions = host
            .list_mcp_tool_definitions()
            .expect("operator tools/list");
        for definition in &definitions {
            if definition.schema.name.starts_with("orbit.task.") {
                assert!(
                    definition
                        .schema
                        .parameters
                        .iter()
                        .all(|param| param.name != "task_id"),
                    "{} must not advertise `task_id`",
                    definition.schema.name
                );
            }
        }

        // 2. Prefix-routed reads succeed with either `id` or `task_id`.
        let by_id = call(&host, "orbit.task.show", json!({"id": "OWN-7"}))
            .expect("id spelling on id-only owner");
        let by_alias = call(&host, "orbit.task.show", json!({"task_id": "OWN-7"}))
            .expect("task_id spelling on id-only owner");
        assert_eq!(by_id, by_alias);
        assert_eq!(by_alias["id"], "OWN-7");

        // 3. Explicit workspace selector reads succeed with `task_id`.
        let by_selector = call(
            &host,
            "orbit.task.show",
            json!({"workspace": format!("{OWNER_MACHINE}/ws_orbit"), "task_id": "OWN-7"}),
        )
        .expect("workspace-qualified task_id on id-only owner");
        assert_eq!(by_selector, by_id);

        // 4. Worker owner route (`OwnerCoordinator`) also canonicalizes `task_id`.
        let worker_session = ToolSessionContext {
            worker_invocation: Some(WorkerInvocation {
                owner_machine_id: OWNER_MACHINE.to_string(),
                owner_workspace_id: "ws_orbit".to_string(),
                owner_destination: format!("{OWNER_MACHINE}/ws_orbit"),
                task_id: "OWN-7".to_string(),
                claim_id: "claim-1".to_string(),
                execution: ExecutionLocation {
                    machine_id: REPLICA_MACHINE.to_string(),
                    machine_name: None,
                },
                bound_run_id: "run-1".to_string(),
            }),
            ..ToolSessionContext::default()
        };
        let by_worker = OwnerCoordinator::call(
            &host,
            "orbit.task.show",
            json!({"workspace": format!("{OWNER_MACHINE}/ws_orbit"), "task_id": "OWN-7"}),
            worker_session.clone(),
        )
        .expect("owner coordinator canonicalizes task_id");
        assert_eq!(by_worker, by_id);

        assert_eq!(
            *calls.lock().expect("calls"),
            vec![
                ("orbit.task.show".to_string(), json!({"id": "OWN-7"})),
                ("orbit.task.show".to_string(), json!({"id": "OWN-7"})),
                (
                    "orbit.task.show".to_string(),
                    json!({"workspace": "ws_orbit", "id": "OWN-7"}),
                ),
                (
                    "orbit.task.show".to_string(),
                    json!({"workspace": "ws_orbit", "id": "OWN-7"}),
                ),
            ]
        );

        // 5. Conflicting pair is rejected before dispatch on both routes.
        let calls_before = calls.lock().expect("calls").len();
        let conflict = call(
            &host,
            "orbit.task.show",
            json!({"id": "OWN-7", "task_id": "OWN-8"}),
        )
        .expect_err("conflicting pair must fail");
        assert!(
            conflict.to_string().contains("id") && conflict.to_string().contains("task_id"),
            "{conflict}"
        );
        let worker_conflict = OwnerCoordinator::call(
            &host,
            "orbit.task.show",
            json!({"workspace": format!("{OWNER_MACHINE}/ws_orbit"), "id": "OWN-7", "task_id": "OWN-7"}),
            worker_session,
        )
        .expect_err("conflicting pair on owner route must fail");
        assert!(
            worker_conflict.to_string().contains("id")
                && worker_conflict.to_string().contains("task_id"),
            "{worker_conflict}"
        );
        assert_eq!(
            calls.lock().expect("calls").len(),
            calls_before,
            "conflicting pair must not dispatch"
        );
    }
}

mod notice_aggregation {
    use orbit_types::workspace::WorkspaceStatus;

    use super::*;

    const OTHER_MACHINE: &str = "hm_other";

    const DOWN_MACHINE: &str = "hm_down";

    fn snapshot(
        machine_id: &str,
        workspaces: Vec<orbit_types::workspace::Workspace>,
    ) -> DestinationSnapshot {
        DestinationSnapshot {
            crews: Default::default(),
            machine_id: machine_id.to_string(),
            workspaces,
            host: Default::default(),
        }
    }

    fn notice(id: &str, kind: &str, updated_at: &str) -> Value {
        json!({ "id": id, "kind": kind, "updated_at": updated_at, "title": id })
    }

    fn mux() -> (FederatedMcpHost, crate::scripted_destination::CallLog) {
        let probe = ScriptedProbe::new()
            .answering(
                OWNER_MACHINE,
                snapshot(
                    OWNER_MACHINE,
                    vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
                ),
            )
            .answering(
                OTHER_MACHINE,
                snapshot(
                    OTHER_MACHINE,
                    vec![workspace("ws_other", Some(OTHER_MACHINE))],
                ),
            )
            .answering(
                REPLICA_MACHINE,
                snapshot(
                    REPLICA_MACHINE,
                    vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
                ),
            )
            .refusing(
                DOWN_MACHINE,
                OrbitError::UnreachableDestination("hm_down: could not start SSH".to_string()),
            )
            .on_call(
                OWNER_MACHINE,
                "orbit.notice.list",
                ScriptedToolResult::Answer(json!({
                    "notices": [
                        notice("ntc_info", "info", "2026-11-02T09:00:00Z"),
                        notice("ntc_incident", "incident", "2026-11-02T07:00:00Z"),
                    ],
                    "degraded": [],
                })),
            )
            .on_call(
                OTHER_MACHINE,
                "orbit.notice.list",
                ScriptedToolResult::Answer(json!({
                    "notices": [
                        notice("ntc_incident", "incident", "2026-11-02T07:00:00Z"),
                        notice("ntc_maint", "maintenance", "2026-11-02T08:00:00Z"),
                    ],
                    "degraded": [],
                })),
            );
        let log = probe.call_log();
        let host = FederatedMcpHost::new(
            vec![
                destination("orbit-owner", OWNER_MACHINE),
                destination("orbit-other", OTHER_MACHINE),
                destination("operator@orbit-replica", REPLICA_MACHINE),
                destination("orbit-down", DOWN_MACHINE),
            ],
            Arc::new(probe),
        );
        (host, log)
    }

    #[test]
    fn workspaceless_notice_list_uses_a_healthy_addressable_owner_checkout() {
        let mut broken = workspace("ws_broken", Some(OWNER_MACHINE));
        broken.status = WorkspaceStatus::Invalid;
        let unaddressable = workspace("legacy", Some(OWNER_MACHINE));
        let good = workspace("ws_good", Some(OWNER_MACHINE));
        let probe = ScriptedProbe::new()
            .answering(
                OWNER_MACHINE,
                snapshot(OWNER_MACHINE, vec![broken, unaddressable, good]),
            )
            .on_call(
                OWNER_MACHINE,
                "orbit.notice.list",
                ScriptedToolResult::Answer(json!({
                    "notices": [notice("ntc_owner", "info", "2026-11-02T09:00:00Z")],
                    "degraded": [],
                })),
            );
        let log = probe.call_log();
        let host = FederatedMcpHost::new(
            vec![destination("orbit-owner", OWNER_MACHINE)],
            Arc::new(probe),
        );
        let answer = host
            .call_tool(
                "orbit.notice.list",
                json!({}),
                ToolSessionContext::default(),
            )
            .unwrap();
        assert_eq!(answer["notices"][0]["id"], "ntc_owner", "{answer}");
        assert_eq!(answer["degraded"], json!([]));
        let exact = host
            .call_tool(
                "orbit.notice.list",
                json!({"limit": 1}),
                ToolSessionContext::default(),
            )
            .unwrap();
        assert_eq!(exact["total"], 1);
        assert_eq!(exact["truncated"], false);
        let calls = log.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].2["workspace"], "ws_good");
        assert_eq!(calls[0].2["all"], true);
    }

    #[test]
    fn workspaceless_notice_list_degrades_an_owner_without_a_usable_checkout() {
        let mut broken = workspace("ws_broken", Some(OWNER_MACHINE));
        broken.status = WorkspaceStatus::Invalid;
        let unaddressable = workspace("legacy", Some(OWNER_MACHINE));
        let probe = ScriptedProbe::new().answering(
            OWNER_MACHINE,
            snapshot(OWNER_MACHINE, vec![broken, unaddressable]),
        );
        let log = probe.call_log();
        let host = FederatedMcpHost::new(
            vec![destination("orbit-owner", OWNER_MACHINE)],
            Arc::new(probe),
        );
        let answer = host
            .call_tool(
                "orbit.notice.list",
                json!({}),
                ToolSessionContext::default(),
            )
            .unwrap();
        assert_eq!(answer["notices"], json!([]));
        assert!(
            answer["degraded"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry.as_str().unwrap().contains(OWNER_MACHINE)),
            "{answer}"
        );
        assert!(log.calls().is_empty());
    }

    /// A workspace-less list reads each owner once with `all: true` and no
    /// limit, then merges: deduplicated by id, in listing order, limited
    /// once. The reachable replica is read through its owner, never
    /// itself; the down host degrades instead of shortening the list.
    #[test]
    fn workspaceless_notice_list_merges_every_owner_once() {
        let (host, log) = mux();
        let answer = host
            .call_tool(
                "orbit.notice.list",
                json!({ "limit": 2 }),
                ToolSessionContext::default(),
            )
            .unwrap();

        let ids: Vec<&str> = answer["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["ntc_incident", "ntc_maint"], "{answer}");
        assert_eq!(answer["truncated"], true);
        assert!(answer["total"].is_null());
        let degraded = answer["degraded"].as_array().unwrap();
        assert_eq!(degraded.len(), 1, "{answer}");
        assert!(
            degraded[0].as_str().unwrap().contains(DOWN_MACHINE),
            "{answer}"
        );

        let calls = log.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        for (machine, tool, arguments) in &calls {
            assert_ne!(machine, REPLICA_MACHINE);
            assert_eq!(tool, "orbit.notice.list");
            assert_eq!(arguments["all"], true, "{arguments}");
            assert!(arguments.get("limit").is_none(), "{arguments}");
            assert!(
                arguments["workspace"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("ws_")),
                "{arguments}"
            );
        }
    }

    /// The workspace-less route applies the shared default after collecting
    /// the owner's unbounded result.
    #[test]
    fn workspaceless_notice_list_uses_the_shared_default_limit() {
        let notices: Vec<Value> = (0..51)
            .map(|index| notice(&format!("ntc_{index:03}"), "info", "2026-11-02T07:00:00Z"))
            .collect();
        let probe = ScriptedProbe::new()
            .answering(
                OWNER_MACHINE,
                snapshot(
                    OWNER_MACHINE,
                    vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
                ),
            )
            .on_call(
                OWNER_MACHINE,
                "orbit.notice.list",
                ScriptedToolResult::Answer(json!({"notices": notices, "degraded": []})),
            );
        let host = FederatedMcpHost::new(
            vec![destination("orbit-owner", OWNER_MACHINE)],
            Arc::new(probe),
        );
        let answer = host
            .call_tool(
                "orbit.notice.list",
                json!({}),
                ToolSessionContext::default(),
            )
            .unwrap();
        let ids: Vec<&str> = answer["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 50);
        assert_eq!(ids.first(), Some(&"ntc_000"));
        assert_eq!(ids.last(), Some(&"ntc_049"));
        assert_eq!(answer["total"], 51);
        assert_eq!(answer["truncated"], true);
    }

    /// An out-of-range `limit` on the workspace-less route is the same
    /// notice `invalid_field` refusal, with the same message, the local list
    /// gives, and no owner is read. ORB-24017: it was a generic
    /// `invalid_input` here.
    #[test]
    fn workspaceless_notice_list_refuses_a_bad_limit_like_the_local_list() {
        for limit in [json!(0), json!(500)] {
            let (host, log) = mux();
            let error = host
                .call_tool(
                    "orbit.notice.list",
                    json!({ "limit": limit }),
                    ToolSessionContext::default(),
                )
                .expect_err("an out-of-range limit is refused");
            assert!(
                matches!(
                    error,
                    OrbitError::NoticeRefused {
                        code: orbit_common::NoticeRefusalCode::InvalidField,
                        ..
                    }
                ),
                "{error:?}"
            );
            assert_eq!(
                error.to_string(),
                "notice_invalid_field: `limit` must be between 1 and 200"
            );
            assert!(log.calls().is_empty());
        }
    }

    /// Merged notices keep the shared list order across owners: kind, then
    /// newest `updated_at`, then id for a tie.
    #[test]
    fn workspaceless_notice_list_orders_ties_like_the_local_list() {
        let probe = ScriptedProbe::new()
            .answering(
                OWNER_MACHINE,
                snapshot(
                    OWNER_MACHINE,
                    vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
                ),
            )
            .answering(
                OTHER_MACHINE,
                snapshot(
                    OTHER_MACHINE,
                    vec![workspace("ws_other", Some(OTHER_MACHINE))],
                ),
            )
            .on_call(
                OWNER_MACHINE,
                "orbit.notice.list",
                ScriptedToolResult::Answer(json!({
                    "notices": [
                        notice("ntc_b", "incident", "2026-11-02T07:00:00Z"),
                        notice("ntc_old", "incident", "2026-11-02T06:00:00Z"),
                    ],
                    "degraded": [],
                })),
            )
            .on_call(
                OTHER_MACHINE,
                "orbit.notice.list",
                ScriptedToolResult::Answer(json!({
                    "notices": [
                        notice("ntc_info", "info", "2026-11-02T09:00:00Z"),
                        notice("ntc_a", "incident", "2026-11-02T07:00:00+00:00"),
                    ],
                    "degraded": [],
                })),
            );
        let host = FederatedMcpHost::new(
            vec![
                destination("orbit-owner", OWNER_MACHINE),
                destination("orbit-other", OTHER_MACHINE),
            ],
            Arc::new(probe),
        );
        let answer = host
            .call_tool(
                "orbit.notice.list",
                json!({}),
                ToolSessionContext::default(),
            )
            .unwrap();
        let ids: Vec<&str> = answer["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["ntc_a", "ntc_b", "ntc_old", "ntc_info"], "{answer}");
    }

    /// A future kind or unreadable timestamp retains the previous federated
    /// fallback order: unknown kinds sort last, with readable update times
    /// before unreadable ones and id breaking ties.
    #[test]
    fn workspaceless_notice_list_preserves_fallback_order_for_unknown_values() {
        let probe = ScriptedProbe::new()
            .answering(
                OWNER_MACHINE,
                snapshot(
                    OWNER_MACHINE,
                    vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
                ),
            )
            .on_call(
                OWNER_MACHINE,
                "orbit.notice.list",
                ScriptedToolResult::Answer(json!({
                    "notices": [
                        notice("ntc_zz_old", "future_kind", "2026-11-02T06:00:00Z"),
                        notice("ntc_known", "incident", "2026-11-02T09:00:00Z"),
                        notice("ntc_aa_new", "future_kind", "2026-11-02T07:00:00Z"),
                        notice("ntc_mm_unreadable", "future_kind", "not-a-timestamp"),
                    ],
                    "degraded": [],
                })),
            );
        let host = FederatedMcpHost::new(
            vec![destination("orbit-owner", OWNER_MACHINE)],
            Arc::new(probe),
        );
        let answer = host
            .call_tool(
                "orbit.notice.list",
                json!({}),
                ToolSessionContext::default(),
            )
            .unwrap();
        let ids: Vec<&str> = answer["notices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|notice| notice["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            ["ntc_known", "ntc_aa_new", "ntc_zz_old", "ntc_mm_unreadable"],
            "{answer}"
        );
    }

    /// With a selector the same tool is one routed workspace read, not an
    /// aggregation: the replica destination gets the call it was addressed
    /// (its own core then refuses the class it does not hold).
    #[test]
    fn notice_list_with_a_selector_routes_to_one_workspace() {
        let (host, log) = mux();
        let answer = host
            .call_tool(
                "orbit.notice.list",
                json!({ "workspace": format!("{OWNER_MACHINE}/ws_orbit") }),
                ToolSessionContext::default(),
            )
            .unwrap();
        assert_eq!(answer["notices"].as_array().unwrap().len(), 2);
        assert_eq!(log.calls().len(), 1);
    }
}

use orbit_common::{HostRegistryCode, OrbitError};
use orbit_mcp::McpHost;
use orbit_mcp::federated::{Destination, DestinationSnapshot, FederatedMcpHost};
use orbit_registry::hosts::{HostEntry, TaskPrefixTable};
use orbit_types::tool::ToolSessionContext;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::scripted_destination::{
    OWNER_MACHINE, REPLICA_MACHINE, ScriptedProbe, ScriptedToolResult, destination, workspace,
};

#[test]
fn workspace_discovery_redacts_destination_envelopes() {
    use orbit_mcp::{HostFacts, execute_discovery_tool, execute_federated_workspace_discovery};
    use orbit_types::workspace::{WorkspaceCheckout, WorkspaceRegistry};

    let mut legacy = workspace("ws_orbit", Some(OWNER_MACHINE));
    legacy.git_remote = Some("https://operator:fixture-secret@github.com/example/orbit.git".into());
    let mut local_remote = workspace("ws_local_remote", Some(OWNER_MACHINE));
    local_remote.git_remote = Some("/Users/operator/private-repo".into());
    let absent = workspace("ws_no_remote", None);
    let registry = WorkspaceRegistry {
        workspaces: vec![legacy.clone(), local_remote.clone(), absent.clone()],
        checkouts: ["ws_orbit", "ws_local_remote", "ws_no_remote"]
            .into_iter()
            .map(|id| WorkspaceCheckout::owner(id.into(), "/repo".into(), "/repo/.orbit".into()))
            .collect(),
        ..Default::default()
    };
    let facts = HostFacts {
        machine_id: OWNER_MACHINE.into(),
        ..Default::default()
    };
    let mut expected = json!([legacy, local_remote, absent]);
    expected[0]["git_remote"] = json!("https://***@github.com/example/orbit.git");
    expected[1]["git_remote"] = json!("<local-path>");
    let rows = orbit_registry::workspace_registry::workspace_list_rows(
        &registry,
        orbit_registry::workspace_registry::WorkspaceListSelection::LocallyBound,
    );
    let local = execute_discovery_tool("orbit.workspace.list", &rows, &facts).unwrap();
    let destination_envelope = execute_federated_workspace_discovery(&rows, &facts);
    assert_eq!(local["workspaces"], expected);
    assert_eq!(destination_envelope["workspaces"], expected);

    assert!(
        registry.workspaces[0]
            .git_remote
            .as_deref()
            .unwrap()
            .contains("fixture-secret"),
        "projection must not mutate stored values"
    );
}

#[test]
fn workspace_discovery_redacts_older_peer_descriptors() {
    let mut legacy = workspace("ws_orbit", Some(OWNER_MACHINE));
    legacy.git_remote = Some("https://operator:fixture-secret@github.com/example/orbit.git".into());
    let mut local_remote = workspace("ws_local_remote", Some(OWNER_MACHINE));
    local_remote.git_remote = Some("/Users/operator/private-repo".into());
    let absent = workspace("ws_no_remote", None);
    let mut expected = json!([legacy, local_remote, absent]);
    expected[0]["git_remote"] = json!("https://***@github.com/example/orbit.git");
    expected[1]["git_remote"] = json!("<local-path>");
    // An older peer sends its unredacted Workspace. The accepting mux must
    // sanitize it independently rather than trusting the destination version.
    let probe = ScriptedProbe::new().answering(
        OWNER_MACHINE,
        DestinationSnapshot {
            machine_id: OWNER_MACHINE.into(),
            workspaces: vec![legacy, local_remote, absent],
            crews: Default::default(),
            host: Default::default(),
        },
    );
    let mux = FederatedMcpHost::new(
        vec![destination("orbit-owner", OWNER_MACHINE)],
        Arc::new(probe),
    );
    let listed = mux
        .call_tool(
            "orbit.workspace.list",
            json!({}),
            ToolSessionContext::default(),
        )
        .unwrap();
    let rows = listed["workspaces"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for expected in expected.as_array().unwrap() {
        let actual = rows.iter().find(|row| row["id"] == expected["id"]).unwrap();
        let mut workspace_fields = actual.as_object().unwrap().clone();
        for key in [
            "selector",
            "machine_name",
            "machine_id",
            "reachability",
            "checkout_health",
            "capabilities",
        ] {
            workspace_fields.remove(key);
        }
        assert_eq!(Value::Object(workspace_fields), *expected);
    }
}

#[test]
fn federated_workspace_and_workspaceless_notice_list_refuse_unknown_fields() {
    let probe = ScriptedProbe::new();
    let log = probe.call_log();
    let mux = FederatedMcpHost::new(
        vec![destination("orbit-owner", OWNER_MACHINE)],
        Arc::new(probe),
    );

    let ws_err = mux
        .call_tool(
            "orbit.workspace.list",
            json!({ "bogus_field": 1 }),
            ToolSessionContext::default(),
        )
        .expect_err("unknown field on federated workspace list must be refused");
    assert!(
        matches!(ws_err, OrbitError::InvalidInput(_))
            && ws_err.to_string().contains("unknown field 'bogus_field'"),
        "{ws_err:?}"
    );

    let notice_err = mux
        .call_tool(
            "orbit.notice.list",
            json!({ "bogus_field": 1 }),
            ToolSessionContext::default(),
        )
        .expect_err("unknown field on workspace-less federated notice list must be refused");
    assert!(
        matches!(notice_err, OrbitError::InvalidInput(_))
            && notice_err
                .to_string()
                .contains("unknown field 'bogus_field'"),
        "{notice_err:?}"
    );
    assert!(
        log.calls().is_empty(),
        "unknown-field refusal must happen before fanning out to owners: {:?}",
        log.calls()
    );
}

#[test]
fn workspace_list_accepts_model_attribution_key() {
    use orbit_mcp::workspace_list_includes_crews;

    // The direct gate shared by `list_workspaces` and
    // `list_federated_workspaces`: `model` is allowed and does not change
    // the crews decision.
    assert!(!workspace_list_includes_crews(&json!({})).unwrap());
    assert!(
        !workspace_list_includes_crews(&json!({ "model": "claude" })).unwrap(),
        "`model` must be accepted and ignored on the direct gate"
    );
    assert!(workspace_list_includes_crews(&json!({ "include": ["crews"] })).unwrap());
    assert!(
        workspace_list_includes_crews(&json!({ "include": ["crews"], "model": "claude" })).unwrap(),
        "`model` must not change the crews decision"
    );
    let direct_err = workspace_list_includes_crews(&json!({ "bogus_field": 1 }))
        .expect_err("an undeclared field is still refused on the direct gate");
    assert!(
        matches!(direct_err, OrbitError::InvalidInput(_))
            && direct_err
                .to_string()
                .contains("unknown field 'bogus_field'"),
        "{direct_err:?}"
    );

    // The federated route answers the same listing with and without `model`.
    let probe = ScriptedProbe::new().answering(
        OWNER_MACHINE,
        DestinationSnapshot {
            machine_id: OWNER_MACHINE.into(),
            workspaces: vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
            crews: Default::default(),
            host: Default::default(),
        },
    );
    let mux = FederatedMcpHost::new(
        vec![destination("orbit-owner", OWNER_MACHINE)],
        Arc::new(probe),
    );
    let plain = mux
        .call_tool(
            "orbit.workspace.list",
            json!({}),
            ToolSessionContext::default(),
        )
        .unwrap();
    let with_model = mux
        .call_tool(
            "orbit.workspace.list",
            json!({ "model": "claude" }),
            ToolSessionContext::default(),
        )
        .unwrap();
    assert_eq!(
        plain, with_model,
        "`model` must not change the federated listing"
    );
    let plain_crews = mux
        .call_tool(
            "orbit.workspace.list",
            json!({ "include": ["crews"] }),
            ToolSessionContext::default(),
        )
        .unwrap();
    let model_crews = mux
        .call_tool(
            "orbit.workspace.list",
            json!({ "include": ["crews"], "model": "claude" }),
            ToolSessionContext::default(),
        )
        .unwrap();
    assert_eq!(
        plain_crews, model_crews,
        "`model` must not change the federated crews listing"
    );
    let federated_err = mux
        .call_tool(
            "orbit.workspace.list",
            json!({ "bogus_field": 1 }),
            ToolSessionContext::default(),
        )
        .expect_err("an undeclared field is still refused on the federated route");
    assert!(
        matches!(federated_err, OrbitError::InvalidInput(_))
            && federated_err
                .to_string()
                .contains("unknown field 'bogus_field'"),
        "{federated_err:?}"
    );
}

#[test]
fn taskless_act_raise_preserves_ambient_owner_and_routes_replica_without_selector() {
    let probe = ScriptedProbe::new()
        .answering(
            OWNER_MACHINE,
            DestinationSnapshot {
                machine_id: OWNER_MACHINE.into(),
                workspaces: vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
                crews: Default::default(),
                host: Default::default(),
            },
        )
        .answering(
            REPLICA_MACHINE,
            DestinationSnapshot {
                machine_id: REPLICA_MACHINE.into(),
                workspaces: vec![workspace("ws_orbit", Some(OWNER_MACHINE))],
                crews: Default::default(),
                host: Default::default(),
            },
        );
    let log = probe.call_log();
    let mux = FederatedMcpHost::new(
        vec![
            destination("owner", OWNER_MACHINE),
            destination("replica", REPLICA_MACHINE),
        ],
        Arc::new(probe),
    );
    let input = json!({
        "action": "raise",
        "options": [{
            "label": "Post", "consequence": "Posted",
            "acts": [{
                "kind": "orbit", "tool": "orbit.notice.post", "input": {}, "reason": "Notice"
            }]
        }]
    });
    for machine in [REPLICA_MACHINE, OWNER_MACHINE] {
        mux.call_tool(
            "orbit.decision",
            input.clone(),
            ToolSessionContext {
                workspace: Some(format!("{machine}/ws_orbit")),
                ..ToolSessionContext::default()
            },
        )
        .unwrap();
    }
    let calls = log.calls();
    assert_eq!(calls[0].0, REPLICA_MACHINE);
    assert!(calls[0].2.get("workspace").is_none());
    assert_eq!(calls[1].0, OWNER_MACHINE);
    assert_eq!(calls[1].2["workspace"], "ws_orbit");
    let mut explicit = input;
    explicit["workspace"] = json!(format!("{REPLICA_MACHINE}/ws_orbit"));
    mux.call_tool("orbit.decision", explicit, ToolSessionContext::default())
        .unwrap();
    assert_eq!(log.calls()[2].2["workspace"], "ws_orbit");
}

#[test]
fn decision_raise_routes_by_act_task_prefix_and_by_explicit_host() {
    use orbit_mcp::federated::AttentionFanout;
    use orbit_registry::hosts::{HostEntry, TaskPrefixTable};
    use std::collections::BTreeMap;

    const LOCAL: &str = "hm_local";
    let probe = ScriptedProbe::new()
        .answering(
            LOCAL,
            DestinationSnapshot {
                machine_id: LOCAL.into(),
                workspaces: vec![workspace("ws_local", Some(LOCAL))],
                crews: Default::default(),
                host: Default::default(),
            },
        )
        .answering(
            OWNER_MACHINE,
            DestinationSnapshot {
                machine_id: OWNER_MACHINE.into(),
                workspaces: vec![workspace("ws_owner", Some(OWNER_MACHINE))],
                crews: Default::default(),
                host: Default::default(),
            },
        );
    let log = probe.call_log();
    let prefixes = TaskPrefixTable::new(
        Some("LOC".into()),
        vec![HostEntry {
            name: "mars".into(),
            ssh: "operator@mars".into(),
            machine_id: OWNER_MACHINE.into(),
            task_prefix: "MRS".into(),
            host_os: None,
            offline: None,
        }],
    );
    let mux = FederatedMcpHost::new(
        vec![
            Destination::local(LOCAL, "earth"),
            destination("operator@mars", OWNER_MACHINE),
        ],
        Arc::new(probe),
    )
    .with_task_prefix_routing(prefixes)
    .with_attention_fanout(AttentionFanout {
        host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "mars".to_string())]),
        ..AttentionFanout::default()
    });

    // 1. No `workspace`, no `task_id`: an `orbit` act targeting `MRS-42` routes to `mars`.
    mux.call_tool(
        "orbit.decision",
        json!({
            "action": "raise",
            "model": "claude",
            "question": "Reject MRS-42?",
            "options": [{
                "label": "Reject MRS-42",
                "consequence": "Task is rejected.",
                "acts": [{
                    "kind": "orbit",
                    "tool": "orbit.task.update",
                    "input": { "id": "MRS-42", "status": "rejected" },
                    "reason": "Superseded."
                }]
            }]
        }),
        ToolSessionContext::default(),
    )
    .unwrap();
    let calls = log.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, OWNER_MACHINE);
    assert!(
        calls[0].2.get("workspace").is_none(),
        "destination resolves task owner without a fabricated workspace selector: {:?}",
        calls[0].2
    );

    // 2. Explicit `host: "mars"` with no `workspace` and no task routes to `mars`.
    mux.call_tool(
        "orbit.decision",
        json!({
            "action": "raise",
            "host": "mars",
            "model": "claude",
            "question": "Post maintenance notice on mars?",
            "options": [{
                "label": "Post notice",
                "consequence": "Notice appears on mars.",
                "acts": [{
                    "kind": "orbit",
                    "tool": "orbit.notice.post",
                    "input": { "severity": "info", "summary": "Maintenance", "ttl": "1h" },
                    "reason": "Scheduled maintenance."
                }]
            }]
        }),
        ToolSessionContext {
            workspace: Some(format!("{LOCAL}/ws_local")),
            ..ToolSessionContext::default()
        },
    )
    .unwrap();
    let calls = log.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, OWNER_MACHINE);
    assert_eq!(calls[1].2["host"], OWNER_MACHINE);
    assert!(calls[1].2.get("workspace").is_none());

    // 3. Conflicting `host` and target task prefix fails before dispatch.
    let conflict = mux
        .call_tool(
            "orbit.decision",
            json!({
                "action": "raise",
                "host": "earth",
                "model": "claude",
                "question": "Reject MRS-42 on earth?",
                "options": [{
                    "label": "Reject",
                    "consequence": "Rejected.",
                    "acts": [{
                        "kind": "orbit",
                        "tool": "orbit.task.update",
                        "input": { "id": "MRS-42", "status": "rejected" },
                        "reason": "Superseded."
                    }]
                }]
            }),
            ToolSessionContext::default(),
        )
        .expect_err("conflicting host and task prefix must fail");
    assert!(
        matches!(conflict, OrbitError::InvalidInput(_)),
        "{conflict:?}"
    );
    assert_eq!(log.calls().len(), 2);

    let mux = mux.with_attention_fanout(AttentionFanout {
        host_names: BTreeMap::from([(LOCAL.to_string(), OWNER_MACHINE.to_uppercase())]),
        ..AttentionFanout::default()
    });
    let collision = mux
        .call_tool(
            "orbit.decision",
            json!({
                "action": "raise",
                "host": OWNER_MACHINE,
                "model": "claude",
                "question": "Post maintenance notice?",
                "options": [{
                    "label": "Post notice",
                    "consequence": "Notice appears on the selected host.",
                    "acts": [{
                        "kind": "orbit",
                        "tool": "orbit.notice.post",
                        "input": { "severity": "info", "summary": "Maintenance", "ttl": "1h" },
                        "reason": "Scheduled maintenance."
                    }]
                }]
            }),
            ToolSessionContext::default(),
        )
        .expect_err("the local alias and remote ID must not select a destination");
    assert_eq!(
        collision.wire_code(),
        "ambiguous_destination",
        "{collision}"
    );
    assert_eq!(log.calls().len(), 2, "ambiguity must precede delivery");
}

#[test]
fn decision_raise_rewrites_caller_local_host_alias_across_all_routes() {
    use orbit_mcp::federated::AttentionFanout;
    use orbit_registry::hosts::{HostEntry, TaskPrefixTable};
    use std::collections::BTreeMap;

    const LOCAL: &str = "hm_local";
    let make_mux = |with_prefixes: bool| {
        let probe = ScriptedProbe::new()
            .answering(
                LOCAL,
                DestinationSnapshot {
                    machine_id: LOCAL.into(),
                    workspaces: vec![workspace("ws_local", Some(LOCAL))],
                    crews: Default::default(),
                    host: Default::default(),
                },
            )
            .answering(
                OWNER_MACHINE,
                DestinationSnapshot {
                    machine_id: OWNER_MACHINE.into(),
                    workspaces: vec![workspace("ws_owner", Some(OWNER_MACHINE))],
                    crews: Default::default(),
                    host: Default::default(),
                },
            );
        let log = probe.call_log();
        let mut mux = FederatedMcpHost::new(
            vec![
                Destination::local(LOCAL, "earth"),
                destination("operator@mars-box", OWNER_MACHINE),
            ],
            Arc::new(probe),
        )
        .with_attention_fanout(AttentionFanout {
            host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "mars-alias".to_string())]),
            ..AttentionFanout::default()
        });
        if with_prefixes {
            mux = mux.with_task_prefix_routing(TaskPrefixTable::new(
                Some("LOC".into()),
                vec![HostEntry {
                    name: "mars-alias".into(),
                    ssh: "operator@mars-box".into(),
                    machine_id: OWNER_MACHINE.into(),
                    task_prefix: "MRS".into(),
                    host_os: None,
                    offline: None,
                }],
            ));
        }
        (mux, log)
    };

    let (mux, log) = make_mux(true);
    let notice_options = json!([{
        "label": "Post notice",
        "consequence": "Notice appears on mars.",
        "acts": [{
            "kind": "orbit",
            "tool": "orbit.notice.post",
            "input": { "kind": "info", "title": "Maintenance", "expires_in_hours": 1 },
            "reason": "Scheduled maintenance."
        }]
    }]);

    // 1. Host-only raise rewrites caller-local alias to destination machine_id.
    mux.call_tool(
        "orbit.decision",
        json!({
            "action": "raise",
            "host": "mars-alias",
            "model": "claude",
            "question": "Post maintenance notice on mars?",
            "options": notice_options,
        }),
        ToolSessionContext::default(),
    )
    .unwrap();

    // 2. Task-targeted raise with matching `host` alias rewrites `host` to machine_id.
    mux.call_tool(
        "orbit.decision",
        json!({
            "action": "raise",
            "host": "mars-alias",
            "task_id": "MRS-42",
            "model": "claude",
            "question": "Choose a path for MRS-42?",
            "options": [
                { "label": "Option A", "consequence": "Path A.", "recommended": true },
                { "label": "Option B", "consequence": "Path B.", "recommended": false },
            ],
        }),
        ToolSessionContext::default(),
    )
    .unwrap();

    // 3. Workspace-qualified raise with matching `host` alias rewrites `host` to machine_id.
    mux.call_tool(
        "orbit.decision",
        json!({
            "action": "raise",
            "host": "mars-alias",
            "workspace": format!("{OWNER_MACHINE}/ws_owner"),
            "task_id": "MRS-43",
            "model": "claude",
            "question": "Choose a path for MRS-43?",
            "options": [
                { "label": "Option A", "consequence": "Path A.", "recommended": true },
                { "label": "Option B", "consequence": "Path B.", "recommended": false },
            ],
        }),
        ToolSessionContext::default(),
    )
    .unwrap();

    let calls = log.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(calls[0].0, OWNER_MACHINE);
    assert_eq!(calls[0].2["host"], OWNER_MACHINE);
    assert!(calls[0].2.get("workspace").is_none());

    assert_eq!(calls[1].0, OWNER_MACHINE);
    assert_eq!(calls[1].2["host"], OWNER_MACHINE);
    assert_eq!(calls[1].2["task_id"], "MRS-42");
    assert!(calls[1].2.get("workspace").is_none());

    assert_eq!(calls[2].0, OWNER_MACHINE);
    assert_eq!(calls[2].2["host"], OWNER_MACHINE);
    assert_eq!(calls[2].2["workspace"], "ws_owner");
    assert_eq!(calls[2].2["task_id"], "MRS-43");

    // 4. Without task prefix routing, a task-targeted raise carrying `host` falls
    // through to host routing and still rewrites `host` to machine_id.
    let (mux_no_prefix, log_no_prefix) = make_mux(false);
    mux_no_prefix
        .call_tool(
            "orbit.decision",
            json!({
                "action": "raise",
                "host": "mars-alias",
                "task_id": "MRS-44",
                "model": "claude",
                "question": "Choose a path for MRS-44?",
                "options": [
                    { "label": "Option A", "consequence": "Path A.", "recommended": true },
                    { "label": "Option B", "consequence": "Path B.", "recommended": false },
                ],
            }),
            ToolSessionContext::default(),
        )
        .unwrap();
    let calls_no_prefix = log_no_prefix.calls();
    assert_eq!(calls_no_prefix.len(), 1, "{calls_no_prefix:?}");
    assert_eq!(calls_no_prefix[0].0, OWNER_MACHINE);
    assert_eq!(calls_no_prefix[0].2["host"], OWNER_MACHINE);
    assert_eq!(calls_no_prefix[0].2["task_id"], "MRS-44");
}

#[test]
fn in_process_route_checks_both_schema_forms_and_tool_spellings() {
    use orbit_mcp::federated::{DestinationProbe, InProcessDestinationProbe};
    use orbit_types::tool::{McpToolDefinition, McpToolScope, ToolSchema};
    struct SchemaHost(bool);
    impl McpHost for SchemaHost {
        fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError> {
            Ok(vec![
                McpToolDefinition::new(
                    ToolSchema {
                        name: "example.tool".into(),
                        description: "example".into(),
                        parameters: vec![],
                        builtin: false,
                        additional_properties: None,
                    },
                    McpToolScope::Global,
                )
                .with_input_schema(Some(
                    json!({"type":"object", "properties":{"custom":{"type":"string"}}}),
                )),
            ])
        }
        fn dynamic_mcp_tool_definitions(
            &self,
        ) -> Result<Option<Arc<Vec<McpToolDefinition>>>, OrbitError> {
            if self.0 {
                Ok(Some(Arc::new(self.list_mcp_tool_definitions()?)))
            } else {
                Ok(None)
            }
        }
        fn call_tool(&self, _: &str, _: Value, _: ToolSessionContext) -> Result<Value, OrbitError> {
            Ok(json!({"machine_id":"hm_local", "workspaces":[]}))
        }
    }
    for dynamic in [false, true] {
        let probe = InProcessDestinationProbe::new(
            Arc::new(SchemaHost(dynamic)),
            ToolSessionContext::default(),
        );
        let mut route = probe
            .open_route(&Destination::local("hm_local", "local"))
            .expect("open local route");
        for name in ["example.tool", "example_tool"] {
            assert!(
                route
                    .supports_tool_argument(name, "custom")
                    .expect("schema lookup")
            );
            assert!(
                !route
                    .supports_tool_argument(name, "missing")
                    .expect("schema lookup")
            );
        }
        assert!(
            !route
                .supports_tool_argument("example.other", "custom")
                .expect("schema lookup")
        );
    }
}

#[test]
fn federated_act_show_is_read_only_global_and_routes_by_host() {
    use orbit_mcp::federated::AttentionFanout;
    use std::collections::BTreeMap;

    const LOCAL: &str = "hm_local";
    let definitions = FederatedMcpHost::new(
        vec![Destination::local(LOCAL, "local-box")],
        Arc::new(ScriptedProbe::new()),
    )
    .list_mcp_tool_definitions()
    .expect("federated tool definitions");

    // Strictly read-only: no mutation tool such as orbit.act.update is exposed.
    assert!(
        definitions.iter().all(|def| {
            !def.schema.name.starts_with("orbit.act.")
                || def.schema.name == orbit_mcp::ACT_SHOW_TOOL
        }),
        "unexpected orbit.act.* tool advertised"
    );
    let act_show = definitions
        .iter()
        .find(|def| def.schema.name == orbit_mcp::ACT_SHOW_TOOL)
        .expect("federated orbit.act.show definition");
    assert_eq!(act_show.scope, orbit_types::tool::McpToolScope::Global);
    assert_eq!(
        act_show.annotations,
        Some(orbit_types::tool::McpToolAnnotations::READ_ONLY)
    );
    assert_eq!(
        act_show.rules.toolset,
        orbit_types::tool::McpToolset::TasksRead
    );
    assert_eq!(
        act_show
            .schema
            .parameters
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["host"]
    );

    let probe = ScriptedProbe::new()
        .answering(
            LOCAL,
            DestinationSnapshot {
                machine_id: LOCAL.into(),
                workspaces: vec![],
                crews: Default::default(),
                host: Default::default(),
            },
        )
        .answering(
            OWNER_MACHINE,
            DestinationSnapshot {
                machine_id: OWNER_MACHINE.into(),
                workspaces: vec![],
                crews: Default::default(),
                host: Default::default(),
            },
        );
    let log = probe.call_log();
    let mux = FederatedMcpHost::new(
        vec![
            Destination::local(LOCAL, "local-box"),
            destination("operator@mars-box", OWNER_MACHINE),
        ],
        Arc::new(probe),
    )
    .with_attention_fanout(AttentionFanout {
        host_names: BTreeMap::from([(OWNER_MACHINE.to_string(), "mars-box".to_string())]),
        ..AttentionFanout::default()
    });

    // Omitted `host` routes to the local destination.
    mux.call_tool(
        orbit_mcp::ACT_SHOW_TOOL,
        json!({}),
        ToolSessionContext::default(),
    )
    .expect("local act show");
    // Named `host` routes to the matching remote destination with `host` stripped.
    mux.call_tool(
        orbit_mcp::ACT_SHOW_TOOL,
        json!({ "host": "mars-box" }),
        ToolSessionContext::default(),
    )
    .expect("remote act show by name");
    // Machine ID `host` routes the same way.
    mux.call_tool(
        orbit_mcp::ACT_SHOW_TOOL,
        json!({ "host": OWNER_MACHINE }),
        ToolSessionContext::default(),
    )
    .expect("remote act show by id");

    let calls = log.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(calls[0].0, LOCAL);
    assert_eq!(calls[0].1, orbit_mcp::ACT_SHOW_TOOL);
    assert_eq!(calls[0].2, json!({}));
    assert_eq!(calls[1].0, OWNER_MACHINE);
    assert_eq!(calls[1].1, orbit_mcp::ACT_SHOW_TOOL);
    assert_eq!(calls[1].2, json!({}));
    assert_eq!(calls[2].0, OWNER_MACHINE);
    assert_eq!(calls[2].1, orbit_mcp::ACT_SHOW_TOOL);
    assert_eq!(calls[2].2, json!({}));

    // Invalid inputs and unknown hosts fail closed before reaching any destination.
    assert!(
        mux.call_tool(
            orbit_mcp::ACT_SHOW_TOOL,
            json!({ "host": "" }),
            ToolSessionContext::default(),
        )
        .is_err()
    );
    assert!(
        mux.call_tool(
            orbit_mcp::ACT_SHOW_TOOL,
            json!({ "host": 123 }),
            ToolSessionContext::default(),
        )
        .is_err()
    );
    assert!(
        mux.call_tool(
            orbit_mcp::ACT_SHOW_TOOL,
            json!({ "bogus": true }),
            ToolSessionContext::default(),
        )
        .is_err()
    );
    let unknown = mux
        .call_tool(
            orbit_mcp::ACT_SHOW_TOOL,
            json!({ "host": "missing-box" }),
            ToolSessionContext::default(),
        )
        .expect_err("unknown host refused");
    assert_eq!(
        unknown.host_registry_code(),
        Some(orbit_common::HostRegistryCode::UnknownHost)
    );
}
