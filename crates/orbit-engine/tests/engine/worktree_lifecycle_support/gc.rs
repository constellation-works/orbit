//! Worktree collection, owner lookup and checkout-root scenarios.

use super::*;

/// One finished-or-live run whose checkout `worktree_setup` created.
struct GcRun {
    run_id: &'static str,
    state: JobRunState,
    /// Every task the run serves, with the status it holds at collection.
    tasks: &'static [(&'static str, TaskStatus)],
    expected_action: &'static str,
    /// The task the report names: the blocking member, or every member
    /// when the bundle is eligible.
    expected_task: &'static str,
}

pub(super) fn worktree_gc_keeps_every_protected_checkout_and_reaps_settled_ones() {
    let (fixture, host) = Fixture::hosted();
    let runs = [
        GcRun {
            run_id: "jrun-gc-blocked",
            state: JobRunState::Success,
            tasks: &[("T-GC-BLOCKED", TaskStatus::Blocked)],
            expected_action: "skipped:task_status_ineligible",
            expected_task: "T-GC-BLOCKED",
        },
        GcRun {
            run_id: "jrun-gc-review",
            state: JobRunState::Success,
            tasks: &[("T-GC-REVIEW", TaskStatus::Review)],
            expected_action: "skipped:task_status_ineligible",
            expected_task: "T-GC-REVIEW",
        },
        GcRun {
            run_id: "jrun-gc-active",
            state: JobRunState::Failed,
            tasks: &[("T-GC-ACTIVE", TaskStatus::InProgress)],
            expected_action: "skipped:task_status_ineligible",
            expected_task: "T-GC-ACTIVE",
        },
        GcRun {
            run_id: "jrun-gc-running",
            state: JobRunState::Running,
            tasks: &[("T-GC-RUNNING", TaskStatus::Done)],
            expected_action: "skipped:run_not_terminal",
            expected_task: "T-GC-RUNNING",
        },
        GcRun {
            run_id: "jrun-gc-bundle",
            state: JobRunState::Success,
            tasks: &[
                ("T-GC-BUNDLE-A", TaskStatus::Done),
                ("T-GC-BUNDLE-B", TaskStatus::Review),
            ],
            expected_action: "skipped:task_status_ineligible",
            expected_task: "T-GC-BUNDLE-B",
        },
        GcRun {
            run_id: "jrun-gc-done",
            state: JobRunState::Success,
            tasks: &[("T-GC-DONE", TaskStatus::Done)],
            expected_action: "removed",
            expected_task: "T-GC-DONE",
        },
        GcRun {
            run_id: "jrun-gc-settled",
            state: JobRunState::Success,
            tasks: &[
                ("T-GC-SETTLED-A", TaskStatus::Done),
                ("T-GC-SETTLED-B", TaskStatus::Archived),
            ],
            expected_action: "removed",
            expected_task: "T-GC-SETTLED-A,T-GC-SETTLED-B",
        },
    ];

    let mut checkouts = Vec::new();
    for run in &runs {
        let task_ids: Vec<&str> = run.tasks.iter().map(|(id, _)| *id).collect();
        let (_, checkout) = setup_checkout_for_tasks(&host, &task_ids, run.run_id);
        for (id, status) in run.tasks {
            host.set_status(id, *status);
        }
        host.add_run(job_run(
            run.run_id,
            run.state,
            setup_input(&task_ids, run.run_id),
        ));
        checkouts.push(checkout);
    }
    // A checkout no run created is never Orbit's to reclaim.
    let hand_made = fixture.root.path().join("hand-made");
    let scratch = ["worktree", "add", "-b", "scratch", path_str(&hand_made)];
    git(&fixture.repo, &scratch);

    let result = gc(&host, json!({}));
    for (run, checkout) in runs.iter().zip(&checkouts) {
        let (id, report) = (run.run_id, gc_report(&result, run.run_id));
        assert_eq!(report["action"], run.expected_action, "{id}: {report:#}");
        assert_eq!(report["task_id"], run.expected_task, "{id}: {report:#}");
        let path = Path::new(report["path"].as_str().expect("report path"));
        let message = format!("{id}: gc resolves the checkout setup created");
        assert_eq!(path, checkout.path, "{message}");
        let reaped = run.expected_action == "removed";
        let gone = !checkout.path.exists();
        assert_eq!(gone, reaped, "{id}: checkout presence after gc");
        let unregistered = !registered_worktrees(&fixture.repo).contains(&checkout.path);
        assert_eq!(unregistered, reaped, "{id}: worktree registration after gc");
        if !reaped {
            let branch = branch(&checkout.path);
            let message = format!("{id}: a retained checkout keeps its branch");
            assert_eq!(branch, checkout.branch, "{message}");
        }
    }
    assert!(hand_made.exists(), "a hand-made worktree survives gc");
    assert!(registered_worktrees(&fixture.repo).contains(&canonical(&hand_made)));
}

