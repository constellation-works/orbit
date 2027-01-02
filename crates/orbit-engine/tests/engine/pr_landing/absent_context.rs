//! Real Git and provider-source proof through public completion/landing actions.

use super::accepted_landing::{
    NEW, accepted_landing, copied_new_setup, setup, setup_with_context, setup_with_sibling,
};
use super::*;

const LIVE_PR_GATE: &str = "tests/engine/pr_landing/infrastructure/fixtures/live-pr-gate.yml";

const LIVE_PR_GATE_CONTEXT: &str = "Windows cargo check (x86_64-pc-windows-msvc)";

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
                pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                    .unwrap()
                    .is_empty(),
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
            fx.commit_on_base(".github/workflows/site #?%.yml", &website);
            fx.write_forge("fault-match", "actions/workflows?per_page=100");
            fx.write_forge(
                "fault-stderr",
                "gh: API rate limit exceeded for user ID 42. (HTTP 403)",
            );
            fx.write_forge(
                "merge-quota-limit",
                json!({"resources":{"core":{"limit":5000,"remaining":0,"reset":1002}}}).to_string(),
            );
            let waited = std::rc::Rc::new(std::cell::Cell::new(false));
            let recorded = waited.clone();
            fs::write(fx.forge.join("website-workflow"), "registered").unwrap();
            fs::write(fx.forge.join("review-approved"), "approved").unwrap();
            let proof = orbit_engine::test_support::with_prerequisite_clock(
                || 1_000_000,
                |_, _| {},
                || {
                    orbit_engine::test_support::with_vcs_retry_wait(
                        move |_| recorded.set(true),
                        || {
                            orbit_engine::run_private_vcs_operation(
                                &orbit_common::Env::capture(),
                                "ci.emission_evidence",
                                &json!({
                                    "workspace_path": fx.repo,
                                    "pr": PR_NUMBER,
                                    "head_sha": fx.candidate,
                                    "head_branch": BRANCH,
                                    "base_branch": BASE,
                                    "accepted_base": fx.base_sha,
                                    "deadline_ms": 1_030_000,
                                }),
                            )
                        },
                    )
                },
            )
            .expect("a path-filtered sibling must not abort authenticated emission proof");
            assert!(waited.get() && fx.forge.join("fault-hit").exists());
            let calls = fx.forge_calls();
            assert!(calls.iter().any(|call| {
                call.contains("/contents/.github/workflows/site%20%23%3F%25.yml?ref=")
            }));
            assert_eq!(
                calls
                    .iter()
                    .filter(|call| call.ends_with("/actions/workflows?per_page=100"))
                    .count(),
                2
            );
            let sources = &proof["evidence"]["base_sources"];
            assert_eq!(
                sources[".github/workflows/ci.yml"]["contexts"],
                json!(["Protected (rust)"])
            );
            assert_eq!(
                sources[".github/workflows/site #?%.yml"]["contexts"],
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
            assert!(
                pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                    .unwrap()
                    .is_empty()
            );
        },
    );
}

