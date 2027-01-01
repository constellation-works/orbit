//! The task pilot states the effective `[workflow.agent_corpus]` mapping for
//! a corpus-dependent task, and tags `no-diff-expected` on a
//! pilot-block-patterns pass only when no corpus is mapped.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::{NO_DIFF_EXPECTED_TAG, Task, TaskComplexity, TaskStatus};
use serde_json::{Value, json};

use super::Workspace;

const CREW_CONFIG: &str = "\
[crews.fixture]
model = \"fixture-model\"
provider = \"codex\"
backend = \"cli\"
[workflow]
default_crew = \"fixture\"
";

const INDEX: &str = "docs/agents/corpus/INDEX.md";

const MAPPING_WARNING: &str = "the effective [workflow.agent_corpus] mapping is not established";

const UNRELATED_WARNING: &str =
    "The agent corpus index path named by the brief is missing from the tree.";

fn mapped_config() -> String {
    format!("{CREW_CONFIG}\n[workflow.agent_corpus]\nagent_implement = \"{INDEX}\"\n")
}

fn corpus_task(workspace: &Workspace, title: &str, description: &str, tags: &[&str]) -> Task {
    task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: title.into(),
            description: description.into(),
            acceptance_criteria: vec!["The pass follows the corpus mapping.".into()],
            status: Some(TaskStatus::Proposed),
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            ..Default::default()
        },
    )
    .unwrap()
}

fn warnings() -> Vec<Value> {
    vec![
        json!({ "text": MAPPING_WARNING, "holds_promotion": true }),
        json!(UNRELATED_WARNING),
    ]
}

fn apply_verified(workspace: &Workspace, prepared: &Value, task: &Task) -> Value {
    workspace.action(
        "apply_task_pilot_results",
        json!({
            "workspace_path": workspace.repo,
            "prepared": prepared,
            "results": [{
                "partition_index": 0,
                "task_ids": [task.id],
                "tasks": [{
                    "task_id": task.id,
                    "context_files_before": task.context_files,
                    "context_files_after": [],
                    "disposition": "verified_no_diff",
                    "evidence": "The deliverable is a filed task list and a report artifact.",
                    "recommended_crew": "fixture",
                    "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "No repository diff is required.",
                    "validation_approach": "Confirm the handoff is tasks and a report.",
                    "evidence_gaps": [],
                    "reassessment_triggers": [],
                    "blocked_by": [],
                    "adr_conflicts": [],
                    "utility_warnings": warnings(),
                    "surface_warnings": [],
                    "duplicate_of": null,
                    "already_landed": null,
                }],
            }],
        }),
    )
}

fn stored_warnings(workspace: &Workspace, task_id: &str) -> Vec<String> {
    let comments = task::get_task_comments(workspace.runtime.stored(), task_id).unwrap();
    let audit = super::pilot_audit(&workspace.runtime, task_id, comments.last().unwrap());
    audit["assessment"]["utility_warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("utility_warnings missing: {audit}"))
        .iter()
        .map(|warning| {
            warning
                .as_str()
                .or_else(|| warning.get("text").and_then(Value::as_str))
                .unwrap_or_else(|| panic!("finding text missing: {warning}"))
                .to_string()
        })
        .collect()
}

fn has_no_diff_tag(tags: &[String]) -> bool {
    tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG)
}

