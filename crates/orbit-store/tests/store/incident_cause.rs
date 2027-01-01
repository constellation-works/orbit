//  Incident causes over fixture audit rows [ORB-15434]: one failure reported
//  at several surfaces shares a cause, distinct structured codes stay
//  distinct, and rows without structured evidence keep their own signature.

/// A tool surface is a dotted name; anything else is a `command subcommand`
/// pair, the shape direct CLI and job-run lifecycle rows record.
fn event(id: i64, row: &IncidentRow<'_>) -> AuditEvent {
    let (command, subcommand, tool) = if row.surface.contains('.') {
        ("tool", Some("run"), Some(row.surface))
    } else {
        let (command, subcommand) = row.surface.split_once(' ').unwrap();
        (command, Some(subcommand), None)
    };
    serde_json::from_value(serde_json::json!({
        "id": id, "execution_id": format!("execution-{id}"),
        "timestamp": DateTime::from_timestamp(1_780_000_000 + row.minute * 60, 0).unwrap(),
        "command": command, "subcommand": subcommand, "tool_name": tool,
        "target_type": null, "target_id": null, "role": row.role,
        "status": if row.denied { "denied" } else { "failure" },
        "exit_code": 1, "duration_ms": 1, "working_directory": ".",
        "arguments_json": null, "stdout_truncated": null, "stderr_truncated": null,
        "error_message": row.message, "host": null, "pid": 1, "session_id": null,
        "job_run_id": row.run, "activity_id": row.activity,
    }))
    .unwrap()
}

fn incidents(rows: &[IncidentRow<'_>]) -> Vec<FailureIncident> {
    let events: Vec<AuditEvent> = rows
        .iter()
        .enumerate()
        .map(|(id, row)| event(id as i64 + 1, row))
        .collect();
    let incidents = group_failure_incidents(&events);
    assert_eq!(
        incidents.len(),
        rows.len(),
        "each fixture row is its own incident, so causes are compared across incidents"
    );
    incidents
}

fn on<'a>(incidents: &'a [FailureIncident], run: &str) -> &'a FailureIncident {
    incidents
        .iter()
        .find(|incident| incident.run_ids == [run])
        .unwrap()
}

#[test]
fn one_action_failure_reported_at_two_surfaces_shares_a_cause() {
    let wrapped = format!(
        "action `outer_guard` failed: child run did not succeed: action `fixture_validate` failed: {VALIDATE_FAILURE}"
    );
    let direct = format!("execution failed: action `fixture_validate` failed: {VALIDATE_FAILURE}");
    let other = "execution failed: action `fixture_validate` failed: candidate checkout is missing";
    let denied = format!("action `fixture_validate` failed: {VALIDATE_FAILURE}");
    let rows = [
        IncidentRow {
            role: "admin",
            ..IncidentRow::new("fixture.wait", "run-wait", 0, &wrapped)
        },
        IncidentRow {
            role: "human",
            ..IncidentRow::new("job worker", "run-worker", 10, &direct)
        },
        IncidentRow::new("job worker", "run-other", 20, other),
        IncidentRow {
            denied: true,
            ..IncidentRow::new("job worker", "run-denied", 30, &denied)
        },
    ];
    let incidents = incidents(&rows);
    let (wait, worker) = (on(&incidents, "run-wait"), on(&incidents, "run-worker"));

    assert_ne!(wait.signature, worker.signature, "two signatures");
    assert_eq!(
        wait.cause, worker.cause,
        "the innermost action and the message after it are one cause, whichever surface and actor reported them"
    );
    assert_eq!(wait.cause.basis, CauseBasis::StepMessage);
    assert_eq!(wait.cause.label, "action `fixture_validate`");
    assert_ne!(
        on(&incidents, "run-other").cause.key,
        wait.cause.key,
        "the same action failing with another message is another cause"
    );
    assert_ne!(
        on(&incidents, "run-denied").cause.key,
        wait.cause.key,
        "a cause never spans failure classes"
    );
    assert_eq!(
        (wait.event_count, worker.event_count),
        (1, 1),
        "sharing a cause leaves each incident's own counts alone"
    );
}

