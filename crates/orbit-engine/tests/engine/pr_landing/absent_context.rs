//! Real Git and provider-source proof through public completion/landing actions.

use orbit_engine::test_support::impl_test_host;
use orbit_engine::{ReviewGate, RunLifecycle};

use super::*;

pub(super) const NEW: &str = "name: CI\non:\n  pull_request:\n    branches: [agent-main]\npermissions: {}\njobs:\n  check:\n    name: Protected (${{ matrix.language }})\n    strategy:\n      matrix:\n        language: [rust]\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo check\n";

const LIVE_PR_GATE: &str = "tests/engine/pr_landing/infrastructure/fixtures/live-pr-gate.yml";

const LIVE_PR_GATE_CONTEXT: &str = "Windows cargo check (x86_64-pc-windows-msvc)";

pub(super) struct AcceptedLanding {
    host: DeliveryHost,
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

impl_test_host! { impl RuntimeHostRunSettings for AcceptedLanding {} }

impl_test_host! {
    impl RunLifecycle for AcceptedLanding {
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
    }
}

impl_test_host! {
    impl RuntimeHostProcessEnvironment for AcceptedLanding {}
}

pub(super) fn setup(sandbox: &Path, source: &str) -> (Fixture, DeliveryHost) {
    setup_with_context(sandbox, source, "Protected (rust)")
}

fn setup_with_context(sandbox: &Path, source: &str, context: &str) -> (Fixture, DeliveryHost) {
    let initial = Fixture::new(sandbox);
    initial.commit_on_base(".github/workflows/ci.yml", "name: CI\non: [pull_request]\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo test\n");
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
fn copied_new_setup(sandbox: &Path) -> (Fixture, DeliveryHost) {
    thread_local! {
        static TEMPLATE: std::cell::RefCell<Option<Fixture>> = const { std::cell::RefCell::new(None) };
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

#[test]
fn absent_context_refreshes_once_before_normal_owner_completion() {
    isolated(
        "absent_context::absent_context_refreshes_once_before_normal_owner_completion",
        |sandbox| {
            let (fx, host) = setup(sandbox, NEW);
            fs::write(fx.forge.join("lost-reply"), "lost").unwrap();
            fs::write(fx.forge.join("legacy-state"), "success").unwrap();
            fs::write(fx.forge.join("legacy-extra"), "control").unwrap();
            let mut input = fx.complete_input();
            input["auto_fix"] = json!(true);
            let completed = orbit_engine::test_support::with_vcs_retry_wait(
                |_| {},
                || action(&host, "pr_complete", &input),
            )
            .expect("verified current-base workflow refreshes without an agent");
            assert_eq!(completed["completed_task_ids"], json!([TASK_ID]));
            assert_eq!(
                fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                "update\nmerge\n"
            );
            assert_eq!(
                host.history(TASK_ID)
                    .iter()
                    .filter(|row| row.event == "pr_base_update_reserved")
                    .count(),
                1
            );
            assert!(
                pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER).is_empty(),
                "no source repair runs"
            );
            assert_ne!(
                completed["merge"]["delivery_evidence"]["head_sha"],
                fx.candidate
            );
        },
    );
}

#[test]
fn path_filtered_website_workflow_preserves_sibling_emission_recovery() {
    isolated(
        "absent_context::path_filtered_website_workflow_preserves_sibling_emission_recovery",
        |sandbox| {
            let (fx, host) = setup(sandbox, NEW);
            let website = fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../.github/workflows/website-check.yml"),
            )
            .unwrap();
            fx.commit_on_base(".github/workflows/website-check.yml", &website);
            fs::write(fx.forge.join("website-workflow"), "registered").unwrap();
            fs::write(fx.forge.join("review-approved"), "approved").unwrap();
            let proof = orbit_engine::run_private_vcs_operation(
                &orbit_common::Env::capture(),
                "ci.emission_evidence",
                &json!({
                    "workspace_path": fx.repo,
                    "pr": PR_NUMBER,
                    "head_sha": fx.candidate,
                    "head_branch": BRANCH,
                    "base_branch": BASE,
                    "accepted_base": fx.base_sha,
                    "deadline_ms": Utc::now().timestamp_millis() + 30_000,
                }),
            )
            .expect("a path-filtered sibling must not abort authenticated emission proof");
            let sources = &proof["evidence"]["base_sources"];
            assert_eq!(
                sources[".github/workflows/ci.yml"]["contexts"],
                json!(["Protected (rust)"])
            );
            assert_eq!(
                sources[".github/workflows/website-check.yml"]["contexts"],
                json!([]),
                "path-filtered checks never contribute guaranteed emission"
            );
            let mut input = fx.complete_input();
            input["auto_fix"] = json!(true);
            let completed = action(&host, "pr_complete", &input)
                .expect("a path-filtered sibling must not abort authenticated emission proof");
            assert_eq!(completed["completed_task_ids"], json!([TASK_ID]));
            assert_eq!(
                fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                "update\nmerge\n",
                "the missing sibling context permits exactly one update and merge"
            );
            assert_eq!(
                host.history(TASK_ID)
                    .iter()
                    .filter(|row| row.event == "pr_base_update_reserved")
                    .count(),
                1
            );
            assert!(pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER).is_empty());
        },
    );
}

#[test]
fn workflow_source_bounds_are_checked_during_emission_proof() {
    isolated(
        "absent_context::workflow_source_bounds_are_checked_during_emission_proof",
        |sandbox| {
            for (case, padding) in [("between_limits", 70 * 1024), ("over_limit", 256 * 1024)] {
                in_fresh_row(sandbox, |row| {
                    let mut source = NEW.to_owned();
                    source.push_str(&format!("\n# {}\n", "x".repeat(padding)));
                    if case == "between_limits" {
                        assert!(source.len() > 64 * 1024 && source.len() < 256 * 1024);
                    } else {
                        assert!(source.len() > 256 * 1024);
                    }

                    let (fx, host) = setup(row, &source);
                    fs::write(fx.forge.join("review-approved"), "approved").unwrap();
                    let mut input = fx.complete_input();
                    input["auto_fix"] = json!(true);
                    let result = action(&host, "pr_complete", &input);

                    if case == "between_limits" {
                        let completed = result.unwrap_or_else(|error| panic!("{case}: {error}"));
                        assert_eq!(completed["completed_task_ids"], json!([TASK_ID]));
                        assert_eq!(
                            fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                            "update\nmerge\n"
                        );
                    } else {
                        let error = result.expect_err(case).to_string();
                        assert!(
                            error.contains("truncated workflow emission source"),
                            "{error}"
                        );
                        assert!(!fx.forge.join("mutations").exists());
                        assert!(pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER).is_empty());
                    }
                });
            }
        },
    );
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
            owner_distributed_completion_done: false,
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
fn absent_context_refreshes_an_accepted_handoff_without_changing_acceptance() {
    isolated(
        "absent_context::absent_context_refreshes_an_accepted_handoff_without_changing_acceptance",
        |sandbox| {
            let (fx, host) = setup(sandbox, NEW);
            let host = accepted_landing(&fx, host);
            let accepted = host.context.candidate.clone();
            let landed = execute_deterministic_action(
                &host,
                "handoff_land",
                &json!({}),
                &json!({"handoff_id":"accepted-fixture","run_id":RUN_ID,"max_wait_seconds":30}),
                false,
                &HashMap::new(),
                None,
            )
            .unwrap();
            assert_eq!(landed["phase"], "landed");
            assert_eq!(
                fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                "update\nmerge\n"
            );
            let updates = host.updates.lock().unwrap();
            assert!(
                updates
                    .iter()
                    .filter_map(|row| row.observed.as_ref())
                    .all(|candidate| *candidate == accepted),
                "acceptance and native evidence stay at the original head/base"
            );
            assert!(matches!(
                updates.last().unwrap().step,
                orbit_engine::HandoffLandingStep::Complete
            ));
        },
    );
}

/// [ORB-20615] The accepted landing merges a mergeable head whose required
/// check was skipped and never failed on it, as branch protection does. A
/// skipped rerun of a check that failed on that head still refuses.
#[test]
fn regression_never_failed_skipped_required_check_lands_accepted_handoff() {
    isolated(
        "absent_context::regression_never_failed_skipped_required_check_lands_accepted_handoff",
        |sandbox| {
            for (case, failed, lands) in [
                ("never_failed", "", true),
                ("failed_then_skipped", "Protected (rust)\n", false),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    let mut host = accepted_landing(&fx, host);
                    // An owed hosted check needs an explicit success; this
                    // case is about branch-protection required checks only.
                    host.context.owed_hosted_checks.clear();
                    // Already current with its base, so no refresh re-gates it.
                    fs::write(fx.forge.join("base-applied"), "current").unwrap();
                    fs::write(fx.forge.join("required-skipped"), "").unwrap();
                    fs::write(fx.forge.join("failed-history"), failed).unwrap();
                    let landed = execute_deterministic_action(
                        &host,
                        "handoff_land",
                        &json!({}),
                        &json!({"handoff_id":"accepted-fixture","run_id":RUN_ID,"max_wait_seconds":30}),
                        false,
                        &HashMap::new(),
                        None,
                    );
                    let merged = fs::read_to_string(fx.forge.join("mutations"))
                        .unwrap_or_default()
                        .contains("merge");
                    assert_eq!(merged, lands, "{case}: {landed:?}");
                    if lands {
                        assert_eq!(landed.unwrap()["phase"], "landed", "{case}");
                    }
                });
            }
        },
    );
}

