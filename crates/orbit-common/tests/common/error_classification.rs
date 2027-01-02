//  `OrbitError` classes are decided where a native error is translated and
//  carried by the variant: an error that merely quotes the text of a class is
//  not in it, and a classified error reads exactly as its unclassified twin.

#[test]
fn denied_io_classifies_as_read_only_and_reads_as_io_error() {
    for denied in [
        io::Error::from(io::ErrorKind::PermissionDenied),
        io::Error::from(io::ErrorKind::ReadOnlyFilesystem),
    ] {
        let text = denied.to_string();
        let error = OrbitError::from(denied);
        assert!(error.is_readonly_or_access_failure(), "{error:?}");
        assert_eq!(error.storage_layer(), Some(StorageLayer::Io));
        assert_eq!(
            error.to_string(),
            OrbitError::Io(text).to_string(),
            "classification must not change the message"
        );
    }
    let missing = OrbitError::from(io::Error::from(io::ErrorKind::NotFound));
    assert!(!missing.is_readonly_or_access_failure(), "{missing:?}");
    assert_eq!(missing.storage_layer(), Some(StorageLayer::Io));
}

#[test]
fn quoted_denial_text_is_not_a_read_only_failure() {
    for quoted in [
        OrbitError::Execution("child stderr: open /data: permission denied".into()),
        OrbitError::Store("attempt to write a readonly database".into()),
        OrbitError::Io("Read-only file system (os error 30)".into()),
        OrbitError::Migration("permission denied".into()),
    ] {
        assert!(!quoted.is_readonly_or_access_failure(), "{quoted:?}");
    }
}

#[test]
fn storage_classification_keeps_each_layer_message() {
    for (layer, plain) in [
        (StorageLayer::Io, OrbitError::Io("denied".into())),
        (StorageLayer::Store, OrbitError::Store("denied".into())),
        (
            StorageLayer::Migration,
            OrbitError::Migration("denied".into()),
        ),
    ] {
        let classified = OrbitError::storage(layer, true, "denied");
        assert!(classified.is_readonly_or_access_failure());
        assert_eq!(classified.storage_layer(), Some(layer));
        assert_eq!(classified.to_string(), plain.to_string());
        let unclassified = OrbitError::storage(layer, false, "denied");
        assert!(!unclassified.is_readonly_or_access_failure());
        assert_eq!(unclassified.to_string(), plain.to_string());
    }
}

#[test]
fn every_task_pilot_refusal_code_classifies_as_expected() {
    use orbit_common::TaskPilotRefusalCode;
    use orbit_types::telemetry::AuditEventStatus;
    use orbit_types::telemetry::incident::FailureClass;
    use orbit_types::telemetry::incident::classify_failure;

    // Adding a variant stops the match below from compiling. Add the new code
    // to both the match and this list; the match cannot update the list itself.
    let codes = [
        TaskPilotRefusalCode::UnsupportedStatus,
        TaskPilotRefusalCode::HumanCrew,
        TaskPilotRefusalCode::AlreadyRunning,
        TaskPilotRefusalCode::DeliveryRunning,
        TaskPilotRefusalCode::ReplicaCheckout,
        TaskPilotRefusalCode::NoDiffTask,
    ];
    for code in codes {
        match code {
            TaskPilotRefusalCode::UnsupportedStatus
            | TaskPilotRefusalCode::HumanCrew
            | TaskPilotRefusalCode::AlreadyRunning
            | TaskPilotRefusalCode::DeliveryRunning
            | TaskPilotRefusalCode::ReplicaCheckout
            | TaskPilotRefusalCode::NoDiffTask => {}
        }
        // The audit row stores the rendered refusal, so classify that text.
        let rendered =
            OrbitError::task_pilot_refused(code, "task ORB-30519 was refused").to_string();
        assert_eq!(
            classify_failure(
                "orbit.task.repilot",
                AuditEventStatus::Failure,
                Some(&rendered)
            ),
            FailureClass::Expected,
            "a typed task-pilot refusal must classify as expected: {rendered}"
        );
    }
}

#[test]
fn timeout_is_the_variant_not_the_words() {
    let timeout = OrbitError::ExecutionTimeout {
        timeout_ms: 5,
        message: "git fetch timed out after 5ms".into(),
    };
    assert!(timeout.is_timeout());
    assert_eq!(
        timeout.to_string(),
        OrbitError::Execution("git fetch timed out after 5ms".into()).to_string()
    );
    assert!(
        OrbitError::ProcessTimeout {
            timeout_ms: 5,
            detail: "git".into()
        }
        .is_timeout()
    );
    assert!(!OrbitError::Execution("git fetch timed out after 5ms".into()).is_timeout());
}

#[test]
fn claim_refusal_reads_as_invalid_input() {
    let refused = OrbitError::claim_refused(ClaimRefusalKind::HandoffAlreadyLanded);
    assert_eq!(
        refused.claim_refusal(),
        Some(ClaimRefusalKind::HandoffAlreadyLanded)
    );
    assert_eq!(
        refused.to_string(),
        OrbitError::InvalidInput(ClaimRefusalKind::HandoffAlreadyLanded.message().into())
            .to_string()
    );
}

