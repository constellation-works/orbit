//! A claimed leaf applies the tag instructions its owner captured in the
//! claim's receipt, not its replica's own `workflow.tag_instructions`. Per-host
//! `.orbit/` configuration is untracked and drifts, so the replica's mapping
//! could otherwise add or drop instructions the owner's runs would not.

use orbit_core::app::experiment::{
    self, AssignmentMode, ExperimentActor, ExperimentChange, ExperimentDefinitionInput,
};
use orbit_core::app::task;
use orbit_engine::Dispatch;
use orbit_engine::DispatchError;
use orbit_store::contract::ExperimentAssignment;
use orbit_types::tool::WorkerInvocation;
use orbit_types::workflow::{
    MAX_TAG_INSTRUCTION_FILE_BYTES, MAX_TAG_INSTRUCTION_PROMPT_BYTES, ShipMode, TagInstructionRole,
    TagInstructionSource,
};

use super::claimed_review::{ReviewedLeaf, revision};
use super::*;

const OWNER: &str = "[workflow.tag_instructions.no-diff-expected]\nimplement = false\n";

/// A mapping the replica cannot read: consulting it would refuse the task.
const REPLICA: &str = "[workflow.tag_instructions.no-diff-expected]\nimplement = \"missing.md\"\n";

fn implement_tags(host: &OrbitRuntime, task: &str) -> Vec<String> {
    Dispatch::tag_instructions_for_activity(
        &orbit_core::test_support::EngineHost::new(host.run()),
        "jrun-tag-instructions",
        "agent_implement",
        &json!({ "task_id": task }),
    )
    .expect("tag instructions resolve")
    .into_iter()
    .map(|instruction| instruction.tag)
    .collect()
}

fn a_claimed_leaf_applies_the_owners_captured_tag_instructions() {
    // A claimed task's tags are frozen, so tag it before the leaf claims it.
    let leaf = ReviewedLeaf::admit_launched(OWNER, REPLICA, |pair, drain| {
        task::update_task_as_human(
            pair.wire.owner.run(),
            &pair.tasks[0],
            orbit_core::app::task::TaskUpdateParams {
                tags: Some(vec!["no-diff-expected".into()]),
                ..Default::default()
            },
            "fixture operator".into(),
        )
        .unwrap();
        pair.launched_leaf(drain, 1, std::process::id())
    });
    let captured = leaf
        .pair
        .admission(&leaf.leaf)
        .receipt
        .unwrap()
        .tag_instructions
        .expect("the owner captures its tag instructions");
    assert!(
        captured.instructions.iter().all(|instruction| {
            !(instruction.tag == "no-diff-expected"
                && instruction.role == TagInstructionRole::Implement)
        }),
        "a default the owner disabled is not captured"
    );

    assert!(
        implement_tags(&leaf.bound, &leaf.task).is_empty(),
        "the leaf applies the owner's mapping, not the replica's"
    );
    assert!(
        implement_tags(&leaf.pair.wire.owner, &leaf.task).is_empty(),
        "the owner's own runs apply the same instructions"
    );
}

crate::scenario_table!(
    a_claimed_leaf_applies_the_owners_captured_tag_instructions_scenarios,
    a_claimed_leaf_applies_the_owners_captured_tag_instructions,
);

/// Route either a replica or owner-local worker through the public owner bridge.
struct CaptureOwner(OrbitRuntime);

impl OwnerCoordinator for CaptureOwner {
    fn call(
        &self,
        name: &str,
        mut input: Value,
        mut session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let binding = session.worker_invocation.as_ref().unwrap();
        input["workspace"] = json!(binding.owner_workspace_id);
        session.workspace = Some(binding.owner_workspace_id.clone());
        session.caller_machine_id = Some(binding.execution.machine_id.clone());
        session.transport = Some(if binding.execution.machine_id == super::OWNER {
            McpTransport::Local
        } else {
            McpTransport::SshMcp
        });
        session.effective_capabilities = BTreeSet::from([McpCapability::Agent]);
        orbit_core::adapter::tool_execution::execute_owner_coordination(
            self.0.run(),
            name,
            input,
            session,
        )
    }
}

