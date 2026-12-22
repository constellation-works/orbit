//! A pilot assessment that judges a review-filed bug invalid rejects it with
//! the pilot's evidence; the same judgement on any other task, or without
//! evidence, is refused before any write. Fixtures drive the real prepare and
//! apply actions against a real store and repository in isolated children.

use orbit_core::app::task;
use orbit_core::app::task::{FindingVerdict, TaskAddParams, TaskUpdateParams, VerdictSource};
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_types::task::{
    FINDING_VERIFICATION_ACTOR, FINDING_VERIFIED_EVENT, TASK_EVENTS_FILE_NAME, Task, TaskDecision,
    TaskEventRowV2, TaskStatus, TaskType,
};
use orbit_types::workflow::handoff::{FindingInvalidCitation, FindingInvalidReport};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::Workspace;

const EVIDENCE: &str =
    "README.md:1 holds only the fixture line; nothing reads it as the review claims.";

impl Workspace {
    fn finding(&self, tags: &[&str]) -> Task {
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: "README is parsed twice".into(),
                description: "The review claims README.md is parsed twice.".into(),
                acceptance_criteria: vec!["README.md is parsed once.".into()],
                plan: "Inspect the cited source.".into(),
                status: Some(TaskStatus::Proposed),
                task_type: Some(TaskType::Bug),
                tags: tags.iter().map(|tag| tag.to_string()).collect(),
                context_files: vec!["file:README.md".into()],
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn judge(&self, prepared: &Value, finding_invalid: Value) -> Value {
        let task_id = prepared["task_ids"][0].clone();
        let assessment = if finding_invalid.is_null() {
            json!({ "context_files_after": ["file:README.md"], "disposition": "selectors" })
        } else {
            json!({
                "context_files_after": [], "disposition": "verified_no_diff",
                "evidence": "The defect the review describes does not exist.",
            })
        };
        let mut task = json!({
            "task_id": task_id, "context_evidence_dropped": [],
            "recommended_crew": "fixture", "recommended_complexity": "low",
            "confidence": "high",
            "assessment_rationale": "The cited source was read at the pinned revision.",
            "validation_approach": "Inspect the persisted verdict.",
            "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
            "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
            "duplicate_of": null, "already_landed": null, "finding_invalid": finding_invalid,
        });
        task.as_object_mut()
            .unwrap()
            .extend(assessment.as_object().unwrap().clone());
        self.action(
            "apply_task_pilot_results",
            json!({
                "workspace_path": self.repo,
                "prepared": prepared,
                "results": [{ "partition_index": 0, "task_ids": [task_id], "tasks": [task] }],
            }),
        )
    }
}

fn invalid_review_finding_is_rejected_with_the_pilot_evidence() {
    assert_review_finding_is_rejected(&["code-review"]);
}

/// A `qa-full-sweep` bug is a review finding: the pilot's invalid judgement
/// rejects it like any other review-filed bug.
fn invalid_qa_full_sweep_finding_is_rejected_with_the_pilot_evidence() {
    assert_review_finding_is_rejected(&["qa-full-sweep"]);
}

fn assert_review_finding_is_rejected(tags: &[&str]) {
    let workspace = Workspace::new();
    let task = workspace.finding(tags);
    let prepared = workspace.prepare(&[&task.id]);
    let applied = workspace.judge(&prepared, json!({ "evidence": EVIDENCE }));
    let outcome = &applied["task_outcomes"][0];
    assert_eq!(outcome["outcome"], "applied", "{applied}");
    assert_eq!(
        applied["tasks"][0]["finding_rejection"]["recorded"], true,
        "{applied}"
    );

    let rejected = task::get_task(workspace.runtime.stored(), &task.id).unwrap();
    assert_eq!(rejected.status, TaskStatus::Rejected);
    let verdict = task::finding_verification(workspace.runtime.stored(), &task.id)
        .unwrap()
        .expect("a recorded verdict");
    assert_eq!(verdict.verdict, FindingVerdict::Rejected);
    assert_eq!(verdict.source, VerdictSource::TaskPilot);
    assert_eq!(verdict.verified_sha, prepared["source"]["source_revision"]);
    assert_eq!(verdict.reasoning, EVIDENCE);
    assert_eq!(verdict.rejection.as_ref().unwrap().detail, EVIDENCE);

    let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
    let entry = history
        .iter()
        .rev()
        .find(|entry| entry.event == FINDING_VERIFIED_EVENT)
        .expect("a finding_verified history entry");
    assert_eq!(entry.by, FINDING_VERIFICATION_ACTOR);
    assert_eq!(
        entry.decision,
        Some(TaskDecision::FindingVerification(verdict.clone())),
        "new writes persist the typed TaskDecision::FindingVerification payload"
    );
    assert_eq!(
        entry.note.as_deref(),
        Some(serde_json::to_string(&verdict).unwrap().as_str()),
        "new writes preserve the identical JSON note for people and older readers"
    );

    let row = task::task_row_with_sidecars(workspace.runtime.stored(), rejected).unwrap();
    let show = task::task_show_json(&workspace.runtime, &row, &BTreeMap::new()).unwrap();
    let raw_entry = show["history"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|item| item["event"] == FINDING_VERIFIED_EVENT)
        .expect("raw history contains finding_verified");
    assert_eq!(raw_entry["decision"]["kind"], "finding_verification");
    assert_eq!(raw_entry["decision"]["verdict"], "REJECTED");
    assert_eq!(raw_entry["note"], entry.note.as_deref().unwrap());
}

fn finding_invalid_without_a_review_finding_or_evidence_writes_nothing() {
    for (tags, finding_invalid) in [
        (&[][..], json!({ "evidence": EVIDENCE })),
        (&["code-review"][..], json!({ "evidence": "  " })),
    ] {
        let workspace = Workspace::new();
        let task = workspace.finding(tags);
        let prepared = workspace.prepare(&[&task.id]);
        let history = task::get_task_history(workspace.runtime.stored(), &task.id)
            .unwrap()
            .len();
        let applied = workspace.judge(&prepared, finding_invalid);
        assert_eq!(
            applied["task_outcomes"][0]["outcome"], "invalid",
            "{applied}"
        );
        assert_eq!(
            task::get_task(workspace.runtime.stored(), &task.id).unwrap(),
            task
        );
        assert_eq!(
            task::get_task_history(workspace.runtime.stored(), &task.id)
                .unwrap()
                .len(),
            history,
            "{tags:?}: {applied}"
        );
        assert!(
            task::finding_verification(workspace.runtime.stored(), &task.id)
                .unwrap()
                .is_none()
        );
    }
}

fn rejection_comment_quotes_the_first_sentence_with_its_citation() {
    for (detail, summary) in [
        // An abbreviation's period does not end the sentence.
        (
            "See e.g. src/main.rs:42 for the guard. Extra detail.",
            "See e.g. src/main.rs:42 for the guard.",
        ),
        // A sentence ends at an exclamation mark.
        (
            "Already fixed! See the old implementation.",
            "Already fixed!",
        ),
    ] {
        let workspace = Workspace::new();
        let task = workspace.finding(&["code-review"]);
        let prepared = workspace.prepare(&[&task.id]);
        let applied = workspace.judge(&prepared, json!({ "evidence": detail }));
        assert_eq!(
            applied["task_outcomes"][0]["outcome"], "applied",
            "{applied}"
        );

        let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
        let verdict_comment = comments.last().expect("a verdict comment");
        assert!(
            verdict_comment.message.ends_with(&format!(": {summary}")),
            "{detail:?}: {}",
            verdict_comment.message
        );

        let verdict = task::finding_verification(workspace.runtime.stored(), &task.id)
            .unwrap()
            .expect("a recorded verdict");
        assert_eq!(verdict.rejection.unwrap().detail, detail);
    }
}

fn null_finding_invalid_applies_as_before() {
    let workspace = Workspace::new();
    let task = workspace.finding(&["code-review"]);
    let prepared = workspace.prepare(&[&task.id]);
    let applied = workspace.judge(&prepared, Value::Null);
    assert_eq!(
        applied["task_outcomes"][0]["outcome"], "applied",
        "{applied}"
    );
    assert!(applied["tasks"][0].get("finding_rejection").is_none());
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Proposed
    );
    assert!(
        task::finding_verification(workspace.runtime.stored(), &task.id)
            .unwrap()
            .is_none()
    );
}

