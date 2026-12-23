use orbit_types::task::{
    DefectSeverity, RegressionClassification, RegressionEscape, RegressionNature, SeveritySource,
    Task, TaskRelation, TaskRelationType,
};
use orbit_types::workflow::{TrailerKey, collect_trailers};

use super::test_support::task_with_file;
use crate::context::PrConfig;
use crate::executor::automation::vcs::commit::attribution::{
    orchestration_trailer, orchestration_trailer_value,
};
use crate::executor::automation::vcs::commit::delivery_marker::delivery_markers;
use crate::executor::automation::vcs::commit::message::{
    InnerCommit, RegressionLandedCommit, RegressionLandedCommits, delivery_commit_message,
    squash_merge_message,
};

const LANDED_SHA: &str = "5cac195ba9abcdef0123456789abcdef01234567";

const LANDED_SUBJECT: &str =
    "Persist declared script output files as durable bounded run artifacts";

fn classified_relation(target: &str) -> TaskRelation {
    TaskRelation {
        relation_type: TaskRelationType::RegressionFrom,
        target: target.to_string(),
        regression: Some(RegressionClassification {
            nature: RegressionNature::DefectInNew,
            escape: RegressionEscape::NoTest,
            severity: DefectSeverity::Medium,
            severity_source: SeveritySource::Filer,
            sites: Vec::new(),
        }),
    }
}

fn task_with_relations(id: &str, relations: Vec<TaskRelation>) -> Task {
    let mut task = task_with_file(id, "Fix the regression", "README.md", "codex");
    task.relations = relations;
    task
}

fn landed_for(target: &str) -> RegressionLandedCommits {
    RegressionLandedCommits::from([(
        target.to_string(),
        RegressionLandedCommit {
            sha: LANDED_SHA.to_string(),
            subject: LANDED_SUBJECT.to_string(),
        },
    )])
}

fn message_for(tasks: &[Task], config: &PrConfig, landed: &RegressionLandedCommits) -> String {
    delivery_commit_message(tasks, config, landed, &[])
}

#[test]
fn delivery_markers_survive_a_title_truncated_inside_brackets() {
    let title = format!("Fix [see {}]", "é".repeat(200));
    let task = task_with_file("ORB-5", &title, "README.md", "codex");
    let message = message_for(
        std::slice::from_ref(&task),
        &PrConfig::default(),
        &RegressionLandedCommits::new(),
    );
    let subject = message.lines().next().expect("subject");
    assert!(!subject.contains('…'), "{subject}");
    assert_eq!(delivery_markers(subject), ["[ORB-5]"]);
    assert_eq!(delivery_markers(&message), ["[ORB-5]"]);
}