#[test]
fn review_decision_variants_gate_accepted_landing_and_preserve_spelling() {
    isolated(
        "absent_context::review_decision_variants_gate_accepted_landing_and_preserve_spelling",
        |sandbox| {
            struct Case {
                label: &'static str,
                raw: Option<&'static str>,
                missing: bool,
                lands: bool,
                review: Option<Value>,
            }
            let cases: &[Case] = &[
                Case {
                    label: "approved",
                    raw: Some("\"APPROVED\""),
                    missing: false,
                    lands: true,
                    review: None,
                },
                Case {
                    label: "review_required",
                    raw: Some("\"REVIEW_REQUIRED\""),
                    missing: false,
                    lands: false,
                    review: Some(
                        json!({"value":"REVIEW_REQUIRED","original_chars":15,"truncated":false}),
                    ),
                },
                Case {
                    label: "changes_requested",
                    raw: Some("\"CHANGES_REQUESTED\""),
                    missing: false,
                    lands: false,
                    review: Some(
                        json!({"value":"CHANGES_REQUESTED","original_chars":17,"truncated":false}),
                    ),
                },
                Case {
                    label: "unknown",
                    raw: Some("\"Future_Decision\""),
                    missing: false,
                    lands: false,
                    review: Some(
                        json!({"value":"Future_Decision","original_chars":15,"truncated":false}),
                    ),
                },
                Case {
                    label: "lowercase",
                    raw: Some("\"approved\""),
                    missing: false,
                    lands: false,
                    review: Some(json!({"value":"approved","original_chars":8,"truncated":false})),
                },
                Case {
                    label: "padded",
                    raw: Some("\" APPROVED \""),
                    missing: false,
                    lands: false,
                    review: Some(
                        json!({"value":" APPROVED ","original_chars":10,"truncated":false}),
                    ),
                },
                Case {
                    label: "whitespace",
                    raw: Some("\" \""),
                    missing: false,
                    lands: false,
                    review: Some(json!({"value":" ","original_chars":1,"truncated":false})),
                },
                Case {
                    label: "empty",
                    raw: Some("\"\""),
                    missing: false,
                    lands: true,
                    review: None,
                },
                Case {
                    label: "null",
                    raw: Some("null"),
                    missing: false,
                    lands: true,
                    review: None,
                },
                Case {
                    label: "missing",
                    raw: None,
                    missing: true,
                    lands: false,
                    review: Some(json!({"state":"unavailable"})),
                },
                Case {
                    label: "numeric",
                    raw: Some("42"),
                    missing: false,
                    lands: false,
                    review: Some(json!({"state":"unavailable"})),
                },
            ];
            for case in cases {
                let (label, raw, missing, lands, expected_review) =
                    (case.label, case.raw, case.missing, case.lands, &case.review);
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    if missing {
                        fs::write(fx.forge.join("review-missing"), "missing").unwrap();
                    } else if let Some(raw) = raw {
                        fs::write(fx.forge.join("review-raw"), raw).unwrap();
                    }
                    let host = accepted_landing(&fx, host);
                    let result = execute_deterministic_action(
                        &host,
                        "handoff_land",
                        &json!({}),
                        &json!({"handoff_id":"accepted-fixture","run_id":RUN_ID,"max_wait_seconds":30}),
                        false,
                        &HashMap::new(),
                        None,
                    );
                    if lands {
                        let landed = result.unwrap_or_else(|e| panic!("{label}: {e}"));
                        assert_eq!(landed["phase"], "landed", "{label}");
                        assert_eq!(
                            fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                            "update\nmerge\n",
                            "{label}: only approved/not-applicable refresh and merge"
                        );
                    } else {
                        assert!(result.is_err(), "{label}: must refuse, got {result:?}");
                        assert!(
                            !fx.forge.join("mutations").exists(),
                            "{label}: refused review must request no mutation"
                        );
                        let updates = host.updates.lock().unwrap();
                        let stopped = updates.last().expect("refusal update");
                        let evidence: Value = serde_json::from_str(&stopped.evidence).unwrap();
                        assert_eq!(
                            &evidence["observation"]["pr"]["review"],
                            expected_review.as_ref().unwrap(),
                            "{label}: diagnostic preserves provider spelling/state"
                        );
                    }
                });
            }
        },
    );
}