#[test]
fn quoted_refusal_wording_is_not_a_claim_refusal() {
    for kind in [
        ClaimRefusalKind::StaleClaim,
        ClaimRefusalKind::HandoffAlreadyLanded,
        ClaimRefusalKind::UnresolvedMergeIntent,
    ] {
        let quoted = OrbitError::InvalidInput(kind.message().to_string());
        assert_eq!(quoted.claim_refusal(), None, "{kind:?}");
    }
}

#[test]
fn absorbed_candidate_preserves_the_execution_display_and_wire_contract() {
    let candidate = orbit_common::CandidateAbsorbed {
        head: "candidate".into(),
        base_sha: "base-sha".into(),
        base_ref: "agent-main".into(),
        covering_commit: "covering-sha".into(),
    };
    let legacy = OrbitError::Execution("[candidate_absorbed] git_rebase: conflict recovery left 'candidate' on base 'base-sha' with no candidate commit; covering commit covering-sha on 'agent-main' already carries the candidate's change, so verified no-diff settlement completes the task".into());
    let typed = OrbitError::CandidateAbsorbed(Box::new(candidate));
    assert_eq!(
        typed.to_string(),
        legacy.to_string(),
        "persisted absorbed-candidate diagnostics are a compatibility contract"
    );
    assert_eq!(
        serde_json::to_string(&typed).unwrap(),
        serde_json::to_string(&legacy).unwrap(),
        "the error wire shape must remain Execution(string)"
    );
}

#[test]
fn private_vcs_failure_preserves_the_execution_display_and_wire_contract() {
    let message = "completion_observation_unavailable: execution failed: private automation VCS \
                   pr.status failed: HTTP 502";
    let typed = OrbitError::PrivateVcs(Box::new(orbit_common::PrivateVcsFailure {
        operation: "pr.status".into(),
        class: orbit_common::PrivateVcsFailureClass::CompletionObservationUnavailable,
        message: message.into(),
        read_throttle: None,
    }));
    let legacy = OrbitError::Execution(message.into());
    assert_eq!(
        typed.to_string(),
        legacy.to_string(),
        "operators and final recovery evidence read the unchanged message"
    );
    assert_eq!(
        serde_json::to_string(&typed).unwrap(),
        serde_json::to_string(&legacy).unwrap(),
        "the error wire shape must remain Execution(string)"
    );
    assert!(legacy.private_vcs_failure().is_none());
}

#[test]
fn preserved_json_rpc_refusal_classifies_as_owner_route_unavailable() {
    use orbit_types::workflow::StepFailureCode;

    for rpc_code in [orbit_common::JSON_RPC_INVALID_PARAMS_CODE, -32601, -32000] {
        let rpc_error = json!({
            "code": rpc_code,
            "message": "legacy owner rejection",
        });
        let preserved =
            OrbitError::json_rpc_refusal("owner-machine", "orbit.drain.claim.bind", &rpc_error);
        assert!(preserved.is_json_rpc_refusal());
        let step_code = preserved
            .step_failure_code()
            .expect("preserved refusal must yield a step failure code");
        assert_eq!(
            step_code,
            StepFailureCode::OwnerRouteUnavailable,
            "preserved JSON-RPC refusal with code {rpc_code} must classify as owner-route unavailable"
        );
        assert!(step_code.is_owner_route_unavailable());
    }

    for wire_code in ["invalid_input", "not_found", "custom_tool_code"] {
        let ordinary = OrbitError::RemoteTool {
            code: orbit_common::RemoteToolCode::from(wire_code),
            message: "tool failed".to_string(),
            payload: json!({
                "code": wire_code,
                "message": "tool failed",
            }),
        };
        assert!(!ordinary.is_json_rpc_refusal());
        let step_code = ordinary
            .step_failure_code()
            .expect("remote tool error must yield a step failure code");
        assert_eq!(
            step_code,
            StepFailureCode::parse(wire_code),
            "ordinary remote tool answer must contribute its wire code verbatim"
        );
        assert!(!step_code.is_owner_route_unavailable());
    }
}

