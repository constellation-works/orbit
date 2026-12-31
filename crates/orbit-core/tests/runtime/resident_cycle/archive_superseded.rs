//! A cycle holding `archive_superseded` archives a queued task the base
//! branch already resolved, and the archive note records the evidence, the
//! reason and the cycle's ledger key. Anything short of that is the
//! operator's: a task a run owns, a call without evidence, a commit off the
//! base branch, an excluded tag, a hold, a human crew, a human creator, an
//! open pull request, or a cycle without the right.

use orbit_core::app::task::{TaskAddOptions, add_task_with_options};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::with_actor;
use orbit_types::task::{TaskHoldText, TaskOrigin};

use super::landing::{LandingForge, action_rows, live_cycle, status};
use super::*;

const REASON: &str = "The base break it repairs was fixed by another PR";

/// Commit an empty change on `branch` (created from `main` when new) and
/// return its full revision; the checkout ends back on `main`.
fn commit_on(fx: &Fixture, branch: &str, message: &str) -> String {
    let git = |args: &[&str]| {
        let output = crate::git_test_support::run(&fx.repo, args).unwrap();
        assert!(output.success, "git {args:?}: {}", output.stderr);
        output.stdout.trim().to_string()
    };
    if branch != "main" {
        git(&["checkout", "-q", "-B", branch]);
    }
    git(&[
        "-c",
        "user.name=Orbit Test",
        "-c",
        "user.email=orbit-test@example.com",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        message,
    ]);
    let commit = git(&["rev-parse", "HEAD"]);
    if branch != "main" {
        git(&["checkout", "-q", "main"]);
    }
    commit
}

/// A backlog repair task an agent filed, shaped by `params`.
fn agent_task(fx: &Fixture, params: TaskAddParams) -> String {
    add_task_with_options(
        &fx.runtime,
        TaskAddParams {
            title: "Repair the red base build".into(),
            status: Some(TaskStatus::Backlog),
            plan: "Fix the failing check.".into(),
            ..params
        },
        TaskAddOptions {
            agent: Some("codex".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .0
    .id
    .to_string()
}

/// Archive `task` as `run`'s cycle agent with `fields` (`archive_superseded`
/// and `note`) beside the move.
fn archive(fx: &Fixture, run: &str, task: &str, fields: Value) -> Result<Value, String> {
    let mut input = json!({"id": task, "status": "archived", "model": "codex"});
    input
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    fx.as_cycle_agent(run, || {
        call(
            &fx.runtime,
            "orbit.task.update",
            input,
            McpCapability::Agent,
        )
    })
}

/// The note on the task's move to `archived`, if it moved.
fn archive_note(fx: &Fixture, task: &str) -> Option<String> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .into_iter()
        .find(|entry| entry.to_status == Some(TaskStatus::Archived))
        .and_then(|entry| entry.note)
}

fn assert_refused(result: Result<Value, String>, condition: &str) {
    let error = result.expect_err(condition);
    assert!(error.contains("resident_right_refused"), "{error}");
    assert!(error.contains(condition), "{condition}: {error}");
}

#[test]
fn a_cycle_archives_a_backlog_task_its_base_branch_resolved_and_records_why() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::archive_superseded::a_cycle_archives_a_backlog_task_its_base_branch_resolved_and_records_why",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (mandate, run) = live_cycle(&mut fx, &forge, &["archive_superseded"]);
    let fix = commit_on(&fx, "main", "Fix the base build");
    let task = agent_task(&fx, TaskAddParams::default());

    let archived = archive(
        &fx,
        &run,
        &task,
        json!({"archive_superseded": &fix[..12], "note": REASON}),
    )
    .unwrap();

    assert_eq!(archived["status"], "archived", "{archived}");
    assert_eq!(status(&fx, &task), TaskStatus::Archived);
    let key = archived["resident_action_key"]
        .as_str()
        .expect("ledgered")
        .to_string();
    let rows = action_rows(&fx, &mandate, "orbit.task.update");
    assert_eq!(rows.last().map(|row| row.key.as_str()), Some(key.as_str()));
    let note = archive_note(&fx, &task).expect("the archive note");
    assert!(
        note.contains(&format!("commit `{fix}` on `main`")),
        "{note}"
    );
    assert!(note.contains(REASON), "{note}");
    assert!(note.contains(&key), "{note}");

    // A `done` task is evidence too.
    let done = agent_task(&fx, TaskAddParams::default());
    fx.update_task(
        &done,
        TaskUpdateParams {
            status: Some(TaskStatus::Archived),
            ..Default::default()
        },
    );
    let task = agent_task(&fx, TaskAddParams::default());
    assert_refused(
        archive(
            &fx,
            &run,
            &task,
            json!({"archive_superseded": done, "note": REASON}),
        ),
        &format!("superseding task `{done}` is `archived`, not `done`"),
    );
    let landed = review_task_done(&fx);
    archive(
        &fx,
        &run,
        &task,
        json!({"archive_superseded": landed, "note": REASON}),
    )
    .unwrap();
    let note = archive_note(&fx, &task).expect("the archive note");
    assert!(note.contains(&format!("done task `{landed}`")), "{note}");
}

/// A task an operator moved to `done`.
fn review_task_done(fx: &Fixture) -> String {
    let id = super::landing::review_task(fx, &[]);
    fx.operator_call(
        "orbit.task.update",
        json!({
            "id": id, "status": "done", "execution_summary": "Delivered.",
            "lands_nothing": "Fixture close",
        }),
    );
    id
}

#[test]
fn archiving_is_refused_for_a_run_owned_task_or_without_evidence_on_the_base_branch() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::archive_superseded::archiving_is_refused_for_a_run_owned_task_or_without_evidence_on_the_base_branch",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["archive_superseded"]);
    let fix = commit_on(&fx, "main", "Fix the base build");
    let task = agent_task(&fx, TaskAddParams::default());

    // No evidence at all, and a reason without evidence.
    let bare = fx.as_cycle_agent(&run, || {
        call(
            &fx.runtime,
            "orbit.task.update",
            json!({"id": task, "status": "archived", "model": "codex"}),
            McpCapability::Agent,
        )
    });
    assert_refused(bare, "the call names no superseding evidence");
    assert_refused(
        archive(&fx, &run, &task, json!({"note": REASON})),
        "the call names no superseding evidence",
    );
    assert_refused(
        archive(&fx, &run, &task, json!({"archive_superseded": fix})),
        "the call gives no reason",
    );
    // A commit only another branch holds.
    let elsewhere = commit_on(&fx, "topic", "Fix on a topic branch");
    assert_refused(
        archive(
            &fx,
            &run,
            &task,
            json!({"archive_superseded": elsewhere, "note": REASON}),
        ),
        "is not on the base branch `main`",
    );

    // A live run that owns the task keeps it.
    fx.jobs
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_id": task, "task_ids": [task]})),
            None,
        )
        .unwrap();
    assert_refused(
        archive(
            &fx,
            &run,
            &task,
            json!({"archive_superseded": fix, "note": REASON}),
        ),
        "still owns it",
    );
    assert_eq!(status(&fx, &task), TaskStatus::Backlog);
    assert_eq!(archive_note(&fx, &task), None);
}

