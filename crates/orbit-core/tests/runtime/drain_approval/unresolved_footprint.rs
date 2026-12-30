//! A pilot that cannot establish a task's lock footprint keeps the task's
//! assessed tier and pool, and that footprint holds the approval whatever the
//! tier or selectors say [ORB-22153]. ORB-22144 was rated low, the pilot
//! returned `unassessed` with its ledger unread and a consulted rulebook as the
//! only selector, and the apply wrote `unassessed` over the tier and redrew the
//! crew. These scenarios drive the drain's own pilot child through prepare,
//! apply and approval.

use orbit_core::app::task;

use super::*;

const LEDGER_GAP: &str =
    "predecessor ledger ORB-22120 artifact unreadable under the pilot's read authority";

const RULEBOOK: &str = "docs/design/CONVENTIONS.md";

/// A pilot assessment for `task` at `complexity`, with the given evidence
/// gaps, selectors and `utility_warnings`.
fn pilot_says(
    task: &Task,
    complexity: &str,
    gaps: &[&str],
    selectors: &[&str],
    warnings: Value,
) -> Value {
    let mut pilot = assessment(task);
    pilot["context_files_after"] = json!(selectors);
    pilot["recommended_complexity"] = json!(complexity);
    pilot["confidence"] = json!(if gaps.is_empty() { "high" } else { "medium" });
    pilot["evidence_gaps"] = json!(gaps);
    pilot["utility_warnings"] = warnings;
    pilot
}

fn stored(ws: &Workspace, task: &Task) -> Task {
    task::get_task(ws.runtime.stored(), &task.id).unwrap()
}

/// A predecessor task that is already `done`, as a ledger task would be.
fn done_predecessor(ws: &Workspace) -> Task {
    task::add_task(
        &ws.runtime,
        TaskAddParams {
            title: "predecessor ledger".into(),
            description: "Already landed.".into(),
            acceptance_criteria: vec!["Done.".into()],
            plan: "Nothing remains.".into(),
            status: Some(TaskStatus::Done),
            context_files: vec!["file:README.md".into()],
            complexity: TaskComplexity::Low,
            ..Default::default()
        },
    )
    .unwrap()
}

/// `task`'s hold in a drain selection names `needle` in one of its findings,
/// so an operator reads what to resolve.
fn assert_held_finding(selection: &Value, task: &Task, needle: &str) {
    let named = selection["held"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|held| held["task_id"] == task.id.as_str())
        .flat_map(|held| held["findings"].as_array().into_iter().flatten())
        .any(|finding| {
            finding["text"]
                .as_str()
                .is_some_and(|text| text.contains(needle))
        });
    assert!(named, "{needle:?} in the hold of {}: {selection}", task.id);
}

/// Select `task` for a drain pilot, pilot it with `assessment`, and return the
/// stored task.
fn pilot_once(ws: &Workspace, drain: &str, task: &Task, assessment: Value) -> Task {
    let selection = ws.select(drain);
    assert_task_ids(&selection, &[task]);
    let pilot = ws.pilot_child(drain, &selection["task_ids"]);
    ws.pilot_ok(drain, &pilot, vec![assessment]);
    stored(ws, task)
}

fn an_unresolved_footprint_keeps_the_tier_and_pool_and_holds_approval() {
    let (ws, drain) = harness();
    std::fs::create_dir_all(ws.repo.join("docs/design")).unwrap();
    ws.commit_file(RULEBOOK, "conventions\n", "add conventions");
    let task = ws.readme_task("ledger driven");
    let before = stored(&ws, &task);
    assert_eq!(before.complexity, Some(TaskComplexity::Low));

    // The ORB-22144 output: unassessed, the ledger unread, and the rulebook as
    // the sole selector.
    let after = pilot_once(
        &ws,
        &drain,
        &task,
        pilot_says(
            &task,
            "unassessed",
            &[LEDGER_GAP],
            &[&format!("file:{RULEBOOK}")],
            json!([]),
        ),
    );
    assert_eq!(
        after.complexity,
        Some(TaskComplexity::Low),
        "tier kept: {after:?}"
    );
    assert_eq!(after.crew, before.crew, "pool kept");
    assert_eq!(
        after.crew_source, before.crew_source,
        "pool provenance kept"
    );
    assert_status(&ws, &task, TaskStatus::Proposed);

    let next = ws.select(&drain);
    assert_task_ids(&next, &[]);
    assert_held(&next, &task, "footprint_unresolved");
    assert_held_finding(&next, &task, "Footprint unresolved");
    assert_held_finding(&next, &task, LEDGER_GAP);
    assert_eq!(ws.record(&drain)["approved"], json!([]));
    assert_status(&ws, &task, TaskStatus::Proposed);
}