/// The blocked-note essay the owner quoted: one line names the spec change
/// and one next step, and the three remedy spellings stay in the detail.
/// The stored error's Display text is not rewritten.
#[test]
fn source_repair_reader_line_names_one_next_step_and_keeps_the_diagnostic() {
    let essay = "source repair refused: the task specification changed after its run published \
         pull request #9722, so that candidate no longer implements this task. Nothing was \
         changed. The requeue resumes the pull request its run published once it is open at \
         the recorded head with every required check passed: requeue again when they pass. \
         If the pull request already merged, settle the task with `orbit task settle-merged`. \
         Otherwise, discard the candidate with `orbit task update ORB-1 --status backlog \
         --discard-candidate` on the operator CLI (orbit.task.update MCP does not accept \
         `discard_candidate`), or requeue the blocked task with the discard option (the \
         dashboard's requeue, or `orbit task requeue ORB-1 --discard-candidate`), to close \
         it and let the next run implement fresh.";
    let stored = OrbitError::InvalidInput(essay.to_string());
    let stored_text = stored.to_string();
    assert!(
        stored_text.contains("source repair refused: "),
        "stored text keeps the prefix: {stored_text}"
    );
    assert!(
        stored_text.contains("--discard-candidate") && stored_text.contains("settle-merged"),
        "stored text keeps the remedy spellings: {stored_text}"
    );
    assert_eq!(stored.wire_code(), "invalid_input");

    let shown = orbit_common::source_repair_reader_text(essay)
        .expect("a source-repair refusal has a reader line");
    assert_eq!(
        shown.line,
        "source repair refused: the spec changed after PR #9722 was published. Discard the candidate to rerun fresh."
    );
    assert!(
        !shown.line.contains('\n'),
        "reader line is one line: {}",
        shown.line
    );
    assert_eq!(shown.detail, essay);
    assert!(shown.detail.contains("settle-merged"), "{}", shown.detail);
    assert!(
        shown.detail.contains("--discard-candidate"),
        "{}",
        shown.detail
    );
    assert!(shown.detail.contains("dashboard"), "{}", shown.detail);

    let checks = "source repair refused: required checks failed on the recorded head: Check. \
         Nothing was changed. The requeue resumes the pull request once every required check \
         passed: requeue again when they pass. If the pull request already merged, settle the \
         task with `orbit task settle-merged`. Otherwise, discard the candidate.";
    let checks_line = orbit_common::source_repair_reader_text(checks).expect("checks refusal");
    assert_eq!(
        checks_line.line,
        "source repair refused: required checks failed on the recorded head: Check. Requeue when the required checks pass."
    );
    assert!(
        checks_line.detail.contains("settle-merged"),
        "{}",
        checks_line.detail
    );

    let running = "job validation failed: source repair refused: delivery `jrun-1` is still \
         running, so it cannot be repaired. Cancel it with `orbit run cancel jrun-1 --confirm`. \
         Nothing was changed. To discard the candidate with `orbit task update T --status \
         backlog --discard-candidate`.";
    let running_line = orbit_common::source_repair_reader_text(running).expect("running refusal");
    assert_eq!(
        running_line.line,
        "source repair refused: delivery `jrun-1` is still running, so it cannot be repaired. Cancel it with `orbit run cancel jrun-1 --confirm`."
    );
    assert!(
        running_line.detail.contains("--discard-candidate"),
        "{}",
        running_line.detail
    );

    let short =
        OrbitError::JobValidation("source repair refused: source checkpoints missing".into());
    let short_text = short.to_string();
    let short_line = short
        .source_repair_reader_text()
        .expect("short refusal still renders one line");
    assert_eq!(
        short_line.line,
        "source repair refused: source checkpoints missing. Inspect the source again before retrying."
    );
    assert_eq!(short_line.detail, short_text);
    assert!(
        short_text.contains("source repair refused: "),
        "{short_text}"
    );

    assert!(
        orbit_common::source_repair_reader_text("published candidate refused: binding changed")
            .is_none()
    );
    assert!(
        orbit_common::source_repair_reader_text("invalid input: the task specification changed")
            .is_none()
    );
}

/// The next step follows the cause it names. A discard the operator already
/// made is not offered again, and a closed pull request is not told to requeue
/// on checks alone: the requeue resumes only an open pull request.
#[test]
fn source_repair_reader_next_step_follows_the_cause_it_names() {
    let discarded = "source repair refused: an operator discarded this run's candidate. Nothing was \
         changed. To discard the candidate with `orbit task update T --status backlog \
         --discard-candidate`.";
    let shown = orbit_common::source_repair_reader_text(discarded).expect("refusal has a line");
    assert_eq!(
        shown.line,
        "source repair refused: an operator discarded this run's candidate. Inspect the source again before retrying."
    );
    assert_eq!(shown.detail, discarded);

    let closed = "source repair refused: pull request #12 is not open, or the forge cannot report its required checks";
    let shown = orbit_common::source_repair_reader_text(closed).expect("refusal has a line");
    assert_eq!(
        shown.line,
        "source repair refused: pull request #12 is not open, or the forge cannot report its required checks. Requeue when the pull request is open and its required checks pass."
    );
}

