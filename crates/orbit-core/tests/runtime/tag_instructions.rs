//! Per-tag instructions through the runtime host: an activity on a task
//! carrying a mapped tag receives trusted text, from Orbit's shipped default
//! or from a repository file read at the run's recorded base revision; an
//! untagged task receives nothing; the delivery's own commits and worktree
//! edits never supply text; an oversized file is refused by name; and the run
//! record lists what each dispatch received.

use chrono::Utc;
use orbit_core::app::experiment::{
    self, AssignmentMode, ExperimentActor, ExperimentChange, ExperimentDefinitionInput,
};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_engine::DispatchError;
use orbit_store::contract::{ExperimentAssignment, V2AuditEventInsertParams};
use orbit_types::workflow::{
    MAX_TAG_INSTRUCTION_FILE_BYTES, MAX_TAG_INSTRUCTION_PROMPT_BYTES, PipelineState,
    TagInstruction, TagInstructionSource, V2AuditEnvelope, V2AuditEvent, V2AuditEventKind,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

use crate::git_test_support;

struct Fixture {
    _root: TempDir,
    repo: PathBuf,
    runtime: Run,
    jobs: Arc<JobRuns>,
}

impl Fixture {
    /// A Git repository with `.orbit/config.toml` holding `config`.
    fn new(config: &str) -> Self {
        crate::scenarios::require_isolated_mutable_fixture("tag_instructions::Fixture::new");
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("global");
        let repo = root.path().join("repo");
        let workspace = repo.join(".orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("config.toml"), config).unwrap();
        std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@example.com"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        Self {
            _root: root,
            repo,
            runtime,
            jobs,
        }
    }

    /// Write `path` and commit it, returning the new commit.
    fn commit(&self, path: &str, contents: &str) -> String {
        let file = self.repo.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, contents).unwrap();
        git(&self.repo, &["add", "-A"]);
        git(&self.repo, &["commit", "-q", "-m", path]);
        git(&self.repo, &["rev-parse", "HEAD"]).trim().to_string()
    }

    fn task(&self, tags: &[&str]) -> String {
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: "Tag instruction fixture".into(),
                description: "A task whose tags select instructions.".into(),
                acceptance_criteria: vec!["The activity receives its tag's text.".into()],
                tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    /// A pipeline run whose `worktree` step recorded `base_sha`.
    fn run(&self, task: &str, base_sha: Option<&str>) -> String {
        let run = self
            .jobs
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({ "task_id": task })),
                None,
            )
            .unwrap();
        let mut state = PipelineState::new(run.run_id.clone(), run.job_id, json!({}));
        if let Some(base_sha) = base_sha {
            state.pipeline = json!({ "worktree": { "base_sha": base_sha } });
        }
        self.jobs.write_run_state(&run.run_id, &state).unwrap();
        run.run_id
    }

    fn instructions(
        &self,
        run: &str,
        activity: &str,
        task: &str,
    ) -> Result<Vec<TagInstruction>, DispatchError> {
        Dispatch::tag_instructions_for_activity(
            &orbit_core::test_support::EngineHost::new(&self.runtime),
            run,
            activity,
            &json!({ "task_id": task }),
        )
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = git_test_support::run(repo, args).unwrap();
    assert!(output.success, "git {args:?} failed: {}", output.stderr);
    output.stdout
}

fn summary(instructions: &[TagInstruction]) -> Vec<(String, TagInstructionSource)> {
    instructions
        .iter()
        .map(|instruction| (instruction.tag.clone(), instruction.source.clone()))
        .collect()
}