fn an_identifiable_task_with_readable_evidence_is_rerated_and_approved() {
    let (ws, drain) = harness();
    let task = ws.readme_task("ledger readable");
    // Readable evidence supports an assessed-to-assessed rerating, which
    // applies and promotes as before.
    let after = pilot_once(
        &ws,
        &drain,
        &task,
        pilot_says(&task, "medium", &[], &["file:README.md"], json!([])),
    );
    assert_eq!(after.complexity, Some(TaskComplexity::Medium));
    assert_status(&ws, &task, TaskStatus::Backlog);
}

fn an_identifiable_task_with_unread_evidence_is_assessed_and_held_by_its_declared_finding() {
    let (ws, drain) = harness();
    let task = ws.readme_task("ledger unread");
    // The pilot rates the identifiable repair and declares the unread source
    // as a holding finding. The hold holds whatever the tier and selectors.
    let warning = json!([{
        "text": "Footprint unresolved: the predecessor ledger could not be read.",
        "holds_promotion": true,
    }]);
    let after = pilot_once(
        &ws,
        &drain,
        &task,
        pilot_says(&task, "low", &[LEDGER_GAP], &["file:README.md"], warning),
    );
    assert_eq!(after.complexity, Some(TaskComplexity::Low));
    assert_status(&ws, &task, TaskStatus::Proposed);
    let next = ws.select(&drain);
    assert_held(&next, &task, "warnings");
    assert_eq!(ws.record(&drain)["approved"], json!([]));
    assert_status(&ws, &task, TaskStatus::Proposed);
}

fn a_truly_unidentifiable_task_stays_unassessed_and_held() {
    let (ws, drain) = harness();
    let task = ws.task(
        "unidentifiable",
        &[],
        &["file:README.md"],
        TaskComplexity::Unassessed,
    );
    // The drain holds an unrated task before it pilots anything.
    let selection = ws.select(&drain);
    assert_task_ids(&selection, &[]);
    assert_held(&selection, &task, "unassessed_complexity");

    // An explicit pilot that cannot identify any repair leaves the task
    // unrated and held, with no footprint hold: there is no tier to keep.
    let (run, prepared) = explicit_pilot(&ws, &task);
    let applied = ws.apply_unpromoted_assessment(
        &run,
        &prepared,
        pilot_says(
            &task,
            "unassessed",
            &["no reproduction or failing signature exists to identify the repair"],
            &["file:README.md"],
            json!([]),
        ),
    );
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(
        stored(&ws, &task).complexity,
        Some(TaskComplexity::Unassessed)
    );
    assert_status(&ws, &task, TaskStatus::Proposed);
    let next = ws.select(&drain);
    assert_ne!(
        held_reason(&next, &task),
        Some("footprint_unresolved"),
        "{next}"
    );
    assert_held(&next, &task, "unassessed_complexity");
    assert_eq!(ws.record(&drain)["approved"], json!([]));
}

fn an_assessed_footprint_warning_naming_a_done_predecessor_still_holds() {
    let (ws, drain) = harness();
    let done = done_predecessor(&ws);
    let task = ws.readme_task("ledger of done predecessor unread");
    let gap = format!(
        "predecessor ledger {} artifact unreadable under the pilot's read authority",
        done.id
    );
    let warning = json!([{
        "text": format!("Footprint unresolved: {gap}"),
        "holds_promotion": true,
        "hold": "footprint_unresolved",
    }]);
    let after = pilot_once(
        &ws,
        &drain,
        &task,
        pilot_says(&task, "low", &[&gap], &["file:README.md"], warning),
    );
    assert_eq!(after.complexity, Some(TaskComplexity::Low));
    assert_status(&ws, &task, TaskStatus::Proposed);
    let next = ws.select(&drain);
    assert_task_ids(&next, &[]);
    assert_held(&next, &task, "footprint_unresolved");
    assert_held_finding(&next, &task, &done.id);
    assert_eq!(ws.record(&drain)["approved"], json!([]));
    assert_status(&ws, &task, TaskStatus::Proposed);
}

