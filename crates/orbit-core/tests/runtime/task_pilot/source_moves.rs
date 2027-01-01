//! A branch head that moves under a claimed preparation supersedes only the
//! tasks whose material it changed: their members are claimed afresh at the
//! head, never retried against the frozen source nor retired, and their
//! disjoint siblings still apply.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::Dispatch;
use orbit_tools::ReservationOwnerContext;

use super::races::apply_input;
use super::*;

/// Two proposed tasks whose selectors name disjoint tracked files.
fn disjoint_tasks(workspace: &Workspace) -> (Task, Task) {
    workspace.commit_file("a.rs", "fn a() {}\n", "add a");
    workspace.commit_file("b.rs", "fn b() {}\n", "add b");
    let task = |title: &str, selector: &str| {
        task::add_task(
            &workspace.runtime,
            TaskAddParams {
                title: title.into(),
                description: format!("Prepare {title}."),
                acceptance_criteria: vec!["Selectors identify the implementation scope.".into()],
                plan: format!("Inspect {selector}."),
                context_files: vec![selector.into()],
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .unwrap()
    };
    (
        task("overlapping", "file:a.rs"),
        task("disjoint", "file:b.rs"),
    )
}

fn head(workspace: &Workspace) -> String {
    workspace.git(&["rev-parse", "HEAD"]).trim().to_string()
}

/// Run a claimed deterministic step as the attempt's own run.
pub(super) fn claimed(
    workspace: &Workspace,
    attempt: &MemberAttempt,
    action: &str,
    input: Value,
) -> Value {
    // Claimed applies simulate the pilot's own output, observed proof
    // included, as `Workspace::action` fills it in.
    let input = if action == "apply_task_pilot_results" {
        workspace.with_inspection_proof(input)
    } else {
        input
    };
    let context = ToolContext {
        reservation_owner: Some(ReservationOwnerContext {
            owner_run_id: attempt.action_id.clone().unwrap(),
            owner_metadata: None,
        }),
        ..ToolContext::default()
    };
    orbit_core::test_support::EngineHost::new(&workspace.runtime)
        .run_deterministic(action, &json!({}), &input, context)
        .unwrap_or_else(|error| panic!("{action}: {error}"))
}

/// Prepare `attempt` the way its run does: at the claim's frozen source.
pub(super) fn prepare_claim(workspace: &Workspace, attempt: &MemberAttempt) -> Value {
    claimed(
        workspace,
        attempt,
        "prepare_task_pilot",
        json!({
            "task_ids": attempt.task_ids(), "workspace_path": workspace.repo,
            "base_branch": "main", "state_automation": attempt,
            "source_revision": attempt.member.source.commit,
        }),
    )
}

pub(super) fn apply_claim(
    workspace: &Workspace,
    attempt: &MemberAttempt,
    prepared: &Value,
) -> Value {
    claimed(
        workspace,
        attempt,
        "apply_task_pilot_results",
        apply_input(workspace, prepared),
    )
}

/// Record `steps` as the run's successful step outputs and stop the run.
fn finish_run(workspace: &Workspace, attempt: &MemberAttempt, steps: &[(&str, &Value)]) {
    let run_id = attempt.action_id.clone().unwrap();
    workspace.record_steps(&run_id, steps);
    workspace
        .jobs
        .mark_job_run_running(&run_id, Utc::now(), std::process::id())
        .unwrap();
    workspace
        .jobs
        .finalize_job_run(&run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();
}

fn outcome_for<'a>(output: &'a Value, task: &Task) -> &'a Value {
    output["task_outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outcome| outcome["task_id"] == task.id)
        .unwrap_or_else(|| panic!("no outcome for {}: {output}", task.id))
}

fn pilot_applied(workspace: &Workspace, task: &Task) -> bool {
    task::get_task_history(workspace.runtime.stored(), &task.id)
        .unwrap()
        .iter()
        .any(|entry| entry.event == "task_pilot_applied")
}

/// Publish changed task material to origin while leaving the primary branch
/// behind. The initial tracking ref is absent, so selection must fetch it.
fn origin_ahead(workspace: &Workspace) -> (String, String) {
    let local = head(workspace);
    workspace.commit_file("a.rs", "fn a() { supported() }\n", "support a");
    let origin = head(workspace);
    let remote = workspace.root.path().join("origin.git");
    workspace.git(&["clone", "--bare", ".", remote.to_str().unwrap()]);
    workspace.git(&["reset", "--hard", &local]);
    workspace.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    (local, origin)
}

fn a_state_pilot_persists_findings_from_origin_while_the_primary_branch_lags() {
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let (task, _) = disjoint_tasks(&workspace);
    let (local, origin) = origin_ahead(&workspace);
    let primary_content = std::fs::read_to_string(workspace.repo.join("a.rs")).unwrap();
    let primary_index = workspace.git(&["write-tree"]);
    evaluate_routine(&workspace.runtime, &pilot_routine(), false, Utc::now()).unwrap();
    let attempt = workspace.admitted(&task, 2);
    assert_eq!(attempt.member.source.commit, origin);
    assert_eq!(workspace.object("refs/remotes/origin/main"), origin);

    let prepared = prepare_claim(&workspace, &attempt);
    assert_eq!(prepared["source"]["source_revision"], origin);
    assert_eq!(prepared["task_ids"], json!([task.id]));
    assert_eq!(prepared["superseded_by_source"], json!([]));
    // Stand in for the pilot by inspecting exactly the supplied pinned tree,
    // then persist its finding through the real deterministic apply boundary.
    let revision = prepared["source"]["source_revision"].as_str().unwrap();
    let material = workspace.git(&["show", &format!("{revision}:a.rs")]);
    assert_eq!(material, "fn a() { supported() }\n");
    let mut input = apply_input(&workspace, &prepared);
    let assessment = &mut input["results"][0]["tasks"][0];
    assessment["context_files_after"] = json!(["file:a.rs"]);
    assessment["assessment_rationale"] = json!(format!("At {revision}, a.rs has {material}"));
    let output = claimed(&workspace, &attempt, "apply_task_pilot_results", input);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    let comments = task::get_task_comments(workspace.runtime.stored(), &task.id).unwrap();
    let audit = super::pilot_audit(&workspace.runtime, &task.id, comments.last().unwrap());
    assert_eq!(
        audit["assessment"]["assessment_rationale"],
        format!("At {origin}, a.rs has {material}")
    );
    assert_eq!(audit["assessment"]["adr_conflicts"], json!([]));
    assert_eq!(head(&workspace), local);
    assert_eq!(workspace.object("refs/heads/main"), local);
    assert_eq!(workspace.git(&["write-tree"]), primary_index);
    assert_eq!(
        std::fs::read_to_string(workspace.repo.join("a.rs")).unwrap(),
        primary_content
    );
}

fn origin_advancing_past_pinned_source_while_local_lags_stales_overlapping_task() {
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let (overlapping, disjoint) = disjoint_tasks(&workspace);
    let (local, origin_c2) = origin_ahead(&workspace);
    evaluate_routine(&workspace.runtime, &pilot_routine(), false, Utc::now()).unwrap();
    let attempt = workspace.admitted_batch(&[&overlapping, &disjoint], 2);
    assert_eq!(attempt.member.source.commit, origin_c2);
    let prepared = prepare_claim(&workspace, &attempt);
    assert_eq!(prepared["superseded_by_source"], json!([]), "{prepared}");

    // Advance origin/main to C3 touching a.rs while local refs/heads/main stays at C1.
    let push_clone = workspace.root.path().join("push-clone");
    let remote = workspace.root.path().join("origin.git");
    workspace.git(&[
        "clone",
        remote.to_str().unwrap(),
        push_clone.to_str().unwrap(),
    ]);
    let run_in_clone = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&push_clone)
            .args(args)
            .output()
            .expect("git in push clone");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run_in_clone(&["config", "user.name", "Orbit Test"]);
    run_in_clone(&["config", "user.email", "orbit@example.test"]);
    std::fs::write(push_clone.join("a.rs"), "fn a() { moved_on_origin() }\n").unwrap();
    run_in_clone(&["add", "a.rs"]);
    run_in_clone(&["commit", "-m", "advance origin a.rs"]);
    run_in_clone(&["push", "origin", "HEAD:main"]);
    workspace.git(&["fetch", "origin", "main"]);
    assert_eq!(head(&workspace), local);
    assert_ne!(workspace.object("refs/remotes/origin/main"), origin_c2);

    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert_eq!(output["superseded_count"], 1, "{output}");
    assert_eq!(
        outcome_for(&output, &overlapping)["reason"],
        "superseded_by_source"
    );
    assert_eq!(outcome_for(&output, &disjoint)["outcome"], "applied");
    assert!(!pilot_applied(&workspace, &overlapping));
    assert!(pilot_applied(&workspace, &disjoint));
}

fn origin_advancing_after_equal_pin_stales_only_overlapping_task_without_fetching() {
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let (overlapping, disjoint) = disjoint_tasks(&workspace);
    let pin = head(&workspace);
    let remote = workspace.root.path().join("origin.git");
    workspace.git(&["clone", "--bare", ".", remote.to_str().unwrap()]);
    workspace.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    evaluate_routine(&workspace.runtime, &pilot_routine(), false, Utc::now()).unwrap();
    let attempt = workspace.admitted_batch(&[&overlapping, &disjoint], 2);
    assert_eq!(attempt.member.source.commit, pin);
    assert_eq!(workspace.object("refs/remotes/origin/main"), pin);
    let prepared = prepare_claim(&workspace, &attempt);
    assert_eq!(prepared["superseded_by_source"], json!([]), "{prepared}");

    let push_clone = workspace.root.path().join("push-clone");
    workspace.git(&[
        "clone",
        remote.to_str().unwrap(),
        push_clone.to_str().unwrap(),
    ]);
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&push_clone)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["config", "user.name", "Orbit Test"]);
    git(&["config", "user.email", "orbit@example.test"]);
    std::fs::write(push_clone.join("a.rs"), "fn a() { changed() }\n").unwrap();
    git(&["add", "a.rs"]);
    git(&["commit", "-m", "change a"]);
    git(&["push", "origin", "HEAD:main"]);
    workspace.git(&["fetch", "origin", "main"]);
    let cached = workspace.object("refs/remotes/origin/main");
    assert_ne!(cached, pin);
    assert_eq!(head(&workspace), pin);

    // A later remote-only change would update the tracking ref if apply fetched.
    std::fs::write(push_clone.join("b.rs"), "fn b() { changed() }\n").unwrap();
    git(&["add", "b.rs"]);
    git(&["commit", "-m", "change b"]);
    git(&["push", "origin", "HEAD:main"]);
    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert_eq!(output["superseded_count"], 1, "{output}");
    assert_eq!(
        outcome_for(&output, &overlapping)["reason"],
        "superseded_by_source"
    );
    assert_eq!(outcome_for(&output, &disjoint)["outcome"], "applied");
    assert!(!pilot_applied(&workspace, &overlapping));
    assert!(pilot_applied(&workspace, &disjoint));
    assert_eq!(head(&workspace), pin);
    assert_eq!(workspace.object("refs/remotes/origin/main"), cached);
}