/// Both blobs and refs are fixed before the public pull; no fetch timing or
/// live remote is needed to reproduce stale local guidance.
fn a_pull_captures_the_shipping_modes_authoritative_tag_instructions() {
    for (mode, base, remote_present) in [
        (ShipMode::Pr, "main", true),
        (ShipMode::Pr, "origin/main", true),
        (ShipMode::Local, "main", true),
        (ShipMode::Local, "origin/main", true),
        (ShipMode::Pr, "main", false),
    ] {
        let config = "[workflow.tag_instructions.changed]\nimplement = \"changed.md\"\n\
                      [workflow.tag_instructions.added]\nimplement = \"added.md\"\n";
        let pair = Pair::with_owner_host(
            config,
            "[workflow.tag_instructions.changed]\nimplement = \"missing.md\"\n\
             [workflow.tag_instructions.added]\nimplement = false\n",
            &[None],
            |owner| {
                let repo = owner.paths().repo_root.clone();
                calm_host(orbit_core::runtime::with_automation_machine_identity(
                    orbit_core::composition::from_roots_with_binding(
                        &owner.global_root(),
                        &repo.join(".orbit"),
                        orbit_core::runtime::WorkspaceRuntimeBinding {
                            logical_workspace_id: owner.workspace_id().unwrap(),
                            task_partition_id: owner.workspace_id().unwrap(),
                            owner_machine_id: Some(super::OWNER.into()),
                            checkout_role: None,
                            repo_root: repo,
                            ship_mode: mode,
                            base_branch: Some(base.into()),
                        },
                    )
                    .unwrap(),
                    Some(super::OWNER.into()),
                ))
            },
        );
        let pair = if mode == ShipMode::Local {
            let local = Pair::follower_of(
                pair._root.clone(),
                pair.wire.owner.clone(),
                pair.owner_repo.clone(),
                pair.tasks.clone(),
                super::OWNER,
            );
            *local.wire.local.lock().unwrap() = true;
            local
        } else {
            pair
        };
        let repo = &pair.owner_repo;
        std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
        std::fs::write(repo.join("changed.md"), "Local instruction.\n").unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", "Local base"]);
        let local = revision(repo, "HEAD").commit;
        git(repo, &["checkout", "-q", "-b", "current"]);
        std::fs::write(repo.join("changed.md"), "Current instruction.\n").unwrap();
        std::fs::write(repo.join("added.md"), "New instruction.\n").unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", "Remote base"]);
        let remote = revision(repo, "HEAD").commit;
        if remote_present {
            git(repo, &["update-ref", "refs/remotes/origin/main", &remote]);
        }
        // HEAD is deliberately neither base, so it cannot mask a bad lookup.
        std::fs::write(repo.join("changed.md"), "Unrelated HEAD.\n").unwrap();
        git(repo, &["commit", "-q", "-am", "Unrelated HEAD"]);
        task::update_task_as_human(
            pair.wire.owner.run(),
            &pair.tasks[0],
            orbit_core::app::task::TaskUpdateParams {
                tags: Some(if mode == ShipMode::Local {
                    vec!["changed".into()]
                } else {
                    vec!["changed".into(), "added".into()]
                }),
                ..Default::default()
            },
            "fixture operator".into(),
        )
        .unwrap();
        let drain = pair.run_drain();
        let leaf = pair.launched_leaf(&drain, 1, std::process::id());
        let record = pair.admission(&leaf);
        let receipt = record.receipt.unwrap();
        let captured = receipt.tag_instructions.unwrap();
        let claim = receipt.claim.unwrap();
        let bound = orbit_core::runtime::with_worker_invocation(
            pair.follower.clone(),
            WorkerInvocation {
                owner_machine_id: super::OWNER.into(),
                owner_workspace_id: record.destination.owner_workspace_id,
                owner_destination: record.destination.selector,
                task_id: claim.task_id.clone(),
                claim_id: claim.claim_id,
                execution: claim.executed_on,
                bound_run_id: leaf.clone(),
            },
            Arc::new(CaptureOwner(pair.wire.owner.clone())),
        )
        .unwrap();
        let received = Dispatch::tag_instructions_for_activity(
            &orbit_core::test_support::EngineHost::new(bound.run()),
            &leaf,
            "agent_implement",
            &json!({"task_id": claim.task_id}),
        );
        if mode == ShipMode::Pr && !remote_present {
            assert_eq!(
                captured.revision, None,
                "missing PR base cannot use local or HEAD"
            );
            assert_eq!(captured.refusals.len(), 2);
            assert!(
                received.is_err(),
                "missing authoritative ref refuses the activity"
            );
            continue;
        }
        let expected = if mode == ShipMode::Pr {
            &remote
        } else {
            &local
        };
        assert_eq!(
            captured.revision.as_ref(),
            Some(expected),
            "{mode:?}: {base}"
        );
        let changed = captured
            .instructions
            .iter()
            .find(|i| i.tag == "changed")
            .unwrap();
        assert_eq!(
            changed.text,
            if mode == ShipMode::Pr {
                "Current instruction.\n"
            } else {
                "Local instruction.\n"
            }
        );
        assert_eq!(
            changed.source,
            TagInstructionSource::Workspace {
                path: "changed.md".into(),
                revision: expected.clone(),
            }
        );
        if mode == ShipMode::Pr {
            assert!(captured.refusals.is_empty(), "new PR-base file is readable");
            let added = captured
                .instructions
                .iter()
                .find(|i| i.tag == "added")
                .unwrap();
            assert_eq!(added.text, "New instruction.\n");
            assert_eq!(
                added.source,
                TagInstructionSource::Workspace {
                    path: "added.md".into(),
                    revision: remote.clone(),
                }
            );
            // The replica has neither mapped file and a different mapping.
            assert!(!pair.follower_repo.join("added.md").exists());
            let received = received.expect("captured owner text reaches the claimed activity");
            assert_eq!(received.len(), 2);
            assert!(received.contains(changed));
            assert!(received.contains(added));
        } else {
            assert_eq!(
                captured.refusals.len(),
                1,
                "added file is absent on local base"
            );
            assert_eq!(captured.refusals[0].tag, "added");
            assert_eq!(
                received.expect("local claimed activity uses its captured local base"),
                vec![changed.clone()],
                "the unused added-file refusal does not affect the local task",
            );
        }
    }
}