fn an_unread_warning_whose_predecessor_finishes_after_assessment_still_holds() {
    let (ws, drain) = harness();
    // Unfinished at apply: in `review`, so it can later move to `done`, and
    // not a dependency of the assessed task.
    let predecessor = task::add_task(
        &ws.runtime,
        TaskAddParams {
            title: "predecessor ledger in review".into(),
            description: "Not yet landed.".into(),
            acceptance_criteria: vec!["Done.".into()],
            plan: "Nothing remains.".into(),
            status: Some(TaskStatus::Review),
            context_files: vec!["file:README.md".into()],
            complexity: TaskComplexity::Low,
            ..Default::default()
        },
    )
    .unwrap();
    let task = ws.readme_task("ledger of later-finishing predecessor unread");
    let gap = format!(
        "predecessor ledger {} artifact unreadable under the pilot's read authority",
        predecessor.id
    );
    // No "footprint" wording: the pilot declares the unread source only
    // through the holding warning and its matching evidence gap.
    let warning = json!([{
        "text": format!("{} artifact is unreadable", predecessor.id),
        "holds_promotion": true,
        "hold": "footprint_unresolved",
    }]);
    let after = pilot_once(
        &ws,
        &drain,
        &task,
        pilot_says(&task, "low", &[&gap], &["file:README.md"], warning),
    );
    assert_eq!(after.complexity, Some(TaskComplexity::Low));
    assert_status(&ws, &task, TaskStatus::Proposed);
    let held = ws.select(&drain);
    assert_task_ids(&held, &[]);
    assert_eq!(ws.record(&drain)["approved"], json!([]));

    // The named predecessor finishes after the assessment was applied.
    ws.edit_with(&predecessor, |params| {
        params.status = Some(TaskStatus::Done);
        params.execution_summary = Some("Predecessor completed.".into());
        params.lands_nothing = Some("Fixture close".into());
    });
    assert_status(&ws, &predecessor, TaskStatus::Done);

    let next = ws.select(&drain);
    assert_task_ids(&next, &[]);
    assert_held(&next, &task, "footprint_unresolved");
    assert_held_finding(&next, &task, &predecessor.id);
    assert_eq!(ws.record(&drain)["approved"], json!([]));
    assert_status(&ws, &task, TaskStatus::Proposed);
}

fn an_explicit_footprint_warning_naming_a_done_predecessor_is_not_reused() {
    let (ws, drain) = harness();
    let done = done_predecessor(&ws);
    let task = ws.readme_task("explicit ledger of done predecessor unread");
    let gap = format!(
        "predecessor ledger {} artifact unreadable under the pilot's read authority",
        done.id
    );
    let warning = json!([{
        "text": format!("Footprint unresolved: {gap}"),
        "holds_promotion": true,
        "hold": "footprint_unresolved",
    }]);
    let (run, prepared) = explicit_pilot(&ws, &task);
    let applied = ws.apply_unpromoted_assessment(
        &run,
        &prepared,
        pilot_says(&task, "low", &[&gap], &["file:README.md"], warning),
    );
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_status(&ws, &task, TaskStatus::Proposed);
    ws.finish(&run, JobRunState::Success);
    let next = ws.select(&drain);
    assert_task_ids(&next, &[]);
    assert_held(&next, &task, "footprint_unresolved");
    assert_held_finding(&next, &task, &done.id);
    assert_eq!(ws.record(&drain)["approved"], json!([]));
    assert_status(&ws, &task, TaskStatus::Proposed);
}