#[test]
fn unsupported_or_unproven_emission_never_updates_or_repairs() {
    isolated(
        "absent_context::unsupported_or_unproven_emission_never_updates_or_repairs",
        |sandbox| {
            for case in [
                "dynamic_name",
                "dynamic_runner",
                "missing_steps",
                "invalid_job",
                "condition",
                "needs",
                "paths",
                "paths-ignore",
                "wrong_branch",
                "wrong_event",
                "old_emits",
                "foreign_app",
                "truncated",
                "auth",
                "review",
                "changed_policy",
                "changed_head",
                "rewound_base",
                "failed_fetch",
                "push",
                "no-runs",
                "source-truncated",
                "legacy-pending",
                "legacy-failed",
            ] {
                in_fresh_row(sandbox, |row| {
                    let source = match case {
                        "dynamic_name" => {
                            NEW.replace("${{ matrix.language }}", "${{ github.actor }}")
                        }
                        "dynamic_runner" => {
                            NEW.replace("runs-on: ubuntu-latest", "runs-on: ${{ github.actor }}")
                        }
                        "missing_steps" => {
                            NEW.replace("    steps:\n      - run: echo check\n", "    steps: []\n")
                        }
                        "invalid_job" => NEW.replace("  check:", "  1check:"),
                        "condition" => {
                            NEW.replace("    name:", "    if: github.actor == 'owner'\n    name:")
                        }
                        "needs" => NEW.replace("    name:", "    needs: unknown\n    name:"),
                        "paths" => {
                            NEW.replace("    branches:", "    paths: ['src/**']\n    branches:")
                        }
                        "paths-ignore" => NEW.replace(
                            "    branches:",
                            "    paths-ignore: ['docs/**']\n    branches:",
                        ),
                        "wrong_branch" => NEW.replace("branches: [agent-main]", "branches: [main]"),
                        "wrong_event" => NEW.replace("pull_request:", "push:"),
                        _ => NEW.into(),
                    };
                    let (fx, host) = if source == NEW {
                        copied_new_setup(row)
                    } else {
                        setup(row, &source)
                    };
                    if matches!(case, "legacy-pending" | "legacy-failed") {
                        fs::write(
                            fx.forge.join("legacy-state"),
                            if case == "legacy-pending" {
                                "pending"
                            } else {
                                "failure"
                            },
                        )
                        .unwrap();
                        fs::write(fx.forge.join("legacy-extra"), "control").unwrap();
                    }
                    if case == "old_emits" {
                        git(
                            &fx.repo,
                            &["merge", "--no-ff", "-qm", "Already emits", BASE],
                        );
                        git(&fx.repo, &["push", "origin", BRANCH]);
                    }
                    if matches!(
                        case,
                        "foreign_app"
                            | "truncated"
                            | "auth"
                            | "review"
                            | "changed_policy"
                            | "changed_head"
                            | "push"
                            | "no-runs"
                            | "source-truncated"
                    ) {
                        fs::write(fx.forge.join(case), "control").unwrap();
                    }
                    if case == "rewound_base" {
                        git(
                            &fx.repo,
                            &[
                                "--git-dir",
                                path_str(&fx.forge.join("orbit/test.git")),
                                "update-ref",
                                &format!("refs/heads/{BASE}"),
                                &fx.base_sha,
                            ],
                        );
                    }
                    if case == "failed_fetch" {
                        git(
                            &fx.repo,
                            &["remote", "set-url", "origin", "/nonexistent/orbit/test.git"],
                        );
                    }
                    let mut input = fx.complete_input();
                    input["auto_fix"] = json!(true);
                    input["max_wait_seconds"] = json!(1);
                    if case == "old_emits" {
                        input["published_head_sha"] = json!(fx.head());
                        input["reviewed_head_sha"] = json!(fx.head());
                    }
                    let failure = action(&host, "pr_complete", &input).unwrap_err();
                    assert!(
                        !failure
                            .to_string()
                            .contains("completion_observation_unavailable:"),
                        "unproven, changed or refused evidence is never a resumable read: \
                         {case}: {failure}"
                    );
                    assert!(
                        !fx.forge.join("mutations").exists(),
                        "no update/merge: {case}"
                    );
                    assert!(
                        pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER).is_empty(),
                        "no source agent: {case}"
                    );
                });
            }
        },
    );
}