/// [ORB-13920] A replica's GC: a settled claim licenses removal without any
/// task answer; a missing owner route and an owner transport failure are told
/// apart and each carries its reason; a directory Git does not list as a
/// worktree is kept with its remedy.
pub(super) fn replica_worktree_gc_reclaims_settled_claims_and_says_why_it_keeps_the_rest() {
    let (fixture, host) = Fixture::hosted();
    let setup = |run_id: &str, task_id: &str| gc_checkout(&host, run_id, task_id, None);

    // The owner would not answer about this task; its settled claim
    // is enough.
    let settled = setup("jrun-claim-settled", "T-CLAIM-SETTLED");
    let settlement = "claim settled with its owner hm_owner/ws";
    host.settle_claim("jrun-claim-settled", settlement);
    let asked = WorktreeGcTaskLookup::OwnerUnreachable("asked anyway".into());
    host.answer("T-CLAIM-SETTLED", asked);
    let no_route = setup("jrun-claim-no-route", "T-CLAIM-NO-ROUTE");
    let missing = WorktreeGcTaskLookup::NoOwnerRoute("no federated owner route".into());
    host.answer("T-CLAIM-NO-ROUTE", missing);
    let unreachable = setup("jrun-claim-unreachable", "T-CLAIM-UNREACHABLE");
    let timed_out = WorktreeGcTaskLookup::OwnerUnreachable("ssh: Connection timed out".into());
    host.answer("T-CLAIM-UNREACHABLE", timed_out);
    let owner_error = setup("jrun-claim-owner-error", "T-CLAIM-OWNER-ERROR");
    let busy = "hm_owner/ws: remote tool failed (execution_failed): store busy";
    let busy = WorktreeGcTaskLookup::OwnerLookupFailed(busy.into());
    host.answer("T-CLAIM-OWNER-ERROR", busy);
    // A settled task's checkout that Git no longer lists but whose
    // `.git` link still resolves, so `git worktree repair` could bring
    // it back. (One whose link is gone is the remains of a failed
    // removal, and GC reclaims it.)
    let moved = gc_checkout(
        &host,
        "jrun-claim-moved",
        "T-CLAIM-MOVED",
        Some(TaskStatus::Done),
    );
    let remove = ["worktree", "remove", "--force", path_str(&moved.path)];
    git(&fixture.repo, &remove);
    fs::create_dir_all(&moved.path).unwrap();
    fs::write(moved.path.join("notes.txt"), "left behind").unwrap();
    let gitdir = format!("gitdir: {}\n", fixture.repo.join(".git").display());
    fs::write(moved.path.join(".git"), gitdir).unwrap();

    for (run_id, expected_action, expected_detail) in [
        (
            "jrun-claim-settled",
            "removed",
            "claim settled with its owner",
        ),
        (
            "jrun-claim-no-route",
            "skipped:no_owner_route",
            "no federated owner route",
        ),
        (
            "jrun-claim-unreachable",
            "skipped:owner_unreachable",
            "Connection timed out",
        ),
        (
            "jrun-claim-owner-error",
            "skipped:owner_lookup_failed",
            "store busy",
        ),
        (
            "jrun-claim-moved",
            "skipped:not_registered_worktree",
            "git worktree repair",
        ),
    ] {
        let result = gc(&host, json!({"target_run_id": run_id}));
        let report = &result["reports"][0];
        assert_eq!(report["run_id"], run_id, "{result:#}");
        assert_eq!(report["action"], expected_action, "{run_id}: {report:#}");
        let detail = report["detail"].as_str().unwrap_or_default();
        assert!(
            detail.contains(expected_detail),
            "{run_id}: the report says why: {report:#}"
        );
    }
    let message = "the settled claim's checkout is removed";
    assert!(!settled.path.exists(), "{message}");
    let branches = git(&fixture.repo, &["branch", "--list", &settled.branch]);
    assert!(branches.is_empty(), "and its branch");
    for kept in [&no_route, &unreachable] {
        assert!(registered_worktrees(&fixture.repo).contains(&kept.path));
    }
    assert!(owner_error.path.exists(), "an owner response error is kept");
    assert!(moved.path.join("notes.txt").exists(), "never removed by GC");
}

