//! The accepted-handoff landing host and the absent-context forge setup shared by the PR landing
//! scenarios.

use orbit_engine::test_support::impl_test_host;
use orbit_engine::{ReviewGate, RunLifecycle};

use super::*;

pub(super) const NEW: &str = concat!(
    "name: CI\n",
    "on:\n",
    "  pull_request:\n",
    "    branches: [agent-main]\n",
    "permissions: {}\n",
    "jobs:\n",
    "  check:\n",
    "    name: Protected (${{ matrix.language }})\n",
    "    strategy:\n",
    "      matrix:\n",
    "        language: [rust]\n",
    "    runs-on: ubuntu-latest\n",
    "    steps:\n",
    "      - run: echo check\n",
);

pub(super) struct AcceptedLanding {
    pub(super) host: DeliveryHost,
    pub(super) context: orbit_engine::HandoffLandingContext,
    pub(super) updates: Mutex<Vec<orbit_engine::HandoffLandingUpdate>>,
    /// Errors the next stop writes fail with, one per stop, before the
    /// update is recorded.
    stop_errors: Mutex<std::collections::VecDeque<OrbitError>>,
}

impl AcceptedLanding {
    /// Fail the next stop write with `error`, as a task store whose lock stays
    /// held past its deadline would.
    pub(super) fn fail_next_stop_with(&self, error: OrbitError) {
        self.stop_errors.lock().unwrap().push_back(error);
    }

    /// Run `hook` once, just before the next merge reaches the provider.
    pub(super) fn before_merge(&self, hook: impl FnOnce() + Send + 'static) {
        *locked(&self.host.before_merge) = Some(Box::new(hook));
    }
}

impl_test_host! { impl Dispatch for AcceptedLanding {} }

impl_test_host! {
    impl HostEnvironment for AcceptedLanding {
        fn run_private_vcs_operation(&self, operation: &str, input: Value) -> Res<Value> {
            // A fixture may change host state just before the merge reaches
            // the real provider adapter.
            if operation == "pr.merge"
                && let Some(before_merge) = locked(&self.host.before_merge).take()
            {
                before_merge();
            }
            run_private_vcs_operation(&orbit_common::Env::capture(), operation, &input)
        }
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for AcceptedLanding {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            orbit_engine::RuntimeHostRunSettings::run_settings(&self.host)
        }
    }
}

impl_test_host! {
    impl RunLifecycle for AcceptedLanding {
        fn get_task(&self, id: &str) -> Result<orbit_types::task::Task, OrbitError> {
            RunLifecycle::get_task(&self.host, id)
        }

        fn get_task_history(&self, id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            RunLifecycle::get_task_history(&self.host, id)
        }
    }
}

impl_test_host! { impl Recovery for AcceptedLanding {} }

impl_test_host! {
    impl ReviewGate for AcceptedLanding {
        fn admit_handoff_base_update(
            &self,
            _: &str,
            request: &orbit_types::workflow::PrBaseUpdateReservation,
        ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
            ReviewGate::admit_pr_base_update(self, &[TASK_ID.into()], request)
        }

        fn handoff_landing_context(
            &self,
            _: &str,
        ) -> Result<orbit_engine::HandoffLandingContext, OrbitError> {
            Ok(self.context.clone())
        }

        fn admit_pr_base_update(
            &self,
            tasks: &[String],
            request: &orbit_types::workflow::PrBaseUpdateReservation,
        ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
            ReviewGate::admit_pr_base_update(&self.host, tasks, request)
        }

        fn record_handoff_landing(
            &self,
            update: &orbit_engine::HandoffLandingUpdate,
        ) -> Result<(), OrbitError> {
            if matches!(update.step, orbit_engine::HandoffLandingStep::Stop { .. })
                && let Some(error) = self.stop_errors.lock().unwrap().pop_front()
            {
                return Err(error);
            }
            self.updates.lock().unwrap().push(update.clone());
            Ok(())
        }

        fn record_handoff_landing_completion_hold(
            &self,
            _handoff_id: &str,
            history: &TaskHistoryEntry,
            comment: &str,
        ) -> Result<(), OrbitError> {
            RunLifecycle::apply_task_automation_update(
                &self.host,
                &self.context.task_id,
                TaskAutomationUpdate {
                    append_comments: vec![TaskComment {
                        actor: None,
                        at: history.at,
                        by: history.by.clone(),
                        message: comment.to_string(),
                        operation_id: None,
                    }],
                    append_history: vec![history.clone()],
                    ..Default::default()
                },
            )
        }
    }
}