#[test]
fn distinct_codes_under_one_step_are_distinct_causes() {
    let envelope = |code: &str| {
        format!(
            "step `fixture_implement`: subprocess declared status=\"failed\" despite exit 0: error.code={code}; error.message=handoff refused"
        )
    };
    let (alpha, beta) = (envelope("alpha_unavailable"), envelope("beta_rejected"));
    let red = |base: &str| {
        format!(
            "execution failed: action `fixture_validate` failed: execution failed: [base_red] {{\"base_sha\":\"{base}\",\"command\":\"make check\"}}"
        )
    };
    let (red_one, red_two) = (red("1111aaaa2222bbbb"), red("3333cccc4444dddd"));
    let rows = [
        IncidentRow::new("fixture.wait", "run-alpha-wait", 0, &alpha),
        IncidentRow::new("job worker", "run-alpha-worker", 10, &alpha),
        IncidentRow::new("job worker", "run-beta", 20, &beta),
        IncidentRow::new("job worker", "run-red-one", 30, &red_one),
        IncidentRow::new("fixture.wait", "run-red-two", 40, &red_two),
    ];
    let incidents = incidents(&rows);
    let alpha_cause = &on(&incidents, "run-alpha-wait").cause;

    assert_eq!(alpha_cause.basis, CauseBasis::StepCode);
    assert_eq!(
        alpha_cause.label,
        "step `fixture_implement` · error.code=alpha_unavailable"
    );
    assert_eq!(
        &on(&incidents, "run-alpha-worker").cause,
        alpha_cause,
        "one code under one step is one cause at every surface"
    );
    assert_ne!(
        on(&incidents, "run-beta").cause.key,
        alpha_cause.key,
        "documented rule: a different code under the same step is a separate cause"
    );
    let (one, two) = (
        &on(&incidents, "run-red-one").cause,
        &on(&incidents, "run-red-two").cause,
    );
    assert_eq!(
        one, two,
        "a bracketed code groups operands that differ only in detail"
    );
    assert_eq!(one.label, "action `fixture_validate` · [base_red]");
}

#[test]
fn a_code_without_a_step_groups_by_the_code() {
    let rows = [
        IncidentRow::new(
            "fixture.wait",
            "run-kind-wait",
            0,
            "[blocked_by_agent] kind=sandbox_refused\nThe host refuses user namespaces.",
        ),
        IncidentRow::new(
            "job worker",
            "run-kind-worker",
            10,
            "[blocked_by_agent] kind=sandbox_refused\nnamespace probe exited 1",
        ),
        IncidentRow::new(
            "job worker",
            "run-tag",
            20,
            "[blocked_by_agent] the agent stopped without a kind",
        ),
    ];
    let incidents = incidents(&rows);
    let wait = &on(&incidents, "run-kind-wait").cause;

    assert_eq!(wait.basis, CauseBasis::Code);
    assert_eq!(wait.label, "kind=sandbox_refused");
    assert_eq!(
        wait,
        &on(&incidents, "run-kind-worker").cause,
        "a `kind=` code outranks the bracketed tag and the prose that follows it"
    );
    let tag = &on(&incidents, "run-tag").cause;
    assert_eq!(
        (tag.basis, tag.label.as_str()),
        (CauseBasis::Code, "[blocked_by_agent]")
    );
}

#[test]
fn an_activity_column_names_the_step_when_the_message_does_not() {
    let rows = [
        IncidentRow {
            activity: Some("fixture_step"),
            ..IncidentRow::new("fixture.wait", "run-col-wait", 0, "disk quota exceeded")
        },
        IncidentRow {
            activity: Some("fixture_step"),
            ..IncidentRow::new("job worker", "run-col-worker", 10, "disk quota exceeded")
        },
        IncidentRow {
            message: None,
            activity: Some("fixture_step"),
            ..IncidentRow::new("job worker", "run-col-silent", 20, "")
        },
    ];
    let incidents = incidents(&rows);
    let wait = &on(&incidents, "run-col-wait").cause;

    assert_eq!(
        (wait.basis, wait.label.as_str()),
        (CauseBasis::StepMessage, "activity `fixture_step`")
    );
    assert_eq!(wait, &on(&incidents, "run-col-worker").cause);
    assert_eq!(
        on(&incidents, "run-col-silent").cause.basis,
        CauseBasis::Signature,
        "a step with no message is no more specific than the signature"
    );
}