fn a_failed_state_pilot_fetch_prepares_the_local_head_even_with_a_stale_tracking_ref() {
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let (_, task) = disjoint_tasks(&workspace);
    let (local, origin) = origin_ahead(&workspace);
    workspace.git(&["fetch", "origin", "main"]);
    workspace.git(&[
        "remote",
        "set-url",
        "origin",
        workspace
            .root
            .path()
            .join("missing-origin.git")
            .to_str()
            .unwrap(),
    ]);
    evaluate_routine(&workspace.runtime, &pilot_routine(), false, Utc::now()).unwrap();
    let attempt = workspace.admitted(&task, 2);
    assert_eq!(attempt.member.source.commit, local);
    assert_eq!(workspace.object("refs/remotes/origin/main"), origin);
    let prepared = prepare_claim(&workspace, &attempt);
    assert_eq!(prepared["source"]["source_revision"], local);
    assert_eq!(prepared["task_ids"], json!([task.id]));
    assert_eq!(prepared["superseded_by_source"], json!([]));
    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert!(pilot_applied(&workspace, &task));
    assert_eq!(head(&workspace), local);
}

/// ORB-21834: pilot prepare queued behind every other Orbit fetch on the
/// shared fetch lock. It now pins the commit its own fetch read from origin
/// while another holder keeps the lock, leaves the remote-tracking ref to
/// that holder, and advances the ref itself once the lock is free.
fn a_pilot_prepare_pins_fresh_origin_while_another_fetch_holds_the_lock() {
    use std::sync::mpsc;
    use std::time::Duration as StdDuration;

    let workspace = Workspace::new();
    let (task, _) = disjoint_tasks(&workspace);
    let (local, origin) = origin_ahead(&workspace);
    let primary_index = workspace.git(&["write-tree"]);
    let tracking = || {
        workspace
            .git(&[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/remotes/origin/main",
            ])
            .trim()
            .to_string()
    };
    assert_eq!(tracking(), "", "the fixture starts with no tracking ref");

    let (held, lock_held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let repo = workspace.repo.clone();
    let holder = std::thread::spawn(move || {
        orbit_common::fs::git::with_git_fetch_lock(&orbit_common::Env::capture(), &repo, || {
            held.send(()).unwrap();
            // A prepare that queues on the lock is still waiting here, so
            // the holder gives up and the case fails instead of hanging.
            Ok::<_, std::io::Error>(released.recv_timeout(StdDuration::from_secs(20)).is_ok())
        })
    });
    lock_held.recv().unwrap();
    let prepared = workspace.prepare(&[&task.id]);
    release.send(()).unwrap();
    assert!(
        holder.join().unwrap().unwrap(),
        "prepare returned only after the other fetch gave up the lock"
    );
    assert_eq!(prepared["source"]["source_revision"], origin);
    assert_eq!(prepared["source"]["source_ref"], "origin/main");
    assert_eq!(prepared["task_ids"], json!([task.id]));
    assert_eq!(tracking(), "", "the tracking ref moved without the lock");
    assert_eq!(
        workspace.git(&["for-each-ref", "refs/orbit/pilot-source/"]),
        "",
        "the private fetch ref is removed"
    );

    // With the lock free, the same fetch also advances the tracking ref.
    let second = workspace.prepare(&[&task.id]);
    assert_eq!(second["source"]["source_revision"], origin, "{second}");
    assert_eq!(tracking(), origin);
    assert_eq!(head(&workspace), local);
    assert_eq!(workspace.git(&["write-tree"]), primary_index);
}

fn a_head_move_supersedes_the_overlapping_task_and_reclaims_it_at_the_head() {
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let (overlapping, disjoint) = disjoint_tasks(&workspace);
    let routine = pilot_routine();
    let now = Utc::now();
    evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
    let attempt = workspace.admitted_batch(&[&overlapping, &disjoint], 2);
    let at_a = head(&workspace);
    assert_eq!(attempt.member.source.commit, at_a);

    let prepared = prepare_claim(&workspace, &attempt);
    assert_eq!(prepared["superseded_by_source"], json!([]), "{prepared}");
    assert!(prepared["source_age"]["age_seconds"].is_u64(), "{prepared}");
    workspace.commit_file("a.rs", "fn a() { changed() }\n", "touch a");
    let at_b = head(&workspace);

    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert_eq!(output["superseded_count"], 1, "{output}");
    assert_eq!(
        outcome_for(&output, &overlapping)["reason"],
        "superseded_by_source"
    );
    assert_eq!(outcome_for(&output, &disjoint)["outcome"], "applied");
    assert!(!pilot_applied(&workspace, &overlapping));
    assert!(pilot_applied(&workspace, &disjoint));

    finish_run(
        &workspace,
        &attempt,
        &[("prepare", &prepared), ("apply", &output)],
    );
    // Settle inside the debounce window, so this pass admits nothing.
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        now + Duration::minutes(1),
    )
    .unwrap();
    let run = orbit_core::app::run::show_job_run(
        &workspace.runtime,
        attempt.action_id.as_deref().unwrap(),
    )
    .unwrap();
    assert_eq!(run.state, JobRunState::Success, "no failed pilot run");
    let members = workspace.routine_state().members.unwrap();
    assert!(members.active.is_none());
    assert_eq!(members.assessed[&disjoint.id].receipt_id, attempt.id);
    assert!(!members.assessed.contains_key(&overlapping.id));
    assert!(
        !members.failed.contains_key(&overlapping.id),
        "a superseded member is not retired at its fingerprint: {:?}",
        members.failed
    );
    assert!(!members.withheld.contains_key(&overlapping.id));
    assert_eq!(members.pending[&overlapping.id].source.commit, at_b);

    // Pending and due again with no edit, at the head.
    let due = evaluate_routine(
        &workspace.runtime,
        &routine,
        true,
        now + Duration::minutes(3),
    )
    .unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    assert_eq!(due.batch.len(), 1);
    assert_eq!(due.batch[0].task_ids, std::slice::from_ref(&overlapping.id));

    let reclaimed = workspace.admitted(&overlapping, 2);
    assert_eq!(reclaimed.attempt, 1);
    assert_eq!(reclaimed.member.source.commit, at_b);
    let prepared = prepare_claim(&workspace, &reclaimed);
    assert_eq!(prepared["source"]["source_revision"], at_b);
    assert_eq!(prepared["task_ids"], json!([overlapping.id]));
    let output = apply_claim(&workspace, &reclaimed, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert!(pilot_applied(&workspace, &overlapping));
}

fn a_run_stopped_after_a_head_move_settles_superseded_without_spending_its_retry() {
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let (overlapping, disjoint) = disjoint_tasks(&workspace);
    let routine = pilot_routine();
    let now = Utc::now();
    evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
    let attempt = workspace.admitted_batch(&[&overlapping, &disjoint], 2);
    workspace.commit_file("a.rs", "fn a() { changed() }\n", "touch a");
    let at_b = head(&workspace);

    // A retry's prepare against the frozen source pilots only what is still
    // fresh there and sets the stale task aside.
    let prepared = prepare_claim(&workspace, &attempt);
    assert_eq!(prepared["task_ids"], json!([disjoint.id]), "{prepared}");
    assert_eq!(
        prepared["superseded_by_source"][0]["task_id"],
        overlapping.id
    );
    assert_eq!(
        prepared["superseded_by_source"][0]["reason"],
        "superseded_by_source"
    );

    // The run stops before apply; it settles instead of retrying.
    workspace
        .jobs
        .finalize_job_run(
            attempt.action_id.as_deref().unwrap(),
            JobRunState::Interrupted,
            Utc::now(),
            None,
        )
        .unwrap();
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        now + Duration::minutes(1),
    )
    .unwrap();
    let members = workspace.routine_state().members.unwrap();
    assert!(members.active.is_none(), "no retry of the frozen claim");
    assert!(members.failed.is_empty(), "{:?}", members.failed);
    assert!(members.assessed.is_empty());
    for task in [&overlapping, &disjoint] {
        assert_eq!(members.pending[&task.id].source.commit, at_b);
    }
    let due = evaluate_routine(
        &workspace.runtime,
        &routine,
        true,
        now + Duration::minutes(3),
    )
    .unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    assert_eq!(due.batch.len(), 2, "{due:?}");
}