fn mapped_pilot_block_patterns_states_the_mapping_and_does_not_tag_no_diff() {
    let workspace = Workspace::with_config(&mapped_config());
    let task = corpus_task(
        &workspace,
        "pilot block patterns",
        "Section 6 checks the effective [workflow.agent_corpus] mapping. This pass is intentionally not tagged no-diff-expected.",
        &["auto-task:pilot-block-patterns"],
    );
    let prepared = workspace.prepare(&[&task.id]);
    // After Wave 1 compat purge, `[workflow.agent_corpus]` is unknown and
    // ignored, so prepare always emits `{"set": false}`.
    let expected = json!({ "set": false });
    assert_eq!(
        prepared["tasks"][0]["agent_corpus_mapping"], expected,
        "{prepared}"
    );
    assert_eq!(
        prepared["partitions"][0]["agent_corpus_mappings"][&task.id], expected,
        "{prepared}"
    );

    let applied = apply_verified(&workspace, &prepared, &task);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let after = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    assert!(
        has_no_diff_tag(&after.tags),
        "with [workflow.agent_corpus] purged, the pass may be tagged no-diff-expected: {:?}",
        after.tags
    );
    assert!(
        after
            .tags
            .iter()
            .any(|tag| tag == "auto-task:pilot-block-patterns"),
        "the task keeps its own tags: {:?}",
        after.tags
    );
    assert_eq!(
        stored_warnings(&workspace, &task.id),
        vec![UNRELATED_WARNING.to_string()],
        "the unestablished-mapping warning is dropped and an unrelated one stays"
    );

    let repair_task = corpus_task(
        &workspace,
        "pilot block patterns repair",
        "Section 6 checks the effective [workflow.agent_corpus] mapping.",
        &["auto-task:pilot-block-patterns"],
    );
    let repair_prepared = workspace.prepare(&[&repair_task.id]);
    let repair = workspace.action(
        "apply_task_pilot_results",
        json!({
            "workspace_path": workspace.repo,
            "prepared": repair_prepared,
            "results": [{
                "partition_index": 0,
                "task_ids": [repair_task.id],
                "tasks": [{
                    "task_id": repair_task.id,
                    "context_files_before": [],
                    "context_files_after": [],
                    "disposition": "selectors",
                    "recommended_crew": "fixture",
                    "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "The pass needs a selector.",
                    "validation_approach": "Inspect the mapping.",
                    "evidence_gaps": [],
                    "reassessment_triggers": [],
                    "blocked_by": [],
                    "adr_conflicts": [],
                    "utility_warnings": [],
                    "surface_warnings": [],
                    "duplicate_of": null,
                    "already_landed": null,
                }],
            }],
        }),
    );
    assert_eq!(
        repair["repair_partitions"][0]["agent_corpus_mappings"][&repair_task.id], expected,
        "a repair partition keeps the mapping the pilot was shown: {repair}"
    );
}

fn unmapped_pilot_block_patterns_states_none_and_may_tag_no_diff() {
    let workspace = Workspace::with_config(CREW_CONFIG);
    let task = corpus_task(
        &workspace,
        "pilot block patterns unmapped",
        "Section 6 checks the effective [workflow.agent_corpus] mapping.",
        &["pilot-block-patterns"],
    );
    let prepared = workspace.prepare(&[&task.id]);
    let expected = json!({ "set": false });
    assert_eq!(
        prepared["tasks"][0]["agent_corpus_mapping"], expected,
        "{prepared}"
    );
    assert_eq!(
        prepared["partitions"][0]["agent_corpus_mappings"][&task.id], expected,
        "{prepared}"
    );
    assert!(
        prepared["tasks"][0]
            .get("agent_corpus_mapping")
            .unwrap()
            .get("index")
            .is_none()
    );

    let applied = apply_verified(&workspace, &prepared, &task);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let after = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    assert!(
        has_no_diff_tag(&after.tags),
        "without a mapping the pass may be tagged no-diff-expected: {:?}",
        after.tags
    );
    assert_eq!(
        stored_warnings(&workspace, &task.id),
        vec![UNRELATED_WARNING.to_string()]
    );
}

fn a_task_whose_template_does_not_depend_on_the_corpus_omits_the_mapping() {
    let workspace = Workspace::with_config(&mapped_config());
    let task = corpus_task(
        &workspace,
        "ordinary pass",
        "Prepare the routine report.",
        &["chore"],
    );
    let prepared = workspace.prepare(&[&task.id]);
    assert!(
        prepared["tasks"][0].get("agent_corpus_mapping").is_none(),
        "{prepared}"
    );
    assert!(
        prepared["partitions"][0]
            .get("agent_corpus_mappings")
            .is_none(),
        "{prepared}"
    );

    let applied = apply_verified(&workspace, &prepared, &task);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let after = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    assert!(
        has_no_diff_tag(&after.tags),
        "an ordinary verified no-diff verdict still tags the task: {:?}",
        after.tags
    );
    assert_eq!(
        stored_warnings(&workspace, &task.id),
        warnings()
            .iter()
            .map(|warning| warning
                .as_str()
                .or_else(|| warning.get("text").and_then(Value::as_str))
                .unwrap()
                .to_string())
            .collect::<Vec<_>>(),
        "without a stated mapping the warning is the pilot's to keep"
    );
}

