//! Section-gap drafts published by a follower must reach a repair, not a
//! permanently stopped owner landing (ORB-18534).

use orbit_engine::test_support::impl_test_host;
use orbit_engine::{HandoffLandingContext, HandoffLandingStep, HandoffLandingUpdate};
use orbit_engine::{RunLifecycle, RuntimeHostRunSettings};
use orbit_types::task::Task;
use orbit_types::workflow::{DeliveryConventions, PR_SECTIONS_ARTIFACT};

use super::*;

struct DraftLanding<'a> {
    follower: &'a DeliveryHost,
    context: HandoffLandingContext,
    updates: Mutex<Vec<HandoffLandingUpdate>>,
}

impl_test_host! { impl Dispatch for DraftLanding<'_> {} }

impl_test_host! {
    impl HostEnvironment for DraftLanding<'_> {
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for DraftLanding<'_> {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                pr_config: RuntimeHostRunSettings::run_settings(self.follower).pr_config.clone(),
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for DraftLanding<'_> {
        fn get_task(&self, id: &str) -> Res<Task> {
            RunLifecycle::get_task(self.follower, id)
        }

        fn get_task_history(&self, id: &str) -> Res<Vec<TaskHistoryEntry>> {
            RunLifecycle::get_task_history(self.follower, id)
        }
    }
}

impl_test_host! { impl Recovery for DraftLanding<'_> {} }

impl_test_host! {
    impl ReviewGate for DraftLanding<'_> {
        fn handoff_landing_context(&self, _: &str) -> Res<HandoffLandingContext> {
            Ok(self.context.clone())
        }

        fn record_handoff_landing(&self, update: &HandoffLandingUpdate) -> Res<()> {
            locked(&self.updates).push(update.clone());
            Ok(())
        }
    }
}

fn hand_off<'a>(fx: &Fixture, follower: &'a DeliveryHost, spent: bool) -> DraftLanding<'a> {
    follower.ship_pr();
    let mut input = fx.claim_input();
    input["pull_request"] = json!(PR_NUMBER);
    let validated = action_ok(follower, "claim_validate", &input);
    input["candidate"] = validated["candidate"].clone();
    input["validation"] = validated["validation"].clone();
    assert_eq!(
        action_ok(follower, "claim_handoff", &input)["handed_off"],
        true
    );
    follower.set_status(TASK_ID, TaskStatus::Review);
    DraftLanding {
        follower,
        context: HandoffLandingContext {
            security_state_review_required: false,
            handoff_id: "draft-handoff".into(),
            task_id: TASK_ID.into(),
            claim_id: "claim-landing".into(),
            producing_run_id: "run-1".into(),
            workspace_path: fx.repo.clone(),
            unresolved_merge_intent: None,
            owed_hosted_checks: vec!["test".into()],
            automatic_repair_spent: spent,
            automatic_retries_spent: false,
            operator_approved: false,
            approved_hold: None,
            owner_distributed_completion_done: false,
            earlier_recorded_pull_requests: Vec::new(),
            candidate: follower.handoffs().last().unwrap().candidate.clone(),
        },
        updates: Mutex::default(),
    }
}

fn land(host: &DraftLanding<'_>) -> Res<Value> {
    execute_deterministic_action(
        host,
        "handoff_land",
        &json!({}),
        &json!({
            "handoff_id": "draft-handoff", "run_id": RUN_ID, "max_wait_seconds": 0,
        }),
        false,
        &HashMap::new(),
        None,
    )
}

