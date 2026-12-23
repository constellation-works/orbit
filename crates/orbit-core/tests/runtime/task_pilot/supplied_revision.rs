//! Supplying a full `source_revision` or selecting a local base branch
//! without `origin` skips the explicit base-branch refresh, but in a partial
//! clone Git still lazily fetches objects that preparation actually reads
//! directly from a configured promisor remote (including one named other than
//! `origin`). A locally present commit resolves with zero fetches even when
//! blobs it references are absent locally. These checks stop at preparation;
//! the inspection checkout's lazy-fetch-free copy is covered in `orbit-engine`.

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

fn has_blob_without_lazy_fetch(repo: &Path, rev: &str, path: &str) -> bool {
    let output = crate::git_test_support::command()
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["cat-file", "-e", &format!("{rev}:{path}")])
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
    let partial_runtime = with_current_env(&partial_runtime);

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

    // With origin unreachable, a locally stored commit still prepares without
    // any remote fetch, while an absent commit fails.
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

fn locally_available_commit_with_absent_blob_resolves_without_fetch_until_read() {
    let workspace = Workspace::new();
    workspace.commit_file("AGENTS.md", "# test instructions\n", "add instructions");
    let local = workspace.object("HEAD");

    // Build a bare promisor remote named `upstream` (no `origin`).
    let upstream = workspace.root.path().join("upstream.git");
    workspace.git(&["clone", "--bare", ".", upstream.to_str().unwrap()]);
    git_in(
        &upstream,
        &["config", "uploadpack.allowfilter", "true"],
        None,
    );
    git_in(
        &upstream,
        &["config", "uploadpack.allowanysha1inwant", "true"],
        None,
    );

    // Clone without checkout so the commit is local while both README.md and
    // AGENTS.md blobs remain absent from the partial clone.
    let upstream_url = format!("file://{}", upstream.display());
    let partial = workspace.root.path().join("partial-upstream");
    git_in(
        workspace.root.path(),
        &[
            "clone",
            "--no-local",
            "--filter=blob:none",
            "--no-checkout",
            "--origin=upstream",
            &upstream_url,
            partial.to_str().unwrap(),
        ],
        None,
    );

    assert_eq!(
        git_in(&partial, &["remote"], None).trim(),
        "upstream",
        "partial clone must configure only `upstream` and no `origin`"
    );
    assert_eq!(
        git_in(
            &partial,
            &["config", "--get", "remote.upstream.promisor"],
            None
        )
        .trim(),
        "true"
    );
    assert_eq!(
        git_in(
            &partial,
            &["config", "--get", "remote.upstream.partialclonefilter"],
            None
        )
        .trim(),
        "blob:none"
    );
    assert!(
        has_object_without_lazy_fetch(&partial, &local),
        "local commit must start stored locally"
    );
    assert!(
        !has_blob_without_lazy_fetch(&partial, &local, "README.md"),
        "README.md blob must start absent (requires Git honoring GIT_NO_LAZY_FETCH)"
    );
    assert!(
        !has_blob_without_lazy_fetch(&partial, &local, "AGENTS.md"),
        "AGENTS.md blob must start absent"
    );

    // Configure the workspace with default material_fields (instructions not read).
    std::fs::create_dir_all(partial.join(".orbit")).unwrap();
    let base_config = std::fs::read_to_string(workspace.repo.join(".orbit/config.toml")).unwrap();
    std::fs::write(partial.join(".orbit/config.toml"), &base_config).unwrap();
    let partial_runtime = runtime_at(
        &workspace.runtime.base().global_root(),
        &partial.join(".orbit"),
    );
    let task = task::add_task(
        &partial_runtime,
        TaskAddParams {
            title: "partial clone absent blob".into(),
            description: "Resolve a local commit while blobs remain absent.".into(),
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
        .join("partial-upstream-trace.jsonl");
    let _env =
        orbit_common::test_env::scoped([("GIT_TRACE2_EVENT", Some(trace.to_str().unwrap()))]);
    let partial_runtime = with_current_env(&partial_runtime);

    // Both skip-refresh routes resolve the locally present commit with zero
    // fetches while `upstream` is unreachable and blobs stay absent.
    let missing_upstream = workspace.root.path().join("missing-upstream.git");
    git_in(
        &partial,
        &[
            "remote",
            "set-url",
            "upstream",
            missing_upstream.to_str().unwrap(),
        ],
        None,
    );

    let pin_prepared = orbit_core::test_support::EngineHost::new(&partial_runtime)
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
        .expect("locally present commit with absent blobs must prepare via source_revision");
    assert_eq!(pin_prepared["source"]["source_revision"], local);
    assert_eq!(pin_prepared["source"]["source_ref"], local);

    let branch_prepared = orbit_core::test_support::EngineHost::new(&partial_runtime)
        .run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "task_ids": [task.id],
                "workspace_path": partial,
                "base_branch": "main",
            }),
            ToolContext::default(),
        )
        .expect("local base branch without origin must prepare while blobs remain absent");
    assert_eq!(branch_prepared["source"]["source_revision"], local);
    assert_eq!(branch_prepared["source"]["source_ref"], "refs/heads/main");

    assert!(
        trace_fetches(&trace).is_empty(),
        "resolving a locally present commit with absent blobs must not invoke git fetch, got: {:?}",
        trace_fetches(&trace)
    );
    assert!(
        !has_blob_without_lazy_fetch(&partial, &local, "README.md"),
        "README.md blob must remain absent after resolution"
    );
    assert!(
        !has_blob_without_lazy_fetch(&partial, &local, "AGENTS.md"),
        "AGENTS.md blob must remain absent when instructions are not read"
    );

    // Restore `upstream` and require `instructions` in task-pilot freshness so
    // preparation reads the missing AGENTS.md blob from the non-`origin`
    // promisor remote without fetching the commit or unrelated README.md blob.
    git_in(
        &partial,
        &["remote", "set-url", "upstream", &upstream_url],
        None,
    );
    let instructions_config = format!(
        "{base_config}\n[workflow.task_pilot_freshness]\nmaterial_fields = [\"description\", \"criteria\", \"instructions\"]\n"
    );
    std::fs::write(partial.join(".orbit/config.toml"), instructions_config).unwrap();
    let instructions_runtime = runtime_at(
        &workspace.runtime.base().global_root(),
        &partial.join(".orbit"),
    );

    let read_prepared = orbit_core::test_support::EngineHost::new(&instructions_runtime)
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
        .expect("reading required missing AGENTS.md blob should lazily fetch from upstream");
    assert_eq!(read_prepared["source"]["source_revision"], local);

    let fetches = trace_fetches(&trace);
    assert!(
        fetches.iter().any(|hierarchy| hierarchy == "show/fetch"),
        "reading missing AGENTS.md blob from non-origin promisor must trigger show/fetch, got: {fetches:?}"
    );
    assert!(
        !fetches
            .iter()
            .any(|hierarchy| hierarchy == "rev-parse/fetch"),
        "commit resolution must not trigger rev-parse/fetch for a locally present commit, got: {fetches:?}"
    );
    assert!(
        has_blob_without_lazy_fetch(&partial, &local, "AGENTS.md"),
        "required AGENTS.md blob should be stored locally after lazy fetch from upstream"
    );
    assert!(
        !has_blob_without_lazy_fetch(&partial, &local, "README.md"),
        "unread README.md blob must remain absent"
    );
}