/// A requeue cannot resume a conflicting pull request and a rework-field
/// submit is refused on a state that takes none: each line names the source
/// repair route that works, never a requeue that the conflict itself refuses.
#[test]
fn source_repair_reader_conflict_and_rework_lines_name_the_working_route() {
    let conflict = "invalid input: source repair refused: pull request #17 conflicts with its \
         base. Nothing was changed. A requeue cannot resume a conflicting pull request.";
    let shown = orbit_common::source_repair_reader_text(conflict).expect("conflict refusal");
    assert_eq!(
        shown.line,
        "source repair refused: pull request #17 conflicts with its base. Resolve the conflict with explicit source repair (inspect, then submit)."
    );

    let rework_conflict = "invalid input: source repair refused: pull request #17 conflicts with \
         its base. Nothing was changed. Resolve the conflict with explicit source repair on run \
         `jrun-1`: `orbit.run` action `resume` with `source_repair` action `inspect`, then \
         `submit` with `request_key`, `diagnosis`, `unmet_acceptance`, and `policy_digest`.";
    let shown =
        orbit_common::source_repair_reader_text(rework_conflict).expect("rework conflict refusal");
    assert_eq!(
        shown.line,
        "source repair refused: pull request #17 conflicts with its base. Resolve the conflict with explicit source repair (inspect, then submit with unmet_acceptance and policy_digest)."
    );

    let unavailable_conflict = "invalid input: source repair refused: pull request #17 conflicts \
         with its base. Nothing was changed. A requeue cannot resume a conflicting pull request, \
         and explicit source repair on run `jrun-1` is unavailable while this task is `blocked` \
         for a `success` run.";
    let shown = orbit_common::source_repair_reader_text(unavailable_conflict)
        .expect("unavailable conflict refusal");
    assert_eq!(
        shown.line,
        "source repair refused: pull request #17 conflicts with its base. Explicit source repair is unavailable in this state; discard the candidate to rerun fresh."
    );

    let rework = "job validation failed: source repair refused: publication rework fields do not \
         authorize this source state; resubmit without unmet_acceptance and policy_digest, which \
         apply only to a successful or kept inline publication";
    let shown = orbit_common::source_repair_reader_text(rework).expect("rework refusal");
    assert_eq!(
        shown.line,
        "source repair refused: publication rework fields do not authorize this source state. Resubmit without unmet_acceptance and policy_digest."
    );
    assert_eq!(shown.detail, rework);
}

/// A terminal record whose worker is not conclusively gone refuses with
/// "still running" and no cancel command (ORB-25168). Cancel reports already
/// terminal and does not stop that worker, so the line must not tell the
/// operator to cancel; discard is the route that can succeed.
#[test]
fn source_repair_reader_terminal_still_running_refusal_offers_discard_not_cancel() {
    let bare =
        "source repair refused: delivery `jrun-1` is still running, so it cannot be repaired";
    let shown = orbit_common::source_repair_reader_text(bare).expect("refusal has a line");
    assert_eq!(
        shown.line,
        "source repair refused: delivery `jrun-1` is still running, so it cannot be repaired. Discard the candidate to rerun fresh."
    );
    assert_eq!(shown.detail, bare);

    let wrapped = "job validation failed: source repair refused: delivery `jrun-1` is still \
         running, so it cannot be repaired. Nothing was changed. To discard the candidate with \
         `orbit task update T --status backlog --discard-candidate`.";
    let shown = orbit_common::source_repair_reader_text(wrapped).expect("wrapped refusal");
    assert_eq!(
        shown.line,
        "source repair refused: delivery `jrun-1` is still running, so it cannot be repaired. Discard the candidate to rerun fresh."
    );
    assert!(
        !shown.line.contains("Cancel"),
        "a terminal record cannot be cancelled: {}",
        shown.line
    );
    assert_eq!(shown.detail, wrapped);
}

#[test]
fn store_writable_open_owed_is_typed_and_reads_as_store_error() {
    let detail =
        "task registry '/tmp/the database is read-only/index.sqlite' requires a writable migration";
    let typed = OrbitError::StoreWritableOpenOwed(detail.into());
    let plain = OrbitError::Store(detail.into());

    assert!(typed.owes_writable_store_open());
    assert!(
        !plain.owes_writable_store_open(),
        "a Store error quoting the phrase must not classify as owing a writable open"
    );
    assert_eq!(typed.wire_code(), plain.wire_code());
    assert_eq!(typed.storage_layer(), plain.storage_layer());
    assert_eq!(typed.to_string(), plain.to_string());
    assert_eq!(
        serde_json::to_value(&typed).expect("serialize typed"),
        serde_json::to_value(&plain).expect("serialize plain"),
        "StoreWritableOpenOwed must serialize identically to Store"
    );
}

#[test]
fn pr_reader_status_only_reads_as_execution_error() {
    let typed = OrbitError::PrReaderStatusOnly;
    let plain = OrbitError::Execution("PR reader supports status only".into());

    assert_eq!(typed.wire_code(), plain.wire_code());
    assert_eq!(typed.to_string(), plain.to_string());
    assert_eq!(
        serde_json::to_value(&typed).expect("serialize typed"),
        serde_json::to_value(&plain).expect("serialize plain"),
        "PrReaderStatusOnly must serialize identically to Execution"
    );
}