#[test]
fn archiving_is_refused_for_operator_work_tags_holds_and_open_pull_requests() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::archive_superseded::archiving_is_refused_for_operator_work_tags_holds_and_open_pull_requests",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["archive_superseded"]);
    let fix = commit_on(&fx, "main", "Fix the base build");
    let evidence = json!({"archive_superseded": fix, "note": REASON});

    // A human created it: the operator archives it.
    let human = fx.add_task(TaskAddParams {
        title: "The operator's own repair".into(),
        plan: "Fix it.".into(),
        status: Some(TaskStatus::Backlog),
        ..Default::default()
    });
    let creator = task::get_task(fx.runtime.stored(), &human)
        .unwrap()
        .created_by
        .unwrap();
    assert_refused(
        archive(&fx, &run, &human, evidence.clone()),
        &format!("it was created by `{creator}`, a human"),
    );
    // Before program names were automation, one was a name a person gave, so
    // such a creator may still be the operator [ORB-42808].
    let named = task::add_task(
        &with_actor(fx.runtime.clone(), ActorIdentity::program("nightly")),
        TaskAddParams {
            title: "A repair filed under a program name".into(),
            plan: "Fix it.".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let creator = task::get_task(fx.runtime.stored(), &named)
        .unwrap()
        .created_by;
    assert_eq!(creator.as_deref(), Some("program:nightly"));
    assert_refused(
        archive(&fx, &run, &named, evidence.clone()),
        "it was created by `program:nightly`",
    );
    // Ambiguous bare labels are no longer read as a person's, yet a resident
    // must still leave archiving them to the operator.
    for ambiguous in ["agent", "workflow", "human:"] {
        let task_id = task::add_task(
            &with_actor(fx.runtime.clone(), ActorIdentity::human(ambiguous)),
            TaskAddParams {
                title: format!("A repair filed under `{ambiguous}`"),
                plan: "Fix it.".into(),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string();
        let creator = task::get_task(fx.runtime.stored(), &task_id)
            .unwrap()
            .created_by;
        assert_eq!(creator.as_deref(), Some(ambiguous));
        assert_refused(
            archive(&fx, &run, &task_id, evidence.clone()),
            &format!("it was created by `{ambiguous}`"),
        );
        assert_eq!(status(&fx, &task_id), TaskStatus::Backlog, "{ambiguous}");
    }
    let requested = agent_task(
        &fx,
        TaskAddParams {
            origin: Some(TaskOrigin::OperatorRequest),
            ..Default::default()
        },
    );
    assert_refused(
        archive(&fx, &run, &requested, evidence.clone()),
        "filed on an operator's request",
    );
    for tag in ["no-auto-approve", "breaking-change", "security", "design"] {
        let tagged = agent_task(
            &fx,
            TaskAddParams {
                tags: vec![tag.into()],
                ..Default::default()
            },
        );
        assert_refused(
            archive(&fx, &run, &tagged, evidence.clone()),
            &format!("it carries the `{tag}` tag"),
        );
    }
    let held = agent_task(
        &fx,
        TaskAddParams {
            hold: Some(TaskHoldText {
                reason: "Waiting on the release".into(),
                until: "the release ships".into(),
            }),
            ..Default::default()
        },
    );
    assert_refused(
        archive(&fx, &run, &held, evidence.clone()),
        "it carries a hold",
    );
    let human_crew = agent_task(
        &fx,
        TaskAddParams {
            crew: Some("dk".into()),
            ..Default::default()
        },
    );
    assert_refused(
        archive(&fx, &run, &human_crew, evidence.clone()),
        "assigned to the human crew `dk`",
    );
    // A task in review is past the right's reach.
    let review = super::landing::review_task(&fx, &[]);
    assert_refused(
        archive(&fx, &run, &review, evidence.clone()),
        "it is `review`, not `proposed`, `backlog` or `blocked`",
    );
    // An open pull request bound to it may still land.
    let bound = agent_task(
        &fx,
        TaskAddParams {
            external_refs: vec![orbit_types::task::ExternalRef::github_pr("311").unwrap()],
            ..Default::default()
        },
    );
    forge.open(311, &bound);
    assert_refused(
        archive(&fx, &run, &bound, evidence.clone()),
        "open pull requests [311] are bound to it",
    );
    for task in [human, requested, held, human_crew, bound] {
        assert_eq!(status(&fx, &task), TaskStatus::Backlog, "{task}");
    }
}

#[test]
fn a_cycle_without_the_right_cannot_archive() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::archive_superseded::a_cycle_without_the_right_cannot_archive",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["merge", "promote"]);
    let fix = commit_on(&fx, "main", "Fix the base build");
    let task = agent_task(&fx, TaskAddParams::default());

    assert_refused(
        archive(
            &fx,
            &run,
            &task,
            json!({"archive_superseded": fix, "note": REASON}),
        ),
        "needs the `archive_superseded` right",
    );
    assert_eq!(status(&fx, &task), TaskStatus::Backlog);

    // Outside a resident cycle the field is refused, not ignored.
    let error = call(
        &fx.runtime,
        "orbit.task.update",
        json!({"id": task, "status": "archived", "model": "codex",
               "archive_superseded": fix, "note": REASON}),
        McpCapability::Agent,
    )
    .expect_err("only a resident cycle archives superseded work");
    assert!(error.contains("`archive_superseded`"), "{error}");
    assert_eq!(status(&fx, &task), TaskStatus::Backlog);
}

#[test]
fn the_grant_recognises_archive_superseded() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::archive_superseded::the_grant_recognises_archive_superseded",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    let granted = fx.operator_call(
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["archive_superseded"],
               "workspaces": [fx.runtime.base().workspace_id().unwrap()]}),
    );
    assert!(
        granted.to_string().contains("\"archive_superseded\""),
        "{granted}"
    );
}