pub(super) fn setup(sandbox: &Path, source: &str) -> (Fixture, DeliveryHost) {
    setup_with_context(sandbox, source, "Protected (rust)")
}

pub(super) fn setup_with_context(
    sandbox: &Path,
    source: &str,
    context: &str,
) -> (Fixture, DeliveryHost) {
    setup_with_sibling(sandbox, source, context, None)
}

pub(super) fn setup_with_sibling(
    sandbox: &Path,
    source: &str,
    context: &str,
    sibling: Option<(&str, &str)>,
) -> (Fixture, DeliveryHost) {
    let initial = Fixture::new(sandbox);
    let mut base_files = vec![(
        ".github/workflows/ci.yml",
        concat!(
            "name: CI\n",
            "on: [pull_request]\n",
            "jobs:\n",
            "  test:\n",
            "    runs-on: ubuntu-latest\n",
            "    steps:\n",
            "      - run: echo test\n",
        ),
    )];
    if let Some((path, contents)) = sibling {
        base_files.push((path, contents));
    }
    initial.commit_files_on_base(&base_files);
    git(
        &initial.repo,
        &["merge", "--no-ff", "-qm", "Seed accepted base", BASE],
    );
    git(&initial.repo, &["push", "origin", BRANCH]);
    let candidate = initial.head();
    let base_sha = git(&initial.repo, &["rev-parse", BASE]);
    let fx = Fixture {
        base_sha,
        candidate,
        ..initial
    };
    let remote = fx.forge.join("orbit/test.git");
    fs::create_dir_all(remote.parent().unwrap()).unwrap();
    fs::rename(fx.forge.join("remote.git"), &remote).unwrap();
    git(
        &fx.repo,
        &["remote", "set-url", "origin", path_str(&remote)],
    );
    fx.commit_on_base(".github/workflows/ci.yml", source);
    for (name, value) in [
        ("remote", path_str(&remote)),
        ("slug", "orbit/test"),
        ("pr-head", BRANCH),
        ("pr-base", BASE),
        ("old-base", fx.base_sha.as_str()),
    ] {
        fs::write(fx.forge.join(name), value).unwrap();
    }
    install_refresh_provider(sandbox, &fx.forge, context);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
    (fx, host)
}

/// The substitute provider, bound to `forge`. A newly written image is primed
/// once so the host's first-exec assessment (ORB-15293) is not on the timed
/// path. `handoff_land` with `max_wait_seconds: 0` still reads PR status under
/// the 15s default process budget.
fn install_refresh_provider(sandbox: &Path, forge: &Path, context: &str) {
    let provider = sandbox.join("bin/gh");
    fs::write(
        &provider,
        fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/engine/pr_landing/fixtures/base-refresh-forge.sh"),
        )
        .unwrap()
        .replace("__FORGE__", path_str(forge))
        .replace("Protected (rust)", context),
    )
    .unwrap();
    fs::set_permissions(&provider, fs::Permissions::from_mode(0o755)).unwrap();
    let mut prime = Command::new(&provider);
    prime.arg("__prime__");
    test_env::prime_executable(&mut prime);
}

/// `setup` for the unchanged [`NEW`] source, built once per child. Rows that
/// only add a forge control file copy this seed instead of replaying its git
/// preparation.
pub(super) fn copied_new_setup(sandbox: &Path) -> (Fixture, DeliveryHost) {
    use std::cell::RefCell;
    thread_local! {
        static TEMPLATE: RefCell<Option<Fixture>> = const { RefCell::new(None) };
    }
    TEMPLATE.with(|slot| {
        let mut template = slot.borrow_mut();
        let seed =
            template.get_or_insert_with(|| setup_with_context(sandbox, NEW, "Protected (rust)").0);
        let fx = seed.copy_to(sandbox);
        let remote = fx.forge.join("orbit/test.git");
        fs::write(fx.forge.join("remote"), path_str(&remote)).unwrap();
        git(
            &fx.repo,
            &["remote", "set-url", "origin", path_str(&remote)],
        );
        install_refresh_provider(sandbox, &fx.forge, "Protected (rust)");
        let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
        (fx, host)
    })
}