/// One failed owner route must not suppress lookups to another owner in the
/// same worktree GC sweep.
pub(super) fn replica_worktree_gc_fences_unreachable_owners_by_route() {
    let (_fixture, host) = Fixture::hosted();
    let left = gc_checkout(&host, "jrun-owner-a", "T-OWNER-A", None);
    let right = gc_checkout(&host, "jrun-owner-b", "T-OWNER-B", None);
    // The checkout GC visits first is the one whose owner is down.
    let left_owner = (&left, "jrun-owner-a", "T-OWNER-A");
    let right_owner = (&right, "jrun-owner-b", "T-OWNER-B");
    let (first, second) = if left.path < right.path {
        (left_owner, right_owner)
    } else {
        (right_owner, left_owner)
    };
    let (unreachable, unreachable_run, unreachable_task) = first;
    let (reachable, reachable_run, reachable_task) = second;
    host.set_lookup_scope(unreachable_run, "hm_down/ws-a");
    host.set_lookup_scope(reachable_run, "hm_up/ws-b");
    let down = WorktreeGcTaskLookup::OwnerUnreachable("ssh: timed out".into());
    host.answer(unreachable_task, down);
    let done = WorktreeGcTaskLookup::Found {
        status: TaskStatus::Done,
        pr_status: None,
        status_since: None,
    };
    host.answer(reachable_task, done);

    let result = gc(&host, json!({}));
    let unreachable_report = gc_report(&result, unreachable_run);
    let reachable_report = gc_report(&result, reachable_run);
    assert_eq!(
        unreachable_report["action"], "skipped:owner_unreachable",
        "{unreachable_report:#}"
    );
    assert_eq!(
        reachable_report["action"], "removed",
        "the reachable owner's done task is still checked: {reachable_report:#}"
    );
    assert!(!reachable.path.exists());
    assert!(unreachable.path.exists());
}