/// A tag the workspace holds for a person keeps the archive with the operator,
/// and a list without `security` does not hand that tag's tasks to a cycle.
#[test]
fn archiving_is_refused_for_the_configured_hold_tags_beside_the_fixed_ones() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::archive_superseded::archiving_is_refused_for_the_configured_hold_tags_beside_the_fixed_ones",
    ) {
        return;
    }
    let mut fx = fixture();
    let config = CONFIG.replacen(
        "[workflow]\n",
        "[workflow]\napproval_hold_tags = [\"billing\"]\n",
        1,
    );
    std::fs::write(fx.repo.join(".orbit/config.toml"), config).unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    fx.jobs = JobRuns::shared(
        fx.runtime.stored().sqlite_store().unwrap(),
        fx.runtime.base().workspace_id().unwrap(),
    );
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["archive_superseded"]);
    let fix = commit_on(&fx, "main", "Fix the base build");
    for tag in ["billing", "security"] {
        let tagged = agent_task(
            &fx,
            TaskAddParams {
                tags: vec![tag.into()],
                ..Default::default()
            },
        );
        assert_refused(
            archive(
                &fx,
                &run,
                &tagged,
                json!({"archive_superseded": fix, "note": REASON}),
            ),
            &format!("it carries the `{tag}` tag"),
        );
        assert_eq!(status(&fx, &tagged), TaskStatus::Backlog, "{tag}");
    }
}