// Capture the action's causal error before a missing marker can obscure it.
fn refresh_diagnostics(
    fx: &Fixture,
    host: &DeliveryHost,
    mode: &str,
    now: u64,
    result: &Result<Value, OrbitError>,
) -> String {
    let reservations = orbit_types::workflow::pr_base_update_reservations(&host.history(TASK_ID))
        .map(|rows| {
            rows.into_iter()
                .map(|row| {
                    json!({
                        "head": row.head_sha, "base": row.base_sha, "deadline_ms": row.deadline_ms,
                        "execution": row.execution,
                    })
                })
                .collect::<Vec<_>>()
        });
    let calls = fx.forge_calls();
    let tail = calls
        .iter()
        .rev()
        .take(16)
        .rev()
        .map(|call| call.chars().take(512).collect::<String>())
        .collect::<Vec<_>>();
    format!(
        "mode={mode} now={now} action={} mutations={:?} reservation_marker={:?} reservations={reservations:?} provider_calls={} tail={tail:?} delay_entered={} delay_finished={}",
        match result {
            Ok(value) => value.to_string(),
            Err(error) => error.to_string(),
        },
        fs::read_to_string(fx.forge.join("mutations")),
        fs::read_to_string(fx.forge.join("base-reserved")),
        calls.len(),
        fx.forge.join("read-delay-entered").exists(),
        fx.forge.join("read-delay-finished").exists(),
    )
}

#[test]
fn completion_retries_transient_repository_and_merge_policy_lookups() {
    isolated(
        "absent_context::completion_retries_transient_repository_and_merge_policy_lookups",
        |sandbox| {
            for matched in ["repo view", "autoMergeAllowed"] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    fs::write(fx.forge.join("base-applied"), "current").unwrap();
                    fs::write(fx.forge.join("fault-match"), matched).unwrap();
                    fs::write(
                        fx.forge.join("fault-stderr"),
                        "Post \"https://api.github.com/graphql\": net/http: TLS handshake timeout",
                    )
                    .unwrap();

                    let completed = action(&host, "pr_complete", &fx.complete_input())
                        .expect("a one-shot read failure must recover within completion");

                    assert!(fx.forge.join("fault-hit").exists(), "{matched}");
                    assert_eq!(
                        fx.forge_calls()
                            .iter()
                            .filter(|call| call.contains(matched))
                            .count(),
                        2,
                        "{matched}: the failed read is retried once"
                    );
                    assert_eq!(completed["merge"]["merged"], true, "{matched}");
                    assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{matched}");
                    assert_eq!(host.landings().len(), 1, "{matched}");
                    assert_eq!(
                        fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                        "merge\n",
                        "{matched}: one merge and no branch update"
                    );
                    assert!(
                        host.comments(TASK_ID).is_empty(),
                        "{matched}: no failure recorded"
                    );
                });
            }
        },
    );
}

/// [ORB-16307] Only a transport failure of an authenticated read made before
/// any mutation, within the cumulative budget, is a resumable completion
/// observation. Permanent or credential refusals, an exhausted budget and
/// durable mutation provenance keep their own failure.
#[test]
fn transient_prerequisite_read_resumes_only_before_any_mutation() {
    const TLS: &str = "Get \"https://api.github.com/graphql\": net/http: TLS handshake timeout";
    isolated(
        "absent_context::transient_prerequisite_read_resumes_only_before_any_mutation",
        |sandbox| {
            for (case, matched, stderr, resumable) in [
                ("emission_status", "/status?", TLS, true),
                (
                    "emission_gateway",
                    "/status?",
                    "gh: Service Unavailable (HTTP 503)",
                    true,
                ),
                ("emission_policy", "requiredStatusChecks", TLS, true),
                ("required_checks", "statusCheckRollup", TLS, true),
                ("merge_policy", "autoMergeAllowed", TLS, true),
                (
                    "forbidden",
                    "/status?",
                    "gh: Resource not accessible by integration (HTTP 403)",
                    false,
                ),
                (
                    "credentials",
                    "/status?",
                    "gh: Bad credentials (HTTP 401)",
                    false,
                ),
                ("not_found", "/status?", "gh: Not Found (HTTP 404)", false),
                ("expired_budget", "/status?", TLS, false),
                ("unknown_merge_outcome", "/status?", TLS, false),
                ("after_base_update", "autoMergeAllowed", TLS, false),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    fs::write(fx.forge.join("fault-match"), matched).unwrap();
                    fs::write(fx.forge.join("fault-stderr"), stderr).unwrap();
                    if matched == "autoMergeAllowed" {
                        // Merge-policy reads retry in-process. Exhaust those
                        // attempts before checking resumable observation rules.
                        fs::write(fx.forge.join("fault-repeat"), "repeat").unwrap();
                    }
                    // Under auto-fix a blocked head's current-gates read makes the
                    // same snapshot reads before absent-context recovery, and its
                    // failure only leaves the wait unrefined. Inject the fault
                    // into recovery's own read, the second one.
                    if matches!(matched, "/status?" | "requiredStatusChecks") {
                        fs::write(fx.forge.join("fault-nth"), "2").unwrap();
                    }
                    if case == "merge_policy" {
                        // Already current and passing: the first read is the merge policy.
                        fs::write(fx.forge.join("base-applied"), "current").unwrap();
                    }
                    if case == "unknown_merge_outcome" {
                        RunLifecycle::apply_task_automation_update(
                            &host,
                            TASK_ID,
                            TaskAutomationUpdate {
                                append_history: vec![TaskHistoryEntry {
                                    actor: None,
                                    at: Utc::now(),
                                    by: "system".into(),
                                    event:
                                        orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT
                                            .into(),
                                    note: Some("{}".into()),
                                    from_status: None,
                                    to_status: None,
                                    operation_id: None,
                                    decision: None,
                                    surface: None,
                                    caller: None,
                                }],
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    }
                    let mut input = fx.complete_input();
                    input["auto_fix"] = json!(true);
                    input["max_wait_seconds"] = json!(600);
                    let hit = fx.forge.join("fault-hit");
                    let failure = orbit_engine::test_support::with_prerequisite_clock(
                        move || {
                            let now = u64::try_from(
                                std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap()
                                    .as_millis(),
                            )
                            .unwrap();
                            // The budget runs out while the failed read is outstanding.
                            if case == "expired_budget" && hit.exists() {
                                now + 601_000
                            } else {
                                now
                            }
                        },
                        |_, _| {},
                        || action(&host, "pr_complete", &input),
                    )
                    .unwrap_err()
                    .to_string();
                    assert!(
                        fx.forge.join("fault-hit").exists(),
                        "{case}: the injected read ran: {failure}"
                    );
                    if matched == "autoMergeAllowed" {
                        assert_eq!(
                            fx.forge_state("fault-seen").as_deref(),
                            Some("3"),
                            "{case}: persistent merge-policy failures stop at three attempts"
                        );
                    }
                    assert_eq!(
                        failure.contains("completion_observation_unavailable:"),
                        resumable,
                        "{case}: {failure}"
                    );
                    let mutations =
                        fs::read_to_string(fx.forge.join("mutations")).unwrap_or_default();
                    let reservations = host
                        .history(TASK_ID)
                        .iter()
                        .filter(|row| row.event == "pr_base_update_reserved")
                        .count();
                    if case == "after_base_update" {
                        assert_eq!(mutations, "update\n", "{case}");
                        assert_eq!(reservations, 1, "{case}");
                    } else {
                        assert_eq!(mutations, "", "{case}: no update or merge");
                        assert_eq!(reservations, 0, "{case}");
                    }
                    assert!(
                        pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER).is_empty(),
                        "{case}: no source agent"
                    );
                });
            }
        },
    );
}