/// [ORB-14099] One recorded run whose `input.run_id` sanitizes to an empty
/// string must not abort the sweep. A scoped call still classifies the run
/// it names, and an unscoped call classifies every other worktree while the
/// bad runs show up as failed report entries.
pub(super) fn worktree_gc_classifies_other_worktrees_when_a_run_id_sanitizes_empty() {
    let (_fixture, host) = Fixture::hosted();
    let in_progress = Some(TaskStatus::InProgress);
    let kept = gc_checkout(&host, "jrun-gc-kept", "T-GC-KEPT", in_progress);
    let done = Some(TaskStatus::Done);
    let reaped = gc_checkout(&host, "jrun-gc-reaped", "T-GC-REAPED", done);
    // Setup rejects these tokens. The runs are recorded anyway, which
    // is the state that used to poison every later sweep.
    for (run_id, task_id, token) in [
        ("jrun-gc-dot", "T-GC-DOT", "."),
        ("jrun-gc-marks", "T-GC-MARKS", "???"),
    ] {
        let mut input = setup_input(&[task_id], run_id);
        input["run_id"] = json!(token);
        host.add_run(job_run(run_id, JobRunState::Failed, input));
    }

    let scoped = action(
        &host,
        "worktree_gc",
        &json!({"target_run_id": "jrun-gc-kept"}),
    )
    .expect("a malformed sibling run must not fail a scoped sweep");
    let scoped_reports = scoped["reports"].as_array().expect("scoped reports");
    assert_eq!(scoped_reports.len(), 1, "{scoped:#}");
    let report = gc_report(&scoped, "jrun-gc-kept");
    let ineligible = "skipped:task_status_ineligible";
    assert_eq!(report["action"], ineligible, "{scoped:#}");
    let message = "the scoped sweep retains in-progress work";
    assert!(kept.path.exists(), "{message}");

    let result = gc(&host, json!({}));
    let report = gc_report(&result, "jrun-gc-kept");
    assert_eq!(report["action"], ineligible, "{report:#}");
    assert!(kept.path.exists(), "in-progress work stays");
    let report = gc_report(&result, "jrun-gc-reaped");
    assert_eq!(report["action"], "removed", "{report:#}");
    let message = "a settled checkout is still reclaimed";
    assert!(!reaped.path.exists(), "{message}");
    for run_id in ["jrun-gc-dot", "jrun-gc-marks"] {
        let bad = gc_report(&result, run_id);
        let action = bad["action"].as_str().expect("action");
        assert!(
            action.starts_with("failed:") && action.contains("sanitizes to an empty string"),
            "ORB-14099: a run id that cannot name a directory is a failed entry, not a sweep abort: {bad:#}"
        );
    }
}

/// [ORB-17621] Non-string target_run_id is rejected with InvalidInput naming
/// target_run_id before any deletion, leaving checkouts untouched.
pub(super) fn worktree_gc_rejects_non_string_target_run_id_and_deletes_nothing() {
    let (_fixture, host) = Fixture::hosted();
    let done = Some(TaskStatus::Done);
    let settled = gc_checkout(&host, "jrun-gc-num-settled", "T-GC-NUM-SETTLED", done);
    let other = gc_checkout(&host, "jrun-gc-num-other", "T-GC-NUM-OTHER", done);
    assert!(
        settled.path.exists(),
        "setup created checkout for settled run"
    );
    assert!(other.path.exists(), "setup created checkout for other run");

    // Numeric, boolean, array, and object target_run_id values are rejected with
    // InvalidInput naming target_run_id, and must not delete any checkout.
    for bad_target in [
        json!(42),
        json!(12345),
        json!(true),
        json!(["jrun"]),
        json!({"id": "jrun"}),
    ] {
        let err = action(&host, "worktree_gc", &json!({"target_run_id": bad_target}))
            .expect_err("non-string target_run_id must be rejected");
        let OrbitError::InvalidInput(message) = err else {
            panic!("expected InvalidInput, got: {err:?}");
        };
        let named = message.contains("target_run_id");
        assert!(named, "refusal must name target_run_id: {message}");
        let message = "refused target_run_id must not delete";
        assert!(settled.path.exists(), "{message} settled checkout");
        assert!(other.path.exists(), "{message} other checkout");
    }

    // A string target_run_id still scopes the sweep and reaps only the targeted checkout,
    // skipping scratch GC.
    let result = gc(
        &host,
        json!({"target_run_id": "jrun-gc-num-settled", "scratch_older_than_hours": 1}),
    );
    let scratch = result.get("scratch");
    assert!(scratch.is_none(), "scoped sweep must skip scratch GC");
    let reports = result["reports"].as_array().expect("gc reports");
    let message = "scoped sweep should only report on target run";
    assert_eq!(reports.len(), 1, "{message}");
    assert_eq!(reports[0]["run_id"], "jrun-gc-num-settled");
    assert_eq!(reports[0]["action"], "removed");

    assert!(!settled.path.exists(), "targeted checkout was removed");
    assert!(other.path.exists(), "untargeted checkout remains untouched");
}