impl Workspace {
    /// The report an implementer writes after judging the prompt it was given.
    fn implementer_report(&self, task: &Task) -> FindingInvalidReport {
        let prompt = Dispatch::task_context_for_agent_input(
            &orbit_core::test_support::EngineHost::new(&self.runtime),
            "jrun-fixture",
            "implement",
            &json!({ "task_id": task.id }),
        )
        .unwrap()
        .expect("a task context");
        FindingInvalidReport {
            schema_version: 1,
            task_id: task.id.clone(),
            run_id: "jrun-fixture".into(),
            tested_head: "a".repeat(40),
            finding_fingerprint: prompt["finding_fingerprint"]
                .as_str()
                .expect("a review finding's prompt carries its fingerprint")
                .to_string(),
            reasoning: EVIDENCE.into(),
            evidence: vec![FindingInvalidCitation {
                location: "README.md:1".into(),
                note: "The only line.".into(),
            }],
        }
    }

    fn set_status(&self, task_id: &str, status: TaskStatus) {
        task::force_update_task_with_identity(
            &self.runtime,
            task_id,
            TaskUpdateParams {
                status: Some(status),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
    }

    fn start(&self, task: &Task) {
        self.set_status(&task.id, TaskStatus::InProgress);
    }
}

fn implementer_rejection_binds_the_material_its_prompt_carried() {
    let workspace = Workspace::new();
    let task = workspace.finding(&["code-review"]);
    workspace.start(&task);
    let report = workspace.implementer_report(&task);

    // An edit after the prompt: the report judged a different claim.
    task::update_task_with_identity(
        &workspace.runtime,
        &task.id,
        TaskUpdateParams {
            description: Some("The review now claims README.md is empty.".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
    let error = RunLifecycle::reject_invalid_finding(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &report,
        "main",
    )
    .expect_err("a stale report refuses");
    assert!(error.to_string().contains("material_changed"), "{error}");
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
    assert_eq!(
        task::get_task_history(workspace.runtime.stored(), &task.id).unwrap(),
        history
    );

    // A report for the current prompt rejects, and replays without a write.
    let report = workspace
        .implementer_report(&task::get_task(workspace.runtime.stored(), &task.id).unwrap());
    RunLifecycle::reject_invalid_finding(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &report,
        "main",
    )
    .unwrap();
    assert_eq!(
        task::get_task(workspace.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Rejected
    );
    let verdict = task::finding_verification(workspace.runtime.stored(), &task.id)
        .unwrap()
        .unwrap();
    assert_eq!(verdict.source, VerdictSource::Implementer);
    assert_eq!(
        verdict.finding_fingerprint.as_deref(),
        Some(report.finding_fingerprint.as_str())
    );
    let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
    let verified_entry = history
        .iter()
        .rev()
        .find(|entry| entry.event == FINDING_VERIFIED_EVENT)
        .expect("a finding_verified history entry");
    assert_eq!(
        verified_entry.decision,
        Some(TaskDecision::FindingVerification(verdict.clone()))
    );
    RunLifecycle::reject_invalid_finding(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &report,
        "main",
    )
    .unwrap();
    assert_eq!(
        task::get_task_history(workspace.runtime.stored(), &task.id).unwrap(),
        history
    );

    // Strip `decision` on disk to simulate a pre-change note-only fixture and
    // verify the same read and same-run replay outcome without a second write.
    let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(
            &workspace.runtime.base().global_root(),
        ),
    )
    .unwrap();
    let events_path = registry
        .find_task_binding(&task.id)
        .unwrap()
        .unwrap()
        .canonical_path
        .join(TASK_EVENTS_FILE_NAME);
    let legacy_lines: Vec<String> = std::fs::read_to_string(&events_path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut row: TaskEventRowV2 = serde_json::from_str(line).unwrap();
            if row.event_type == FINDING_VERIFIED_EVENT {
                row.decision = None;
            }
            serde_json::to_string(&row).unwrap()
        })
        .collect();
    std::fs::write(&events_path, format!("{}\n", legacy_lines.join("\n"))).unwrap();

    let legacy_history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
    let legacy_entry = legacy_history
        .iter()
        .rev()
        .find(|entry| entry.event == FINDING_VERIFIED_EVENT)
        .expect("legacy finding_verified entry");
    assert_eq!(legacy_entry.decision, None);
    assert_eq!(
        task::finding_verification(workspace.runtime.stored(), &task.id).unwrap(),
        Some(verdict),
        "pre-change note-only fixture yields the identical verdict"
    );
    RunLifecycle::reject_invalid_finding(
        &orbit_core::test_support::EngineHost::new(&workspace.runtime),
        &report,
        "main",
    )
    .unwrap();
    assert_eq!(
        task::get_task_history(workspace.runtime.stored(), &task.id).unwrap(),
        legacy_history,
        "same-run replay is idempotent on a pre-change note-only fixture"
    );
}

fn implementer_rejection_never_reaches_a_task_outside_its_run() {
    for status in [TaskStatus::Backlog, TaskStatus::Archived, TaskStatus::Done] {
        let workspace = Workspace::new();
        let task = workspace.finding(&["code-review"]);
        workspace.start(&task);
        let report = workspace.implementer_report(&task);
        workspace.set_status(&task.id, status);
        let history = task::get_task_history(workspace.runtime.stored(), &task.id).unwrap();
        let error = RunLifecycle::reject_invalid_finding(
            &orbit_core::test_support::EngineHost::new(&workspace.runtime),
            &report,
            "main",
        )
        .expect_err("a task outside its run refuses");
        assert!(
            error.to_string().contains("status_changed"),
            "{status}: {error}"
        );
        assert_eq!(
            task::get_task(workspace.runtime.stored(), &task.id)
                .unwrap()
                .status,
            status
        );
        assert_eq!(
            task::get_task_history(workspace.runtime.stored(), &task.id).unwrap(),
            history
        );
        assert!(
            task::finding_verification(workspace.runtime.stored(), &task.id)
                .unwrap()
                .is_none()
        );
    }
}

crate::scenario_table!(
    finding_invalid_scenarios,
    invalid_review_finding_is_rejected_with_the_pilot_evidence,
    invalid_qa_full_sweep_finding_is_rejected_with_the_pilot_evidence,
    finding_invalid_without_a_review_finding_or_evidence_writes_nothing,
    rejection_comment_quotes_the_first_sentence_with_its_citation,
    null_finding_invalid_applies_as_before,
    implementer_rejection_binds_the_material_its_prompt_carried,
    implementer_rejection_never_reaches_a_task_outside_its_run,
);