fn editing_one_claimed_task_before_prepare_pilots_its_siblings_and_reclaims_it() {
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let tasks = (0..5)
        .map(|index| workspace.task(&format!("claimed {index}")))
        .collect::<Vec<_>>();
    let routine = pilot_routine();
    let now = Utc::now();
    evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
    let attempt = workspace.admitted_batch(&tasks.iter().collect::<Vec<_>>(), 2);
    let edited = &tasks[2];
    task::update_task_as_human(
        &workspace.runtime,
        &edited.id,
        TaskUpdateParams {
            description: Some("Prepare the edited scope.".into()),
            ..Default::default()
        },
        "fixture".into(),
    )
    .unwrap();

    let prepared = prepare_claim(&workspace, &attempt);
    let siblings = tasks
        .iter()
        .filter(|task| task.id != edited.id)
        .collect::<Vec<_>>();
    assert_eq!(
        prepared["task_ids"],
        json!(siblings.iter().map(|task| &task.id).collect::<Vec<_>>()),
        "{prepared}"
    );
    let set_aside = &prepared["superseded_during_preparation"];
    assert_eq!(set_aside.as_array().map(Vec::len), Some(1), "{prepared}");
    assert_eq!(set_aside[0]["task_id"], edited.id);
    assert_eq!(set_aside[0]["reason"], "material_changed");

    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 4, "{output}");
    assert_eq!(output["superseded_count"], 1, "{output}");
    assert_eq!(outcome_for(&output, edited)["reason"], "material_changed");
    assert!(!pilot_applied(&workspace, edited));
    assert!(siblings.iter().all(|task| pilot_applied(&workspace, task)));

    finish_run(
        &workspace,
        &attempt,
        &[("prepare", &prepared), ("apply", &output)],
    );
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        now + Duration::minutes(1),
    )
    .unwrap();
    let members = workspace.routine_state().members.unwrap();
    assert!(members.active.is_none());
    assert!(members.failed.is_empty(), "{:?}", members.failed);
    assert!(
        siblings
            .iter()
            .all(|task| members.assessed[&task.id].receipt_id == attempt.id)
    );
    assert!(!members.assessed.contains_key(&edited.id));
    let claimed_fingerprint = &attempt
        .members()
        .iter()
        .find(|member| member.key == edited.id)
        .unwrap()
        .fingerprint;
    assert_ne!(
        &members.pending[&edited.id].fingerprint,
        claimed_fingerprint
    );

    let due = evaluate_routine(
        &workspace.runtime,
        &routine,
        true,
        now + Duration::minutes(3),
    )
    .unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    assert_eq!(due.batch.len(), 1, "{due:?}");
    assert_eq!(due.batch[0].task_ids, std::slice::from_ref(&edited.id));
    let reclaimed = workspace.admitted(edited, 2);
    let fresh = prepare_claim(&workspace, &reclaimed);
    assert_eq!(fresh["task_ids"], json!([edited.id]), "{fresh}");
    let applied = apply_claim(&workspace, &reclaimed, &fresh);
    assert_eq!(applied["status"], "succeeded", "{applied}");
    assert_eq!(applied["applied_count"], 1, "{applied}");
    assert!(pilot_applied(&workspace, edited));
}

