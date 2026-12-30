//! Claimed clean-tree evidence crosses scratch import and commit verification.

use orbit_types::task::ExecutionLocation;
use orbit_types::tool::WorkerInvocation;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    HandoffArtifactRef, HandoffCandidate, HandoffDelivery, HandoffReview, TaskHandoff,
    already_landed_scope,
};

use super::*;

fn mixed_evidence(head: &str) -> (Value, Vec<(&'static str, Value)>) {
    let checks = [
        ("make test", "required", "passed", "required.json", 0),
        (
            "negative control",
            "expected_failure",
            "failed",
            "control.json",
            1,
        ),
        (
            "inspect candidate",
            "diagnostic",
            "failed",
            "diagnostic.json",
            2,
        ),
    ];
    let report = json!({
        "schema_version": 1,
        "task_id": TASK_ID,
        "run_id": RUN_ID,
        "tested_head": head,
        "covering_commit": head,
        "covering_task_id": TASK_ID,
        "scope": already_landed_scope(&fixture_task(), &[]),
        "required_commands": ["make test"],
        "validation": checks.iter().map(|(command, role, outcome, path, _)| json!({
            "command": command, "role": role, "outcome": outcome, "log_artifact": path,
        })).collect::<Vec<_>>(),
        "criteria_evidence": ["Verified criterion"],
    });
    let logs = checks
        .into_iter()
        .map(|(command, _, _, path, exit_code)| {
            (
                path,
                json!({
                    "run_id": RUN_ID, "tested_head": head, "command": command,
                    "exit_code": exit_code, "output": "captured output",
                }),
            )
        })
        .collect();
    (report, logs)
}

fn claimed_action(
    repo: &Path,
    head: &str,
    report: Value,
    logs: Vec<(&str, Value)>,
) -> (VerifierHost, Result<Value, OrbitError>) {
    claimed_action_on(
        VerifierHost::new(repo, fixture_task()),
        repo,
        head,
        report,
        logs,
    )
}

/// [`claimed_action`] against a host the caller prepared, such as one whose
/// task already carries comments.
fn claimed_action_on(
    mut host: VerifierHost,
    repo: &Path,
    head: &str,
    report: Value,
    logs: Vec<(&str, Value)>,
) -> (VerifierHost, Result<Value, OrbitError>) {
    host.worker = Some(WorkerInvocation {
        owner_machine_id: "owner".into(),
        owner_workspace_id: "ws_owner".into(),
        owner_destination: "owner/ws_owner".into(),
        task_id: TASK_ID.into(),
        claim_id: "claim-verifier".into(),
        execution: ExecutionLocation {
            machine_id: "follower".into(),
            machine_name: None,
        },
        bound_run_id: RUN_ID.into(),
    });
    let scratch = repo.join(".orbit/tmp");
    fs::write(repo.join(".git/info/exclude"), ".orbit/tmp/\n").unwrap();
    fs::create_dir_all(&scratch).unwrap();
    let mut references = Vec::new();
    for (path, content) in std::iter::once(("already-landed.json", report)).chain(logs) {
        fs::write(scratch.join(path), serde_json::to_vec(&content).unwrap()).unwrap();
        references.push(json!({"path": path, "source_path": format!(".orbit/tmp/{path}")}));
    }
    let mut input = commit_input(repo, head);
    input["implementation"] = json!({
        "execution_summary": "Outcome: success\nVerified existing delivery.",
        "no_diff_artifacts": references,
    });
    let result = action(&host, &input);
    (host, result)
}

/// The ORB-24605 sequence: a claimed leaf verifies already-landed evidence
/// against a task with no `regression_from` relation, returns the culprit in
/// its output, and the owner records that relation on acceptance. Re-verifying
/// on the owner must accept exactly that recording, and refuse any relation
/// change the handoff did not supply [ORB-24696].
fn claimed_commit_lands_after_owner_records_supplied_regression_from() {
    use orbit_types::task::{TaskRelation, TaskRelationType};
    let relation = |relation_type: TaskRelationType, target: &str| TaskRelation {
        relation_type,
        target: target.to_string(),
        regression: None,
    };
    let regression = |target: &str| relation(TaskRelationType::RegressionFrom, target);
    type Case = (
        &'static str,
        Vec<TaskRelation>,
        &'static [&'static str],
        bool,
    );
    let cases: &[Case] = &[
        (
            "owner records the supplied culprit",
            vec![regression("ORB-24427")],
            &["ORB-24427"],
            true,
        ),
        (
            "owner records a culprit the handoff did not supply",
            vec![regression("ORB-24428")],
            &["ORB-24427"],
            false,
        ),
        (
            "a different relation type to the supplied target",
            vec![relation(TaskRelationType::SpawnedFrom, "ORB-24427")],
            &["ORB-24427"],
            false,
        ),
        (
            "supplied culprit plus an unsupplied one",
            vec![regression("ORB-24427"), regression("ORB-24428")],
            &["ORB-24427"],
            false,
        ),
        (
            "no supplied culprit at all",
            vec![regression("ORB-24427")],
            &[],
            false,
        ),
    ];
    let temp = tempdir().unwrap();
    init_git_repo(temp.path());
    let head = git_head(temp.path());
    for (case, recorded, supplied, lands) in cases {
        let (report, logs) = mixed_evidence(&head);
        let (host, result) = claimed_action_after_owner_records(
            temp.path(),
            &head,
            report,
            logs,
            recorded.clone(),
            supplied,
        );
        if *lands {
            let result = result.unwrap_or_else(|error| {
                panic!("{case} must land without already_landed_unverified, got: {error}")
            });
            assert_eq!(result["decision"], "verified_already_landed", "{case}");
            assert_eq!(host.artifacts.lock().unwrap()[TASK_ID].len(), 4, "{case}");
        } else {
            let error = result.expect_err(case);
            let message = error.to_string();
            assert!(
                message.contains("already_landed_unverified")
                    && message.contains("scope.relations"),
                "{case} must still be refused at scope.relations, got: {message}"
            );
            assert!(
                matches!(error, OrbitError::Execution(_)),
                "{case}: an implement-side refusal stays a failure, got: {error:?}"
            );
        }
        assert_eq!(git_head(temp.path()), head, "{case}");
    }
}