pub(super) fn accepted_landing(fx: &Fixture, host: DeliveryHost) -> AcceptedLanding {
    let revision = |commit: &str| orbit_types::workflow::automation::SourceRevision {
        commit: commit.into(),
        tree: git(&fx.repo, &["rev-parse", &format!("{commit}^{{tree}}")]),
    };
    AcceptedLanding {
        host,
        context: orbit_engine::HandoffLandingContext {
            security_state_review_required: false,
            handoff_id: "accepted-fixture".into(),
            task_id: TASK_ID.into(),
            claim_id: "fixture-claim".into(),
            producing_run_id: "run-1".into(),
            workspace_path: fx.repo.clone(),
            unresolved_merge_intent: None,
            owed_hosted_checks: vec!["Protected (rust)".into()],
            automatic_repair_spent: false,
            automatic_retries_spent: false,
            operator_approved: false,
            approved_hold: None,
            owner_distributed_completion_done: false,
            earlier_recorded_pull_requests: Vec::new(),
            candidate: orbit_types::workflow::handoff::HandoffCandidate {
                repository: "orbit/test".into(),
                source_branch: BRANCH.into(),
                base_branch: BASE.into(),
                landing_branch: BASE.into(),
                candidate: revision(&fx.candidate),
                base: revision(&fx.base_sha),
                delivery: HandoffDelivery::PullRequest { number: 42 },
            },
        },
        updates: Mutex::default(),
        stop_errors: Mutex::default(),
    }
}