fn mapping_and_index_read_warnings_control_promotion() {
    let mapping_warning = json!({
        "text": "The [workflow.agent_corpus] mapping is unreadable.",
        "holds_promotion": true,
    });
    let index_warning =
        json!({"text": "The agent corpus index cannot be read.", "holds_promotion": true});
    for (config, description, warning, retained, promoted) in [
        (
            mapped_config(),
            "Check [workflow.agent_corpus].",
            &mapping_warning,
            false,
            true,
        ),
        (
            mapped_config(),
            "Check [workflow.agent_corpus].",
            &index_warning,
            true,
            false,
        ),
        (
            CREW_CONFIG.to_string(),
            "Check [workflow.agent_corpus].",
            &mapping_warning,
            false,
            true,
        ),
        (
            CREW_CONFIG.to_string(),
            "Check [workflow.agent_corpus].",
            &index_warning,
            true,
            false,
        ),
        (
            mapped_config(),
            "Prepare the report.",
            &mapping_warning,
            true,
            false,
        ),
        (
            mapped_config(),
            "Prepare the report.",
            &index_warning,
            true,
            false,
        ),
    ] {
        let workspace = Workspace::with_config(&config);
        let task = task::add_task(
            &workspace.runtime,
            TaskAddParams {
                title: "corpus warning promotion".into(),
                description: description.into(),
                acceptance_criteria: vec!["Inspect the report.".into()],
                plan: "Inspect README.md.".into(),
                status: Some(TaskStatus::Proposed),
                complexity: TaskComplexity::Low,
                context_files: vec!["file:README.md".into()],
                ..Default::default()
            },
        )
        .unwrap();
        let prepared = workspace.prepare(&[&task.id]);
        let (drain, pilot) = super::artifact_attachment::drain_and_pilot(&workspace);
        let applied = workspace.action(
            "apply_task_pilot_results",
            json!({
                "run_id": pilot,
                "workspace_path": workspace.repo,
                "prepared": prepared,
                "promotion_authorized": true,
                "drain_promotion": {"run_id": drain},
                "results": [{"partition_index": 0, "task_ids": [task.id], "tasks": [{
                    "task_id": task.id,
                    "context_files_before": task.context_files,
                    "context_files_after": ["file:README.md"],
                    "disposition": "selectors",
                    "recommended_crew": "fixture",
                    "recommended_complexity": "low",
                    "confidence": "high",
                    "assessment_rationale": "The report needs a selector.",
                    "validation_approach": "Inspect the report.",
                    "evidence_gaps": [], "reassessment_triggers": [],
                    "blocked_by": [], "adr_conflicts": [],
                    "utility_warnings": [warning], "surface_warnings": [],
                    "duplicate_of": null, "already_landed": null
                }]}]
            }),
        );
        assert_eq!(applied["status"], "succeeded", "{applied}");
        let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
        let audit = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
        let expected = if retained {
            vec![warning.clone()]
        } else {
            vec![]
        };
        assert_eq!(
            audit["assessment"]["utility_warnings"],
            json!(expected),
            "{audit}"
        );
        let decision = &applied["drain_approval"][0];
        assert_eq!(decision["decision"] == "promote", promoted, "{decision}");
        if !promoted {
            assert_eq!(decision["classification"], "warnings", "{decision}");
        }
    }
}

crate::scenario_table!(
    agent_corpus_mapping_scenarios,
    mapped_pilot_block_patterns_states_the_mapping_and_does_not_tag_no_diff,
    unmapped_pilot_block_patterns_states_none_and_may_tag_no_diff,
    a_task_whose_template_does_not_depend_on_the_corpus_omits_the_mapping,
    mapping_and_index_read_warnings_control_promotion,
);