#[test]
fn rows_without_structured_evidence_fall_back_to_their_signature() {
    let rows = [
        IncidentRow::new(
            "fixture.read",
            "run-plain-one",
            0,
            "database connection failed",
        ),
        IncidentRow::new(
            "job worker",
            "run-plain-two",
            10,
            "database connection failed",
        ),
        IncidentRow::new(
            "job worker",
            "run-log-level",
            20,
            "[error] the `fixture_validate` check failed with code -",
        ),
    ];
    let incidents = incidents(&rows);
    for incident in &incidents {
        assert_eq!(
            incident.cause.basis,
            CauseBasis::Signature,
            "{}: a log level, an unintroduced backtick name or an empty code is not structured evidence",
            incident.signature
        );
        assert_eq!(incident.cause.label, incident.surface);
    }
    assert_ne!(
        on(&incidents, "run-plain-one").cause.key,
        on(&incidents, "run-plain-two").cause.key,
        "the same prose at two surfaces is not merged without evidence"
    );
}

#[test]
fn cause_keys_are_stable_across_repeated_computation_and_input_order() {
    let message = format!("execution failed: action `fixture_validate` failed: {VALIDATE_FAILURE}");
    let rows = [
        IncidentRow::new("fixture.wait", "run-a", 0, &message),
        IncidentRow::new("job worker", "run-b", 10, &message),
        IncidentRow::new("job worker", "run-c", 20, "database connection failed"),
    ];
    let events: Vec<AuditEvent> = rows
        .iter()
        .enumerate()
        .map(|(id, row)| event(id as i64 + 1, row))
        .collect();
    let keys = |events: &[AuditEvent]| {
        let mut keys: Vec<(String, String)> = group_failure_incidents(events)
            .into_iter()
            .map(|incident| (incident.incident_id, incident.cause.key))
            .collect();
        keys.sort();
        keys
    };
    let first = keys(&events);
    assert_eq!(first, keys(&events), "a refresh over the same rows");
    let reversed: Vec<AuditEvent> = events.iter().rev().cloned().collect();
    assert_eq!(first, keys(&reversed), "the same rows in another order");
    assert!(
        first
            .iter()
            .all(|(_, key)| key.starts_with("cause-") && key.len() == 22)
    );
}

#[test]
fn cluster_root_uses_earliest_timestamp_then_id() {
    for tied in [false, true] {
        let early = IncidentRow {
            activity: Some("compile"),
            ..IncidentRow::new("job worker", "run-root", 1, "runner crashed")
        };
        let late = IncidentRow {
            activity: Some("guard"),
            ..IncidentRow::new(
                "job worker",
                "run-root",
                if tied { 1 } else { 2 },
                "runner crashed",
            )
        };
        let events = vec![event(1, &early), event(2, &late)];
        let forward = group_failure_incidents(&events);
        let reversed = group_failure_incidents(&events.into_iter().rev().collect::<Vec<_>>());
        assert_eq!(forward.len(), 1);
        assert_eq!(forward[0].activity_id.as_deref(), Some("compile"));
        assert_eq!(forward[0].activity_id, reversed[0].activity_id);
        assert_eq!(forward[0].message, reversed[0].message);
        assert_eq!(forward[0].cause, reversed[0].cause);
        assert_eq!(
            (
                forward[0].event_count,
                forward[0].root_event_count,
                forward[0].events.len()
            ),
            (2, 2, 2)
        );
        assert_eq!(forward[0].events, reversed[0].events);
    }
}

#[test]
fn incident_cause_role_letter_run_ids_share_one_incident_and_hyphenated_words_stay() {
    use orbit_types::telemetry::incident::normalize_message;

    let child = "task_pilot_already_running: task ORB-30519 is already held by pilot run \
                 jrun-20261129-2341-c1";
    let top = "task_pilot_already_running: task ORB-30519 is already held by pilot run \
               jrun-20261021-0100-t1";
    let normalized = normalize_message(child);
    assert_eq!(normalized, normalize_message(top));
    assert!(
        normalized.contains("<id>"),
        "a role-letter run id normalizes to <id>: {normalized}"
    );
    assert!(
        !normalized.contains("jrun-"),
        "the minted run id must not survive normalization: {normalized}"
    );
    assert_eq!(
        normalize_message("legacy run jrun-20260816-0634-8"),
        normalize_message("legacy run jrun-20260816-0634-9")
    );
    let two_roles = normalize_message("minted jrun-20261129-2341-c1-t2");
    assert!(
        two_roles.contains("jrun-20261129-2341-c1-t2"),
        "a second role-letter segment is not one id: {two_roles}"
    );
    assert!(!two_roles.contains("<id>"), "{two_roles}");

    let words = normalize_message("the well-known pre-commit check failed on a non-empty tree");
    assert!(words.contains("well-known"), "{words}");
    assert!(words.contains("pre-commit"), "{words}");
    assert!(words.contains("non-empty"), "{words}");
    assert!(!words.contains("<id>"), "{words}");

    let same_run = "run-shared";
    let child_row = IncidentRow::new("job worker", same_run, 0, child);
    let top_row = IncidentRow::new("job worker", same_run, 1, top);
    let grouped = group_failure_incidents(&[event(1, &child_row), event(2, &top_row)]);
    assert_eq!(
        grouped.len(),
        1,
        "the same failure citing two run ids is one incident"
    );
    assert_eq!(grouped[0].event_count, 2);
    assert!(grouped[0].signature.contains("<id>"));
    assert!(!grouped[0].signature.contains("jrun-"));

    // Far enough apart that a same-run cascade window cannot fold two signatures.
    let known = IncidentRow::new("job worker", same_run, 0, "the well-known adapter failed");
    let commit = IncidentRow::new("job worker", same_run, 3, "the pre-commit adapter failed");
    let distinct = group_failure_incidents(&[event(1, &known), event(2, &commit)]);
    assert_eq!(
        distinct.len(),
        2,
        "hyphenated words stay distinct signatures"
    );
    assert_ne!(distinct[0].signature, distinct[1].signature);
}