/// [ORB-45195] A non-integer hours window is reported as a type error, and a
/// negative or overflowing window as that fault. Every refusal happens before
/// any deletion, so the settled checkout stays.
pub(super) fn worktree_gc_names_the_hours_input_fault_and_deletes_nothing() {
    let (_fixture, host) = Fixture::hosted();
    let settled = gc_checkout(
        &host,
        "jrun-gc-hours-settled",
        "T-GC-HOURS-SETTLED",
        Some(TaskStatus::Done),
    );
    assert!(settled.path.exists(), "setup created settled checkout");

    let cases = [
        (
            "older_than_hours",
            json!("24"),
            "older_than_hours must be a non-negative integer",
        ),
        (
            "older_than_hours",
            json!(1.5),
            "older_than_hours must be a non-negative integer",
        ),
        (
            "older_than_hours",
            json!(-1),
            "older_than_hours must be non-negative",
        ),
        (
            "older_than_hours",
            json!(u64::MAX),
            "older_than_hours is too large",
        ),
        (
            "scratch_older_than_hours",
            json!(true),
            "scratch_older_than_hours must be a non-negative integer",
        ),
        (
            "scratch_older_than_hours",
            json!([]),
            "scratch_older_than_hours must be a non-negative integer",
        ),
        (
            "scratch_older_than_hours",
            json!(-1),
            "scratch_older_than_hours must be non-negative",
        ),
    ];
    for (field, value, expected) in cases {
        let mut input = json!({});
        input[field] = value;
        let err = action(&host, "worktree_gc", &input)
            .expect_err("an invalid hours window must be refused");
        let OrbitError::InvalidInput(message) = err else {
            panic!("expected InvalidInput for {field}, got: {err:?}");
        };
        assert_eq!(message, expected, "refusal for {field}");
        assert!(
            settled.path.exists(),
            "refused {field} must not delete the settled checkout"
        );
    }
}