/// [`claimed_action`] with the owner's task already carrying `recorded`
/// relations and the implementer's output carrying `supplied` culprits.
fn claimed_action_after_owner_records(
    repo: &Path,
    head: &str,
    report: Value,
    logs: Vec<(&'static str, Value)>,
    recorded: Vec<orbit_types::task::TaskRelation>,
    supplied: &[&str],
) -> (VerifierHost, Result<Value, OrbitError>) {
    let mut host = VerifierHost::new(repo, fixture_task());
    host.tasks
        .lock()
        .unwrap()
        .get_mut(TASK_ID)
        .unwrap()
        .relations = recorded;
    host.worker = Some(WorkerInvocation {
        owner_machine_id: "owner".into(),
        owner_workspace_id: "ws_owner".into(),
        owner_destination: "owner/ws_owner".into(),
        task_id: TASK_ID.into(),
        claim_id: "claim-verifier".into(),
        execution: ExecutionLocation {
            machine_id: "follower".into(),
            machine_name: None,
        },
        bound_run_id: RUN_ID.into(),
    });
    let scratch = repo.join(".orbit/tmp");
    fs::write(repo.join(".git/info/exclude"), ".orbit/tmp/\n").unwrap();
    fs::create_dir_all(&scratch).unwrap();
    let mut references = Vec::new();
    for (path, content) in std::iter::once(("already-landed.json", report)).chain(logs) {
        fs::write(scratch.join(path), serde_json::to_vec(&content).unwrap()).unwrap();
        references.push(json!({"path": path, "source_path": format!(".orbit/tmp/{path}")}));
    }
    let mut input = commit_input(repo, head);
    input["implementation"] = json!({
        "execution_summary": "Outcome: success\nVerified existing delivery.",
        "no_diff_artifacts": references,
        "regression_from": supplied,
    });
    let result = action(&host, &input);
    (host, result)
}

fn claimed_commit_accepts_required_checks_with_controls_and_diagnostics() {
    let temp = tempdir().unwrap();
    init_git_repo(temp.path());
    let head = git_head(temp.path());
    // Diagnostics retain either exit status and any observation outcome.
    for (outcome, exit_code) in [("failed", 2), ("passed", 0), ("not_run", 0)] {
        let (mut report, mut logs) = mixed_evidence(&head);
        report["validation"][2]["outcome"] = json!(outcome);
        logs[2].1["exit_code"] = json!(exit_code);
        let (host, result) = claimed_action(temp.path(), &head, report.clone(), logs.clone());
        let result = result.expect(
            "mixed-role evidence must survive claim import and verification [F2026-10-327]",
        );
        assert_eq!(result["decision"], "verified_already_landed");
        assert_eq!(result["committed"], false);
        assert_eq!(result["already_landed"], report);
        assert_eq!(
            result["validation_provenance"],
            json!(logs.iter().map(|(_, log)| log).collect::<Vec<_>>())
        );
        assert_eq!(host.artifacts.lock().unwrap()[TASK_ID].len(), 4);
        assert_eq!(git_head(temp.path()), head);
        assert!(git_output(temp.path(), &["status", "--porcelain"]).is_empty());
    }
}

fn claimed_commit_refuses_incomplete_or_mismatched_mixed_role_evidence() {
    type Mutation = fn(&mut Value, &mut Vec<(&'static str, Value)>);
    // Omitting a command the workspace does not require, and labelling a
    // passing check `diagnostic`, are accepted: the agent's
    // `required_commands` list is not the requirement. A command the
    // workspace does require is covered in
    // `commit_verifier_derives_already_landed_requirements_from_the_workspace`.
    let cases: &[(&str, Mutation)] = &[
        ("duplicated required command", |r, _| {
            let check = r["validation"][0].clone();
            r["validation"].as_array_mut().unwrap().push(check);
        }),
        ("failed required outcome", |r, _| {
            r["validation"][0]["outcome"] = json!("failed");
        }),
        ("required nonzero exit", |_, l| {
            l[0].1["exit_code"] = json!(1);
        }),
        ("missing required log", |_, l| {
            l.remove(0);
        }),
        ("required run mismatch", |_, l| {
            l[0].1["run_id"] = json!("another-run");
        }),
        ("required HEAD mismatch", |_, l| {
            l[0].1["tested_head"] = json!("another-head");
        }),
        ("required command mismatch", |_, l| {
            l[0].1["command"] = json!("another command");
        }),
        ("required output missing", |_, l| {
            l[0].1.as_object_mut().unwrap().remove("output");
        }),
        ("unexpected required command", |r, _| {
            r["validation"][2]["role"] = json!("required");
            r["validation"][2]["outcome"] = json!("passed");
        }),
        ("control exited zero", |_, l| {
            l[1].1["exit_code"] = json!(0);
        }),
        ("control lacks exit", |_, l| {
            l[1].1.as_object_mut().unwrap().remove("exit_code");
        }),
        ("control run mismatch", |_, l| {
            l[1].1["run_id"] = json!("another-run");
        }),
        ("control HEAD mismatch", |_, l| {
            l[1].1["tested_head"] = json!("another-head");
        }),
        ("diagnostic missing log", |_, l| {
            l.remove(2);
        }),
        ("diagnostic run mismatch", |_, l| {
            l[2].1["run_id"] = json!("another-run");
        }),
        ("diagnostic command mismatch", |_, l| {
            l[2].1["command"] = json!("another command");
        }),
        ("diagnostic invalid exit", |_, l| {
            l[2].1["exit_code"] = json!("unknown");
        }),
        ("excluded entry", |r, _| {
            r["validation"][2]["role"] = json!("excluded");
        }),
        ("superseded entry", |r, _| {
            r["validation"][2]["role"] = json!("superseded");
        }),
    ];
    let temp = tempdir().unwrap();
    init_git_repo(temp.path());
    let head = git_head(temp.path());
    for (case, mutate) in cases {
        let (mut report, mut logs) = mixed_evidence(&head);
        mutate(&mut report, &mut logs);
        let (_, result) = claimed_action(temp.path(), &head, report, logs);
        let message = result.expect_err(case).to_string();
        assert!(
            message.contains("already_landed_unverified"),
            "{case} must be refused by the verifier after import, got: {message}"
        );
        assert_eq!(git_head(temp.path()), head);
    }
}

/// The owner's recheck of an accepted already-landed checkpoint refuses a task
/// whose scope changed after the evidence was captured as typed stale
/// evidence, which a landing holds [ORB-25394]. The same recheck of an
/// unchanged scope accepts it.
fn owner_recheck_types_a_task_scope_change_after_the_evidence_as_stale() {
    use orbit_types::task::{TaskRelation, TaskRelationType};
    use orbit_types::workflow::DeliveryRefusal;
    let temp = tempdir().unwrap();
    init_git_repo(temp.path());
    let head = git_head(temp.path());
    let (report, logs) = mixed_evidence(&head);
    let (host, checkpoint) = claimed_action(temp.path(), &head, report, logs);
    let checkpoint = checkpoint.expect("the claimed leaf verifies its evidence");
    let handoff = no_diff_handoff(&host, temp.path(), &head, &checkpoint);
    let observe = || {
        orbit_engine::observe_no_diff_candidate(
            &host,
            temp.path(),
            &handoff,
            orbit_engine::BaseSyncMode::Local,
        )
    };
    observe().expect("an unchanged scope still verifies on the owner");
    host.tasks
        .lock()
        .unwrap()
        .get_mut(TASK_ID)
        .unwrap()
        .relations = vec![TaskRelation {
        relation_type: TaskRelationType::RegressionFrom,
        target: "ORB-24428".to_string(),
        regression: None,
    }];
    let error = observe().expect_err("a scope change after capture makes the evidence stale");
    assert!(
        matches!(
            &error,
            OrbitError::DeliveryRefused { refusal: DeliveryRefusal::EvidenceStale, message, .. }
                if message.contains("already_landed_unverified")
                    && message.contains("scope.relations")
        ),
        "the owner's recheck types the stale evidence, got: {error:?}"
    );
}

/// A task comment at minute `minute` of a fixed hour. Its `at` is fixed, so a
/// scope captured from it compares equal to a later read of the same comment.
fn scope_comment(minute: u32, by: &str, message: &str) -> TaskComment {
    use chrono::TimeZone;
    TaskComment {
        actor: None,
        at: Utc.with_ymd_and_hms(2026, 12, 30, 8, minute, 0).unwrap(),
        by: by.to_string(),
        message: message.to_string(),
        operation_id: None,
    }
}

/// Comments appended after `already-landed.json` captured the scope make that
/// evidence stale, so the implement-side commit records a typed hold instead
/// of failing the run.
fn commit_holds_comments_appended_after_capture_as_stale_evidence() {
    use orbit_types::workflow::DeliveryRefusal;
    let temp = tempdir().unwrap();
    init_git_repo(temp.path());
    let head = git_head(temp.path());
    let captured = vec![scope_comment(
        0,
        "task-pilot",
        "Bounded repair, no new contract.",
    )];
    let mut current = captured.clone();
    current.push(scope_comment(
        5,
        "operator",
        "PR #17120 already landed on agent-main.",
    ));
    let (mut report, logs) = mixed_evidence(&head);
    report["scope"] = already_landed_scope(&fixture_task(), &captured);
    let host = VerifierHost::new(temp.path(), fixture_task());
    host.set_comments(TASK_ID, current);
    let (_, result) = claimed_action_on(host, temp.path(), &head, report, logs);
    let error = result.expect_err("an appended comment makes the captured scope stale");
    assert!(
        matches!(
            &error,
            OrbitError::DeliveryRefused { refusal: DeliveryRefusal::EvidenceStale, message, .. }
                if message.contains("already_landed_unverified")
                    && message.contains("scope.comments")
        ),
        "the commit records a typed stale-evidence hold, got: {error:?}"
    );
    assert_eq!(git_head(temp.path()), head);
}

/// An existing comment whose message is altered or summarized is not an
/// append. The commit still fails as unverified, with or without a later
/// comment.
fn commit_still_fails_an_altered_comment_as_unverified() {
    let temp = tempdir().unwrap();
    init_git_repo(temp.path());
    let head = git_head(temp.path());
    let captured = vec![scope_comment(
        0,
        "task-pilot",
        "Bounded repair, no new contract, with the full original message.",
    )];
    let summarized = scope_comment(0, "task-pilot", "Bounded repair.");
    let appended = scope_comment(5, "operator", "PR already landed.");
    for (case, current) in [
        ("summarized comment", vec![summarized.clone()]),
        (
            "summarized comment with a later comment",
            vec![summarized.clone(), appended.clone()],
        ),
    ] {
        let (mut report, logs) = mixed_evidence(&head);
        report["scope"] = already_landed_scope(&fixture_task(), &captured);
        let host = VerifierHost::new(temp.path(), fixture_task());
        host.set_comments(TASK_ID, current);
        let (_, result) = claimed_action_on(host, temp.path(), &head, report, logs);
        let error = result.expect_err(case);
        assert!(
            matches!(
                &error,
                OrbitError::Execution(message)
                    if message.contains("already_landed_unverified")
                        && message.contains("scope.comments")
            ),
            "{case} must still fail as unverified evidence, got: {error:?}"
        );
        assert_eq!(git_head(temp.path()), head, "{case}");
    }
}

/// A no-diff report this task cannot use falls back to the already-landed
/// route. A comment appended since capture still holds there as a typed
/// stale-evidence refusal, so the fallback does not flatten it into a failure.
fn commit_keeps_the_stale_hold_through_the_no_diff_fallback() {
    use orbit_types::workflow::DeliveryRefusal;
    let temp = tempdir().unwrap();
    init_git_repo(temp.path());
    let head = git_head(temp.path());
    let captured = vec![scope_comment(
        0,
        "task-pilot",
        "Bounded repair, no new contract.",
    )];
    let mut current = captured.clone();
    current.push(scope_comment(
        5,
        "operator",
        "PR already landed on agent-main.",
    ));
    let (mut report, mut logs) = mixed_evidence(&head);
    report["scope"] = already_landed_scope(&fixture_task(), &captured);
    // A complete no-diff report that names another task decodes, then fails
    // its own identity check, which is an execution refusal that falls back.
    let mut no_diff = evidence_fixture::verifier_no_diff_report(&head, "make test", "No change.");
    no_diff["task_id"] = json!("another-task");
    logs.push(("no-diff.json", no_diff));
    let host = VerifierHost::new(temp.path(), fixture_task());
    host.set_comments(TASK_ID, current);
    let (_, result) = claimed_action_on(host, temp.path(), &head, report, logs);
    let error = result.expect_err("the stale hold survives the no-diff fallback");
    assert!(
        matches!(
            &error,
            OrbitError::DeliveryRefused { refusal: DeliveryRefusal::EvidenceStale, message, .. }
                if message.contains("already_landed_unverified")
                    && message.contains("scope.comments")
        ),
        "the fallback keeps the typed stale-evidence hold, got: {error:?}"
    );
    assert_eq!(git_head(temp.path()), head);
}

fn no_diff_handoff(
    host: &VerifierHost,
    repo: &Path,
    head: &str,
    checkpoint: &Value,
) -> TaskHandoff {
    let bytes = serde_json::to_vec(checkpoint).unwrap();
    host.artifacts
        .lock()
        .unwrap()
        .get_mut(TASK_ID)
        .unwrap()
        .push(TaskArtifact::from_text(
            "checkpoint.json",
            String::from_utf8(bytes.clone()).unwrap(),
        ));
    let revision = SourceRevision {
        commit: head.to_owned(),
        tree: git_output(repo, &["rev-parse", "HEAD^{tree}"]),
    };
    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    TaskHandoff {
        schema_version: 1,
        workspace_id: "ws_owner".into(),
        task_id: TASK_ID.into(),
        claim_id: "claim-verifier".into(),
        machine_id: "follower".into(),
        run_id: RUN_ID.into(),
        candidate: HandoffCandidate {
            repository: "ws_owner".into(),
            source_branch: "none".into(),
            base_branch: branch.clone(),
            landing_branch: branch,
            candidate: revision.clone(),
            base: revision,
            delivery: HandoffDelivery::NoDiff {
                evidence: HandoffArtifactRef {
                    path: "checkpoint.json".into(),
                    sha256: orbit_common::security::release::sha256_hex(&bytes),
                },
            },
        },
        review: HandoffReview::not_required(),
        execution_summary: String::new(),
        validation: Vec::new(),
        footprint_widening: Vec::new(),
        owed_criteria: Vec::new(),
        unmet_criteria: Some(Vec::new()),
        regression_from: Vec::new(),
        visual: None,
    }
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn claimed_evidence_contracts_1() {
    crate::git_fixture::isolated(module_path!(), "claimed_evidence_contracts_1", || {
        crate::git_fixture::run_scenarios(&[
            (
                "claimed_commit_accepts_required_checks_with_controls_and_diagnostics",
                claimed_commit_accepts_required_checks_with_controls_and_diagnostics,
            ),
            (
                "claimed_commit_refuses_incomplete_or_mismatched_mixed_role_evidence",
                claimed_commit_refuses_incomplete_or_mismatched_mixed_role_evidence,
            ),
            (
                "claimed_commit_lands_after_owner_records_supplied_regression_from",
                claimed_commit_lands_after_owner_records_supplied_regression_from,
            ),
            (
                "owner_recheck_types_a_task_scope_change_after_the_evidence_as_stale",
                owner_recheck_types_a_task_scope_change_after_the_evidence_as_stale,
            ),
            (
                "commit_holds_comments_appended_after_capture_as_stale_evidence",
                commit_holds_comments_appended_after_capture_as_stale_evidence,
            ),
            (
                "commit_still_fails_an_altered_comment_as_unverified",
                commit_still_fails_an_altered_comment_as_unverified,
            ),
            (
                "commit_keeps_the_stale_hold_through_the_no_diff_fallback",
                commit_keeps_the_stale_hold_through_the_no_diff_fallback,
            ),
            (
                "claimed_commit_revalidates_a_moved_block_after_a_disjoint_edit",
                claimed_commit_revalidates_a_moved_block_after_a_disjoint_edit,
            ),
            (
                "claimed_commit_revalidates_an_adjacent_insertion",
                claimed_commit_revalidates_an_adjacent_insertion,
            ),
        ]);
    });
}

fn claimed_commit_revalidates_an_adjacent_insertion() {
    let temp = tempdir().unwrap();
    let repo = temp.path();
    init_git_repo(repo);
    let commit = |content: &str, message: &str| {
        fs::write(repo.join("README.md"), content).unwrap();
        git_output(repo, &["add", "README.md"]);
        git_output(repo, &["commit", "-m", message]);
        git_head(repo)
    };
    let before = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";
    commit(before, "before");
    let landed = before.replace("four\n", "four\ncovered\n");
    let covering = commit(&landed, "add covered line [T1]");
    let verify = |head: &str| {
        let (mut report, logs) = mixed_evidence(head);
        report["covering_commit"] = json!(covering);
        claimed_action(repo, head, report, logs).1
    };
    let adjacent = landed.replace("covered\n", "covered\nadjacent\n");
    let head = commit(&adjacent, "insert immediately after covered line");
    assert_eq!(
        verify(&head).unwrap()["decision"],
        "verified_already_landed"
    );
    let changed = commit(
        &adjacent.replace("covered\n", "changed\n"),
        "change covered",
    );
    assert!(verify(&changed).is_err());
    let restored = commit(&adjacent, "restore covered");
    assert!(verify(&restored).is_err());

    git_output(repo, &["checkout", "-B", "duplicate", &covering]);
    let duplicate = commit(&format!("{landed}covered\n"), "duplicate covered image");
    assert!(verify(&duplicate).is_err());

    git_output(repo, &["checkout", "-B", "revision-cap", &covering]);
    let mut content = landed.clone();
    let mut head = covering.clone();
    for index in 0..33 {
        content.push_str(&format!("later {index}\n"));
        head = commit(&content, "later revision");
    }
    assert!(verify(&head).is_err());

    git_output(repo, &["checkout", "-B", "deletion", &covering]);
    let deletion = commit(&landed.replace("four\n", ""), "delete line [T1]");
    let changed_context = commit(
        &landed.replace("four\n", "").replace("three\n", "changed\n"),
        "change deletion context",
    );
    let (mut report, logs) = mixed_evidence(&changed_context);
    report["covering_commit"] = json!(deletion);
    assert!(
        claimed_action(repo, &changed_context, report, logs)
            .1
            .is_err()
    );
}

/// A declaration moved past the body remains covered after an independent
/// body edit. The claimed verifier still refuses changed or ambiguous proof.
fn claimed_commit_revalidates_a_moved_block_after_a_disjoint_edit() {
    let temp = tempdir().unwrap();
    let repo = temp.path();
    init_git_repo(repo);
    let commit = |content: &str, message: &str| {
        fs::write(repo.join("README.md"), content).unwrap();
        git_output(repo, &["add", "README.md"]);
        git_output(repo, &["commit", "-m", message]);
        git_head(repo)
    };
    let start = "preamble\nsection header\nbody starts\n";
    let block = "helper starts\nhelper body\nhelper ends\n";
    let body = "init\nload\nprepare\ncheck worker role\nrecord\nfinish\nbody ends\ntrailer\n";
    commit(&format!("{start}{block}{body}"), "before declaration move");
    let moved = format!("{start}{body}{block}");
    let covering = commit(&moved, "move helper [T1]");
    let updated = moved.replace("check worker role", "check claimed run");
    let head = commit(&updated, "change the role check");

    let verify = |head: &str| {
        let (mut report, logs) = mixed_evidence(head);
        report["covering_commit"] = json!(covering);
        claimed_action(repo, head, report, logs)
    };
    let (host, checkpoint) = verify(&head);
    let checkpoint = checkpoint.expect("the disjoint edit preserves the move");
    assert_eq!(checkpoint["decision"], "verified_already_landed");
    assert_eq!(checkpoint["base_sha"], head);
    let handoff = no_diff_handoff(&host, repo, &head, &checkpoint);
    orbit_engine::observe_no_diff_candidate(
        &host,
        repo,
        &handoff,
        orbit_engine::BaseSyncMode::Local,
    )
    .expect("the owner independently verifies the disjoint edit at the pinned revision");

    let assert_refused = |label: &str, rejected_head: &str| {
        let message = verify(rejected_head).1.expect_err(label).to_string();
        assert!(
            message.contains("already_landed_unverified")
                && message.contains("README.md")
                && message.contains("no-diff.json"),
            "{label} must identify the affected path and recovery route: {message}"
        );
        assert_eq!(git_head(repo), rejected_head);
        assert!(git_output(repo, &["status", "--porcelain"]).is_empty());
    };
    for (label, content) in [
        (
            "changed helper",
            updated.replace("helper body", "new helper body"),
        ),
        ("removed helper", updated.replace(block, "")),
        (
            "restored old location",
            format!("{start}{block}{}", &updated[start.len()..]),
        ),
        (
            "ambiguous duplicate",
            updated.replace(
                "record\n",
                &format!("record\nfinish\nbody ends\ntrailer\n{block}"),
            ),
        ),
    ] {
        git_output(repo, &["checkout", "-B", "refusal-fixture", &head]);
        assert_refused(label, &commit(&content, label));
    }
    git_output(repo, &["checkout", "-B", "refusal-fixture", &covering]);
    commit(&moved.replace(block, ""), "remove the helper");
    let restored = commit(&moved, "restore the covering file exactly");
    assert_refused("removed helper in an earlier revision", &restored);
}