#[test]
fn target_levels_outside_the_cascade_window_keep_distinct_signatures() {
    use orbit_types::telemetry::incident::normalize_message;

    let v2 = "the current target does not support x86-64-v2";
    let v3 = "the current target does not support x86-64-v3";
    assert_eq!(normalize_message(v2), v2);
    assert_eq!(normalize_message(v3), v3);

    // Far enough apart that a same-run cascade window cannot fold two signatures.
    let same_run = "run-targets";
    let row_v2 = IncidentRow::new("job worker", same_run, 0, v2);
    let row_v3 = IncidentRow::new("job worker", same_run, 3, v3);
    let grouped = group_failure_incidents(&[event(1, &row_v2), event(2, &row_v3)]);
    assert_eq!(
        grouped.len(),
        2,
        "target levels on one source and run stay distinct incidents outside the cascade window"
    );
    let signatures: Vec<&str> = grouped
        .iter()
        .map(|incident| incident.signature.as_str())
        .collect();
    assert_ne!(signatures[0], signatures[1]);
    assert!(
        signatures
            .iter()
            .any(|signature| signature.contains("x86-64-v2")),
        "{signatures:?}"
    );
    assert!(
        signatures
            .iter()
            .any(|signature| signature.contains("x86-64-v3")),
        "{signatures:?}"
    );
}

#[test]
fn punctuated_pilot_refusals_collapse_minted_and_legacy_run_ids() {
    use orbit_types::telemetry::incident::normalize_message;

    // `OrbitError::TaskPilotRefused` renders `{code}: {message}`, and
    // `TaskPilotRefusal::PilotRunning` ends the cited run with a semicolon.
    fn refusal(run_id: &str) -> String {
        format!(
            "task_pilot_already_running: task ORB-30519 is already held by pilot run {run_id}; \
             wait for it to finish or cancel it"
        )
    }

    let child = refusal("jrun-20261129-2341-c1");
    let top = refusal("jrun-20261021-0100-t1");
    let normalized = normalize_message(&child);
    assert_eq!(normalized, normalize_message(&top));
    assert!(
        normalized.contains("<id>"),
        "a punctuated minted run id normalizes to <id>: {normalized}"
    );
    assert!(
        !normalized.contains("jrun-"),
        "the semicolon must not preserve the minted run id: {normalized}"
    );
    assert!(
        normalized.contains("wait for it to finish or cancel it"),
        "{normalized}"
    );

    let legacy_a = refusal("jrun-20260816-0634-8");
    let legacy_b = refusal("jrun-20260816-0634-9");
    let legacy = normalize_message(&legacy_a);
    assert_eq!(legacy, normalize_message(&legacy_b));
    assert!(legacy.contains("<id>"), "{legacy}");
    assert!(!legacy.contains("jrun-"), "{legacy}");

    let same_run = "run-shared";
    let child_row = IncidentRow::new("job worker", same_run, 0, &child);
    let top_row = IncidentRow::new("job worker", same_run, 1, &top);
    let grouped = group_failure_incidents(&[event(1, &child_row), event(2, &top_row)]);
    assert_eq!(
        grouped.len(),
        1,
        "two complete pilot refusals that differ only by the cited run are one signature"
    );
    assert!(grouped[0].signature.contains("<id>"));
    assert!(!grouped[0].signature.contains("jrun-"));
}