#[test]
fn reserved_refresh_observes_lost_unapplied_and_pending_outcomes_without_another_write() {
    isolated(
        "absent_context::reserved_refresh_observes_lost_unapplied_and_pending_outcomes_without_another_write",
        |sandbox| {
            for mode in [
                "no-apply",
                "gates-pending",
                "policy-after",
                "foreign-after",
                "clean-missing",
                "unreadable-after",
                "revision-after",
                "legacy-substitute",
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = setup(row, NEW);
                    fs::write(fx.forge.join(mode), "control").unwrap();
                    if mode == "no-apply" {
                        fs::write(fx.forge.join("delay-read"), "control").unwrap();
                    }
                    let mut input = fx.complete_input();
                    input["auto_fix"] = json!(true);
                    // Reservation expiry is a logical-clock transition, not a
                    // one-second allowance for native provider/Git processes.
                    let started = 1_000;
                    let wait_seconds = 30;
                    let deadline = started + wait_seconds * 1_000;
                    input["max_wait_seconds"] = json!(wait_seconds);
                    input["poll_interval_seconds"] = json!(wait_seconds);
                    let mut original_reservation = None;
                    for (phase, now) in [
                        ("initial", started),
                        ("replay", started),
                        ("expired resume", deadline + 1),
                    ] {
                        let clock = std::rc::Rc::new(std::cell::Cell::new(now));
                        let read_clock = std::rc::Rc::clone(&clock);
                        let wait_clock = std::rc::Rc::clone(&clock);
                        let result = orbit_engine::test_support::with_prerequisite_clock(
                            move || read_clock.get(),
                            |_, _| {},
                            || {
                                orbit_engine::test_support::with_vcs_retry_wait(
                                    move |duration| {
                                        wait_clock.set(
                                            wait_clock.get()
                                                + u64::try_from(duration.as_millis()).unwrap(),
                                        );
                                    },
                                    || action(&host, "pr_complete", &input),
                                )
                            },
                        );
                        let diagnostics = format!(
                            "phase={phase} {}",
                            refresh_diagnostics(&fx, &host, mode, now, &result)
                        );
                        assert!(result.is_err(), "{diagnostics}");
                        assert_eq!(
                            fs::read_to_string(fx.forge.join("mutations")).unwrap_or_else(
                                |error| panic!("{diagnostics}; marker read: {error}")
                            ),
                            "update\n",
                            "one write across polls, replay and expired resume: {diagnostics}"
                        );
                        let reservations = orbit_types::workflow::pr_base_update_reservations(
                            &host.history(TASK_ID),
                        )
                        .unwrap_or_else(|error| panic!("{diagnostics}; reservation: {error}"));
                        assert_eq!(reservations.len(), 1, "{diagnostics}");
                        let reservation = &reservations[0];
                        assert_eq!(reservation.deadline_ms, deadline, "{diagnostics}");
                        if let Some(original) = &original_reservation {
                            assert_eq!(
                                reservation, original,
                                "reservation cannot renew: {diagnostics}"
                            );
                        } else {
                            original_reservation = Some(reservation.clone());
                        }
                        if phase == "expired resume" {
                            assert!(
                                result
                                    .unwrap_err()
                                    .to_string()
                                    .contains("completion deadline expired"),
                                "the original reservation deadline refuses resume: {diagnostics}"
                            );
                        }
                        if mode == "no-apply" {
                            assert!(
                                fx.forge.join("read-delay-finished").exists(),
                                "controlled slow read finishes before reservation: {diagnostics}"
                            );
                        }
                        assert!(
                            pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER).is_empty(),
                            "no code agent: {mode}"
                        );
                    }
                });
            }
        },
    );
}