#[test]
fn unknown_workspace_selector_is_typed_and_reads_as_invalid_input() {
    let selector = "unknown-example";
    let legacy_msg = format!(
        "unknown workspace selector '{selector}'; run `orbit workspace list` to see registered workspaces, then pass a registered workspace name, a logical workspace ID, or an absolute local checkout path"
    );
    let legacy = OrbitError::InvalidInput(legacy_msg.clone());
    let typed = OrbitError::unknown_workspace_selector(selector);

    let details = typed
        .unknown_workspace_selector_details()
        .expect("typed variant must expose structured selector details");
    assert_eq!(details.selector, selector);
    assert_eq!(details.bound, None);
    assert_eq!(typed.wire_code(), legacy.wire_code());
    assert_eq!(typed.wire_details(), legacy.wire_details());
    assert_eq!(typed.to_string(), legacy.to_string());
    assert_eq!(
        serde_json::to_value(&typed).expect("serialize typed"),
        serde_json::to_value(&legacy).expect("serialize legacy"),
        "UnknownWorkspaceSelector must serialize identically to InvalidInput"
    );

    let bound = typed.with_bound_workspace(
        "bound-example",
        orbit_common::BoundWorkspaceRemedy::OmitSelector,
    );
    let bound_details = bound
        .unknown_workspace_selector_details()
        .expect("bound guidance must preserve UnknownWorkspaceSelector identity");
    assert_eq!(bound_details.selector, selector);
    assert_eq!(
        bound_details
            .bound
            .as_ref()
            .map(|bound| bound.name.as_str()),
        Some("bound-example")
    );
    let legacy_bound = OrbitError::InvalidInput(format!(
        "{legacy_msg}; this session is bound to workspace 'bound-example'; omit `workspace`"
    ));
    assert_eq!(bound.wire_code(), legacy_bound.wire_code());
    assert_eq!(bound.to_string(), legacy_bound.to_string());
    assert_eq!(
        serde_json::to_value(&bound).expect("serialize bound"),
        serde_json::to_value(&legacy_bound).expect("serialize legacy bound")
    );

    // An ID-resolved tool ignores the binding when `workspace` is omitted, so
    // its remedy must name the bound workspace as the filter to pass.
    let pass_bound = OrbitError::unknown_workspace_selector(selector).with_bound_workspace(
        "bound-example",
        orbit_common::BoundWorkspaceRemedy::PassBoundSelector,
    );
    let legacy_pass_bound = OrbitError::InvalidInput(format!(
        "{legacy_msg}; this session is bound to workspace 'bound-example'; pass `workspace` as 'bound-example' to keep that filter, since omitting `workspace` looks the task up by its ID in whichever workspace owns it"
    ));
    assert_eq!(pass_bound.wire_code(), legacy_pass_bound.wire_code());
    assert_eq!(pass_bound.to_string(), legacy_pass_bound.to_string());
    assert_eq!(
        serde_json::to_value(&pass_bound).expect("serialize pass-bound"),
        serde_json::to_value(&legacy_pass_bound).expect("serialize legacy pass-bound")
    );

    for non_unknown in [
        OrbitError::InvalidInput(legacy_msg),
        OrbitError::InvalidInput(
            "ambiguous workspace selector 'ws_alpha'; it matches more than one registered workspace"
                .into(),
        ),
        OrbitError::InvalidInput(
            "workspace 'deleted-ws' (ws_deleted-ws) is invalid on this machine".into(),
        ),
        OrbitError::InvalidInput("`workspace` must be a string".into()),
    ] {
        assert!(
            non_unknown.unknown_workspace_selector_details().is_none(),
            "quoted or distinct InvalidInput must not classify as UnknownWorkspaceSelector: {non_unknown}"
        );
    }
}

#[test]
fn requeue_reason_required_keeps_invalid_input_wire_and_serde_contract() {
    let typed = OrbitError::RequeueReasonRequired;
    let legacy = OrbitError::InvalidInput(orbit_common::REQUEUE_REASON_REQUIRED_MESSAGE.into());

    assert_eq!(typed.wire_code(), legacy.wire_code());
    assert_eq!(typed.wire_details(), legacy.wire_details());
    assert_eq!(typed.to_string(), legacy.to_string());
    assert_eq!(
        serde_json::to_value(&typed).expect("serialize typed"),
        serde_json::to_value(&legacy).expect("serialize legacy"),
        "RequeueReasonRequired must serialize identically to InvalidInput"
    );
    assert!(matches!(
        orbit_common::security::redaction::redact_all_error(typed),
        OrbitError::RequeueReasonRequired
    ));
}

#[test]
fn inspection_crew_unavailable_keeps_invalid_input_wire_and_serde_contract() {
    let reason = "no crew in `workflow.medium_complexity_crews` can inspect";
    let typed = OrbitError::InspectionCrewUnavailable(reason.into());
    let legacy = OrbitError::InvalidInput(format!("inspection_crew_unavailable: {reason}"));

    assert_eq!(
        typed.to_string(),
        format!("invalid input: inspection_crew_unavailable: {reason}")
    );
    assert_eq!(typed.to_string(), legacy.to_string());
    assert_eq!(typed.wire_code(), legacy.wire_code());
    assert_eq!(typed.wire_details(), legacy.wire_details());
    assert_eq!(
        serde_json::to_value(&typed).expect("serialize typed"),
        serde_json::to_value(&legacy).expect("serialize legacy"),
        "InspectionCrewUnavailable must serialize identically to InvalidInput"
    );
    assert_eq!(
        typed.step_failure_code(),
        Some(orbit_types::workflow::StepFailureCode::InspectionCrewUnavailable)
    );
    assert_eq!(legacy.step_failure_code(), None);
    assert!(matches!(
        OrbitError::InspectionCrewUnavailable(reason.into()).with_message_suffix("; see logs"),
        OrbitError::InspectionCrewUnavailable(ref message) if message.ends_with("; see logs")
    ));
    assert!(matches!(
        orbit_common::security::redaction::redact_all_error(typed),
        OrbitError::InspectionCrewUnavailable(_)
    ));
}

