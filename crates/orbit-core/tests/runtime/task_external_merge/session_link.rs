//! With `machine.delivery.agent_link` on, an identified agent session links a
//! hand-opened pull request while it is open, and the merge of that head
//! closes the task. The setting opens that one operation and nothing else,
//! and a session's link is never a review, a way past a hold or a replacement
//! for an operator's.

use orbit_common::governance::authorization::{GOVERNED_OPERATIONS, governed_tool};
use orbit_core::app::config::{ConfigScope, ConfigWriteInit};
use orbit_core::runtime::task_pr_forge::MergedPullRequest;
use orbit_types::task::{
    DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::McpTransport;

use super::manual_link::*;
use super::*;

crate::scenario_table!(
    session_link,
    a_session_links_only_with_the_setting_on_and_its_link_closes_the_task,
    only_the_operator_turns_the_setting_on,
    the_setting_opens_the_link_and_no_other_operator_operation,
    only_an_identified_session_of_its_own_is_admitted,
    a_session_link_never_replaces_an_operators,
    a_session_link_written_late_closes_nothing,
    a_session_link_stands_over_no_hold_decision_or_review,
    a_session_link_is_held_by_a_hold_rule_that_matches_its_diff
);

/// Turn the host setting on, in the file the owner host reads.
fn let_sessions_link(fx: &Fixture) {
    std::fs::write(
        fx.runtime.base().global_root().join("config.toml"),
        "[machine.delivery]\nagent_link = true\n",
    )
    .unwrap();
}

/// An agent's own session: `agent` authority, its agent and model named.
fn agent_session() -> ToolSessionContext {
    session(&[McpCapability::Agent])
}

fn agent_link(fx: &Fixture, task: &str, head: &str) -> Result<(), OrbitError> {
    let fields = link_fields(REVIEW_PR, head);
    session_update(fx, agent_session(), task, fields).map(|_| ())
}

/// A review task and its open pull request, not yet linked.
fn open_review_task(fx: &Fixture, title: &str) -> String {
    let task = fx.add_task(title, Review, &[]);
    open_pr(fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    task
}

/// Merge the pull request at the linked head, with its checks passing.
fn merge_linked(fx: &Fixture) {
    merge(fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(fx, REVIEW_PR, REVIEW_HEAD, |_| {});
}

/// Neither route settles `task`; the sweep records `code`, saying `why`.
fn assert_doubt(fx: &Fixture, task: &str, code: &str, why: &str, case: &str) {
    for route in Route::ALL {
        let reason = route.refusal(fx, task, case).unwrap_or_default();
        assert!(reason.contains(why), "{case}: {reason}");
    }
    let recorded = refusals(fx, task);
    let last = recorded.last().expect("the sweep records the refusal");
    assert_eq!(last["code"], code, "{case}: {last}");
}

fn a_session_links_only_with_the_setting_on_and_its_link_closes_the_task() {
    for route in Route::ALL {
        let fx = Fixture::new();
        let task = open_review_task(&fx, "Delivered by hand by a session");

        let refused = agent_link(&fx, &task, REVIEW_HEAD)
            .expect_err("with the setting off only the operator links");
        assert!(
            matches!(refused, OrbitError::CapabilityDenied(_)),
            "{refused}"
        );
        assert!(links(&fx, &task).is_empty());

        let_sessions_link(&fx);
        session_update(
            &fx,
            agent_session(),
            &task,
            json!({
                "delivery_pr": REVIEW_PR,
                "delivery_head": REVIEW_HEAD,
                "delivery_reading": "the second reading, in a task comment",
            }),
        )
        .expect("the setting lets an identified session link");
        let link = links(&fx, &task).pop().expect("one link");
        assert_eq!(link["authority"], "agent_session", "{link}");
        assert_eq!(link["head_sha"], REVIEW_HEAD, "{link}");
        assert_eq!(
            link["reading"], "the second reading, in a task comment",
            "{link}"
        );
        assert_eq!(
            link["session"],
            json!({
                "reported_agent": "claude",
                "reported_model": CAPTAIN_MODEL,
                "open_at_link": true,
            }),
            "{link}"
        );
        assert!(
            link_decisions(&fx).ends_with(&[AuditEventStatus::Success]),
            "the admission is on the audit trail"
        );

        merge_linked(&fx);
        assert_eq!(route.settle(&fx, &task).len(), 1, "{route:?}");
        fx.assert_done(&task, "closed on the session's link");
        fx.note_has(
            &task,
            &["#895", MERGE_COMMIT, REVIEW_HEAD, "agent session"],
            "the close records the head, the merge commit and the link",
        );
    }
}

fn only_the_operator_turns_the_setting_on() {
    let fx = Fixture::new();
    let set_from = |vars: &[(&'static str, &'static str)]| {
        let _env =
            orbit_common::test_env::scoped(vars.iter().map(|(name, value)| (*name, Some(*value))));
        let runtime = orbit_core::test_support::with_runtime_env(
            fx.runtime.clone(),
            orbit_common::Env::capture(),
        );
        orbit_core::app::config::set_key(
            &runtime,
            "machine.delivery.agent_link",
            &json!(true),
            ConfigScope::Global,
            ConfigWriteInit::Fresh,
        )
        .map(|_| ())
    };
    for vars in [
        [("CLAUDECODE", "1")],
        [("ORBIT_AGENT_NAME", "claude")],
        [("ORBIT_MANAGED_RUN_CONTEXT", "1")],
    ] {
        let refused = set_from(&vars).expect_err("an agent cannot admit itself");
        assert!(
            matches!(refused, OrbitError::CapabilityDenied(_)),
            "{vars:?}: {refused}"
        );
    }
    set_from(&[("ORBIT_OPERATOR", "1")]).expect("the operator turns it on");
    let task = open_review_task(&fx, "Turned on by the operator");
    agent_link(&fx, &task, REVIEW_HEAD).expect("and then a session links");
}

fn the_setting_opens_the_link_and_no_other_operator_operation() {
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Only the link opens");
    let_sessions_link(&fx);

    let linked_with = |field: &str, value: Value| {
        let mut fields = link_fields(REVIEW_PR, REVIEW_HEAD);
        fields[field] = value;
        session_update(&fx, agent_session(), &task, fields)
            .expect_err(field)
            .to_string()
    };
    // Another field the link records is refused beside it, as for an operator.
    for (field, value) in [
        ("description", json!("Rewritten beside the link")),
        ("acceptance_criteria", json!(["another criterion"])),
        ("job_run_id", json!("jrun-20990101-000000")),
    ] {
        let refused = linked_with(field, value);
        assert!(refused.contains("this update also sets"), "{refused}");
    }
    // A field with an operator floor of its own keeps that floor.
    let refused = linked_with("granted_tools", json!(["orbit.task.delete"]));
    assert!(refused.contains("orbit.task.grant_tools"), "{refused}");
    assert!(links(&fx, &task).is_empty(), "nothing was written");

    // Every other governed tool that takes `operator` alone stays refused.
    let mut refused_tools = Vec::new();
    for operation in GOVERNED_OPERATIONS {
        if operation.allowed != [McpCapability::Operator] || governed_tool(operation.id).is_none() {
            continue;
        }
        let refused = dispatch_tool(
            &fx.runtime,
            operation.id,
            json!({}),
            None,
            None,
            ToolEntryPoint::Mcp,
            agent_session(),
        )
        .map(|outcome| outcome.value)
        .expect_err(operation.id);
        match refused {
            OrbitError::CapabilityDenied(_) | OrbitError::PolicyDenied(_) => {
                refused_tools.push(operation.id)
            }
            // A catalog row that no tool of this name carries.
            other => assert!(
                other.to_string().contains("tool not found"),
                "{}: {other}",
                operation.id
            ),
        }
    }
    assert!(
        !refused_tools.is_empty(),
        "the catalog lists operator tools"
    );
}

fn only_an_identified_session_of_its_own_is_admitted() {
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Who the setting admits");
    let_sessions_link(&fx);
    let try_as = |session: ToolSessionContext, case: &str| {
        let fields = link_fields(REVIEW_PR, REVIEW_HEAD);
        let refused = session_update(&fx, session, &task, fields).expect_err(case);
        assert!(links(&fx, &task).is_empty(), "{case}: {refused}");
    };

    let mut unnamed = agent_session();
    unnamed.agent_session.model = None;
    try_as(unnamed, "a session that reports no model");
    try_as(session(&[]), "a session without agent authority");

    // A managed run's shell is a run, whatever its session claims.
    for vars in [
        [
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "jrun-20990101-000000"),
        ],
        [
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_TASK_ID", "ORB-00001"),
        ],
    ] {
        let _env =
            orbit_common::test_env::scoped(vars.iter().map(|(name, value)| (*name, Some(*value))));
        let runtime = orbit_core::test_support::with_runtime_env(
            fx.runtime.clone(),
            orbit_common::Env::capture(),
        );
        let mut fields = link_fields(REVIEW_PR, REVIEW_HEAD);
        fields["id"] = json!(task);
        dispatch_tool(
            &runtime,
            "orbit.task.update",
            fields,
            None,
            None,
            ToolEntryPoint::Mcp,
            agent_session(),
        )
        .map(|outcome| outcome.value)
        .expect_err("a managed run never links");
        assert!(links(&fx, &task).is_empty(), "{vars:?}");
    }

    // The host that owns the task decides, whatever the caller's says.
    let mut remote = agent_session();
    remote.transport = Some(McpTransport::SshMcp);
    remote.caller_machine_id = Some("machine-caller".into());
    std::fs::remove_file(fx.runtime.base().global_root().join("config.toml")).unwrap();
    try_as(remote.clone(), "the owner's setting is off");
    let_sessions_link(&fx);
    let fields = link_fields(REVIEW_PR, REVIEW_HEAD);
    session_update(&fx, remote, &task, fields).expect("the owner's setting admits it");
    let link = links(&fx, &task).pop().expect("one link");
    assert_eq!(
        link["session"]["caller_machine_id"], "machine-caller",
        "{link}"
    );
}

fn a_session_link_never_replaces_an_operators() {
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Who replaces whom");
    let_sessions_link(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("a session links");

    open_pr(&fx, REVIEW_PR, OTHER_HEAD, &fx.base);
    agent_link(&fx, &task, OTHER_HEAD).expect("a session replaces a session");
    link(&fx, &task, REVIEW_PR, OTHER_HEAD).expect("the operator replaces a session");
    let recorded = links(&fx, &task);
    assert_eq!(
        recorded.len(),
        3,
        "every link stays on record: {recorded:?}"
    );
    assert_eq!(recorded[1]["supersedes"]["head_sha"], REVIEW_HEAD);
    assert_eq!(recorded[2]["authority"], "operator_session");

    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    let refused = agent_link(&fx, &task, REVIEW_HEAD)
        .expect_err("a session never replaces an operator")
        .to_string();
    assert!(
        refused.contains("never replaces an operator's"),
        "{refused}"
    );
    assert_eq!(links(&fx, &task).len(), 3);
}

fn a_session_link_written_late_closes_nothing() {
    // Written after the merge: kept, doubted, and ended by the operator.
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Linked after the merge");
    let_sessions_link(&fx);
    merge_linked(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("the link is kept on record");
    let link_note = links(&fx, &task).pop().unwrap();
    assert_eq!(link_note["session"]["open_at_link"], false, "{link_note}");
    let why = "was not written while the pull request was open";
    assert_doubt(&fx, &task, "not_approved", why, "written after the merge");
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the operator approves the merged head");
    assert_eq!(fx.settle_all().len(), 1);
    fx.assert_done(&task, "closed on the operator's approval");

    // The forge dates the merge before the link: doubt decides.
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Merged before the link");
    let_sessions_link(&fx);
    let earlier = merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base);
    agent_link(&fx, &task, REVIEW_HEAD).unwrap();
    merge(&fx, earlier);
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
    assert_doubt(&fx, &task, "not_approved", why, "merged before the link");

    // A repeat after the merge does not spoil the link that counts.
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Linked again after the merge");
    let_sessions_link(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).unwrap();
    merge_linked(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("the repeat is accepted");
    assert_eq!(links(&fx, &task).len(), 1, "and records nothing");
    assert_eq!(fx.settle_all().len(), 1);
    fx.assert_done(&task, "closed on the first link");
}

fn a_session_link_stands_over_no_hold_decision_or_review() {
    let session_linked = |fx: &Fixture, title: &str| {
        let task = open_review_task(fx, title);
        let_sessions_link(fx);
        agent_link(fx, &task, REVIEW_HEAD).expect("the session links");
        task
    };
    let code = "approval_insufficient";

    let fx = Fixture::new();
    let task = session_linked(&fx, "Security review asked for");
    task::update_task_as_human(
        &fx.runtime,
        &task,
        task::TaskUpdateParams {
            tags: Some(vec!["security-state-review".into()]),
            ..Default::default()
        },
        "human:fixture".to_string(),
    )
    .unwrap();
    merge_linked(&fx);
    let why = "the required review does not cover that head";
    assert_doubt(&fx, &task, code, why, "a required review");
    record_review(&fx, &task, REVIEW_HEAD, |_| {});
    assert_eq!(fx.settle_all().len(), 1, "Orbit's certificate ends it");
    fx.assert_done(&task, "reviewed at the linked head");

    let fx = Fixture::new();
    let task = session_linked(&fx, "Waiting on a decision");
    let bound = task::get_task(fx.runtime.stored(), &task).unwrap();
    let request = DecisionRequest::new(
        task.to_string(),
        DecisionGate::AgentRequest,
        vec![
            DecisionAnswer::plain("accept", "Accept", "Proceed"),
            DecisionAnswer::plain("hold", "Hold", "Keep held"),
        ],
        DecisionBinding::for_task(&bound, None),
        "agent_request".into(),
        Utc::now(),
    );
    let note = serde_json::to_string(&request).unwrap();
    append_history(&fx, &task, DECISION_REQUESTED_EVENT, note);
    merge_linked(&fx);
    let why = "an operator decision is still open";
    assert_doubt(&fx, &task, code, why, "an open decision");
}

fn a_session_link_is_held_by_a_hold_rule_that_matches_its_diff() {
    for (guarded, held) in [("guarded.txt", true), ("elsewhere.txt", false)] {
        let fx = Fixture::with_config(&format!(
            "[[completion.hold]]\nname = \"owner sign-off\"\npaths = [\"{guarded}\"]\n"
        ));
        let repo = fx.runtime.base().paths().repo_root.clone();
        let git = |args: &[&str]| settlement_git(&repo, args);
        for args in [
            &["init", "-q"][..],
            &["config", "user.name", "Orbit Test"][..],
            &["config", "user.email", "orbit-test@example.com"][..],
            &["config", "commit.gpgsign", "false"][..],
            &["checkout", "-qb", &fx.base][..],
            &["commit", "-qm", "base", "--allow-empty"][..],
            &["checkout", "-qb", BRANCH][..],
        ] {
            git(args);
        }
        std::fs::write(repo.join("guarded.txt"), "changed\n").unwrap();
        git(&["add", "guarded.txt"]);
        git(&["commit", "-qm", "delivery"]);
        let head = git(&["rev-parse", "HEAD"]);
        git(&["checkout", "-q", &fx.base]);
        git(&["merge", "-q", "--no-ff", "-m", "merge", BRANCH]);
        let merge_commit = git(&["rev-parse", "HEAD"]);

        let task = fx.add_task("Delivered by hand under a hold rule", Review, &[]);
        open_pr(&fx, REVIEW_PR, &head, &fx.base);
        let_sessions_link(&fx);
        agent_link(&fx, &task, &head).expect("the session links");
        merge(
            &fx,
            MergedPullRequest {
                merge_commit,
                ..merged_pr(REVIEW_PR, &head, &fx.base)
            },
        );
        checks(&fx, REVIEW_PR, &head, |_| {});
        if held {
            let case = "a matching rule";
            assert_doubt(&fx, &task, "approval_insufficient", "owner sign-off", case);
        } else {
            assert_eq!(fx.settle_all().len(), 1, "a rule that does not match");
            fx.assert_done(&task, "no rule matched");
        }
    }
}