#[test]
fn completion_hold_rule_holds_owner_landing_and_non_matching_rule_lands() {
    use orbit_engine::HandoffLandingStep;
    use orbit_types::workflow::{
        COMPLETION_HELD_EVENT, CompletionHoldField, CompletionHoldRule, DeliveryRefusal,
    };

    isolated(
        "accepted_landing::completion_hold_rule_holds_owner_landing_and_non_matching_rule_lands",
        |sandbox| {
            let run_land = |owner: &AcceptedLanding| {
                execute_deterministic_action(
                    owner,
                    "handoff_land",
                    &json!({}),
                    &json!({
                        "handoff_id": "accepted-fixture",
                        "run_id": RUN_ID,
                        "max_wait_seconds": 0,
                    }),
                    false,
                    &HashMap::new(),
                    None,
                )
            };

            // Matching completion.hold rule: stop unmerged with completion_held history,
            // comment, non-repairable Stop, task left in review, and a typed hold refusal.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup(row, NEW);
                fs::write(fx.forge.join("base-applied"), "current").unwrap();
                host.set_completion_hold_rules(vec![CompletionHoldRule {
                    name: Some("protected-feature".into()),
                    paths: vec!["src/**".into()],
                    complexity_at_least: None,
                    types: Vec::new(),
                    tags: Vec::new(),
                }]);
                let mut owner = accepted_landing(&fx, host);
                owner.context.owner_distributed_completion_done = true;

                let error = run_land(&owner).expect_err("matching completion.hold stops landing");
                let OrbitError::DeliveryRefused {
                    refusal, message, ..
                } = &error
                else {
                    panic!(
                        "completion-held owner landing must return DeliveryRefused, got: {error:?}"
                    );
                };
                assert_eq!(*refusal, DeliveryRefusal::CompletionHeld);
                assert_eq!(refusal.error_code(), "delivery_completion_held");
                assert_eq!(
                    HeldFailure::of(Some(refusal.error_code()), Some(message)),
                    Some(HeldFailure::DeliveryRefused(
                        DeliveryRefusal::CompletionHeld
                    ))
                );
                assert!(
                    message.contains("held for review")
                        && message.contains("stopped before merging")
                        && message.contains("protected-feature")
                        && !message.contains("src/feature.txt")
                        && !message.contains("src/**"),
                    "{message}"
                );

                assert_eq!(owner.host.status(TASK_ID), TaskStatus::Review);
                let history = owner.host.history(TASK_ID);
                let hold_entry = history
                    .iter()
                    .find(|entry| entry.event == COMPLETION_HELD_EVENT)
                    .expect("completion_held history entry recorded");
                let Some(TaskDecision::CompletionHeld(hold)) = &hold_entry.decision else {
                    panic!("expected typed CompletionHeld decision: {hold_entry:?}");
                };
                assert_eq!(hold.rule, "protected-feature");
                assert_eq!(hold.field, CompletionHoldField::Paths);
                assert_eq!(hold.pattern, "src/**");
                assert_eq!(hold.matched, "src/feature.txt");
                assert_eq!(hold.run_id, RUN_ID);
                assert_eq!(
                    hold_entry.note.as_deref(),
                    Some(hold.summary().as_str()),
                    "the completion_held note keeps the full hold record"
                );
                assert_eq!(
                    orbit_types::workflow::current_completion_hold(TaskStatus::Review, &history),
                    Some(hold),
                    "the task's completion_hold field keeps the full hold"
                );

                let comments = owner.host.comments(TASK_ID);
                assert_eq!(
                    comments.len(),
                    1,
                    "one system comment recorded: {comments:?}"
                );
                let comment = &comments[0].message;
                assert!(
                    comment.contains("held for review")
                        && comment.contains("protected-feature")
                        && !comment.contains('\n')
                        && !comment.contains(RUN_ID)
                        && !comment.contains("src/feature.txt")
                        && !comment.contains("src/**")
                        && !comment.contains("completion.hold"),
                    "{comment}"
                );

                let updates = owner.updates.lock().unwrap();
                assert_eq!(updates.len(), 1, "single stop update recorded: {updates:?}");
                assert_eq!(
                    updates[0].step,
                    HandoffLandingStep::Stop { repairable: false }
                );
                assert!(
                    updates[0].evidence.contains("held for review")
                        && !updates[0].evidence.contains("src/feature.txt"),
                    "{}",
                    updates[0].evidence
                );
                drop(updates);

                assert!(!fx.forge.join("merged").exists(), "no merge happened");
                let mutations = fs::read_to_string(fx.forge.join("mutations")).unwrap_or_default();
                assert!(mutations.is_empty(), "no forge mutation sent: {mutations}");
                let calls = fs::read_to_string(fx.forge.join("calls")).unwrap_or_default();
                assert!(
                    !calls.contains("pulls/42/merge"),
                    "no merge request sent: {calls}"
                );

                // A repeat of the landing for the same run and match adds no
                // second comment or completion_held entry.
                let repeat = run_land(&owner);
                assert!(
                    matches!(
                        &repeat,
                        Err(OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::CompletionHeld,
                            ..
                        })
                    ),
                    "repeat stays held: {repeat:?}"
                );
                assert_eq!(
                    owner.host.comments(TASK_ID).len(),
                    1,
                    "repeat adds no comment"
                );
                let held_entries = owner
                    .host
                    .history(TASK_ID)
                    .iter()
                    .filter(|entry| entry.event == COMPLETION_HELD_EVENT)
                    .count();
                assert_eq!(held_entries, 1, "repeat adds no completion_held entry");
            });

            // The operator saw the tag hold. A later rule must still run, and a
            // moved base branch alone keeps the approval valid without updating
            // the approved branch.
            for (also_path, moved) in [(true, false), (true, true), (false, true), (false, false)] {
                in_fresh_row(sandbox, |row| {
                    let (mut fx, host) = copied_new_setup(row);
                    // The refresh fixture advances BASE after saving the old revision.
                    if !moved {
                        fx.base_sha = git(&fx.repo, &["rev-parse", BASE]);
                    }
                    fs::write(fx.forge.join("base-applied"), "current").unwrap();
                    locked(&host.tasks)
                        .get_mut(TASK_ID)
                        .unwrap()
                        .tags
                        .push("security".into());
                    let mut rules = vec![CompletionHoldRule {
                        name: Some("sensitive".into()),
                        paths: vec![],
                        complexity_at_least: None,
                        types: vec![],
                        tags: vec!["security".into()],
                    }];
                    if also_path {
                        rules.push(CompletionHoldRule {
                            name: Some("protected-feature".into()),
                            paths: vec!["src/**".into()],
                            complexity_at_least: None,
                            types: vec![],
                            tags: vec![],
                        });
                    }
                    host.set_completion_hold_rules(rules);
                    let mut owner = accepted_landing(&fx, host);
                    owner.context.owner_distributed_completion_done = true;
                    assert!(matches!(
                        run_land(&owner),
                        Err(OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::CompletionHeld,
                            ..
                        })
                    ));
                    let history = owner.host.history(TASK_ID);
                    let held = orbit_types::workflow::current_completion_hold(
                        TaskStatus::Review,
                        &history,
                    )
                    .unwrap();
                    assert_eq!(held.rule, "sensitive");
                    owner.context.approved_hold = Some(held.clone());
                    let result = run_land(&owner);
                    if also_path {
                        assert!(
                            matches!(
                                &result,
                                Err(OrbitError::DeliveryRefused {
                                    refusal: DeliveryRefusal::CompletionHeld,
                                    ..
                                })
                            ),
                            "{result:?}"
                        );
                        let history = owner.host.history(TASK_ID);
                        assert_eq!(
                            orbit_types::workflow::current_completion_hold(
                                TaskStatus::Review,
                                &history
                            )
                            .unwrap()
                            .rule,
                            "protected-feature"
                        );
                    } else {
                        assert_eq!(result.unwrap()["phase"], "landed");
                    }
                    let calls = fs::read_to_string(fx.forge.join("calls")).unwrap_or_default();
                    assert!(
                        !calls.contains("update-branch"),
                        "approved branch must never be updated: {calls}"
                    );
                    assert_eq!(fx.forge.join("merged").exists(), !also_path);
                });
            }

            // Non-matching rule on the same fixture lands as it does today.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup(row, NEW);
                fs::write(fx.forge.join("base-applied"), "current").unwrap();
                host.set_completion_hold_rules(vec![CompletionHoldRule {
                    name: Some("docs-only".into()),
                    paths: vec!["docs/**".into()],
                    complexity_at_least: None,
                    types: Vec::new(),
                    tags: Vec::new(),
                }]);
                let mut owner = accepted_landing(&fx, host);
                owner.context.owner_distributed_completion_done = true;

                let landed = run_land(&owner)
                    .unwrap_or_else(|error| panic!("non-matching rule should land: {error}"));
                assert_eq!(landed["phase"], "landed");
                assert!(fx.forge.join("merged").exists(), "PR merged");
                assert!(
                    owner
                        .host
                        .history(TASK_ID)
                        .iter()
                        .all(|entry| entry.event != COMPLETION_HELD_EVENT),
                    "no completion_held history recorded"
                );
                assert!(owner.host.comments(TASK_ID).is_empty(), "no hold comment");
                assert!(
                    owner
                        .updates
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|update| update.step == HandoffLandingStep::Complete),
                    "landing completed"
                );
            });
        },
    );
}