fn context_and_instruction_edits_skip_stale_partitions_and_requeue_without_failures() {
    for instructions in [false, true] {
        let workspace = Workspace::new();
        workspace.install_pilot_job();
        let (edited, sibling) = disjoint_tasks(&workspace);
        let routine = if instructions {
            instructions_routine()
        } else {
            pilot_routine()
        };
        // Prepare/apply resolve a claimed consumer's policy from its durable
        // routine, rather than the definition passed directly to evaluation.
        let routines = workspace.runtime.base().shared_root().join("routines");
        std::fs::create_dir_all(&routines).unwrap();
        std::fs::write(
            routines.join("fixture-pilot.yaml"),
            serde_yaml::to_string(&routine).unwrap(),
        )
        .unwrap();
        let now = Utc::now();
        evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
        let attempt = workspace.admitted_batch(&[&edited, &sibling], 2);
        let prepared = claimed(
            &workspace,
            &attempt,
            "prepare_task_pilot",
            json!({
                "task_ids": attempt.task_ids(), "workspace_path": workspace.repo,
                "base_branch": "main", "state_automation": attempt,
                "source_revision": attempt.member.source.commit, "max_partition_size": 1,
            }),
        );
        assert_eq!(prepared["partition_count"], 2, "{prepared}");
        let expected_reason = if instructions {
            // An instruction edit outside both selector paths still invalidates
            // every member when instructions are material (on-call deploy race).
            workspace.commit_file(
                "crates/other/CLAUDE.md",
                "# Updated repository instructions\n",
                "deploy instructions",
            );
            "superseded_by_source"
        } else {
            task::update_task_as_human(
                &workspace.runtime,
                &edited.id,
                TaskUpdateParams {
                    context_files: Some(vec!["file:README.md".into()]),
                    ..Default::default()
                },
                "fixture".into(),
            )
            .unwrap();
            "material_changed"
        };
        let before = task::get_task(workspace.runtime.stored(), &edited.id).unwrap();
        let output = apply_claim(&workspace, &attempt, &prepared);
        let skip_count = if instructions { 2 } else { 1 };
        assert_eq!(output["status"], "succeeded", "{output}");
        assert_eq!(output["outcome"], "superseded", "{output}");
        assert_eq!(output["superseded_count"], skip_count, "{output}");
        assert_eq!(output["applied_count"], 2 - skip_count, "{output}");
        assert_eq!(output["unresolved_count"], 0, "{output}");
        assert_eq!(output["repair_count"], 0, "{output}");
        assert!(output["error"].is_null(), "{output}");
        assert_eq!(outcome_for(&output, &edited)["outcome"], "superseded");
        assert_eq!(outcome_for(&output, &edited)["reason"], expected_reason);
        assert_eq!(output["partition_decisions"][0]["outcome"], "superseded");
        assert_eq!(
            task::get_task(workspace.runtime.stored(), &edited.id).unwrap(),
            before
        );
        assert!(!pilot_applied(&workspace, &edited));
        assert_eq!(pilot_applied(&workspace, &sibling), !instructions);
        assert_eq!(
            workspace.action("pipeline_success_guard", json!({"result": output}))["succeeded"],
            true
        );

        finish_run(
            &workspace,
            &attempt,
            &[("prepare", &prepared), ("apply", &output)],
        );
        evaluate_routine(
            &workspace.runtime,
            &routine,
            false,
            now + Duration::minutes(1),
        )
        .unwrap();
        let run = orbit_core::app::run::show_job_run(
            &workspace.runtime,
            attempt.action_id.as_deref().unwrap(),
        )
        .unwrap();
        assert_eq!(run.state, JobRunState::Success);
        let members = workspace.routine_state().members.unwrap();
        assert!(members.active.is_none(), "no retry of stale preparation");
        assert!(members.failed.is_empty(), "{:?}", members.failed);
        assert!(members.withheld.is_empty(), "{:?}", members.withheld);
        assert!(!members.assessed.contains_key(&edited.id));
        assert_eq!(members.assessed.contains_key(&sibling.id), !instructions);
        assert_eq!(members.pending[&edited.id].source.commit, head(&workspace));
        if !instructions {
            assert_ne!(
                members.pending[&edited.id].fingerprint, attempt.member.fingerprint,
                "the edited context must be prepared afresh"
            );
        }
        let due = evaluate_routine(
            &workspace.runtime,
            &routine,
            true,
            now + Duration::minutes(3),
        )
        .unwrap();
        assert_eq!(due.reason, "would_fire", "{due:?}");
        assert_eq!(due.batch.len(), skip_count);
        assert!(
            due.batch
                .iter()
                .any(|member| member.task_ids == [edited.id.clone()])
        );
        let reclaimed = workspace.admitted(&edited, 2);
        assert_eq!(reclaimed.attempt, 1);
        assert_eq!(reclaimed.member.source.commit, head(&workspace));
        let fresh = prepare_claim(&workspace, &reclaimed);
        assert_eq!(
            fresh["tasks"][0]["context_files_before"],
            json!(before.context_files)
        );
        let applied = apply_claim(&workspace, &reclaimed, &fresh);
        assert_eq!(applied["status"], "succeeded", "{applied}");
        assert_eq!(applied["applied_count"], 1, "{applied}");
        assert!(pilot_applied(&workspace, &edited));
    }
}