#[test]
fn live_pr_gate_emission_contract_and_push_only_platform_workflows() {
    isolated(
        "absent_context::live_pr_gate_emission_contract_and_push_only_platform_workflows",
        |sandbox| {
            // The live-PR gate shape, frozen from the retired Windows workflow:
            // a missing check it emits is proven and repaired by one update.
            in_fresh_row(sandbox, |row| {
                let source =
                    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(LIVE_PR_GATE))
                        .unwrap();
                let (fx, host) = setup_with_context(row, &source, LIVE_PR_GATE_CONTEXT);
                let mut input = fx.complete_input();
                input["auto_fix"] = json!(true);
                action(&host, "pr_complete", &input)
                    .unwrap_or_else(|error| panic!("{LIVE_PR_GATE}: {error}"));
                assert_eq!(
                    fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                    "update\nmerge\n"
                );
            });
            // The repository's own ci.yml gates its required jobs on the
            // change-scope job, and a full-mode head reports `Docs guards` as
            // skipped. Every mutation of that exact scope shape still refuses.
            let ci_source = fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml"),
            )
            .unwrap();
            let ci = || -> Value { serde_yaml::from_str(&ci_source).unwrap() };
            // Keep the live source exact for the full-workflow case below. The
            // mutation cases only exercise emission metadata, so discard large
            // unrelated step bodies after parsing to keep their fixtures within
            // the production source bound despite YAML scalar reformatting.
            let compact = |source: &Value| {
                let mut source = source.clone();
                for (id, job) in source["jobs"].as_object_mut().unwrap() {
                    if !matches!(id.as_str(), "pr-state" | "scope") {
                        job["steps"] = json!([{"run":"true"}]);
                    }
                }
                source
            };
            let full = |row: &Path, source: &Value| {
                let source = serde_yaml::to_string(&compact(source)).unwrap();
                let (fx, host) = setup_with_context(row, &source, "Check / Clippy / Test");
                fs::write(fx.forge.join("scope-checks"), "full").unwrap();
                let mut input = fx.complete_input();
                input["auto_fix"] = json!(true);
                (fx, action(&host, "pr_complete", &input))
            };
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup_with_context(row, &ci_source, "Check / Clippy / Test");
                fs::write(fx.forge.join("scope-checks"), "full").unwrap();
                let mut input = fx.complete_input();
                input["auto_fix"] = json!(true);
                let result = action(&host, "pr_complete", &input);
                result.unwrap_or_else(|error| panic!("ci.yml: {error}"));
                assert_eq!(
                    fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                    "update\nmerge\n"
                );
            });
            // A job behind the full scope gate may also need sibling jobs
            // that are behind that same gate and need nothing else. `peers`
            // adds five such jobs; `need` appends to a job's `needs`.
            let peers = |source: &mut Value| {
                for id in ["peer-1", "peer-2", "peer-3", "peer-4", "peer-5"] {
                    source["jobs"][id] = json!({
                        "needs": source["jobs"]["ci"]["needs"],
                        "if": source["jobs"]["ci"]["if"],
                        "runs-on": "ubuntu-latest",
                        "steps": [{"run": "true"}],
                    });
                }
            };
            let need = |source: &mut Value, job: &str, siblings: &[&str]| {
                source["jobs"][job]["needs"]
                    .as_array_mut()
                    .unwrap()
                    .extend(siblings.iter().map(|sibling| json!(sibling)));
            };
            // One job needs a single sibling and `ci` needs four: both report
            // under their own names whatever the siblings do, so the missing
            // check is still proven and repaired by one update.
            in_fresh_row(sandbox, |row| {
                let mut source = ci();
                peers(&mut source);
                need(&mut source, "peer-5", &["peer-1"]);
                need(&mut source, "ci", &["peer-1", "peer-2", "peer-3", "peer-4"]);
                let (fx, result) = full(row, &source);
                result.unwrap_or_else(|error| panic!("sibling needs: {error}"));
                assert_eq!(
                    fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                    "update\nmerge\n"
                );
            });
            for case in [
                "scope_script",
                "scope_output",
                "scope_condition",
                "scope_failure",
                "scope_step",
                "always",
                "needs",
                "sibling_unknown",
                "sibling_self",
                "sibling_repeated",
                "sibling_other_shape",
                "sibling_chained",
                "sibling_excess",
                "sibling_docs_dependent",
                "sibling_dependent_condition",
                "stale_open_fallback",
                "stale_closed_fallback",
                "stale_event_fallback",
                "unknown_condition",
                "scope_unknown_condition",
                "count_output",
                "scope_count",
                "live_endpoint",
                "live_output",
                "live_shell",
                "live_environment",
                "conditional_live_step",
                "extra_live_step",
                "count_injection",
            ] {
                in_fresh_row(sandbox, |row| {
                    let mut source = ci();
                    let scope = &mut source["jobs"]["scope"];
                    match case {
                        "scope_script" => {
                            scope["steps"][1]["run"] = json!("scripts/ci-change-scope.sh --docs")
                        }
                        "scope_output" => {
                            scope["outputs"]["mode"] = json!("${{ steps.foreign.outputs.mode }}")
                        }
                        "scope_condition" => {
                            scope["if"] = json!(
                                scope["if"]
                                    .as_str()
                                    .unwrap()
                                    .replace(" }}", " && github.actor == 'owner' }}")
                            )
                        }
                        "scope_failure" => {
                            scope.as_object_mut().unwrap().remove("continue-on-error");
                        }
                        "scope_step" => {
                            scope["steps"][1]["env"]["EVENT"] = json!("push");
                        }
                        "always" => {
                            source["jobs"]["ci"]["if"] = json!(
                                source["jobs"]["ci"]["if"]
                                    .as_str()
                                    .unwrap()
                                    .replace(" }}", " && always() }}")
                            )
                        }
                        "needs" => {
                            source["jobs"]["ci"]["needs"]
                                .as_array_mut()
                                .unwrap()
                                .push(json!("docs"));
                        }
                        "sibling_unknown" => need(&mut source, "ci", &["absent"]),
                        "sibling_self" => need(&mut source, "ci", &["ci"]),
                        "sibling_repeated" => {
                            peers(&mut source);
                            need(&mut source, "ci", &["peer-1", "peer-1"]);
                        }
                        // An unconditional job is admitted by itself, but it is
                        // not behind the dependent's gate.
                        "sibling_other_shape" => {
                            peers(&mut source);
                            let peer = source["jobs"]["peer-1"].as_object_mut().unwrap();
                            peer.remove("needs");
                            peer.remove("if");
                            need(&mut source, "ci", &["peer-1"]);
                        }
                        "sibling_chained" => {
                            peers(&mut source);
                            need(&mut source, "peer-1", &["peer-2"]);
                            need(&mut source, "ci", &["peer-1"]);
                        }
                        "sibling_excess" => {
                            peers(&mut source);
                            need(
                                &mut source,
                                "ci",
                                &["peer-1", "peer-2", "peer-3", "peer-4", "peer-5"],
                            );
                        }
                        "sibling_docs_dependent" => {
                            peers(&mut source);
                            need(&mut source, "docs", &["peer-1"]);
                        }
                        "sibling_dependent_condition" => {
                            peers(&mut source);
                            need(&mut source, "ci", &["peer-1"]);
                            source["jobs"]["ci"]["if"] = json!(
                                source["jobs"]["ci"]["if"]
                                    .as_str()
                                    .unwrap()
                                    .replace(" }}", " && github.actor == 'owner' }}")
                            );
                        }
                        "unknown_condition" | "scope_unknown_condition" => {
                            let job = if case == "unknown_condition" {
                                "ci"
                            } else {
                                "scope"
                            };
                            source["jobs"][job]["if"] = json!(
                                source["jobs"][job]["if"]
                                    .as_str()
                                    .unwrap()
                                    .replace(" || needs.pr-state.outputs.state == 'unknown'", "")
                            );
                        }
                        "count_output" => {
                            source["jobs"]["pr-state"]["outputs"]["changed_files"] =
                                json!("${{ steps.foreign.outputs.changed_files }}");
                        }
                        "scope_count" => {
                            scope["steps"][1]["env"]["PR_CHANGED_FILES"] =
                                json!("${{ github.event.pull_request.changed_files }}");
                        }
                        "live_output" => {
                            source["jobs"]["pr-state"]["outputs"]["state"] =
                                json!("${{ steps.foreign.outputs.state }}");
                        }
                        "extra_live_step" => {
                            source["jobs"]["pr-state"]["steps"]
                                .as_array_mut()
                                .unwrap()
                                .push(json!({"run": "echo state=closed >> \"$GITHUB_OUTPUT\""}));
                        }
                        _ => {
                            let step = &mut source["jobs"]["pr-state"]["steps"][0];
                            match case {
                                "live_shell" => step["shell"] = json!("python"),
                                "live_environment" => {
                                    step["env"]["GH_REPO"] = json!("foreign/repository")
                                }
                                "conditional_live_step" => step["if"] = json!(false),
                                _ => {
                                    let (from, to) = match case {
                                        "stale_open_fallback" => {
                                            ("'state=unknown'", "'state=open'")
                                        }
                                        "stale_closed_fallback" => {
                                            ("'state=unknown'", "'state=closed'")
                                        }
                                        "stale_event_fallback" => (
                                            "'state=unknown'",
                                            "'state=${{ github.event.pull_request.state }}'",
                                        ),
                                        "live_endpoint" => ("/pulls/", "/issues/"),
                                        "count_injection" => ("== \"number\"", "== \"string\""),
                                        _ => panic!("unknown case: {case}"),
                                    };
                                    let command = step["run"].as_str().unwrap();
                                    assert!(
                                        command.contains(from),
                                        "counterfactual must change the workflow: {case}"
                                    );
                                    step["run"] = json!(command.replace(from, to));
                                }
                            }
                        }
                    }
                    let (fx, result) = full(row, &source);
                    assert!(result.is_err(), "{case}");
                    assert!(
                        !fx.forge.join("mutations").exists(),
                        "unknown live-state or change-scope semantics cannot update: {case}"
                    );
                });
            }
            // macOS runs only on agent-main pushes, so a pull request can never
            // emit its checks: a missing one must not prompt a branch update.
            in_fresh_row(sandbox, |row| {
                let source = fs::read_to_string(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../.github/workflows/ci-macos.yml"),
                )
                .unwrap();
                let (fx, host) = setup_with_context(row, &source, "macOS Sandbox");
                let mut input = fx.complete_input();
                input["auto_fix"] = json!(true);
                assert!(action(&host, "pr_complete", &input).is_err());
                assert!(
                    !fx.forge.join("mutations").exists(),
                    "a push-only workflow cannot update the branch"
                );
            });
            for case in ["endpoint", "output", "condition", "conditional_step"] {
                in_fresh_row(sandbox, |row| {
                    let mut source: Value = serde_yaml::from_str(
                        &fs::read_to_string(
                            Path::new(env!("CARGO_MANIFEST_DIR")).join(LIVE_PR_GATE),
                        )
                        .unwrap(),
                    )
                    .unwrap();
                    match case {
                        "endpoint" => {
                            source["jobs"]["pr-state"]["steps"][0]["run"] = json!(
                                source["jobs"]["pr-state"]["steps"][0]["run"]
                                    .as_str()
                                    .unwrap()
                                    .replace("/pulls/", "/issues/")
                            )
                        }
                        "output" => {
                            source["jobs"]["pr-state"]["outputs"]["state"] =
                                json!("${{ steps.foreign.outputs.state }}")
                        }
                        "condition" => {
                            source["jobs"]["windows-check"]["if"] = json!("${{ always() }}")
                        }
                        _ => source["jobs"]["pr-state"]["steps"][0]["if"] = json!(false),
                    }
                    let (fx, host) = setup_with_context(
                        row,
                        &serde_yaml::to_string(&source).unwrap(),
                        LIVE_PR_GATE_CONTEXT,
                    );
                    let mut input = fx.complete_input();
                    input["auto_fix"] = json!(true);
                    assert!(action(&host, "pr_complete", &input).is_err(), "{case}");
                    assert!(
                        !fx.forge.join("mutations").exists(),
                        "unknown live-state semantics cannot update: {case}"
                    );
                });
            }
        },
    );
}