/// A setup refused before admission reads on every surface as the failure it
/// wraps, and adds only the typed step code and the unreadable task.
#[test]
fn pre_admission_setup_failure_keeps_the_surface_of_the_error_it_wraps() {
    use orbit_common::{ArtifactPayloadFault, PreAdmissionSetupFailure};

    let cause = || OrbitError::TaskBundleCorrupt {
        task_id: "ORB-00001".into(),
        path: "/store/ORB-00001".into(),
        reason: "artifact manifest references missing file".into(),
        payload_fault: Some(ArtifactPayloadFault::Missing),
    };
    let refused = OrbitError::PreAdmissionSetupFailed(Box::new(PreAdmissionSetupFailure {
        error: cause(),
        unreadable_task_id: Some("ORB-00001".into()),
    }));
    assert_eq!(refused.to_string(), cause().to_string());
    assert_eq!(refused.wire_code(), cause().wire_code());
    assert_eq!(refused.wire_details(), cause().wire_details());
    assert_eq!(
        refused.step_failure_code(),
        Some(orbit_types::workflow::StepFailureCode::PreAdmissionSetupFailed)
    );

    let refused = orbit_common::security::redaction::redact_all_error(
        refused.with_message_suffix("; token sk-setupSECRETvalue0123456789abcd"),
    );
    assert!(!refused.to_string().contains("setupSECRETvalue"), "{refused}");
    assert_eq!(
        refused.artifact_payload_fault(),
        Some(ArtifactPayloadFault::Missing)
    );
}

/// The unknown-crew diagnostic redacts all three caller-shaped fields: the
/// crew name, the message and each suggestion. Each field carries a distinct
/// secret so dropping the redaction of any one field fails this test.
#[test]
fn unknown_crew_diagnostic_redacts_crew_message_and_suggestions() {
    let crew_secret = "sk-crewSECRETvalue0123456789abcd";
    let message_secret = "sk-messageSECRETvalue0987654321abcd";
    let suggestion_secret = "sk-suggestSECRETvalue1122334455abcd";
    let error = OrbitError::InvalidInputDiagnostic {
        message: format!("crew '{crew_secret}' is not defined in [crews.*]: {message_secret}"),
        did_you_mean: vec![format!("did you mean {suggestion_secret}?")],
        unknown_config_key: false,
        unknown_crew: Some(crew_secret.to_string()),
    };

    let redacted = orbit_common::security::redaction::redact_all_error(error);
    let OrbitError::InvalidInputDiagnostic {
        message,
        did_you_mean,
        unknown_config_key,
        unknown_crew,
    } = &redacted
    else {
        panic!("redaction must keep the InvalidInputDiagnostic variant: {redacted:?}");
    };
    assert!(!unknown_config_key);

    let crew = unknown_crew
        .as_deref()
        .expect("redaction must keep the unknown crew name, masked");
    assert!(!crew.contains(crew_secret), "crew name leaked: {crew}");
    assert!(!message.contains(message_secret), "message leaked: {message}");
    assert!(message.contains("is not defined"), "{message}");
    assert_eq!(did_you_mean.len(), 1);
    assert!(
        !did_you_mean[0].contains(suggestion_secret),
        "suggestion leaked: {}",
        did_you_mean[0]
    );
    assert!(did_you_mean[0].contains("did you mean"), "{}", did_you_mean[0]);

    let shown = redacted.to_string();
    for secret in [crew_secret, message_secret, suggestion_secret] {
        assert!(!shown.contains(secret), "display leaked {secret}: {shown}");
    }
    let wire = serde_json::to_string(&redacted).expect("serialize redacted error");
    for secret in [crew_secret, message_secret, suggestion_secret] {
        assert!(!wire.contains(secret), "wire shape leaked {secret}: {wire}");
    }
}