#[test]
fn an_instruction_edit_off_every_selector_path_is_ignored_by_default() {
    if !crate::dispatch_admission::isolated(
        "task_pilot::source_moves::an_instruction_edit_off_every_selector_path_is_ignored_by_default",
    ) {
        return;
    }
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    workspace.commit_file("src/a.rs", "fn a() {}\n", "add a");
    let task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "nested".into(),
            description: "Prepare nested.".into(),
            acceptance_criteria: vec!["Selectors identify the implementation scope.".into()],
            plan: "Inspect src/a.rs.".into(),
            context_files: vec!["file:src/a.rs".into()],
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let routine = pilot_routine();
    evaluate_routine(&workspace.runtime, &routine, false, Utc::now()).unwrap();
    let attempt = workspace.admitted(&task, 2);
    let prepared = prepare_claim(&workspace, &attempt);
    workspace.commit_file("docs/AGENTS.md", "# Docs agents\n", "docs instructions");

    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 1, "{output}");
    assert_eq!(output["superseded_count"], 0, "{output}");

    // An instruction file on the selector's path governs it.
    let task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "governed".into(),
            description: "Prepare governed.".into(),
            acceptance_criteria: vec!["Selectors identify the implementation scope.".into()],
            plan: "Inspect src/a.rs.".into(),
            context_files: vec!["file:src/a.rs".into()],
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    finish_run(
        &workspace,
        &attempt,
        &[("prepare", &prepared), ("apply", &output)],
    );
    evaluate_routine(&workspace.runtime, &routine, false, Utc::now()).unwrap();
    let attempt = workspace.admitted(&task, 2);
    let prepared = prepare_claim(&workspace, &attempt);
    workspace.commit_file("src/AGENTS.md", "# Source agents\n", "src instructions");
    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["applied_count"], 0, "{output}");
    assert_eq!(output["superseded_count"], 1, "{output}");
    assert_eq!(output["task_outcomes"][0]["reason"], "superseded_by_source");
}

/// Deletion during debounce must retire the oldest member without blocking
/// either a status preview or admission of the next eligible task.
fn deleting_a_pending_pilot_task_does_not_block_its_successor() {
    // Exercise real submission without running a pilot; wait for the
    // substitute worker to be reaped before dropping the workspace.
    orbit_core::test_support::install_substitute_pipeline_worker([
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        "--list".into(),
    ]);
    let (exited, exit) = std::sync::mpsc::sync_channel(1);
    orbit_core::test_support::install_worker_reap_hook(
        orbit_core::test_support::WorkerReapPhase::AfterExitRecorded,
        move |run| exited.send(run.to_owned()).unwrap(),
    );
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    let deleted = workspace.task("deleted during debounce");
    let routine = pilot_routine();
    let now = Utc::now();
    let observed = evaluate_routine(&workspace.runtime, &routine, false, now).unwrap();
    assert!(
        observed
            .state
            .unwrap()
            .members
            .unwrap()
            .pending
            .contains_key(&deleted.id)
    );

    let successor = workspace.task("next eligible task");
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        now + Duration::minutes(1),
    )
    .unwrap();
    task::delete_task_guarded(workspace.runtime.stored(), &deleted.id, false).unwrap();

    let due = now + Duration::minutes(3);
    let preview = evaluate_routine(&workspace.runtime, &routine, true, due).unwrap();
    assert_eq!(preview.reason, "would_fire", "{preview:?}");
    assert_eq!(preview.batch.len(), 1);
    assert_eq!(
        preview.batch[0].task_ids,
        std::slice::from_ref(&successor.id)
    );
    assert!(
        !preview
            .state
            .unwrap()
            .members
            .unwrap()
            .pending
            .contains_key(&deleted.id)
    );
    assert!(
        workspace
            .routine_state()
            .members
            .unwrap()
            .pending
            .contains_key(&deleted.id),
        "a dry run must leave retirement for the real evaluation"
    );

    let admitted = evaluate_routine(&workspace.runtime, &routine, false, due).unwrap();
    assert_eq!(admitted.reason, "fired", "{admitted:?}");
    assert_eq!(admitted.batch.len(), 1);
    assert_eq!(
        admitted.batch[0].task_ids,
        std::slice::from_ref(&successor.id)
    );
    let members = workspace.routine_state().members.unwrap();
    assert!(!members.pending.contains_key(&deleted.id));
    let active = members.active.unwrap();
    assert_eq!(active.task_ids(), vec![successor.id]);
    assert!(
        active.action_id.is_some(),
        "the successor has a submitted run"
    );
    assert_eq!(
        exit.recv_timeout(std::time::Duration::from_secs(10))
            .unwrap(),
        active.action_id.unwrap()
    );
}