#[test]
fn expired_refresh_still_settles_an_exact_existing_merge_without_another_provider_write() {
    isolated(
        "absent_context::expired_refresh_still_settles_an_exact_existing_merge_without_another_provider_write",
        |sandbox| {
            let (fx, host) = setup(sandbox, NEW);
            let host = accepted_landing(&fx, host);
            fs::write(fx.forge.join("gates-pending"), "pending").unwrap();
            fs::write(fx.forge.join("delay-read"), "control").unwrap();
            let started = 1_000;
            let wait_seconds = 30;
            let deadline = started + wait_seconds * 1_000;
            let input = json!({
                "handoff_id":"accepted-fixture","run_id":RUN_ID,
                "max_wait_seconds":wait_seconds,"poll_interval_seconds":wait_seconds,
            });
            let land = || {
                execute_deterministic_action(
                    &host,
                    "handoff_land",
                    &json!({}),
                    &input,
                    false,
                    &HashMap::new(),
                    None,
                )
            };
            let first = orbit_engine::test_support::with_prerequisite_clock(
                move || started,
                |_, _| {},
                || orbit_engine::test_support::with_vcs_retry_wait(|_| {}, land),
            );
            let diagnostics =
                refresh_diagnostics(&fx, &host.host, "gates-pending", started, &first);
            assert!(first.is_err(), "{diagnostics}");
            assert_eq!(
                fs::read_to_string(fx.forge.join("mutations"))
                    .unwrap_or_else(|error| panic!("{diagnostics}; marker read: {error}")),
                "update\n",
                "the initial action reserved and requested the update: {diagnostics}"
            );
            let reservations =
                orbit_types::workflow::pr_base_update_reservations(&host.host.history(TASK_ID))
                    .unwrap_or_else(|error| panic!("{diagnostics}; reservation: {error}"));
            assert_eq!(reservations.len(), 1, "{diagnostics}");
            assert_eq!(reservations[0].deadline_ms, deadline, "{diagnostics}");
            assert!(
                fx.forge.join("read-delay-finished").exists(),
                "controlled slow read finishes before reservation: {diagnostics}"
            );
            // The fixture provider completes the already requested external work
            // after the owner's bounded wait. No claim/receipt is edited.
            fs::remove_file(fx.forge.join("gates-pending")).unwrap();
            let head = git(
                &fx.repo,
                &[
                    "ls-remote",
                    "--heads",
                    "origin",
                    &format!("refs/heads/{BRANCH}"),
                ],
            )
            .split_whitespace()
            .next()
            .unwrap()
            .to_string();
            let merged = orbit_common::process::run_bounded_capped(
                Command::new(sandbox.join("bin/gh")).args([
                    "api",
                    "repos/{owner}/{repo}/pulls/42/merge",
                    "--method",
                    "PUT",
                    "-f",
                    &format!("sha={head}"),
                ]),
                Duration::from_secs(10),
                4096,
            )
            .unwrap();
            assert!(merged.status.success(), "{diagnostics}; merge: {merged:?}");
            let settled = orbit_engine::test_support::with_prerequisite_clock(
                move || deadline + 1,
                |_, _| {},
                land,
            )
            .unwrap();
            assert_eq!(settled["phase"], "landed");
            assert_eq!(
                fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                "update\nmerge\n",
                "expiry grants readback, never another external mutation"
            );
        },
    );
}