#[test]
fn label_gated_macos_workflow_preserves_sibling_emission_recovery() {
    isolated(
        "absent_context::label_gated_macos_workflow_preserves_sibling_emission_recovery",
        |sandbox| {
            let macos = fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci-macos.yml"),
            )
            .unwrap();
            let emission_evidence = |fx: &Fixture| {
                orbit_engine::run_private_vcs_operation(
                    &orbit_common::Env::capture(),
                    "ci.emission_evidence",
                    &json!({
                        "workspace_path": fx.repo,
                        "pr": PR_NUMBER,
                        "head_sha": fx.candidate,
                        "head_branch": BRANCH,
                        "base_branch": BASE,
                        "accepted_base": fx.base_sha,
                        "deadline_ms": 1_030_000,
                    }),
                )
            };
            // With ci-macos.yml present on both the PR head and the new base,
            // and a prior pull_request run whose jobs were skipped, ci.yml's
            // missing required check is still uniquely proven and recovered.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup_with_sibling(
                    row,
                    NEW,
                    "Protected (rust)",
                    Some((".github/workflows/ci-macos.yml", &macos)),
                );
                fs::write(fx.forge.join("macos-workflow"), "registered").unwrap();
                fs::write(fx.forge.join("review-approved"), "approved").unwrap();
                let proof = orbit_engine::test_support::with_prerequisite_clock(
                    || 1_000_000,
                    |_, _| {},
                    || emission_evidence(&fx),
                )
                .expect("a label-gated sibling with a skipped PR run must not abort proof");
                assert_eq!(
                    proof["evidence"]["base_sources"][".github/workflows/ci.yml"]["contexts"],
                    json!(["Protected (rust)"])
                );
                assert_eq!(
                    proof["evidence"]["base_sources"][".github/workflows/ci-macos.yml"]["contexts"],
                    json!([]),
                    "label-gated jobs never contribute guaranteed emission"
                );
                assert_eq!(
                    proof["evidence"]["old_sources"][".github/workflows/ci-macos.yml"]["contexts"],
                    json!([])
                );
                let mut input = fx.complete_input();
                input["auto_fix"] = json!(true);
                let completed = action(&host, "pr_complete", &input)
                    .expect("a label-gated sibling must not abort absent-context recovery");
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
                assert!(
                    pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                        .unwrap()
                        .is_empty()
                );
            });
            // A skipped prior PR run of a workflow that guarantees contexts
            // still returns no absent-context proof.
            in_fresh_row(sandbox, |row| {
                let (fx, _host) = setup_with_sibling(
                    row,
                    NEW,
                    "Protected (rust)",
                    Some((".github/workflows/ci-macos.yml", &macos)),
                );
                fs::write(fx.forge.join("macos-workflow"), "registered").unwrap();
                fs::write(fx.forge.join("ci-run-skipped"), "skipped").unwrap();
                let proof = orbit_engine::test_support::with_prerequisite_clock(
                    || 1_000_000,
                    |_, _| {},
                    || emission_evidence(&fx),
                )
                .expect("skipped guaranteed workflow returns null evidence");
                assert_eq!(proof["evidence"], Value::Null);
            });
            // Extra predicates or `needs:` on a label-gated job still refuse.
            for (case, expected_error) in [
                ("extra_predicate", "conditional emission is unsupported"),
                ("with_needs", "unsupported live-state dependency"),
            ] {
                in_fresh_row(sandbox, |row| {
                    let mut source: Value = serde_yaml::from_str(&macos).unwrap();
                    let job = &mut source["jobs"]["macos-sandbox"];
                    match case {
                        "extra_predicate" => {
                            job["if"] = json!(
                                job["if"]
                                    .as_str()
                                    .unwrap()
                                    .replace(" }}", " && github.actor == 'owner' }}")
                            );
                        }
                        "with_needs" => {
                            job["needs"] = json!("macos-clippy");
                        }
                        _ => unreachable!(),
                    }
                    let mutated = serde_yaml::to_string(&source).unwrap();
                    let (fx, _host) = setup_with_sibling(
                        row,
                        NEW,
                        "Protected (rust)",
                        Some((".github/workflows/ci-macos.yml", &mutated)),
                    );
                    fs::write(fx.forge.join("macos-workflow"), "registered").unwrap();
                    let error = orbit_engine::test_support::with_prerequisite_clock(
                        || 1_000_000,
                        |_, _| {},
                        || emission_evidence(&fx),
                    )
                    .expect_err(case)
                    .to_string();
                    assert!(error.contains(expected_error), "{case}: {error}");
                });
            }
        },
    );
}