fn configured_mappings_normalize_dedupe_order_and_skip_untagged_tasks() {
    // Fixture-only tags and explicit role files exercise normalization,
    // deduplication, ordering and configured role routing.
    let fx = Fixture::new(
        "[workflow.tag_instructions.zeta]\n\
         implement = \"docs/zeta-implement.md\"\n\
         review = \"docs/zeta-review.md\"\n\
         recovery = false\n\
         \n\
         [workflow.tag_instructions.alpha]\n\
         implement = \"docs/alpha-implement.md\"\n\
         review = false\n\
         recovery = \"docs/alpha-recovery.md\"\n",
    );
    fx.commit("docs/alpha-implement.md", "alpha implement\n");
    fx.commit("docs/alpha-recovery.md", "alpha recovery\n");
    fx.commit("docs/zeta-implement.md", "zeta implement\n");
    let base = fx.commit("docs/zeta-review.md", "zeta review\n");
    let tagged = fx.task(&["Zeta", "alpha", "ALPHA", "zeta"]);
    let run = fx.run(&tagged, Some(&base));
    let workspace = |path: &str| TagInstructionSource::Workspace {
        path: path.to_string(),
        revision: base.clone(),
    };

    let implement = fx.instructions(&run, "agent_implement", &tagged).unwrap();
    assert_eq!(
        summary(&implement),
        vec![
            ("alpha".to_string(), workspace("docs/alpha-implement.md")),
            ("zeta".to_string(), workspace("docs/zeta-implement.md")),
        ],
        "tags match case-insensitively, apply once each and in sorted order"
    );
    let review = fx
        .instructions(&run, "agent_review_repair", &tagged)
        .unwrap();
    assert_eq!(
        summary(&review),
        vec![("zeta".to_string(), workspace("docs/zeta-review.md"))],
        "review receives only the role this fixture maps, and a disabled role adds nothing"
    );
    let recovery = fx
        .instructions(&run, "step_failure_recovery", &tagged)
        .unwrap();
    assert_eq!(
        summary(&recovery),
        vec![("alpha".to_string(), workspace("docs/alpha-recovery.md"))],
        "recovery receives only the role this fixture maps"
    );
    assert!(
        fx.instructions(&run, "agent_plan", &tagged)
            .unwrap()
            .is_empty(),
        "an activity no role covers receives nothing"
    );

    let untagged = fx.task(&[]);
    let run = fx.run(&untagged, Some(&base));
    assert!(
        fx.instructions(&run, "agent_implement", &untagged)
            .unwrap()
            .is_empty(),
        "an untagged task receives no tag instructions"
    );
}

fn workspace_files_replace_defaults_and_are_read_at_the_base_revision() {
    let fx = Fixture::new(
        "[workflow.tag_instructions.UI]\n\
         implement = \"./docs/agents/ui.md\"\n\
         review = false\n\
         recovery = \"docs/agents/added-later.md\"\n",
    );
    let base = fx.commit("docs/agents/ui.md", "Base revision UI rule.\n");
    fx.commit("docs/agents/ui.md", "A delivery's committed rewrite.\n");
    fx.commit("docs/agents/added-later.md", "Added by the delivery.\n");
    std::fs::write(
        fx.repo.join("docs/agents/ui.md"),
        "An uncommitted worktree edit.\n",
    )
    .unwrap();
    let task = fx.task(&["ui"]);
    let run = fx.run(&task, Some(&base));

    let implement = fx.instructions(&run, "agent_implement", &task).unwrap();
    assert_eq!(
        summary(&implement),
        vec![(
            "ui".to_string(),
            TagInstructionSource::Workspace {
                path: "docs/agents/ui.md".to_string(),
                revision: base.clone(),
            }
        )],
        "the workspace file replaces the shipped default"
    );
    assert_eq!(
        implement[0].text, "Base revision UI rule.\n",
        "neither the delivery's commits nor its worktree edits supply the text"
    );
    assert!(
        fx.instructions(&run, "agent_review_repair", &task)
            .unwrap()
            .is_empty(),
        "`false` disables the shipped default"
    );
    let refused = fx
        .instructions(&run, "final_recovery", &task)
        .expect_err("a file absent at the base revision is refused");
    assert!(
        matches!(&refused, DispatchError::CliInvocationPermanent(message)
            if message.starts_with("tag_instruction_unreadable")
                && message.contains("docs/agents/added-later.md")),
        "the refusal names the error and the file: {refused}"
    );
}

fn an_oversized_instruction_file_is_refused_by_name() {
    let fx = Fixture::new("[workflow.tag_instructions.big]\nimplement = \"big.md\"\n");
    let base = fx.commit("big.md", &"x".repeat(MAX_TAG_INSTRUCTION_FILE_BYTES + 1));
    let task = fx.task(&["big"]);
    let run = fx.run(&task, Some(&base));

    let refused = fx
        .instructions(&run, "agent_implement", &task)
        .expect_err("an oversized file is refused, not cut");
    assert!(
        matches!(&refused, DispatchError::CliInvocationPermanent(message)
            if message.starts_with("tag_instruction_too_large") && message.contains("big.md")),
        "the refusal names the error and the file: {refused}"
    );
    let other = fx.task(&["unrelated"]);
    let run = fx.run(&other, Some(&base));
    assert!(
        fx.instructions(&run, "agent_implement", &other)
            .unwrap()
            .is_empty(),
        "a task without the tag is unaffected by its refused file"
    );
}