/// Shared provider fixture for the public handoff landing regressions.
pub(crate) fn adopted_policy_cases(cases: &[&str]) {
    let parent = tempfile::tempdir().unwrap();
    for case in cases {
        in_fresh_row(parent.path(), |row| {
            let (fx, host) = setup(row, NEW);
            let mut host = accepted_landing(&fx, host);
            host.context.owed_hosted_checks = vec!["test".into()];
            let accepted = host.context.candidate.clone();
            // An external provider cleanly merges the current base into the
            // accepted head, without an Orbit emission reservation or mutation.
            let remote = fx.forge.join("orbit/test.git");
            let remote_args = ["--git-dir", path_str(&remote)];
            let base = git(
                &fx.repo,
                &[remote_args[0], remote_args[1], "rev-parse", BASE],
            );
            let tree = git(
                &fx.repo,
                &[
                    remote_args[0],
                    remote_args[1],
                    "merge-tree",
                    "--write-tree",
                    &fx.candidate,
                    &base,
                ],
            );
            let head = git(
                &fx.repo,
                &[
                    remote_args[0],
                    remote_args[1],
                    "-c",
                    "user.name=Forge",
                    "-c",
                    "user.email=forge@example.invalid",
                    "commit-tree",
                    &tree,
                    "-p",
                    &fx.candidate,
                    "-p",
                    &base,
                    "-m",
                    "External provider base update",
                ],
            );
            git(
                &fx.repo,
                &[
                    remote_args[0],
                    remote_args[1],
                    "update-ref",
                    &format!("refs/heads/{BRANCH}"),
                    &head,
                    &fx.candidate,
                ],
            );
            fs::write(fx.forge.join("base-applied"), "external").unwrap();
            match *case {
                "empty" | "unavailable" | "no-rule" => {
                    fs::write(
                        fx.forge.join(if *case == "no-rule" {
                            "policy-no-rule"
                        } else {
                            "policy-empty"
                        }),
                        "control",
                    )
                    .unwrap();
                    if *case == "unavailable" {
                        fs::write(fx.forge.join("policy-unreadable"), "control").unwrap();
                    }
                }
                _ => {
                    let state = match *case {
                        "pending" => "pending",
                        "failed" => "failure",
                        _ => "success",
                    };
                    fs::write(fx.forge.join("legacy-state"), state).unwrap();
                    if !matches!(*case, "success" | "pending" | "failed") {
                        fs::write(fx.forge.join(format!("legacy-{case}")), "control").unwrap();
                    }
                }
            }
            let result = super::with_completion_clock(|| {
                execute_deterministic_action(
                    &host,
                    "handoff_land",
                    &json!({}),
                    &json!({"handoff_id":"accepted-fixture","run_id":RUN_ID,"max_wait_seconds":30}),
                    false,
                    &HashMap::new(),
                    None,
                )
            });
            let should_merge = matches!(*case, "empty" | "no-rule" | "success");
            if should_merge {
                assert_eq!(
                    result.unwrap_or_else(|error| panic!("{case}: {error}"))["phase"],
                    "landed"
                );
                assert_eq!(
                    fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                    "merge\n",
                    "one ordinary merge and no owner base update: {case}"
                );
            } else {
                assert!(result.is_err(), "{case}: {result:?}");
                assert!(
                    !fx.forge.join("mutations").exists(),
                    "refused evidence never merges: {case}"
                );
            }
            let calls = fs::read_to_string(fx.forge.join("calls")).unwrap();
            assert!(
                calls.contains("requiredStatusChecks"),
                "real adapter policy read: {case}"
            );
            let updates = host.updates.lock().unwrap();
            if should_merge {
                assert_eq!(
                    updates.last().unwrap().observed.as_ref(),
                    Some(&accepted),
                    "settlement names original acceptance: {case}"
                );
            }
            assert!(
                updates
                    .iter()
                    .filter_map(|row| row.observed.as_ref())
                    .all(|candidate| *candidate == accepted),
                "original acceptance survives: {case}"
            );
            assert_eq!(
                matches!(
                    updates.last().unwrap().step,
                    orbit_engine::HandoffLandingStep::Complete
                ),
                should_merge,
                "settlement: {case}"
            );
        });
    }
}