/// ORB-22622: a prepared file whose NUL-delimited diff path begins with
/// whitespace is still stale; the comparison preserves exact filename bytes.
/// Disjoint siblings still apply, and `Any` sensitivity still stales every
/// task on a move disjoint from all selectors.
fn a_leading_whitespace_prepared_path_is_stale_while_disjoint_siblings_apply() {
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    workspace.commit_file(" leading.rs", "fn leading() {}\n", "add leading");
    workspace.commit_file("ordinary.rs", "fn ordinary() {}\n", "add ordinary");
    workspace.commit_file("unrelated.rs", "fn unrelated() {}\n", "add unrelated");
    let task = |title: &str, selector: &str| {
        task::add_task(
            &workspace.runtime,
            TaskAddParams {
                title: title.into(),
                description: format!("Prepare {title}."),
                acceptance_criteria: vec!["Selectors identify the implementation scope.".into()],
                plan: format!("Inspect {selector}."),
                context_files: vec![selector.into()],
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let whitespace = task("whitespace", "file: leading.rs");
    let ordinary = task("ordinary", "file:ordinary.rs");
    let disjoint = task("disjoint", "file:unrelated.rs");
    assert_eq!(
        whitespace.context_files,
        ["file: leading.rs"],
        "the selector preserves the leading space"
    );
    let routine = pilot_routine();
    evaluate_routine(&workspace.runtime, &routine, false, Utc::now()).unwrap();
    let attempt = workspace.admitted_batch(&[&whitespace, &ordinary, &disjoint], 2);
    let prepared = prepare_claim(&workspace, &attempt);
    assert_eq!(prepared["superseded_by_source"], json!([]), "{prepared}");
    // Only the whitespace file changes, so it is the first diff path.
    workspace.commit_file(
        " leading.rs",
        "fn leading() { changed() }\n",
        "touch leading",
    );
    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 2, "{output}");
    assert_eq!(output["superseded_count"], 1, "{output}");
    let outcome = outcome_for(&output, &whitespace);
    assert_eq!(outcome["reason"], "superseded_by_source");
    let detail = outcome["detail"].as_str().unwrap();
    assert!(
        detail.contains("` leading.rs`"),
        "stale detail preserves the leading space: {detail}"
    );
    assert_eq!(outcome_for(&output, &ordinary)["outcome"], "applied");
    assert_eq!(outcome_for(&output, &disjoint)["outcome"], "applied");
    assert!(!pilot_applied(&workspace, &whitespace));
    assert!(pilot_applied(&workspace, &ordinary));
    assert!(pilot_applied(&workspace, &disjoint));

    // `Any` sensitivity still stales every task on any move, even one
    // disjoint from all selectors.
    let workspace = Workspace::new();
    workspace.install_pilot_job();
    workspace.commit_file("a.rs", "fn a() {}\n", "add a");
    workspace.commit_file("b.rs", "fn b() {}\n", "add b");
    workspace.commit_file("other.rs", "fn other() {}\n", "add other");
    let task = |title: &str, selector: &str| {
        task::add_task(
            &workspace.runtime,
            TaskAddParams {
                title: title.into(),
                description: format!("Prepare {title}."),
                acceptance_criteria: vec!["Selectors identify the implementation scope.".into()],
                plan: format!("Inspect {selector}."),
                context_files: vec![selector.into()],
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let first = task("first", "file:a.rs");
    let second = task("second", "file:b.rs");
    let routine: RoutineDefinition = serde_json::from_value(json!({
        "schemaVersion": 1, "name": "fixture-pilot", "enabled": true,
        "target": "job:task_pilot_pipeline",
        "trigger": {"state": {
            "kind": "preparation_eligible", "owner_machine": "fixture-machine", "branch": "main",
            "debounce_minutes": 2, "max_wait_minutes": 10, "max_items": 50,
            "retries": 1, "deadline_minutes": 90,
            "freshness": {"source_sensitivity": "any"},
        }},
    }))
    .unwrap();
    let routines = workspace.runtime.base().shared_root().join("routines");
    std::fs::create_dir_all(&routines).unwrap();
    std::fs::write(
        routines.join("fixture-pilot.yaml"),
        serde_yaml::to_string(&routine).unwrap(),
    )
    .unwrap();
    evaluate_routine(&workspace.runtime, &routine, false, Utc::now()).unwrap();
    let attempt = workspace.admitted_batch(&[&first, &second], 2);
    let prepared = prepare_claim(&workspace, &attempt);
    assert_eq!(prepared["superseded_by_source"], json!([]), "{prepared}");
    workspace.commit_file("other.rs", "fn other() { changed() }\n", "touch other");
    let output = apply_claim(&workspace, &attempt, &prepared);
    assert_eq!(output["status"], "succeeded", "{output}");
    assert_eq!(output["applied_count"], 0, "{output}");
    assert_eq!(output["superseded_count"], 2, "{output}");
    for task in [&first, &second] {
        let outcome = outcome_for(&output, task);
        assert_eq!(outcome["reason"], "superseded_by_source");
        assert!(
            outcome["detail"]
                .as_str()
                .unwrap()
                .contains("source_sensitivity is any"),
            "{outcome}"
        );
        assert!(!pilot_applied(&workspace, task));
    }
}

fn evaluation_clock_now_governs_when_guards_through_evaluate_routine() {
    let workspace = Workspace::new();
    let task = workspace.task("guarded task");
    let past = chrono::TimeZone::timestamp_opt(
        &chrono::Utc,
        chrono::NaiveDate::from_ymd_opt(2025, 6, 15)
            .unwrap()
            .and_hms_opt(3, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp(),
        0,
    )
    .unwrap();
    let future = past + Duration::hours(12);

    let routine: RoutineDefinition = serde_json::from_value(json!({
        "schemaVersion": 1,
        "name": "fixture-pilot",
        "enabled": true,
        "target": "job:task_pilot_pipeline",
        "trigger": {
            "when": "now >= timestamp('2025-06-15T12:00:00Z')",
            "state": {
                "kind": "preparation_eligible",
                "owner_machine": "fixture-machine",
                "branch": "main",
                "debounce_minutes": 1,
                "max_wait_minutes": 10,
                "max_items": 10,
                "retries": 1,
                "deadline_minutes": 30,
            }
        }
    }))
    .unwrap();

    // Observe the pending member before debounce expires under `past`.
    evaluate_routine(
        &workspace.runtime,
        &routine,
        false,
        past - Duration::minutes(5),
    )
    .unwrap();

    // At 03:00 UTC (past debounce, before guard threshold), admission must
    // withhold via the `when:` guard evaluated against `now = past`.
    let withheld = evaluate_routine(&workspace.runtime, &routine, true, past).unwrap();
    assert!(
        withheld.reason.contains("withheld")
            || withheld.reason.contains("when")
            || withheld.reason.contains("false"),
        "03:00 UTC evaluation clock must withhold `now >= 12:00Z`: {withheld:?}"
    );
    assert!(
        withheld.batch.is_empty(),
        "withheld evaluation must not admit: {withheld:?}"
    );

    // At 15:00 UTC (past guard threshold), the same evaluation admits the task.
    let admitted = evaluate_routine(&workspace.runtime, &routine, true, future).unwrap();
    assert_eq!(
        admitted.reason, "would_fire",
        "15:00 UTC evaluation clock must allow `now >= 12:00Z`: {admitted:?}"
    );
    assert_eq!(admitted.batch.len(), 1);
    assert_eq!(admitted.batch[0].task_ids, std::slice::from_ref(&task.id));
}

fn member_admission_retires_human_crew_block_escalated_and_deleted_tasks_through_evaluate_routine()
{
    let config = concat!(
        "[crews.fixture]\n",
        "model = \"fixture-model\"\n",
        "provider = \"codex\"\n",
        "backend = \"cli\"\n",
        "[crews.daniel]\n",
        "kind = \"human\"\n",
        "[workflow]\n",
        "default_crew = \"fixture\"\n",
    );
    let workspace = Workspace::with_config(config);
    workspace.install_pilot_job();
    let now = Utc::now();
    let head = orbit_types::workflow::automation::SourceRevision {
        commit: workspace.git(&["rev-parse", "HEAD^{commit}"]),
        tree: workspace.git(&["rev-parse", "HEAD^{tree}"]),
    };

    let make_routine = |name: &str, kind: StateTriggerKind| -> RoutineDefinition {
        serde_json::from_value(json!({
            "schemaVersion": 1,
            "name": name,
            "enabled": true,
            "target": format!("job:{}", kind.job_name()),
            "trigger": {
                "state": {
                    "kind": kind,
                    "owner_machine": "fixture-machine",
                    "branch": "main",
                    "debounce_minutes": 1,
                    "max_wait_minutes": 10,
                    "max_items": 10,
                    "retries": 1,
                    "deadline_minutes": 30,
                }
            }
        }))
        .unwrap()
    };

    let seed_pending = |routine: &RoutineDefinition, key: &str, task_id: &str| {
        // Let production initialize the consumer state (epoch, repository,
        // baseline) before inserting the pending member that admission must
        // evaluate and retire.
        evaluate_routine(
            &workspace.runtime,
            routine,
            false,
            now - Duration::minutes(5),
        )
        .unwrap();
        let consumer = consumer_key(workspace.runtime.stored(), "routine", &routine.name).unwrap();
        let store = workspace.runtime.stored().sqlite_store().unwrap();
        let before = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .expect("initialized member state");
        let mut next = before.clone();
        next.generation += 1;
        next.members.as_mut().unwrap().pending.insert(
            key.to_string(),
            orbit_types::workflow::automation::members::StateMember {
                key: key.to_string(),
                task_ids: vec![task_id.to_string()],
                fingerprint: "fp".into(),
                source: head.clone(),
                evidence: json!({}),
                first_seen: now - Duration::minutes(5),
                changed_at: now - Duration::minutes(5),
                crew: None,
            },
        );
        assert!(
            store
                .write(|tx| {
                    orbit_core::test_support::automation_checkpoint::commit_state(
                        tx, &before, &next, None,
                    )
                })
                .unwrap()
        );
        consumer
    };

    // (a) PreparationEligible retires a human-crew task cleanly.
    let human_task = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: "Human task".into(),
            description: "desc".into(),
            acceptance_criteria: vec!["done".into()],
            plan: "plan".into(),
            status: Some(TaskStatus::Proposed),
            crew: Some("fixture".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let prep = make_routine("human-crew-prep", StateTriggerKind::PreparationEligible);
    // Capture a real fingerprint before changing only the crew, which is not
    // material under the default freshness policy. The unresolved claim is
    // reconciled before observation can withhold the human task.
    evaluate_routine(&workspace.runtime, &prep, false, now - Duration::minutes(5)).unwrap();
    let prep_consumer = consumer_key(workspace.runtime.stored(), "routine", &prep.name).unwrap();
    let store = workspace.runtime.stored().sqlite_store().unwrap();
    let before = store
        .read()
        .unwrap()
        .automation()
        .state(&prep_consumer)
        .unwrap()
        .unwrap();
    let member = before.members.as_ref().unwrap().pending[&human_task.id].clone();
    task::update_task_as_human(
        &workspace.runtime,
        &human_task.id,
        TaskUpdateParams {
            crew: Some(Some("daniel".into())),
            ..Default::default()
        },
        "fixture".into(),
    )
    .unwrap();
    let attempt = MemberAttempt {
        consumer: prep_consumer.clone(),
        kind: StateTriggerKind::PreparationEligible,
        id: super::digest(b"human-claim"),
        member: member.clone(),
        members: vec![],
        attempt: 1,
        max_attempts: 2,
        deadline: now + Duration::minutes(90),
        retry_after: now,
        action_key: "human-claim".into(),
        action_id: None,
        exhausted: false,
    };
    let mut next = before.clone();
    next.generation += 1;
    next.members.as_mut().unwrap().active = Some(attempt);
    assert!(
        store
            .write(
                |tx| orbit_core::test_support::automation_checkpoint::commit_state(
                    tx, &before, &next, None
                )
            )
            .unwrap()
    );
    let prep_preview = evaluate_routine(&workspace.runtime, &prep, true, now).unwrap();
    assert_eq!(prep_preview.reason, "human_crew");
    let prep_diag = evaluate_routine(&workspace.runtime, &prep, false, now).unwrap();
    assert!(prep_diag.batch.is_empty(), "{prep_diag:?}");
    let prep_state = store
        .read()
        .unwrap()
        .automation()
        .state(&prep_consumer)
        .unwrap()
        .unwrap();
    assert!(
        prep_state.members.as_ref().unwrap().active.is_none(),
        "the unresolved human-crew claim must be retired: {prep_state:?}"
    );

    // A historical blocked-task claim has the task ID as its key and an
    // episode timestamp as its fingerprint. Reconciliation must retire it
    // before the retired trigger's empty observation can discard it.
    let block = make_routine("retired-block-esc", StateTriggerKind::BlockEscalated);
    let block_consumer = seed_pending(&block, &human_task.id, &human_task.id);
    let before = store
        .read()
        .unwrap()
        .automation()
        .state(&block_consumer)
        .unwrap()
        .unwrap();
    let mut member = before.members.as_ref().unwrap().pending[&human_task.id].clone();
    let episode = (now - Duration::minutes(10)).to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    member.fingerprint = episode.clone();
    member.evidence = json!({
        "task_id": human_task.id,
        "episode": episode,
        "basis": "escalated",
    });
    let mut next = before.clone();
    next.generation += 1;
    next.members
        .as_mut()
        .unwrap()
        .pending
        .insert(human_task.id.clone(), member.clone());
    next.members.as_mut().unwrap().active = Some(MemberAttempt {
        consumer: block_consumer.clone(),
        kind: StateTriggerKind::BlockEscalated,
        id: super::digest(b"retired-block-claim"),
        member: member.clone(),
        members: vec![member],
        attempt: 1,
        max_attempts: 2,
        deadline: now + Duration::minutes(90),
        retry_after: now,
        action_key: "retired-block-claim".into(),
        action_id: None,
        exhausted: false,
    });
    assert!(
        store
            .write(
                |tx| orbit_core::test_support::automation_checkpoint::commit_state(
                    tx, &before, &next, None
                )
            )
            .unwrap()
    );
    let block_preview = evaluate_routine(&workspace.runtime, &block, true, now).unwrap();
    assert_eq!(block_preview.reason, "trigger_retired");
    let block_diag = evaluate_routine(&workspace.runtime, &block, false, now).unwrap();
    assert!(block_diag.batch.is_empty(), "{block_diag:?}");
    let block_state = store
        .read()
        .unwrap()
        .automation()
        .state(&block_consumer)
        .unwrap()
        .unwrap();
    assert!(
        block_state.members.as_ref().unwrap().active.is_none(),
        "retired trigger claim must be retired: {block_state:?}"
    );

    // (c) The ExecutionFailed incident inventory mismatch retires this missing
    // task before admission reaches the later task lookup.
    let exec = make_routine("deleted-exec-fail", StateTriggerKind::ExecutionFailed);
    let exec_consumer = seed_pending(&exec, "ORB-999999", "ORB-999999");
    let exec_diag = evaluate_routine(&workspace.runtime, &exec, false, now)
        .expect("missing task must retire cleanly, not fail with NotFound");
    assert!(exec_diag.batch.is_empty(), "{exec_diag:?}");
    let exec_state = workspace
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .read()
        .unwrap()
        .automation()
        .state(&exec_consumer)
        .unwrap()
        .unwrap();
    assert!(
        !exec_state
            .members
            .as_ref()
            .unwrap()
            .pending
            .contains_key("ORB-999999"),
        "deleted task member must be retired from pending: {exec_state:?}"
    );
}

fn partial_clone_with_absent_selector_tree_matches_complete_clone_fingerprint() {
    let setup = Workspace::new();
    setup.commit_file("nested/selected.rs", "pub fn ok() {}\n", "add nested file");
    let commit = head(&setup);
    let origin = setup.root.path().join("origin.git");
    setup.git(&["clone", "--bare", ".", origin.to_str().unwrap()]);
    let git_in_dir = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git_in_dir(&origin, &["config", "uploadpack.allowfilter", "true"]);
    git_in_dir(
        &origin,
        &["config", "uploadpack.allowanysha1inwant", "true"],
    );
    let nested_tree = git_in_dir(&origin, &["rev-parse", &format!("{commit}:nested")]);

    let make_workspace = |partial: bool| {
        let ws = Workspace::new();
        ws.install_pilot_job();
        let target = ws
            .root
            .path()
            .join(if partial { "partial" } else { "full" });
        let origin_url = format!("file://{}", origin.display());
        let mut args = vec!["clone", "--no-local"];
        if partial {
            args.push("--filter=tree:1");
            args.push("--no-checkout");
        }
        args.push(&origin_url);
        args.push(target.to_str().unwrap());
        let out = std::process::Command::new("git")
            .args(&args)
            .output()
            .expect("git clone");
        assert!(
            out.status.success(),
            "git clone {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        // Copy `.orbit` config into the cloned repo and open a runtime bound to it.
        std::fs::create_dir_all(target.join(".orbit")).unwrap();
        std::fs::copy(
            ws.repo.join(".orbit/config.toml"),
            target.join(".orbit/config.toml"),
        )
        .unwrap();
        let runtime = runtime_at(&ws.runtime.base().global_root(), &target.join(".orbit"));
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        Workspace {
            workers: None,
            root: ws.root,
            runtime,
            repo: target,
            jobs,
        }
    };

    let full = make_workspace(false);
    let partial = make_workspace(true);
    // Keep a promisor remote for lazy object fetches without making the
    // routine's best-effort origin fetch hydrate the tree before observation.
    git_in_dir(&partial.repo, &["remote", "rename", "origin", "promisor"]);

    // Prove the selector's tree object is genuinely absent locally in the
    // partial clone, so the parent libgit2 branch fails to open it.
    let libgit2_repo = git2::Repository::open(&partial.repo).expect("open partial repo");
    let tree_oid = git2::Oid::from_str(&nested_tree).expect("tree oid");
    assert!(
        libgit2_repo.find_tree(tree_oid).is_err(),
        "selector tree object {nested_tree} must be absent locally from the partial clone"
    );

    let add_selector_task = |ws: &Workspace| {
        task::add_task(
            &ws.runtime,
            TaskAddParams {
                title: "Partial clone selector task".into(),
                description: "Prepare selected nested file.".into(),
                acceptance_criteria: vec!["Selectors identify the implementation scope.".into()],
                plan: "Inspect nested/selected.rs.".into(),
                context_files: vec!["file:nested/selected.rs".into()],
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .unwrap()
    };

    let full_task = add_selector_task(&full);
    let partial_task = add_selector_task(&partial);

    // Exclude instructions so their Git scan cannot fetch the tree first.
    // Observation fingerprints the task before pilot preparation validates
    // its selectors. Evaluate the partial clone before the shared cache can
    // be populated by the complete clone.
    let routine: RoutineDefinition = serde_json::from_value(json!({
        "schemaVersion": 1, "name": "partial-selector", "enabled": true,
        "target": "job:task_pilot_pipeline",
        "trigger": {"state": {
            "kind": "preparation_eligible", "owner_machine": "fixture-machine", "branch": "main",
            "debounce_minutes": 2, "max_wait_minutes": 10, "max_items": 50,
            "retries": 1, "deadline_minutes": 90,
            "freshness": {"material_fields": ["description"], "source_sensitivity": "context_files"}
        }}
    }))
    .unwrap();
    assert!(
        libgit2_repo.find_tree(tree_oid).is_err(),
        "tree fetched before observation"
    );
    let fingerprint = |ws: &Workspace, task: &Task| {
        let diag = evaluate_routine(&ws.runtime, &routine, false, Utc::now()).unwrap();
        let consumer = consumer_key(ws.runtime.stored(), "routine", &routine.name).unwrap();
        let state = ws
            .runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .unwrap()
            .automation()
            .state(&consumer)
            .unwrap()
            .unwrap();
        state
            .members
            .unwrap()
            .pending
            .get(&task.id)
            .unwrap_or_else(|| panic!("task not observed: {diag:?}"))
            .fingerprint
            .clone()
    };
    let actual = fingerprint(&partial, &partial_task);
    assert!(
        libgit2_repo.find_tree(tree_oid).is_ok(),
        "selector lookup must fetch the missing tree"
    );
    let expected = fingerprint(&full, &full_task);
    assert_eq!(actual, expected);
}

crate::scenario_table!(
    deleted_pending_member_scenarios,
    deleting_a_pending_pilot_task_does_not_block_its_successor,
    evaluation_clock_now_governs_when_guards_through_evaluate_routine,
    member_admission_retires_human_crew_block_escalated_and_deleted_tasks_through_evaluate_routine,
    partial_clone_with_absent_selector_tree_matches_complete_clone_fingerprint
);

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_state_pilot_persists_findings_from_origin_while_the_primary_branch_lags_scenarios,
    a_state_pilot_persists_findings_from_origin_while_the_primary_branch_lags,
    origin_advancing_past_pinned_source_while_local_lags_stales_overlapping_task,
    origin_advancing_after_equal_pin_stales_only_overlapping_task_without_fetching,
    a_failed_state_pilot_fetch_prepares_the_local_head_even_with_a_stale_tracking_ref,
    a_pilot_prepare_pins_fresh_origin_while_another_fetch_holds_the_lock,
    a_head_move_supersedes_the_overlapping_task_and_reclaims_it_at_the_head,
    a_run_stopped_after_a_head_move_settles_superseded_without_spending_its_retry,
    editing_one_claimed_task_before_prepare_pilots_its_siblings_and_reclaims_it,
    context_and_instruction_edits_skip_stale_partitions_and_requeue_without_failures,
    a_leading_whitespace_prepared_path_is_stale_while_disjoint_siblings_apply
);