/// [ORB-14101] `branch_prefix` is a Git namespace, not a path. `..` and a
/// leading `-` are refused before any checkout exists. A slash stays in the
/// branch ref and becomes one directory component, including when
/// `ORBIT_WORKTREE_ROOT` relocates the root. GC still matches that checkout.
pub(super) fn worktree_setup_keeps_a_branch_prefix_checkout_under_the_worktree_root() {
    let (fixture, host) = Fixture::hosted();
    let prefixed = |prefix: &str, run_id: &str, task_id: &str| {
        host.add_task(task_id, TaskStatus::Backlog);
        let mut input = setup_input(&[task_id], run_id);
        input["branch_prefix"] = json!(prefix);
        (action(&host, "worktree_setup", &input), input)
    };
    // `../../../tmp/esc` joined under `.orbit/state/worktrees` would
    // land at `<repo>/tmp/esc-<run>`, outside the worktree root.
    for (prefix, run_id, task_id) in [
        ("../../../tmp/esc", "jrun-escape", "T-ESCAPE"),
        ("-hidden", "jrun-dash", "T-DASH"),
        ("///", "jrun-slashes", "T-SLASHES"),
    ] {
        let error = prefixed(prefix, run_id, task_id).0;
        let error = error.expect_err("unsafe branch_prefix is refused");
        let OrbitError::PreAdmissionSetupFailed(refusal) = error else {
            panic!("refused before checkout creation, got {error:?}");
        };
        let OrbitError::InvalidInput(message) = refusal.error else {
            panic!("the refusal keeps its cause: {refusal:?}");
        };
        assert!(
            message.contains("branch_prefix") && message.contains(prefix),
            "refusal names the prefix: {message}"
        );
    }

    let admitted = host.admitted();
    assert!(admitted.is_empty(), "a refused prefix admits no task");
    let message = "ORB-14101: traversal prefix must not create <repo>/tmp";
    assert!(!fixture.repo.join("tmp").exists(), "{message}");
    let message = "a refused prefix creates no worktree root";
    assert!(!fixture.repo.join(".orbit").exists(), "{message}");
    let primary = canonical(&fixture.repo);
    for path in registered_worktrees(&fixture.repo) {
        let message = "ORB-14101: refused prefix registered an extra worktree";
        assert_eq!(canonical(&path), primary, "{message}");
    }

    let configured = fixture.root.path().join("configured-worktrees");
    let _env =
        orbit_common::test_env::scoped([("ORBIT_WORKTREE_ROOT", Some(path_str(&configured)))]);
    let checkout_root = configured.join(fixture.repo.file_name().expect("repo name"));
    let run_id = "jrun-prefix-slash";
    let (setup, input) = prefixed("team/x", run_id, "T-PREFIX");
    let checkout = Checkout::from_setup(&setup.expect("slash prefix setup"));

    let message = "checkout is one child of the configured worktree root";
    let parent = checkout.path.parent();
    assert_eq!(parent, Some(checkout_root.as_path()), "{message}");
    let name = checkout.path.file_name().and_then(|name| name.to_str());
    let message = "a slash in the prefix is a hyphen in the directory name";
    assert_eq!(name, Some("team-x-jrun-prefix-slash"), "{message}");
    let message = "the prefix must not create a nested team/ directory";
    assert!(!checkout_root.join("team").exists(), "{message}");
    let canonical_root = canonical(&checkout_root);
    let canonical_checkout = canonical(&checkout.path);
    let parent = canonical_checkout.parent().map(Path::to_path_buf);
    let message = "canonical checkout stays under the configured root";
    assert_eq!(parent, Some(canonical_root), "{message}");
    let registered = registered_worktrees(&fixture.repo);
    let contained = registered
        .iter()
        .any(|path| canonical(path) == canonical_checkout);
    assert!(contained, "git registered the contained checkout");
    assert!(
        checkout.branch.starts_with("team/x/T-PREFIX-"),
        "the branch namespace keeps the slash: {}",
        checkout.branch
    );
    assert_eq!(host.admitted(), ["T-PREFIX"]);

    host.set_status("T-PREFIX", TaskStatus::Done);
    host.add_run(job_run(run_id, JobRunState::Success, input));
    let result = gc(&host, json!({}));
    let report = gc_report(&result, run_id);
    assert_eq!(report["action"], "removed", "{report:#}");
    let path = Path::new(report["path"].as_str().expect("report path"));
    let message = "gc resolves the sanitized directory setup created";
    assert_eq!(path, checkout.path, "{message}");
    assert!(!checkout.path.exists(), "gc removes the contained checkout");
    let reports = result["reports"].as_array().expect("gc reports");
    assert!(
        reports
            .iter()
            .all(|report| report["action"] != "skipped:unrecognized"),
        "a sanitized prefix is not an unrecognized nested directory: {result:#}"
    );
}

/// A successful run's checkout as GC finds it, its task then at `status`
/// (still admitted when `None`).
fn gc_checkout(
    host: &LifecycleHost,
    run_id: &str,
    task_id: &str,
    status: Option<TaskStatus>,
) -> Checkout {
    let (_, checkout) = setup_checkout(host, task_id, run_id);
    if let Some(status) = status {
        host.set_status(task_id, status);
    }
    let input = setup_input(&[task_id], run_id);
    host.add_run(job_run(run_id, JobRunState::Success, input));
    checkout
}

fn gc(host: &LifecycleHost, input: Value) -> Value {
    action(host, "worktree_gc", &input).expect("worktree gc")
}

/// The report a `worktree_gc` result gives for `run_id`.
fn gc_report<'a>(result: &'a Value, run_id: &str) -> &'a Value {
    let reports = result["reports"].as_array().expect("gc reports");
    reports
        .iter()
        .find(|report| report["run_id"] == run_id)
        .unwrap_or_else(|| panic!("{run_id}: no gc report in {result:#}"))
}