fn implicit_promisor_reads_pinned_instruction_blob() {
    let workspace = Workspace::new();
    // Distinct content and message: the instruction cache is keyed by
    // revision, and the rows above share this process, so a colliding
    // revision would serve their snapshot without running the detector.
    workspace.commit_file(
        "AGENTS.md",
        "# implicit promisor test instructions\n",
        "add implicit promisor instructions",
    );
    let local = workspace.object("HEAD");

    // Build a bare promisor remote named `upstream` (no `origin`) serving
    // partial-clone filters, mirroring
    // `locally_available_commit_with_absent_blob_resolves_without_fetch_until_read`.
    let upstream = workspace.root.path().join("implicit-upstream.git");
    workspace.git(&["clone", "--bare", ".", upstream.to_str().unwrap()]);
    git_in(
        &upstream,
        &["config", "uploadpack.allowfilter", "true"],
        None,
    );
    git_in(
        &upstream,
        &["config", "uploadpack.allowanysha1inwant", "true"],
        None,
    );

    // Clone without checkout so the commit is local while the AGENTS.md blob
    // remains absent from the partial clone.
    let upstream_url = format!("file://{}", upstream.display());
    let partial = workspace.root.path().join("partial-implicit");
    git_in(
        workspace.root.path(),
        &[
            "clone",
            "--no-local",
            "--filter=blob:none",
            "--no-checkout",
            "--origin=upstream",
            &upstream_url,
            partial.to_str().unwrap(),
        ],
        None,
    );
    assert!(
        has_object_without_lazy_fetch(&partial, &local),
        "local commit must start stored locally"
    );
    assert!(
        !has_blob_without_lazy_fetch(&partial, &local, "AGENTS.md"),
        "AGENTS.md blob must start absent"
    );

    // Rewrite the promisor setting to Git's valueless boolean spelling (a
    // bare `promisor` key, which Git reads as true) and drop
    // `extensions.partialclone` when present, so only the promisor entry can
    // mark the clone partial. The explicit spelling is covered by the rows
    // above.
    let config_path = partial.join(".git").join("config");
    let config = std::fs::read_to_string(&config_path).unwrap();
    let rewritten = config.replace("promisor = true", "promisor");
    assert_ne!(
        rewritten, config,
        "fixture must start from the explicit spelling: {config}"
    );
    std::fs::write(&config_path, &rewritten).unwrap();
    let _ = crate::git_test_support::command()
        .args(["config", "--unset-all", "extensions.partialclone"])
        .current_dir(&partial)
        .status();
    let extension = crate::git_test_support::command()
        .args(["config", "--get", "extensions.partialclone"])
        .current_dir(&partial)
        .output()
        .unwrap();
    assert!(
        !extension.status.success() || extension.stdout.is_empty(),
        "extensions.partialclone must be absent so detection reads the promisor entry"
    );
    assert_eq!(
        git_in(
            &partial,
            &["config", "--type=bool", "--get", "remote.upstream.promisor"],
            None
        )
        .trim(),
        "true"
    );
    assert!(
        !std::fs::read_to_string(&config_path)
            .unwrap()
            .contains("promisor = true"),
        "promisor must keep the valueless spelling"
    );

    // Require `instructions` in task-pilot freshness so preparation reads the
    // pinned AGENTS.md blob, which only Git can lazily fetch from the
    // promisor remote.
    std::fs::create_dir_all(partial.join(".orbit")).unwrap();
    let base_config = std::fs::read_to_string(workspace.repo.join(".orbit/config.toml")).unwrap();
    let instructions_config = format!(
        "{base_config}\n[workflow.task_pilot_freshness]\nmaterial_fields = [\"description\", \"criteria\", \"instructions\"]\n"
    );
    std::fs::write(partial.join(".orbit/config.toml"), instructions_config).unwrap();
    let partial_runtime = runtime_at(
        &workspace.runtime.base().global_root(),
        &partial.join(".orbit"),
    );
    let task = task::add_task(
        &partial_runtime,
        TaskAddParams {
            title: "implicit promisor instruction blob".into(),
            description: "Read a pinned instruction blob from a valueless promisor.".into(),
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
        .join("implicit-git-trace.jsonl");
    let _env =
        orbit_common::test_env::scoped([("GIT_TRACE2_EVENT", Some(trace.to_str().unwrap()))]);
    let partial_runtime = with_current_env(&partial_runtime);

    let prepared = orbit_core::test_support::EngineHost::new(&partial_runtime)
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
        .expect("valueless promisor must read as true and read the pinned AGENTS.md blob");
    assert_eq!(prepared["source"]["source_revision"], local);

    let fetches = trace_fetches(&trace);
    assert!(
        fetches.iter().any(|hierarchy| hierarchy == "show/fetch"),
        "reading the missing AGENTS.md blob must trigger show/fetch, got: {fetches:?}"
    );
    assert!(
        has_blob_without_lazy_fetch(&partial, &local, "AGENTS.md"),
        "required AGENTS.md blob should be stored locally after lazy fetch from upstream"
    );
    assert!(
        !has_blob_without_lazy_fetch(&partial, &local, "README.md"),
        "unread README.md blob must remain absent"
    );
}

crate::scenario_table!(
    supplied_revision_scenarios,
    supplied_revision_in_partial_clone_lazily_fetches_missing_commit_without_refreshing_base,
    locally_available_commit_with_absent_blob_resolves_without_fetch_until_read,
    implicit_promisor_reads_pinned_instruction_blob,
);