#[test]
fn regression_trailers_on_task_batch_and_finalize_paths() {
    let mut task = task_with_relations("ORB-9", vec![classified_relation("ORB-20866")]);
    task.planned_by = Some("planner".to_string());
    task.orchestrator = Some("crew".to_string());
    let landed = landed_for("ORB-20866");
    let group = format!(
        "Fixes: 5cac195ba9ab (\"{LANDED_SUBJECT}\")\n\
         Regression-From: ORB-20866\n\
         Regression: defect_in_new; escape=no_test; severity=medium"
    );
    let config = PrConfig::default();
    let other = task_with_file("ORB-10", "Other", "b.rs", "claude");
    for message in [
        message_for(std::slice::from_ref(&task), &config, &landed),
        message_for(&[task.clone(), other], &config, &landed),
    ] {
        assert!(message.contains(&group), "message: {message}");
        assert!(!message.contains("Planned-By:"), "{message}");
        assert!(!message.contains("Implemented-By:"), "{message}");
        let orchestrated = message
            .lines()
            .filter(|line| line.starts_with("Orchestrated-By:"))
            .collect::<Vec<_>>();
        assert_eq!(
            orchestrated,
            vec!["Orchestrated-By: crew"],
            "one clean Orchestrated-By line: {message}"
        );
        let parsed = collect_trailers(&message);
        let values = parsed
            .iter()
            .filter(|trailer| trailer.key == TrailerKey::OrchestratedBy)
            .map(|trailer| trailer.value.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            vec!["crew"],
            "parsed value holds only the identity: {message}"
        );
    }

    // A bundle with duplicate, unsorted orchestrators emits one key whose
    // parsed value holds only the distinct sorted identities, and squashing
    // a branch containing that commit preserves the clean value.
    let mut first = task_with_file("ORB-9", "First", "a.rs", "codex");
    first.orchestrator = Some("zulu".to_string());
    let mut second = task_with_file("ORB-10", "Second", "b.rs", "claude");
    second.orchestrator = Some("alpha".to_string());
    let mut dupe = task_with_file("ORB-11", "Third", "c.rs", "codex");
    dupe.orchestrator = Some("zulu".to_string());
    let tasks = vec![first, second, dupe];
    assert_eq!(
        orchestration_trailer_value(&tasks).as_deref(),
        Some("alpha, zulu"),
        "bare value is distinct and sorted"
    );
    assert_eq!(
        orchestration_trailer(&tasks).as_deref(),
        Some("Orchestrated-By: alpha, zulu"),
        "PR body line keeps one key"
    );
    let bundled = message_for(&tasks, &config, &RegressionLandedCommits::new());
    assert_eq!(
        bundled.matches("Orchestrated-By:").count(),
        1,
        "exactly one key: {bundled}"
    );
    assert!(
        !bundled.contains("Orchestrated-By: Orchestrated-By:"),
        "no doubled key: {bundled}"
    );
    let parsed = collect_trailers(&bundled);
    let values = parsed
        .iter()
        .filter(|trailer| trailer.key == TrailerKey::OrchestratedBy)
        .map(|trailer| trailer.value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        values,
        vec!["alpha, zulu"],
        "parsed value holds only the sorted identities: {bundled}"
    );
    let inner = [InnerCommit {
        author_name: "orbit[fable]".to_string(),
        author_email: "implementer@orbit.invalid".to_string(),
        message: bundled.clone(),
    }];
    let squash = squash_merge_message(&tasks, &config, 12, &inner, &[]).render();
    assert_eq!(
        squash.matches("Orchestrated-By:").count(),
        1,
        "squash keeps one key: {squash}"
    );
    assert!(
        !squash.contains("Orchestrated-By: Orchestrated-By:"),
        "squash keeps the clean value: {squash}"
    );
    let squashed = collect_trailers(&squash);
    let squashed_values = squashed
        .iter()
        .filter(|trailer| trailer.key == TrailerKey::OrchestratedBy)
        .map(|trailer| trailer.value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        squashed_values,
        vec!["alpha, zulu"],
        "squash preserves the clean value: {squash}"
    );

    // No valid orchestrator omits the line, while the PR-body helper still
    // renders one key followed by the value when one exists.
    for orchestrator in [None, Some(String::new()), Some("   ".to_string())] {
        let mut unorchestrated =
            task_with_file("ORB-9", "Fix the regression", "README.md", "codex");
        unorchestrated.orchestrator = orchestrator;
        assert!(
            orchestration_trailer_value(std::slice::from_ref(&unorchestrated)).is_none(),
            "no bare value"
        );
        assert!(
            orchestration_trailer(std::slice::from_ref(&unorchestrated)).is_none(),
            "no PR body line"
        );
        let message = message_for(
            std::slice::from_ref(&unorchestrated),
            &config,
            &RegressionLandedCommits::new(),
        );
        assert!(
            !message.contains("Orchestrated-By:"),
            "omitted without a valid orchestrator: {message}"
        );
    }
    let mut newline = task_with_file("ORB-9", "Fix the regression", "README.md", "codex");
    newline.orchestrator = Some("a\nb".to_string());
    let message = message_for(
        std::slice::from_ref(&newline),
        &config,
        &RegressionLandedCommits::new(),
    );
    assert!(
        !message.contains("Orchestrated-By:"),
        "newline identity is not a valid trailer value: {message}"
    );
    let mut fable = task_with_file("ORB-9", "Fix the regression", "README.md", "codex");
    fable.orchestrator = Some("fable".to_string());
    assert_eq!(
        orchestration_trailer(std::slice::from_ref(&fable)).as_deref(),
        Some("Orchestrated-By: fable"),
        "PR bodies still render one key followed by the value"
    );
}

#[test]
fn regression_trailers_two_relations_in_order_and_missing_evidence() {
    let unclassified = TaskRelation {
        relation_type: TaskRelationType::RegressionFrom,
        target: "ORB-30000".to_string(),
        regression: None,
    };
    let task = task_with_relations(
        "ORB-9",
        vec![classified_relation("ORB-20866"), unclassified],
    );
    // Only the first target has a resolvable landed commit.
    let message = message_for(
        std::slice::from_ref(&task),
        &PrConfig::default(),
        &landed_for("ORB-20866"),
    );
    let first = message
        .find("Regression-From: ORB-20866")
        .expect("first relation present");
    let second = message
        .find("Regression-From: ORB-30000")
        .expect("second relation present");
    assert!(first < second, "relations in order: {message}");
    assert_eq!(message.matches("Fixes:").count(), 1, "message: {message}");
    assert_eq!(
        message.matches("Regression:").count(),
        1,
        "unclassified relation gets no Regression line: {message}"
    );
}

#[test]
fn regression_trailers_disabled_by_setting() {
    let task = task_with_relations("ORB-9", vec![classified_relation("ORB-20866")]);
    let mut config = PrConfig::default();
    config.conventions.regression_trailers = false;
    let message = message_for(
        std::slice::from_ref(&task),
        &config,
        &landed_for("ORB-20866"),
    );
    assert!(!message.contains("Fixes:"), "message: {message}");
    assert!(!message.contains("Regression-From:"), "message: {message}");
    assert!(!message.contains("Regression:"), "message: {message}");
}