fn the_run_record_lists_the_instructions_each_dispatch_received() {
    let fx = Fixture::new("");
    fx.commit("README.md", "fixture\n");
    let task = fx.task(&["ui"]);
    let run = fx.run(&task, None);
    assert_eq!(
        fx.runtime
            .stored()
            .collect_run_tag_instructions(&run)
            .unwrap()
            .state,
        "unavailable",
        "a run without v2 audit evidence cannot say what it received"
    );

    for (index, payload) in [
        r#"{"event_id":123,"body_kind":"step_recovery_attempted"}"#,
        r#"{"event_id":false,"body_kind":"step_recovery_attempted"}"#,
        r#"{"event_id":[],"body_kind":"step_recovery_attempted"}"#,
        r#"{"event_id":{},"body_kind":"step_recovery_attempted"}"#,
        r#"{"event_id":null,"body_kind":"step_recovery_attempted"}"#,
        r#"{"body_kind":"step_recovery_attempted"}"#,
        "{",
    ]
    .iter()
    .enumerate()
    {
        fx.runtime
            .stored()
            .insert_v2_audit_event(&V2AuditEventInsertParams {
                workspace_id: fx.runtime.base().workspace_id().unwrap(),
                event_id: format!("invalid-{index}"),
                source: "v2_envelope".into(),
                schema_version: 1,
                event_type: "step_started".into(),
                ts: Utc::now(),
                run_id: run.clone(),
                agent_identity: "claude".into(),
                parent_event_id: None,
                workspace_path: None,
                payload_json: (*payload).into(),
            })
            .unwrap();
        assert_eq!(
            fx.runtime
                .stored()
                .collect_run_tag_instructions(&run)
                .unwrap()
                .state,
            "unavailable"
        );
        assert_eq!(
            fx.runtime
                .stored()
                .collect_run_recovery_attempts(&run)
                .unwrap()
                .state,
            "unavailable"
        );
        assert_eq!(
            fx.runtime
                .stored()
                .collect_bounded_run_detail(&run, 0, 10, 128)
                .unwrap()
                .state,
            "unavailable"
        );
    }

    let received = fx.instructions(&run, "agent_implement", &task).unwrap();
    let event = V2AuditEvent {
        envelope: V2AuditEnvelope {
            schema_version: 1,
            event_type: "activity.tag_instructions_applied".into(),
            event_id: "tag-instructions-1".into(),
            ts: Utc::now(),
            run_id: run.clone(),
            agent_identity: "claude".into(),
            parent_event_id: None,
            workspace_path: None,
        },
        kind: V2AuditEventKind::TagInstructionsApplied {
            step_id: "implement".into(),
            activity_name: "agent_implement".into(),
            task_id: task.clone(),
            instructions: received.iter().map(TagInstruction::record).collect(),
        },
    };
    fx.runtime
        .stored()
        .insert_v2_audit_event(&V2AuditEventInsertParams {
            workspace_id: fx.runtime.base().workspace_id().unwrap(),
            event_id: event.envelope.event_id.clone(),
            source: "v2_envelope".into(),
            schema_version: 1,
            event_type: "tag_instructions_applied".into(),
            ts: event.envelope.ts,
            run_id: run.clone(),
            agent_identity: "claude".into(),
            parent_event_id: None,
            workspace_path: None,
            payload_json: serde_json::to_string(&event).unwrap(),
        })
        .unwrap();

    let listed = fx
        .runtime
        .stored()
        .collect_run_tag_instructions(&run)
        .unwrap();
    assert_eq!(listed.state, "observed");
    assert_eq!(
        fx.runtime
            .stored()
            .collect_run_recovery_attempts(&run)
            .unwrap()
            .state,
        "not_attempted"
    );
    assert_eq!(
        fx.runtime
            .stored()
            .collect_bounded_run_detail(&run, 0, 10, 128)
            .unwrap()
            .state,
        "observed"
    );
    let projected = listed.to_json();
    assert_eq!(projected["items"][0]["step_id"], "implement");
    assert_eq!(projected["items"][0]["instructions"][0]["tag"], "ui");
    assert_eq!(
        projected["items"][0]["instructions"][0]["source"]["kind"],
        "default"
    );
    assert_eq!(
        projected["items"][0]["instructions"][0]["sha256"],
        received[0].sha256.as_str()
    );
    assert!(
        projected["items"][0]["instructions"][0]
            .get("text")
            .is_none(),
        "the run record carries the digest, not the text"
    );
    assert_eq!(
        listed.header_lines(),
        vec![format!(
            "Tag instructions: implement (agent_implement): ui (Orbit default, sha256 {})",
            &received[0].sha256[..12]
        )]
    );
}