#[test]
fn skipped_only_label_gated_workflow_run_returns_no_emission_proof() {
    isolated(
        "absent_context::skipped_only_label_gated_workflow_run_returns_no_emission_proof",
        |sandbox| {
            let macos = fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci-macos.yml"),
            )
            .unwrap();
            let emission_evidence = |fx: &Fixture| {
                orbit_engine::run_private_vcs_operation(
                    &orbit_common::Env::capture(),
                    "ci.emission_evidence",
                    &json!({
                        "workspace_path": fx.repo,
                        "pr": PR_NUMBER,
                        "head_sha": fx.candidate,
                        "head_branch": BRANCH,
                        "base_branch": BASE,
                        "accepted_base": fx.base_sha,
                        "deadline_ms": 1_030_000,
                    }),
                )
            };
            let setup_skipped_only = |row: &Path, advance_base: bool| {
                let (fx, host) = setup_with_sibling(
                    row,
                    NEW,
                    "Protected (rust)",
                    Some((".github/workflows/ci-macos.yml", &macos)),
                );
                fs::write(fx.forge.join("macos-workflow"), "registered").unwrap();
                fs::write(fx.forge.join("macos-run-only"), "only-skipped").unwrap();
                fs::write(fx.forge.join("review-approved"), "approved").unwrap();
                if !advance_base {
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
                (fx, host)
            };
            // Direct ci.emission_evidence returns null evidence both when the
            // base has advanced and when it has not.
            for (case, advance_base) in [("base_advanced", true), ("base_not_advanced", false)] {
                in_fresh_row(sandbox, |row| {
                    let (fx, _host) = setup_skipped_only(row, advance_base);
                    let proof = orbit_engine::test_support::with_prerequisite_clock(
                        || 1_000_000,
                        |_, _| {},
                        || emission_evidence(&fx),
                    )
                    .unwrap_or_else(|error| panic!("{case}: {error}"));
                    assert_eq!(proof["evidence"], Value::Null, "{case}");
                });
            }
            // pr_complete neither updates/merges nor aborts with
            // WorkflowEvidenceUnavailable when only the skipped label-gated
            // run is present.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup_skipped_only(row, true);
                let mut input = fx.complete_input();
                input["auto_fix"] = json!(true);
                input["max_wait_seconds"] = json!(1);
                let failure = action(&host, "pr_complete", &input)
                    .expect_err("skipped-only workflow run must not refresh or merge")
                    .to_string();
                assert!(
                    !failure.contains("base is not a fresh descendant advance")
                        && !failure
                            .contains("missing context has no unique old/new emission proof"),
                    "unexpected emission-proof abort: {failure}"
                );
                assert!(!fx.forge.join("mutations").exists());
                assert!(
                    !host
                        .history(TASK_ID)
                        .iter()
                        .any(|row| row.event == "pr_base_update_reserved")
                );
                assert!(
                    pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                        .unwrap()
                        .is_empty()
                );
            });
            // handoff_land likewise refuses to update/merge or reserve a base
            // update without a successful prior PR workflow run.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = setup_skipped_only(row, true);
                let host = accepted_landing(&fx, host);
                let failure = execute_deterministic_action(
                    &host,
                    "handoff_land",
                    &json!({}),
                    &json!({"handoff_id":"accepted-fixture","run_id":RUN_ID,"max_wait_seconds":1}),
                    false,
                    &HashMap::new(),
                    None,
                )
                .expect_err("skipped-only workflow run must not refresh or merge")
                .to_string();
                assert!(
                    !failure.contains("base is not a fresh descendant advance")
                        && !failure
                            .contains("missing context has no unique old/new emission proof"),
                    "unexpected emission-proof abort: {failure}"
                );
                assert!(!fx.forge.join("mutations").exists());
                assert!(
                    !host
                        .host
                        .history(TASK_ID)
                        .iter()
                        .any(|row| row.event == "pr_base_update_reserved")
                );
            });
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
                        assert!(
                            pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                                .unwrap()
                                .is_empty()
                        );
                    }
                });
            }
        },
    );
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
                        pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                            .unwrap()
                            .is_empty(),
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
                        pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                            .unwrap()
                            .is_empty(),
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
                            pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER)
                                .unwrap()
                                .is_empty(),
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
            // The scope checkout may keep the job token in the working copy
            // or not. Both forms are set here, whatever ci.yml holds.
            for with in [
                json!({"token": "${{ secrets.GITHUB_TOKEN }}"}),
                json!({"token": "${{ secrets.GITHUB_TOKEN }}", "persist-credentials": false}),
            ] {
                in_fresh_row(sandbox, |row| {
                    let mut source = ci();
                    source["jobs"]["scope"]["steps"][0]["with"] = with.clone();
                    let (fx, result) = full(row, &source);
                    result.unwrap_or_else(|error| panic!("scope checkout {with}: {error}"));
                    assert_eq!(
                        fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                        "update\nmerge\n"
                    );
                });
            }
            for case in [
                "scope_script",
                "scope_persist_credentials",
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
                        "scope_persist_credentials" => {
                            scope["steps"][0]["with"]["persist-credentials"] = json!(true)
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
            // macOS triggers on pull_request, but its jobs run only when the
            // pull request carries `mac-ci` (or on workflow_dispatch), so it
            // guarantees no PR checks: a missing one must not update the branch.
            in_fresh_row(sandbox, |row| {
                let source = fs::read_to_string(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../.github/workflows/ci-macos.yml"),
                )
                .unwrap();
                let (fx, host) = setup_with_context(row, &source, "macOS Sandbox");
                let mut input = fx.complete_input();
                input["auto_fix"] = json!(true);
                let error = action(&host, "pr_complete", &input)
                    .expect_err("label-gated workflow cannot prove emission")
                    .to_string();
                assert!(
                    error.contains("missing context has no unique old/new emission proof"),
                    "expected unprovable missing context rather than unsupported condition: {error}"
                );
                assert!(
                    !fx.forge.join("mutations").exists(),
                    "a label-gated workflow cannot update the branch"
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
            let refusal = result.as_ref().err().map(ToString::to_string);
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
            if *case == "app-bound" {
                // The landing gate holds a check pinned to an app that only a
                // legacy status reported, before adoption reads the policy.
                let error = refusal.unwrap_or_default();
                assert!(
                    error.contains("external-ci from app 900"),
                    "landing gate names the pinned source: {error}"
                );
            } else {
                assert!(
                    calls.contains("requiredStatusChecks"),
                    "real adapter policy read: {case}"
                );
            }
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