fn a_claimed_leaf_applies_experiment_suppression_before_prompt_budget() {
    let owner_config = "[experiments]\nenabled = true\n\
                        [workflow.tag_instructions.alpha]\nimplement = \"alpha.md\"\n\
                        [workflow.tag_instructions.beta]\nimplement = \"beta.md\"\n\
                        [workflow.tag_instructions.extra]\nimplement = \"extra.md\"\n\
                        [workflow.tag_instructions.oversized]\nimplement = \"oversized.md\"\n";
    let pair = Pair::with_owner_host(
        owner_config,
        "[experiments]\nenabled = false\n",
        &[None, None, None, None],
        |owner| {
            let repo = owner.paths().repo_root.clone();
            calm_host(orbit_core::runtime::with_automation_machine_identity(
                orbit_core::composition::from_roots_with_binding(
                    &owner.global_root(),
                    &repo.join(".orbit"),
                    orbit_core::runtime::WorkspaceRuntimeBinding {
                        logical_workspace_id: owner.workspace_id().unwrap(),
                        task_partition_id: owner.workspace_id().unwrap(),
                        owner_machine_id: Some(super::OWNER.into()),
                        checkout_role: None,
                        repo_root: repo,
                        ship_mode: ShipMode::Pr,
                        base_branch: Some("main".into()),
                    },
                )
                .unwrap(),
                Some(super::OWNER.into()),
            ))
        },
    );
    let repo = &pair.owner_repo;
    std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
    std::fs::write(
        repo.join("alpha.md"),
        "a".repeat(MAX_TAG_INSTRUCTION_FILE_BYTES),
    )
    .unwrap();
    std::fs::write(
        repo.join("beta.md"),
        "b".repeat(MAX_TAG_INSTRUCTION_FILE_BYTES),
    )
    .unwrap();
    std::fs::write(repo.join("extra.md"), "x").unwrap();
    std::fs::write(
        repo.join("oversized.md"),
        "z".repeat(MAX_TAG_INSTRUCTION_FILE_BYTES + 1),
    )
    .unwrap();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "Tag instructions"]);
    let head = revision(repo, "HEAD").commit;
    git(repo, &["update-ref", "refs/remotes/origin/main", &head]);

    let actor = ExperimentActor {
        actor: "fixture operator".into(),
        reason: None,
    };
    let created = experiment::create_experiment(
        pair.wire.owner.stored(),
        "claimed-suppress-default",
        ExperimentDefinitionInput {
            mode: Some("live".into()),
            primary_metric: Some("total_tokens".into()),
            arms: Some(json!([
                {"name": "control", "control": true},
                {"name": "suppress", "overlay": {"instructions": {"implement": false}}}
            ])),
            ..Default::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(
        pair.wire.owner.run(),
        &created.id,
        ExperimentChange::Start,
        actor,
    )
    .unwrap();

    let cases = [
        ("suppress", vec!["alpha", "beta", "no-diff-expected"]),
        ("control", vec!["alpha", "beta", "no-diff-expected"]),
        (
            "suppress",
            vec!["alpha", "beta", "extra", "no-diff-expected"],
        ),
        ("suppress", vec!["alpha", "oversized", "no-diff-expected"]),
    ];
    for (task_id, (arm_name, tags)) in pair.tasks.iter().zip(cases) {
        task::update_task_as_human(
            pair.wire.owner.run(),
            task_id,
            orbit_core::app::task::TaskUpdateParams {
                tags: Some(tags.into_iter().map(str::to_string).collect()),
                ..Default::default()
            },
            "fixture operator".into(),
        )
        .unwrap();
        pair.wire
            .owner
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                experiment::assign_experiments(
                    tx,
                    &pair.wire.owner.workspace_id().unwrap(),
                    task_id,
                    AssignmentMode::AdmitEnabled,
                    &|records, _, _| {
                        let record = records
                            .iter()
                            .find(|record| record.experiment.id == created.id)
                            .unwrap();
                        let arm = record.arms.iter().find(|arm| arm.name == arm_name).unwrap();
                        Ok(vec![ExperimentAssignment {
                            experiment: created.id.clone(),
                            task_id: task_id.clone(),
                            arm: Some(arm.name.clone()),
                            segment: Some(record.experiment.segment),
                            digest: Some(arm.overlay_digest.clone()),
                            assigned_at: Utc::now(),
                            forced: false,
                            exclusion_reason: None,
                        }])
                    },
                )
            })
            .unwrap();
    }

    let mut by_task = std::collections::BTreeMap::new();
    for _ in 0..pair.tasks.len() {
        let drain = pair.run_drain();
        let leaf = pair.launched_leaf(&drain, 4, std::process::id());
        let record = pair.admission(&leaf);
        let claim = record.receipt.unwrap().claim.unwrap();
        let bound = orbit_core::runtime::with_worker_invocation(
            pair.follower.clone(),
            WorkerInvocation {
                owner_machine_id: super::OWNER.into(),
                owner_workspace_id: record.destination.owner_workspace_id,
                owner_destination: record.destination.selector,
                task_id: claim.task_id.clone(),
                claim_id: claim.claim_id,
                execution: claim.executed_on,
                bound_run_id: leaf.clone(),
            },
            Arc::new(CaptureOwner(pair.wire.owner.clone())),
        )
        .unwrap();
        by_task.insert(claim.task_id, (leaf, bound));
    }

    // 1. Suppressing arm at the exact 16 KiB limit succeeds.
    let (leaf, bound) = by_task.remove(&pair.tasks[0]).unwrap();
    let received = Dispatch::tag_instructions_for_activity(
        &orbit_core::test_support::EngineHost::new(bound.run()),
        &leaf,
        "agent_implement",
        &json!({"task_id": pair.tasks[0]}),
    )
    .expect("claimed leaf applies suppression before checking 16 KiB prompt budget");
    let tags: Vec<&str> = received.iter().map(|i| i.tag.as_str()).collect();
    assert_eq!(tags, vec!["alpha", "beta"]);
    assert_eq!(
        received.iter().map(|i| i.text.len()).sum::<usize>(),
        MAX_TAG_INSTRUCTION_PROMPT_BYTES
    );

    // 2. Unsuppressed control arm fails the 16 KiB prompt budget.
    let (leaf, bound) = by_task.remove(&pair.tasks[1]).unwrap();
    let err = Dispatch::tag_instructions_for_activity(
        &orbit_core::test_support::EngineHost::new(bound.run()),
        &leaf,
        "agent_implement",
        &json!({"task_id": pair.tasks[1]}),
    )
    .expect_err("unsuppressed control arm exceeds 16 KiB");
    assert!(
        matches!(
            &err,
            DispatchError::CliInvocationPermanent(msg)
                if msg.starts_with("tag_instructions_too_large:")
        ),
        "{err}"
    );

    // 3. Suppressing arm with one extra byte still fails the 16 KiB prompt budget.
    let (leaf, bound) = by_task.remove(&pair.tasks[2]).unwrap();
    let err = Dispatch::tag_instructions_for_activity(
        &orbit_core::test_support::EngineHost::new(bound.run()),
        &leaf,
        "agent_implement",
        &json!({"task_id": pair.tasks[2]}),
    )
    .expect_err("final prompt over 16 KiB is still refused on claimed leaf");
    assert!(
        matches!(
            &err,
            DispatchError::CliInvocationPermanent(msg)
                if msg.starts_with("tag_instructions_too_large:")
        ),
        "{err}"
    );

    // 4. Captured invalid-file refusal still refuses the claimed leaf.
    let (leaf, bound) = by_task.remove(&pair.tasks[3]).unwrap();
    let err = Dispatch::tag_instructions_for_activity(
        &orbit_core::test_support::EngineHost::new(bound.run()),
        &leaf,
        "agent_implement",
        &json!({"task_id": pair.tasks[3]}),
    )
    .expect_err("captured invalid-file refusal still refuses claimed leaf");
    assert!(
        matches!(&err, DispatchError::CliInvocationPermanent(msg) if msg.contains("oversized.md")),
        "{err}"
    );
}

crate::scenario_table!(
    authoritative_claimed_tag_instructions_scenarios,
    a_pull_captures_the_shipping_modes_authoritative_tag_instructions,
    a_claimed_leaf_applies_experiment_suppression_before_prompt_budget,
);