/// The provider squash-merges the pull request outside this landing.
fn merged_by_somebody(fx: &Fixture) {
    let remote = fs::read_to_string(fx.forge.join("remote")).unwrap();
    let remote = std::path::Path::new(remote.trim());
    let base = git(remote, &["rev-parse", &format!("refs/heads/{BASE}")]);
    let tree = git(
        remote,
        &["rev-parse", &format!("{}^{{tree}}", fx.candidate)],
    );
    let landed = git(
        remote,
        &[
            "-c",
            "user.name=Forge",
            "-c",
            "user.email=forge@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            &base,
            "-m",
            "Squash PR 42",
        ],
    );
    git(
        remote,
        &["update-ref", &format!("refs/heads/{BASE}"), &landed, &base],
    );
    fs::write(fx.forge.join("merged"), format!("{landed}\n")).unwrap();
}

/// Record on the task the hold or the open decision `case` names.
fn keep_task(host: &DeliveryHost, case: &str) {
    use orbit_types::task::{
        DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
    };
    use orbit_types::workflow::{COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField};

    let event = if case.ends_with("hold") {
        let hold = CompletionHold {
            rule: "release-freeze".into(),
            field: CompletionHoldField::Paths,
            pattern: "src/**".into(),
            matched: "src/feature.txt".into(),
            matched_task_id: None,
            run_id: "run-1".into(),
        };
        TaskHistoryEntry::new(chrono::Utc::now(), "system", COMPLETION_HELD_EVENT)
            .with_decision(Some(TaskDecision::CompletionHeld(hold)))
    } else if case.ends_with("decision") {
        let request = DecisionRequest::new(
            TASK_ID.to_string(),
            DecisionGate::AgentRequest,
            vec![
                DecisionAnswer::plain("accept", "Accept", "Proceed"),
                DecisionAnswer::plain("hold", "Hold", "Keep held"),
            ],
            DecisionBinding::for_task(&host.get_task(TASK_ID).unwrap(), None),
            "agent_request".into(),
            chrono::Utc::now(),
        );
        let mut entry =
            TaskHistoryEntry::new(chrono::Utc::now(), "system", DECISION_REQUESTED_EVENT);
        entry.note = Some(serde_json::to_string(&request).unwrap());
        entry
    } else {
        return;
    };
    host.apply_task_automation_update(
        TASK_ID,
        TaskAutomationUpdate {
            append_history: vec![event],
            ..Default::default()
        },
    )
    .unwrap();
}

