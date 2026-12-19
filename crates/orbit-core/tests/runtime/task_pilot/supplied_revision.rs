//! A supplied full `source_revision` skips the explicit base-branch refresh
//! from `origin`, but in a partial clone Git still lazily fetches missing
//! objects from its promisor remote on demand. A commit whose objects are all
//! stored locally still prepares with `origin` unreachable.

use super::*;

fn has_object_without_lazy_fetch(repo: &Path, rev: &str) -> bool {
    let output = crate::git_test_support::command()
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["cat-file", "-e", &format!("{rev}^{{commit}}")])
        .current_dir(repo)
        .output()
        .unwrap();
    output.status.success()
}

fn trace_fetches(trace: &Path) -> Vec<String> {
    std::fs::read_to_string(trace)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["event"] == "cmd_name" && event["name"] == "fetch")
        .map(|event| event["hierarchy"].as_str().unwrap_or_default().to_string())
        .collect()
}

fn supplied_revision_in_partial_clone_lazily_fetches_missing_commit_without_refreshing_base() {
    let workspace = Workspace::new();
    let local = workspace.object("HEAD");

    // Build a bare promisor origin serving partial-clone filters.
    let origin = workspace.root.path().join("origin.git");
    workspace.git(&["clone", "--bare", ".", origin.to_str().unwrap()]);
    git_in(&origin, &["config", "uploadpack.allowfilter", "true"], None);
    git_in(
        &origin,
        &["config", "uploadpack.allowanysha1inwant", "true"],
        None,
    );

    // Clone as a blobless partial clone at `local` before origin advances.
    let origin_url = format!("file://{}", origin.display());
    let partial = workspace.root.path().join("partial");
    git_in(
        workspace.root.path(),
        &[
            "clone",
            "--no-local",
            "--filter=blob:none",
            &origin_url,
            partial.to_str().unwrap(),
        ],
        None,
    );
    git_in(
        &partial,
        &["update-ref", "-d", "refs/remotes/origin/main"],
        None,
    );

    // Advance origin with a pinned commit and a newer main tip that must stay
    // absent when preparation resolves only the supplied pin.
    let publisher = workspace.root.path().join("publisher");
    git_in(
        workspace.root.path(),
        &[
            "clone",
            origin.to_str().unwrap(),
            publisher.to_str().unwrap(),
        ],
        None,
    );
    git_in(&publisher, &["config", "user.name", "Orbit Test"], None);
    git_in(
        &publisher,
        &["config", "user.email", "orbit-test@example.com"],
        None,
    );
    git_in(&publisher, &["config", "commit.gpgsign", "false"], None);
    std::fs::write(publisher.join("pinned.txt"), "pinned commit\n").unwrap();
    git_in(&publisher, &["add", "pinned.txt"], None);
    git_in(&publisher, &["commit", "-m", "pinned"], None);
    let pin = git_in(&publisher, &["rev-parse", "HEAD"], None)
        .trim()
        .to_string();
    std::fs::write(publisher.join("tip.txt"), "newer tip\n").unwrap();
    git_in(&publisher, &["add", "tip.txt"], None);
    git_in(&publisher, &["commit", "-m", "tip"], None);
    let tip = git_in(&publisher, &["rev-parse", "HEAD"], None)
        .trim()
        .to_string();
    git_in(&publisher, &["push", "origin", "main"], None);

    // Preconditions: the partial clone has `origin` as its promisor remote and
    // lacks both `pin` and `tip`.
    assert_eq!(
        git_in(
            &partial,
            &["config", "--get", "core.repositoryformatversion"],
            None
        )
        .trim(),
        "1"
    );
    assert_eq!(
        git_in(
            &partial,
            &["config", "--get", "remote.origin.promisor"],
            None
        )
        .trim(),
        "true"
    );
    assert_eq!(
        git_in(
            &partial,
            &["config", "--get", "remote.origin.partialclonefilter"],
            None
        )
        .trim(),
        "blob:none"
    );
    assert!(
        has_object_without_lazy_fetch(&partial, &local),
        "base commit must start stored locally"
    );
    assert!(
        !has_object_without_lazy_fetch(&partial, &pin),
        "supplied pin must start absent (requires Git honoring GIT_NO_LAZY_FETCH)"
    );
    assert!(
        !has_object_without_lazy_fetch(&partial, &tip),
        "origin main tip must start absent"
    );

    // Point a runtime over the partial clone using the same workspace metadata.
    std::fs::create_dir_all(partial.join(".orbit")).unwrap();
    std::fs::copy(
        workspace.repo.join(".orbit/config.toml"),
        partial.join(".orbit/config.toml"),
    )
    .unwrap();
    let partial_runtime = runtime_at(
        &workspace.runtime.base().global_root(),
        &partial.join(".orbit"),
    );
    let task = task::add_task(
        &partial_runtime,
        TaskAddParams {
            title: "partial clone supplied pin".into(),
            description: "Prepare partial clone supplied pin.".into(),
            acceptance_criteria: vec!["Selectors identify the implementation scope.".into()],
            plan: "Inspect README.md.".into(),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();

    let trace = workspace
        .root
        .path()
        .canonicalize()
        .unwrap()
        .join("partial-git-trace.jsonl");
    let _env =
        orbit_common::test_env::scoped([("GIT_TRACE2_EVENT", Some(trace.to_str().unwrap()))]);

    let prepared = orbit_core::test_support::EngineHost::new(&partial_runtime)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "task_ids": [task.id],
                "workspace_path": partial,
                "base_branch": "main",
                "source_revision": pin,
            }),
            ToolContext::default(),
        )
        .expect("prepare_task_pilot should resolve missing pin via partial clone lazy fetch");
    assert_eq!(prepared["source"]["source_revision"], pin, "{prepared}");
    assert_eq!(prepared["source"]["source_ref"], pin, "{prepared}");
    assert!(
        has_object_without_lazy_fetch(&partial, &pin),
        "pin should now be stored locally after lazy fetch during preparation"
    );
    let pin_fetches = trace_fetches(&trace);
    assert!(
        pin_fetches
            .iter()
            .any(|hierarchy| hierarchy == "rev-parse/fetch"),
        "resolving an absent pin from a promisor remote should trigger a lazy rev-parse/fetch, got: {pin_fetches:?}"
    );
    assert!(
        !has_object_without_lazy_fetch(&partial, &tip),
        "origin main tip must not be fetched when source_revision is supplied"
    );
    assert_eq!(
        git_in(
            &partial,
            &["for-each-ref", "refs/remotes/origin/main"],
            None
        ),
        "",
        "explicit base-branch refresh must be skipped"
    );
    assert_eq!(
        git_in(&partial, &["rev-parse", "HEAD"], None).trim(),
        local,
        "primary HEAD must not move"
    );

    // With origin unreachable, a commit whose objects are stored locally still
    // prepares without any remote fetch, while an absent commit fails.
    let missing_origin = workspace.root.path().join("missing-origin.git");
    git_in(
        &partial,
        &[
            "remote",
            "set-url",
            "origin",
            missing_origin.to_str().unwrap(),
        ],
        None,
    );
    let fetches_before_local = pin_fetches.len();
    let local_prepared = orbit_core::test_support::EngineHost::new(&partial_runtime)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "task_ids": [task.id],
                "workspace_path": partial,
                "base_branch": "main",
                "source_revision": local,
            }),
            ToolContext::default(),
        )
        .expect("locally stored commit must prepare with origin unreachable");
    assert_eq!(
        local_prepared["source"]["source_revision"], local,
        "{local_prepared}"
    );
    assert_eq!(
        trace_fetches(&trace).len() - fetches_before_local,
        0,
        "locally stored commit must not invoke git fetch"
    );

    let missing_err = orbit_core::test_support::EngineHost::new(&partial_runtime)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "task_ids": [task.id],
                "workspace_path": partial,
                "base_branch": "main",
                "source_revision": tip,
            }),
            ToolContext::default(),
        )
        .expect_err("absent commit must fail when origin is unreachable");
    assert!(
        missing_err
            .to_string()
            .contains("unable to resolve source revision"),
        "unexpected error: {missing_err}"
    );
}

crate::scenario_table!(
    supplied_revision_scenarios,
    supplied_revision_in_partial_clone_lazily_fetches_missing_commit_without_refreshing_base,
);