fn an_unresolved_footprint_naming_a_done_task_reports_its_finding() {
    let (ws, drain) = harness();
    std::fs::create_dir_all(ws.repo.join("docs/design")).unwrap();
    ws.commit_file(RULEBOOK, "conventions\n", "add conventions");
    let done = done_predecessor(&ws);
    let task = ws.readme_task("ledger driven by done predecessor");
    let gap = format!(
        "predecessor ledger {} artifact unreadable under the pilot's read authority",
        done.id
    );
    let after = pilot_once(
        &ws,
        &drain,
        &task,
        pilot_says(
            &task,
            "unassessed",
            &[&gap],
            &[&format!("file:{RULEBOOK}")],
            json!([]),
        ),
    );
    assert_eq!(after.complexity, Some(TaskComplexity::Low));
    assert_status(&ws, &task, TaskStatus::Proposed);
    let next = ws.select(&drain);
    assert_task_ids(&next, &[]);
    assert_held(&next, &task, "footprint_unresolved");
    assert_held_finding(&next, &task, "Footprint unresolved");
    assert_held_finding(&next, &task, &gap);
    assert_eq!(ws.record(&drain)["approved"], json!([]));
    assert_status(&ws, &task, TaskStatus::Proposed);
}

fn a_done_prerequisite_that_mentions_the_footprint_does_not_hold() {
    // A prerequisite finding that merely says "footprint" is an ordinary
    // prerequisite: once the named task is done, it releases the task.
    for field in ["blocked_by", "utility_warnings", "surface_warnings"] {
        let (ws, drain) = harness();
        let done = done_predecessor(&ws);
        let task = ws.readme_task("done prerequisite mentions footprint");
        let finding = json!({
            "text": format!("{} must land before adjusting the footprint", done.id),
            "holds_promotion": true,
        });
        let mut pilot = pilot_says(&task, "low", &[], &["file:README.md"], json!([]));
        pilot[field] = if field == "blocked_by" {
            json!([format!(
                "{} must land before adjusting the footprint",
                done.id
            )])
        } else {
            json!([finding])
        };
        let after = pilot_once(&ws, &drain, &task, pilot);
        assert_eq!(after.complexity, Some(TaskComplexity::Low), "{field}");
        assert_status(&ws, &task, TaskStatus::Backlog);
        let next = ws.select(&drain);
        assert_ne!(
            held_reason(&next, &task),
            Some("footprint_unresolved"),
            "{field}: {next}"
        );
    }
}

fn a_finding_quoting_unread_without_structured_hold_field_does_not_set_footprint_hold() {
    let (ws, drain) = harness();
    let done = done_predecessor(&ws);
    let task = ws.readme_task("incidental unread prose");
    let gap = format!(
        "checked context around {} before settling the footprint",
        done.id
    );
    // The word "unread" is quoted/incidental and no structured `hold` field
    // is present, so apply must not stamp `footprint_unresolved`. Because the
    // named prerequisite is already done, the warning releases normally.
    let warning = json!([{
        "text": format!(
            "{} fixed the quoted \"unread\" badge counter in notifications.",
            done.id
        ),
        "holds_promotion": true,
    }]);
    let after = pilot_once(
        &ws,
        &drain,
        &task,
        pilot_says(&task, "low", &[&gap], &["file:README.md"], warning),
    );
    assert_eq!(after.complexity, Some(TaskComplexity::Low));
    assert_status(&ws, &task, TaskStatus::Backlog);
    let next = ws.select(&drain);
    assert_ne!(
        held_reason(&next, &task),
        Some("footprint_unresolved"),
        "{next}"
    );
}

crate::scenario_table!(
    unresolved_footprint_scenarios,
    an_unresolved_footprint_keeps_the_tier_and_pool_and_holds_approval,
    an_identifiable_task_with_readable_evidence_is_rerated_and_approved,
    an_identifiable_task_with_unread_evidence_is_assessed_and_held_by_its_declared_finding,
    a_truly_unidentifiable_task_stays_unassessed_and_held,
    an_assessed_footprint_warning_naming_a_done_predecessor_still_holds,
    an_unread_warning_whose_predecessor_finishes_after_assessment_still_holds,
    an_explicit_footprint_warning_naming_a_done_predecessor_is_not_reused,
    an_unresolved_footprint_naming_a_done_task_reports_its_finding,
    a_done_prerequisite_that_mentions_the_footprint_does_not_hold,
    a_finding_quoting_unread_without_structured_hold_field_does_not_set_footprint_hold
);