/// A commit on the pull request's branch that only the provider has.
fn follower_commit(fx: &Fixture) -> orbit_types::workflow::automation::SourceRevision {
    let remote = fs::read_to_string(fx.forge.join("remote")).unwrap();
    let remote = std::path::Path::new(remote.trim());
    let tree = git(
        remote,
        &["rev-parse", &format!("{}^{{tree}}", fx.candidate)],
    );
    let commit = git(
        remote,
        &[
            "-c",
            "user.name=Follower",
            "-c",
            "user.email=follower@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            &fx.candidate,
            "-m",
            "Follower work",
        ],
    );
    git(
        remote,
        &["update-ref", &format!("refs/heads/{BRANCH}"), &commit],
    );
    orbit_types::workflow::automation::SourceRevision { commit, tree }
}

/// Before its own merge or branch move the owner landing asks the standing
/// holds; an approval of the handoff answers the rules on every path, never an
/// open decision; and each stop says what it stopped before.
#[test]
fn the_owner_landing_asks_its_holds_on_every_path() {
    use orbit_types::task::TaskType;
    use orbit_types::workflow::{CompletionHoldRule, DeliveryRefusal};

    isolated(
        "accepted_landing::the_owner_landing_asks_its_holds_on_every_path",
        |sandbox| {
            for (case, approved, refused) in [
                (
                    "pull request, open decision",
                    true,
                    Some(("operator decision", "before merging")),
                ),
                (
                    "pull request, recorded hold",
                    false,
                    Some(("release-freeze", "before merging")),
                ),
                ("pull request, approved rule", true, None),
                (
                    "local branch, open decision",
                    true,
                    Some(("operator decision", "before merging")),
                ),
                ("already landed, approved rule", true, None),
                ("no diff, approved rule", true, None),
                (
                    "already landed, open decision",
                    true,
                    Some(("operator decision", "already-landed delivery")),
                ),
                (
                    "no diff, recorded hold",
                    false,
                    Some(("release-freeze", "delivery with no diff")),
                ),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    fs::write(fx.forge.join("base-applied"), "current").unwrap();
                    if case.ends_with("rule") {
                        host.set_completion_hold_rules(vec![CompletionHoldRule {
                            name: Some("protected-feature".into()),
                            paths: Vec::new(),
                            complexity_at_least: None,
                            types: vec![TaskType::Chore],
                            tags: Vec::new(),
                        }]);
                    }
                    keep_task(&host, case);
                    let mut owner = accepted_landing(&fx, host);
                    owner.context.owner_distributed_completion_done = true;
                    owner.context.operator_approved = approved;
                    let base = owner.context.candidate.base.clone();
                    let evidence = orbit_types::workflow::handoff::HandoffArtifactRef {
                        path: "checkpoint.json".into(),
                        sha256: "0".repeat(64),
                    };
                    let delivery = &mut owner.context.candidate.delivery;
                    if case.starts_with("local branch") {
                        // The owner's checkout stands on the landing branch.
                        git(&fx.repo, &["checkout", "-q", BASE]);
                        *delivery = HandoffDelivery::LocalCandidate;
                    } else if case.starts_with("already landed") {
                        *delivery = HandoffDelivery::AlreadyLanded {
                            covering_commit: base.commit.clone(),
                            evidence,
                        };
                    } else if case.starts_with("no diff") {
                        *delivery = HandoffDelivery::NoDiff { evidence };
                        owner.context.candidate.candidate = base.clone();
                    }
                    if !case.starts_with("pull request") {
                        owner.context.owed_hosted_checks.clear();
                    }
                    let landing_ref = format!("refs/heads/{BASE}");
                    let before = git(&fx.repo, &["rev-parse", &landing_ref]);

                    let outcome = execute_deterministic_action(
                        &owner,
                        "handoff_land",
                        &json!({}),
                        &json!({
                            "handoff_id": "accepted-fixture",
                            "run_id": RUN_ID,
                            "max_wait_seconds": 0,
                        }),
                        false,
                        &HashMap::new(),
                        None,
                    );
                    match refused {
                        Some((reason, when)) => {
                            let Err(OrbitError::DeliveryRefused {
                                refusal, message, ..
                            }) = &outcome
                            else {
                                panic!("{case}: expected a held landing, got {outcome:?}");
                            };
                            assert_eq!(*refusal, DeliveryRefusal::CompletionHeld, "{case}");
                            assert!(
                                message.contains(reason) && message.contains(when),
                                "{case}: {message}"
                            );
                            assert!(fx.merge_requests().is_empty(), "{case}: nothing is sent");
                            assert_eq!(
                                git(&fx.repo, &["rev-parse", &landing_ref]),
                                before,
                                "{case}: the branch does not move"
                            );
                        }
                        None => {
                            let landed = outcome.unwrap_or_else(|error| panic!("{case}: {error}"));
                            assert_eq!(landed["phase"], "landed", "{case}");
                        }
                    }
                });
            }
        },
    );
}