#[test]
fn follower_section_gap_draft_returns_for_repair_then_lands() {
    isolated(
        "draft_handoff::follower_section_gap_draft_returns_for_repair_then_lands",
        |sandbox| {
            for case in ["missing", "configured", "manual", "legacy", "edited"] {
                let (fx, follower) = fx_host(sandbox);
                // Keep the bare fixture remote while giving observation the
                // same repository identity the substitute forge reports.
                fs::create_dir(fx.forge.join("orbit")).unwrap();
                let remote = fx.forge.join("orbit/test.git");
                std::os::unix::fs::symlink(fx.forge.join("remote.git"), &remote).unwrap();
                fx.git(&["remote", "set-url", "origin", path_str(&remote)]);
                // Screenshots are optional (ORB-18535), so the gap is a
                // required agent section that the artifact does not fill.
                follower.set_conventions(DeliveryConventions {
                    agent_sections: vec!["Rollback".into()],
                    required_sections: vec!["Rollback".into()],
                    draft: case == "configured",
                    ..DeliveryConventions::default()
                });
                let opened = open_ok(&fx, &follower);
                assert_eq!(opened["draft"], true);
                assert_eq!(opened["missing_required_sections"], json!(["Rollback"]));
                assert!(
                    fx.forge_state("pr-body")
                        .unwrap()
                        .contains("Missing required section")
                );
                if matches!(case, "manual" | "legacy") {
                    // History as a build before the typed decision wrote it:
                    // only the live body's note identifies the gap.
                    follower.as_legacy_section_gap_history();
                }
                if case == "manual" {
                    // A human draft quoting the generated body is not an
                    // unfilled section eligible for automatic repair.
                    fx.write_forge(
                        "pr-body",
                        format!(
                            "## Human notes\n\n```markdown\n{}\n```\n",
                            fx.forge_state("pr-body").unwrap()
                        ),
                    );
                }
                if case == "edited" {
                    // A human edit keeps the note but is no longer the body
                    // the typed decision published; the prose cannot route it.
                    let body = fx.forge_state("pr-body").unwrap();
                    fx.write_forge("pr-body", format!("{body}\n\nReviewer note.\n"));
                }
                let repairable = matches!(case, "missing" | "legacy");

                let owner = hand_off(&fx, &follower, false);
                let error = land(&owner).expect_err("draft cannot merge").to_string();
                assert_eq!(follower.status(TASK_ID), TaskStatus::Review);
                assert_eq!(fx.remote_tip(BASE), fx.base_sha);
                assert!(fx.forge_state("merge-requests").is_none());
                let updates = locked(&owner.updates);
                assert_eq!(updates.len(), 1);
                assert_eq!(
                    updates[0].step,
                    HandoffLandingStep::Stop { repairable },
                    "{error}"
                );
                if !repairable {
                    assert!(
                        error.contains("still a draft")
                            && error.contains(if case == "configured" {
                                "open every pull request as a draft"
                            } else {
                                "no section-gap recovery evidence"
                            })
                            && error.contains("next action"),
                        "{error}"
                    );
                    continue;
                }
                assert!(
                    error.contains("Rollback") && error.contains("repair"),
                    "{error}"
                );
                assert!(updates[0].evidence.contains("Rollback"));
                drop(updates);

                // A repair that still omits the section must keep its candidate
                // for the next run, rather than become another silent stop.
                let spent = hand_off(&fx, &follower, true);
                let error = land(&spent).unwrap_err().to_string();
                assert_eq!(
                    locked(&spent.updates)[0].step,
                    HandoffLandingStep::StopForRequeue,
                    "{error}"
                );

                // The repair leaf supplies the artifact and reuses pr_open's
                // existing guarded body refresh / ready transition.
                follower.put_artifact(
                    TASK_ID,
                    PR_SECTIONS_ARTIFACT,
                    r#"{"sections":{"Rollback":"The change can be reverted."}}"#,
                );
                assert_eq!(open_ok(&fx, &follower)["pr_reused"], true);
                assert!(fx.forge_state("pr-draft").is_none());
                assert!(
                    !fx.forge_state("pr-body")
                        .unwrap()
                        .contains("Missing required section")
                );
                let repaired = hand_off(&fx, &follower, true);
                assert_eq!(land(&repaired).unwrap()["phase"], "landed");
                assert_eq!(fx.merge_requests(), squash(&fx.candidate));
                assert_ne!(fx.remote_tip(BASE), fx.base_sha);
                assert_eq!(
                    locked(&repaired.updates).last().unwrap().step,
                    HandoffLandingStep::Complete
                );
            }
        },
    );
}

#[test]
fn follower_required_field_gap_draft_returns_for_repair_then_lands() {
    isolated(
        "draft_handoff::follower_required_field_gap_draft_returns_for_repair_then_lands",
        |sandbox| {
            let (fx, follower) = fx_host(sandbox);
            fs::create_dir(fx.forge.join("orbit")).unwrap();
            let remote = fx.forge.join("orbit/test.git");
            std::os::unix::fs::symlink(fx.forge.join("remote.git"), &remote).unwrap();
            fx.git(&["remote", "set-url", "origin", path_str(&remote)]);
            follower.set_conventions(DeliveryConventions {
                required_fields: vec!["Cases".into(), "Validation".into()],
                ..DeliveryConventions::default()
            });
            let opened = open_ok(&fx, &follower);
            assert_eq!(opened["draft"], true);
            assert_eq!(
                opened["missing_required_fields"],
                json!(["Cases", "Validation"])
            );

            let owner = hand_off(&fx, &follower, false);
            let error = land(&owner).expect_err("draft cannot merge").to_string();
            assert!(
                error.contains("Cases") && error.contains("Validation") && error.contains("repair"),
                "{error}"
            );
            assert_eq!(
                locked(&owner.updates)[0].step,
                HandoffLandingStep::Stop { repairable: true }
            );

            locked(&follower.tasks)
                .get_mut(TASK_ID)
                .unwrap()
                .execution_summary = "Cases: 2 field checks\nValidation: cargo test passed".into();
            assert_eq!(open_ok(&fx, &follower)["pr_reused"], true);
            assert!(fx.forge_state("pr-draft").is_none());
            let repaired = hand_off(&fx, &follower, true);
            assert_eq!(land(&repaired).unwrap()["phase"], "landed");
            assert_eq!(
                locked(&repaired.updates).last().unwrap().step,
                HandoffLandingStep::Complete
            );
        },
    );
}