#[test]
fn resident_checkpoint_refused_keeps_invalid_input_wire_and_serde_contract() {
    use orbit_types::workflow::{ResidentCheckpointRefusalCode, ResidentCommentError};

    let raw_message = "resident_record_invalid: unsupported `decisions.p_wrong`: certain";
    let typed = OrbitError::resident_checkpoint_refused(
        ResidentCheckpointRefusalCode::ResidentRecordInvalid,
        Some("decisions.p_wrong".into()),
        raw_message,
    );
    let legacy = OrbitError::InvalidInput(raw_message.into());

    assert_eq!(typed.to_string(), format!("invalid input: {raw_message}"));
    assert_eq!(typed.to_string(), legacy.to_string());
    assert_eq!(typed.wire_code(), legacy.wire_code());
    assert_eq!(typed.wire_details(), legacy.wire_details());
    assert_eq!(
        serde_json::to_value(&typed).expect("serialize typed"),
        serde_json::to_value(&legacy).expect("serialize legacy"),
        "ResidentCheckpointRefused must serialize identically to InvalidInput"
    );

    let suffixed = OrbitError::resident_checkpoint_refused(
        ResidentCheckpointRefusalCode::ResidentCheckpointInvalid,
        Some("kind".into()),
        "checkpoint requires a resident.checkpoint record",
    )
    .with_message_suffix("; retry with kind resident.checkpoint");
    match suffixed {
        OrbitError::ResidentCheckpointRefused(refusal) => {
            assert_eq!(
                refusal.code,
                ResidentCheckpointRefusalCode::ResidentCheckpointInvalid
            );
            assert_eq!(refusal.field.as_deref(), Some("kind"));
            assert!(refusal.message.ends_with("; retry with kind resident.checkpoint"));
        }
        other => panic!("expected ResidentCheckpointRefused, got {other:?}"),
    }

    let secret_refusal = OrbitError::resident_checkpoint_refused(
        ResidentCheckpointRefusalCode::ResidentRecordRedactionRefused,
        None,
        "Bearer sk-secret-token-1234567890",
    );
    match orbit_common::security::redaction::redact_all_error(secret_refusal) {
        OrbitError::ResidentCheckpointRefused(refusal) => {
            assert_eq!(
                refusal.code,
                ResidentCheckpointRefusalCode::ResidentRecordRedactionRefused
            );
            assert!(!refusal.message.contains("sk-secret-token-1234567890"));
        }
        other => panic!("expected ResidentCheckpointRefused, got {other:?}"),
    }

    let comment_err = ResidentCommentError::Invalid {
        field: Some("notes".into()),
        message: "`notes` exceeds 600 characters".into(),
    };
    let converted = OrbitError::from(comment_err);
    match &converted {
        OrbitError::ResidentCheckpointRefused(refusal) => {
            assert_eq!(
                refusal.code,
                ResidentCheckpointRefusalCode::ResidentRecordInvalid
            );
            assert_eq!(refusal.field.as_deref(), Some("notes"));
            assert_eq!(
                refusal.message,
                "resident_record_invalid: `notes` exceeds 600 characters"
            );
        }
        other => panic!("expected ResidentCheckpointRefused, got {other:?}"),
    }
    assert_eq!(
        converted.to_string(),
        "invalid input: resident_record_invalid: `notes` exceeds 600 characters"
    );
}

#[test]
fn task_bundle_payload_fault_survives_rebuilds_and_stays_off_the_wire() {
    use orbit_common::ArtifactPayloadFault;
    use orbit_common::security::redaction::redact_all_error;

    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    for (fault, problem) in [
        (ArtifactPayloadFault::Missing, "references missing file"),
        (ArtifactPayloadFault::SizeMismatch, "size mismatch for"),
        (ArtifactPayloadFault::DigestMismatch, "sha256 mismatch for"),
    ] {
        let reason = format!("store error: artifact manifest {problem} /b/files/x");
        let corrupt = |reason: &str| OrbitError::TaskBundleCorrupt {
            task_id: "ORB-1".into(),
            path: "/b".into(),
            reason: reason.into(),
            payload_fault: Some(fault),
        };
        let error = corrupt(&reason);
        assert_eq!(
            error.to_string(),
            format!("task bundle corrupt for ORB-1 at /b: {reason}")
        );
        assert_eq!(error.wire_code(), "task_bundle_corrupt");
        assert_eq!(
            serde_json::to_string(&error).expect("serialize"),
            format!(
                r#"{{"TaskBundleCorrupt":{{"task_id":"ORB-1","path":"/b","reason":"{reason}"}}}}"#
            )
        );

        let rebuilt = redact_all_error(corrupt(&format!("{reason} {secret}")))
            .with_message_suffix("; restore it");
        let text = rebuilt.to_string();
        assert!(!text.contains(secret), "{text}");
        assert!(text.ends_with("; restore it"), "{text}");
        assert!(
            matches!(
                rebuilt,
                OrbitError::TaskBundleCorrupt { payload_fault, .. } if payload_fault == Some(fault)
            ),
            "{text}"
        );
    }
}

#[test]
fn storage_lock_busy_wire_code_and_lock_busy_messages() {
    use orbit_common::{LOCK_BUSY_ERROR_CODE, RemoteToolCode, is_lock_busy_message};

    for (layer, plain) in [
        (StorageLayer::Io, OrbitError::Io("busy".into())),
        (StorageLayer::Store, OrbitError::Store("busy".into())),
        (
            StorageLayer::Migration,
            OrbitError::Migration("busy".into()),
        ),
    ] {
        let busy = OrbitError::StorageLockBusy {
            layer,
            message: "busy".into(),
        };
        assert!(busy.is_lock_busy(), "{layer:?}");
        assert_eq!(busy.wire_code(), LOCK_BUSY_ERROR_CODE, "{layer:?}");
        assert_eq!(busy.to_string(), plain.to_string(), "{layer:?}");
        assert_eq!(
            serde_json::to_value(&busy).expect("serialize busy"),
            serde_json::to_value(&plain).expect("serialize plain"),
            "{layer:?}: StorageLockBusy must serialize identically to its layer"
        );
        let remote = OrbitError::RemoteTool {
            code: RemoteToolCode::from(busy.wire_code()),
            message: format!("owner: {busy}"),
            payload: json!({
                "code": busy.wire_code(),
                "message": busy.to_string(),
            }),
        };
        assert!(
            matches!(
                &remote,
                OrbitError::RemoteTool {
                    code: RemoteToolCode::LockBusy,
                    ..
                }
            ),
            "{remote:?}"
        );
        assert!(remote.is_lock_busy(), "{remote:?}");
    }

    assert!(is_lock_busy_message(
        "timed out after 500ms acquiring task commit boundary lock '/state/.lock'"
    ));
    assert!(is_lock_busy_message(
        "store error: timed out after 500ms acquiring task commit boundary lock '/state/.lock'"
    ));
    assert!(is_lock_busy_message(
        "store error: every one of the 16 database readers stayed busy for 5s; retry in a moment"
    ));
    assert!(!is_lock_busy_message(
        "timed out after 500ms waiting for subprocess"
    ));
    assert!(!is_lock_busy_message("store error: disk full"));
}