/// Under the operator's December 30, 2026 rule, an exact merged PR answers
/// the hold and rule. An open decision still stops it, and a local branch
/// move keeps all existing holds.
#[test]
fn a_delivery_made_by_somebody_else_keeps_the_holds() {
    use orbit_types::workflow::{CompletionHoldRule, DeliveryRefusal};

    isolated(
        "accepted_landing::a_delivery_made_by_somebody_else_keeps_the_holds",
        |sandbox| {
            for (case, approved, refused) in [
                ("merged, recorded hold", false, None),
                ("merged, approved hold", true, None),
                ("merged, open decision", true, Some("operator decision")),
                ("merged, matching rule", false, None),
                ("merged, approved rule", true, None),
                (
                    "branch moved, matching rule",
                    false,
                    Some("protected-feature"),
                ),
                ("branch moved, recorded hold", false, Some("release-freeze")),
                ("merged unfetched, unmatched rule", false, None),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    fs::write(fx.forge.join("base-applied"), "current").unwrap();
                    if case.ends_with("rule") {
                        host.set_completion_hold_rules(vec![CompletionHoldRule {
                            name: Some("protected-feature".into()),
                            paths: vec!["src/**".into()],
                            complexity_at_least: None,
                            types: Vec::new(),
                            tags: Vec::new(),
                        }]);
                    }
                    keep_task(&host, case);
                    let unfetched = case.contains("unfetched").then(|| follower_commit(&fx));
                    if unfetched.is_some() {
                        host.set_completion_hold_rules(vec![CompletionHoldRule {
                            name: Some("docs".into()),
                            paths: vec!["docs/**".into()],
                            complexity_at_least: None,
                            types: Vec::new(),
                            tags: Vec::new(),
                        }]);
                    }
                    let mut owner = accepted_landing(&fx, host);
                    if let Some(revision) = unfetched {
                        owner.context.candidate.candidate = revision;
                    }
                    owner.context.owner_distributed_completion_done = true;
                    owner.context.operator_approved = approved;
                    if case.starts_with("branch moved") {
                        owner.context.candidate.delivery = HandoffDelivery::LocalCandidate;
                        owner.context.owed_hosted_checks.clear();
                        git(
                            &fx.repo,
                            &["update-ref", &format!("refs/heads/{BASE}"), &fx.candidate],
                        );
                    } else {
                        merged_by_somebody(&fx);
                    }

                    let outcome = execute_deterministic_action(
                        &owner,
                        "handoff_land",
                        &json!({}),
                        &json!({
                            "handoff_id": "accepted-fixture",
                            "run_id": RUN_ID,
                            "max_wait_seconds": 0,
                        }),
                        false,
                        &HashMap::new(),
                        None,
                    );
                    let completed =
                        owner.updates.lock().unwrap().iter().any(|update| {
                            update.step == orbit_engine::HandoffLandingStep::Complete
                        });
                    match refused {
                        Some(reason) => {
                            let Err(OrbitError::DeliveryRefused {
                                refusal, message, ..
                            }) = &outcome
                            else {
                                panic!("{case}: expected a held landing, got {outcome:?}");
                            };
                            assert_eq!(*refusal, DeliveryRefusal::CompletionHeld, "{case}");
                            assert!(
                                message.contains(reason) && message.contains("did not merge"),
                                "{case}: {message}"
                            );
                            assert!(!completed, "{case}: the task is not completed");
                        }
                        None => {
                            let landed = outcome.unwrap_or_else(|error| panic!("{case}: {error}"));
                            assert_eq!(landed["phase"], "landed", "{case}");
                            assert!(completed, "{case}");
                        }
                    }
                });
            }
        },
    );
}