fn experiment_suppression_applies_before_prompt_budget_on_owner() {
    let fx = Fixture::new(
        "[experiments]\nenabled = true\n\
         [workflow.tag_instructions.alpha]\nimplement = \"alpha.md\"\n\
         [workflow.tag_instructions.beta]\nimplement = \"beta.md\"\n\
         [workflow.tag_instructions.extra]\nimplement = \"extra.md\"\n\
         [workflow.tag_instructions.oversized]\nimplement = \"oversized.md\"\n",
    );
    fx.commit("alpha.md", &"a".repeat(MAX_TAG_INSTRUCTION_FILE_BYTES));
    fx.commit("beta.md", &"b".repeat(MAX_TAG_INSTRUCTION_FILE_BYTES));
    fx.commit("extra.md", "x");
    let base = fx.commit(
        "oversized.md",
        &"z".repeat(MAX_TAG_INSTRUCTION_FILE_BYTES + 1),
    );
    let actor = ExperimentActor {
        actor: "fixture operator".into(),
        reason: None,
    };
    let created = experiment::create_experiment(
        fx.runtime.stored(),
        "suppress-ui-default",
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
    experiment::change_experiment(&fx.runtime, &created.id, ExperimentChange::Start, actor)
        .unwrap();

    let assign = |task_id: &str, arm_name: &str| {
        fx.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                experiment::assign_experiments(
                    tx,
                    &fx.runtime.base().workspace_id().unwrap(),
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
                            task_id: task_id.to_string(),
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
    };

    // Two 8 KiB workspace files + shipped `ui` default exceed 16 KiB before
    // suppression, but fit exactly 16 KiB once the live arm suppresses `ui`.
    let suppressed_at_limit = fx.task(&["alpha", "beta", "ui"]);
    assign(&suppressed_at_limit, "suppress");
    let run = fx.run(&suppressed_at_limit, Some(&base));
    let instructions = fx
        .instructions(&run, "agent_implement", &suppressed_at_limit)
        .expect("suppression must run before the 16 KiB prompt budget");
    let tags: Vec<&str> = instructions.iter().map(|i| i.tag.as_str()).collect();
    assert_eq!(tags, vec!["alpha", "beta"]);
    assert_eq!(
        instructions.iter().map(|i| i.text.len()).sum::<usize>(),
        MAX_TAG_INSTRUCTION_PROMPT_BYTES
    );

    // Without suppression, the shipped `ui` default pushes the total over 16 KiB.
    let unsuppressed = fx.task(&["alpha", "beta", "ui"]);
    assign(&unsuppressed, "control");
    let run = fx.run(&unsuppressed, Some(&base));
    let err = fx
        .instructions(&run, "agent_implement", &unsuppressed)
        .expect_err("unsuppressed shipped default exceeds 16 KiB");
    assert!(
        matches!(
            &err,
            DispatchError::CliInvocationPermanent(msg)
                if msg.starts_with("tag_instructions_too_large:")
        ),
        "{err}"
    );

    // Even with suppression, adding one extra workspace byte exceeds 16 KiB.
    let suppressed_oversized = fx.task(&["alpha", "beta", "extra", "ui"]);
    assign(&suppressed_oversized, "suppress");
    let run = fx.run(&suppressed_oversized, Some(&base));
    let err = fx
        .instructions(&run, "agent_implement", &suppressed_oversized)
        .expect_err("final prompt over 16 KiB is still refused");
    assert!(
        matches!(
            &err,
            DispatchError::CliInvocationPermanent(msg)
                if msg.starts_with("tag_instructions_too_large:")
        ),
        "{err}"
    );

    // An invalid selected file is still refused with its per-file error.
    let suppressed_invalid = fx.task(&["alpha", "oversized", "ui"]);
    assign(&suppressed_invalid, "suppress");
    let run = fx.run(&suppressed_invalid, Some(&base));
    let err = fx
        .instructions(&run, "agent_implement", &suppressed_invalid)
        .expect_err("invalid selected file is still refused");
    assert!(
        matches!(&err, DispatchError::CliInvocationPermanent(msg)
            if msg.starts_with("tag_instruction_too_large:") && msg.contains("oversized.md")),
        "{err}"
    );
}

crate::scenario_table!(
    tag_instructions,
    configured_mappings_normalize_dedupe_order_and_skip_untagged_tasks,
    workspace_files_replace_defaults_and_are_read_at_the_base_revision,
    an_oversized_instruction_file_is_refused_by_name,
    the_run_record_lists_the_instructions_each_dispatch_received,
    experiment_suppression_applies_before_prompt_budget_on_owner,
);