#[test]
fn mcp_error_message_rewrites_workspace_not_found_and_preserves_selector() {
    use orbit_common::{BoundWorkspaceRemedy, McpErrorSurface, NotFoundKind};

    let advertised = McpErrorSurface {
        workspace_list: true,
        ..McpErrorSurface::default()
    };
    let hidden = McpErrorSurface::default();

    let missing = OrbitError::not_found(NotFoundKind::Workspace, "ws_missing");
    let shown_advertised = missing.mcp_error_message_for_surface(advertised);
    assert_eq!(
        shown_advertised,
        "workspace not found: ws_missing; see `orbit_workspace_list {}` for registered workspaces"
    );
    assert!(!shown_advertised.contains("orbit workspace list"));

    let shown_hidden = missing.mcp_error_message_for_surface(hidden);
    assert_eq!(
        shown_hidden,
        "workspace not found: ws_missing; ask an operator to list registered workspaces"
    );
    assert!(!shown_hidden.contains("orbit workspace list"));

    let unbound = OrbitError::not_found(NotFoundKind::Workspace, "ws_unbound-data-dir");
    for surface in [advertised, hidden] {
        let message = unbound.mcp_error_message_for_surface(surface);
        assert!(message.contains("orbit workspace init"), "{message}");
        assert!(message.contains("--workspace"), "{message}");
        assert!(!message.contains("ws_unbound-data-dir"), "{message}");
    }

    let explicit = OrbitError::NotFound {
        kind: NotFoundKind::Workspace,
        id: "ws_missing".into(),
        guidance: Some("; custom guidance".into()),
    };
    assert_eq!(
        explicit.mcp_error_message_for_surface(advertised),
        "workspace not found: ws_missing; custom guidance"
    );

    let selector = "bad: run `orbit workspace list` now";
    let unknown = OrbitError::unknown_workspace_selector(selector);
    let rendered_advertised = unknown.mcp_error_message_for_surface(advertised);
    assert!(
        rendered_advertised.contains(&format!("unknown workspace selector '{selector}';")),
        "{rendered_advertised}"
    );
    assert!(
        rendered_advertised
            .contains("; call `orbit_workspace_list {}` to see registered workspaces"),
        "{rendered_advertised}"
    );

    let rendered_hidden = unknown.mcp_error_message_for_surface(hidden);
    assert!(
        rendered_hidden.contains(&format!("unknown workspace selector '{selector}';")),
        "{rendered_hidden}"
    );
    assert!(
        rendered_hidden.contains(
            "; ask an operator to list registered workspaces to see registered workspaces"
        ),
        "{rendered_hidden}"
    );

    let bound = OrbitError::unknown_workspace_selector(selector)
        .with_bound_workspace("bound-ws", BoundWorkspaceRemedy::OmitSelector);
    let rendered_bound = bound.mcp_error_message_for_surface(advertised);
    assert!(
        rendered_bound.contains(&format!("unknown workspace selector '{selector}';")),
        "{rendered_bound}"
    );
    assert!(
        rendered_bound.contains("call `orbit_workspace_list {}`"),
        "{rendered_bound}"
    );
    assert!(
        rendered_bound.contains("this session is bound to workspace 'bound-ws'; omit `workspace`"),
        "{rendered_bound}"
    );
}

#[test]
fn not_found_with_message_suffix_preserves_default_guidance() {
    use orbit_common::NotFoundKind;

    for (kind, id) in [
        (NotFoundKind::Task, "ORB-1"),
        (NotFoundKind::Friction, "F2026-10-1"),
        (NotFoundKind::Job, "job-1"),
        (NotFoundKind::JobRun, "jrun-1"),
        (NotFoundKind::JobRun, "ORB-1"),
        (NotFoundKind::Tool, "orbit.nope"),
        (NotFoundKind::Workspace, "ws_missing"),
    ] {
        let base = OrbitError::not_found(kind, id).to_string();
        let suffixed = OrbitError::not_found(kind, id)
            .with_message_suffix("; extra")
            .to_string();
        assert_eq!(suffixed, format!("{base}; extra"), "{kind:?} {id}");
    }

    let explicit = OrbitError::NotFound {
        kind: NotFoundKind::Task,
        id: "ORB-1".into(),
        guidance: Some("; custom".into()),
    }
    .with_message_suffix("; extra");
    assert_eq!(explicit.to_string(), "task not found: ORB-1; custom; extra");

    let artifact = OrbitError::not_found(NotFoundKind::Artifact, "art-1")
        .with_message_suffix("; extra");
    assert_eq!(
        artifact.to_string(),
        "task artifact not found: art-1; extra"
    );
}
