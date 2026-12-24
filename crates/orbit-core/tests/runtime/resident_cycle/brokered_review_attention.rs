//! A sandboxed resident cycle holds no forge credentials, so its direct
//! `orbit.attention` reads of `review_delivery_stalled` and `ci_red` reach
//! GitHub through the host broker, never through a local `gh`. A refused or
//! failed broker read degrades the source instead of reporting an all-clear,
//! and the due check stays cache-only.

use orbit_core::runtime::plugin::broker::PluginBroker;
use orbit_engine::PluginBrokerHandle;
use orbit_types::workflow::ActivityToolDenyPolicy;
use std::collections::BTreeSet;
use std::path::Path;

use super::*;

/// The host account's credential: only the broker's environment holds it.
const HOST_TOKEN: &str = "ghp_hostonlyfixturecredential0000000000";

const PR: &str = "42";

// Opening a selected workspace captures the caller's current broker environment.
struct CoveredWorkspaces {
    targets: Vec<orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget>,
    runtimes: Vec<Run>,
}

impl orbit_core::runtime::workspace::catalog::WorkspaceCatalog for CoveredWorkspaces {
    fn resolve_scope(
        &self,
        scope: &orbit_core::runtime::workspace::catalog::WorkspaceScope,
    ) -> Result<
        Vec<orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget>,
        orbit_common::OrbitError,
    > {
        use orbit_core::runtime::workspace::catalog::WorkspaceScope;
        Ok(match scope {
            WorkspaceScope::Selectors(selectors) => self
                .targets
                .iter()
                .filter(|target| {
                    selectors.contains(&target.workspace_id) || selectors.contains(&target.name)
                })
                .cloned()
                .collect(),
            _ => self.targets.clone(),
        })
    }

    fn open(
        &self,
        target: &orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget,
    ) -> Result<orbit_runtime::Stored, orbit_common::OrbitError> {
        let index = self
            .targets
            .iter()
            .position(|item| item.workspace_id == target.workspace_id)
            .unwrap();
        let runtime = orbit_core::test_support::with_runtime_env(
            self.runtimes[index].clone(),
            orbit_common::EnvSnapshot::capture(),
        );
        Ok(runtime.stored().clone())
    }
}

/// A `gh` that logs each call to `calls` and answers only with `$GH_TOKEN`
/// set to [`HOST_TOKEN`]; otherwise it fails the way an unauthenticated `gh`
/// does.
fn fake_gh(bin: &Path, state: &Path, calls: &str) {
    std::fs::create_dir_all(bin).unwrap();
    let script = format!(
        "#!/bin/sh\nstate='{state}'\nprintf '%s\\n' \"$*\" >> \"$state/{calls}\"\n\
         if [ \"${{GH_TOKEN:-}}\" != '{HOST_TOKEN}' ]; then\n  \
         echo 'To get started with GitHub CLI, please run:  gh auth login' >&2\n  exit 4\nfi\n\
         case \"$1 ${{2:-}}\" in\n  \"api graphql\") cat \"$state/pull.json\" ;;\n  \
         \"api repos/acme/orbit/activity\") cat \"$state/activity.json\" ;;\n  *) exit 2 ;;\nesac\n",
        state = state.display(),
    );
    let gh = bin.join("gh");
    std::fs::write(&gh, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// `bin` ahead of the inherited `PATH`.
fn path_with(bin: &Path) -> String {
    let mut paths = vec![bin.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).unwrap().into_string().unwrap()
}

/// Run `body` under exactly `vars` and the cleared managed-run envelope.
fn with_env<T>(fx: &Fixture, vars: &[(&str, Option<&str>)], body: impl FnOnce() -> T) -> T {
    drop(fx.env.borrow_mut().take());
    let mut pairs: Vec<(&str, Option<&str>)> = TOOL_ENV
        .iter()
        .filter(|name| !vars.iter().any(|(set, _)| set == *name))
        .map(|&name| (name, None))
        .collect();
    pairs.extend(vars.iter().copied());
    let scoped = orbit_common::test_env::scoped(pairs);
    let result = body();
    drop(scoped);
    *fx.env.borrow_mut() = Some(orbit_common::test_env::unset(TOOL_ENV));
    result
}

/// The host side: the cycle's broker, started under the host's `PATH` and,
/// when given, its credential.
fn host_broker(
    fx: &Fixture,
    mandate: &str,
    run: &str,
    host_path: &str,
    token: Option<&str>,
    policy: Option<ActivityToolDenyPolicy>,
) -> PluginBroker {
    let vars = [
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_RUN_ID", Some(run)),
        ("PATH", Some(host_path)),
        ("GH_TOKEN", token),
        ("GITHUB_TOKEN", None),
    ];
    with_env(fx, &vars, || {
        let env = orbit_common::EnvSnapshot::capture();
        let rt = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env);
        resident_broker_under(&rt, mandate, run, policy)
    })
}

/// The cycle's own direct attention read, as its sandboxed shell makes it:
/// the local `PATH`, no credential, and the broker's socket.
fn cycle_attention(fx: &Fixture, run: &str, broker: &PluginBroker, local_path: &str) -> Value {
    cycle_attention_with_input(
        fx,
        run,
        broker,
        local_path,
        json!({"kind": "review_delivery_stalled"}),
    )
}

fn cycle_attention_with_input(
    fx: &Fixture,
    run: &str,
    broker: &PluginBroker,
    local_path: &str,
    input: Value,
) -> Value {
    cycle_attention_at_socket(fx, run, broker.socket_path(), local_path, input)
}

fn cycle_attention_at_socket(
    fx: &Fixture,
    run: &str,
    socket: &Path,
    local_path: &str,
    input: Value,
) -> Value {
    try_cycle_attention_at_socket(fx, run, socket, local_path, input).unwrap()
}

fn try_cycle_attention_at_socket(
    fx: &Fixture,
    run: &str,
    socket: &Path,
    local_path: &str,
    input: Value,
) -> Result<Value, String> {
    let socket = socket.to_str().unwrap().to_string();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let vars = [
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_RUN_ID", Some(run)),
        // A managed run's envelope names the workspace it was launched in.
        ("ORBIT_WORKSPACE", Some(workspace.as_str())),
        ("ORBIT_PLUGIN_BROKER", Some(socket.as_str())),
        ("PATH", Some(local_path)),
        ("GH_TOKEN", None),
        ("GITHUB_TOKEN", None),
    ];
    with_env(fx, &vars, || {
        let env = orbit_common::EnvSnapshot::capture();
        assert!(env.var("GH_TOKEN").is_none() && env.var("GITHUB_TOKEN").is_none());
        call(&fx.runtime, "orbit.attention", input, McpCapability::Agent)
    })
}

fn read_calls(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// The single `review_delivery_stalled` degradation, which names the review
/// task and the reason.
fn assert_source_unavailable(response: &Value, task: &str, reason: &str) {
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "{response}"
    );
    let degraded = response["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["kind"] == "review_delivery_stalled")
        .collect::<Vec<_>>();
    assert_eq!(degraded.len(), 1, "{response}");
    assert_eq!(degraded[0]["code"], "source_unavailable", "{response}");
    let message = degraded[0]["message"].as_str().unwrap();
    assert!(
        message.contains(task) && message.contains(reason),
        "{message}"
    );
}

#[test]
fn a_sandboxed_cycle_reads_review_delivery_through_its_host_broker() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::brokered_review_attention::a_sandboxed_cycle_reads_review_delivery_through_its_host_broker",
    ) {
        return;
    }
    let fx = fixture();
    git_in(
        &fx.repo,
        &["remote", "add", "origin", "git@github.com:acme/orbit.git"],
    );
    let state = fx._root.path().join("gh-state");
    std::fs::create_dir_all(&state).unwrap();
    let (host_bin, local_bin) = (
        fx._root.path().join("host-bin"),
        fx._root.path().join("local-bin"),
    );
    fake_gh(&host_bin, &state, "host-calls");
    fake_gh(&local_bin, &state, "local-calls");
    let (host_path, local_path) = (path_with(&host_bin), path_with(&local_bin));
    let (host_calls, local_calls) = (state.join("host-calls"), state.join("local-calls"));
    let head = "a".repeat(40);
    let idle = (Utc::now() - Duration::minutes(45)).to_rfc3339();
    let mut pull = super::would_wake::failed_review_pull(&head, &idle);
    pull["data"]["repository"]["nameWithOwner"] = json!("acme/orbit");
    std::fs::write(state.join("pull.json"), pull.to_string()).unwrap();
    std::fs::write(
        state.join("activity.json"),
        json!([{"after": head, "ref": "refs/heads/agent/review-delivery", "timestamp": idle}])
            .to_string(),
    )
    .unwrap();

    let watched = fx.task("Watched review delivery");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["recover", "refresh", "merge"]);
    let review = fx.add_task(TaskAddParams {
        title: "Stalled review delivery".into(),
        description: "A review task with a recorded pull request.".into(),
        acceptance_criteria: vec!["The cycle sees the stall through its broker.".into()],
        status: Some(TaskStatus::Review),
        external_refs: vec![orbit_types::task::ExternalRef::github_pr(PR).unwrap()],
        ..Default::default()
    });
    let covered = BTreeSet::from([fx.runtime.base().workspace_id().unwrap()]);
    let due_check = |label: &str| {
        let items = orbit_core::app::attention::ResidentDueAttention(&fx.runtime)
            .query(json!({"kind": ["review_delivery_stalled"]}), &covered)
            .unwrap()
            .items;
        assert!(
            read_calls(&host_calls).is_empty() && read_calls(&local_calls).is_empty(),
            "{label}: the due check must make no provider call"
        );
        items
    };

    // A broker whose run may not call the attention read refuses it on the
    // host: nothing is cached and no `gh` runs on either side.
    let run = fx.cycle_run(&mandate, "brokered-review-refused");
    fx.begin_cycle(&run, Utc::now());
    let broker = host_broker(&fx, &mandate, &run, &host_path, Some(HOST_TOKEN), None);
    let refused = try_cycle_attention_at_socket(
        &fx,
        &run,
        broker.socket_path(),
        &local_path,
        json!({"kind": "review_delivery_stalled"}),
    )
    .unwrap_err();
    drop(broker);
    assert!(
        refused.contains("not in the activity allowlist"),
        "{refused}"
    );
    assert!(read_calls(&host_calls).is_empty() && read_calls(&local_calls).is_empty());
    assert!(due_check("after a refusal").is_empty());
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();

    // The shipped cycle policy admits the read; a host whose `gh` cannot
    // authenticate fails it, and that failure is reported, not hidden.
    let run = fx.cycle_run(&mandate, "brokered-review-unauthenticated");
    fx.begin_cycle(&run, Utc::now());
    let shipped = || ActivityToolDenyPolicy {
        activity: "resident_cycle".into(),
        disallow_list: fx.shipped_cycle_policy(&run).disallow_list.unwrap(),
    };
    let broker = host_broker(&fx, &mandate, &run, &host_path, None, Some(shipped()));
    let failed = cycle_attention(&fx, &run, &broker, &local_path);
    drop(broker);
    assert_source_unavailable(&failed, &review, "gh auth login");
    assert!(
        !read_calls(&host_calls).is_empty(),
        "the broker ran the read"
    );
    assert!(read_calls(&local_calls).is_empty(), "no local `gh` ran");
    std::fs::write(&host_calls, "").unwrap();
    assert!(due_check("after a failed read").is_empty());

    // With the host's credential the broker answers, and the cycle sees the
    // stall without running a `gh` of its own or holding the credential.
    let broker = host_broker(
        &fx,
        &mandate,
        &run,
        &host_path,
        Some(HOST_TOKEN),
        Some(shipped()),
    );
    let read = cycle_attention(&fx, &run, &broker, &local_path);
    drop(broker);
    assert_eq!(read["degraded"], json!([]), "{read}");
    let items = read["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{read}");
    assert_eq!(items[0]["kind"], "review_delivery_stalled");
    assert_eq!(items[0]["refs"]["pr_number"], PR);
    assert_eq!(items[0]["detail"]["blocker"], "failed_checks");
    assert_eq!(items[0]["detail"]["head_sha"], head);
    let host_log = read_calls(&host_calls);
    // The attention read itself runs on the host, which reads the forge
    // from the workspace's checkout.
    assert!(
        host_log.contains("api graphql"),
        "the broker read the workspace's repository: {host_log}"
    );
    assert!(
        host_log.contains("api repos/acme/orbit/activity"),
        "{host_log}"
    );
    assert!(read_calls(&local_calls).is_empty(), "no local `gh` ran");
    assert!(!read.to_string().contains(HOST_TOKEN));
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();

    // The read filled the cache the due check reads, which still calls
    // nothing.
    std::fs::write(&host_calls, "").unwrap();
    let cached = due_check("after the brokered read");
    assert_eq!(cached.len(), 1, "{cached:?}");
    assert_eq!(cached[0].refs["pr_number"], PR);
    assert_eq!(cached[0].detail["blocker"], "failed_checks");
}

#[test]
fn stalled_broker_read_preserves_other_attention() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::brokered_review_attention::stalled_broker_read_preserves_other_attention",
    ) {
        return;
    }
    let fx = fixture();
    git_in(
        &fx.repo,
        &["remote", "add", "origin", "git@github.com:acme/orbit.git"],
    );
    let bin = fx._root.path().join("slow-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, "#!/bin/sh\nexec sleep 30\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = path_with(&bin);
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["dispatch"]);
    let review = fx.add_task(TaskAddParams {
        title: "Stalled review".into(),
        description: "Review task".into(),
        acceptance_criteria: vec!["Observe the review".into()],
        status: Some(TaskStatus::Review),
        external_refs: vec![orbit_types::task::ExternalRef::github_pr(PR).unwrap()],
        ..Default::default()
    });
    let run = fx.cycle_run(&mandate, "brokered-review-slow");
    fx.begin_cycle(&run, Utc::now());
    let KeyedJobRunAdmission::Admitted(failed) = fx
        .jobs
        .insert_automation_job_run(
            "delivery_pipeline",
            json!({"task_ids": [watched]}),
            "failed-slow-review",
        )
        .unwrap()
    else {
        panic!("fresh run");
    };
    fx.stop_run(&failed.run_id, JobRunState::Failed);
    let policy = ActivityToolDenyPolicy {
        activity: "resident_cycle".into(),
        disallow_list: fx.shipped_cycle_policy(&run).disallow_list.unwrap(),
    };
    let broker = host_broker(&fx, &mandate, &run, &path, Some(HOST_TOKEN), Some(policy));
    let started = std::time::Instant::now();
    let response = cycle_attention_with_input(
        &fx,
        &run,
        &broker,
        &path,
        json!({"kind": ["review_delivery_stalled", "run_failed"]}),
    );
    let elapsed = started.elapsed();
    drop(broker);
    assert!(
        elapsed < std::time::Duration::from_secs(12),
        "{elapsed:?}: {response}"
    );
    assert!(
        response["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["kind"] == "review_delivery_stalled"
                && entry["code"] == "source_unavailable"
                && entry["message"].as_str().unwrap().contains(&review)),
        "{response}"
    );
    assert!(
        response["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "run_failed"),
        "{response}"
    );
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_broker_queue_fails_the_forwarded_attention_read_within_its_bound() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::brokered_review_attention::a_full_broker_queue_fails_the_forwarded_attention_read_within_its_bound",
    ) {
        return;
    }
    use std::os::fd::AsRawFd;
    use std::os::unix::net::{UnixListener, UnixStream};
    let fx = fixture();
    git_in(
        &fx.repo,
        &["remote", "add", "origin", "git@github.com:acme/orbit.git"],
    );
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["dispatch"]);
    let _review = fx.add_task(TaskAddParams {
        title: "Stalled review".into(),
        description: "Review task".into(),
        acceptance_criteria: vec!["Observe the review".into()],
        status: Some(TaskStatus::Review),
        external_refs: vec![orbit_types::task::ExternalRef::github_pr(PR).unwrap()],
        ..Default::default()
    });
    let run = fx.cycle_run(&mandate, "brokered-review-full-queue");
    fx.begin_cycle(&run, Utc::now());
    let KeyedJobRunAdmission::Admitted(failed) = fx
        .jobs
        .insert_automation_job_run(
            "delivery_pipeline",
            json!({"task_ids": [watched]}),
            "failed-full-queue",
        )
        .unwrap()
    else {
        panic!("fresh run");
    };
    fx.stop_run(&failed.run_id, JobRunState::Failed);
    let dir = tempfile::Builder::new()
        .prefix("orbit-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("broker.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    // SAFETY: listener owns a live socket; zero backlog admits one queued peer on Linux.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    let _queued = UnixStream::connect(&socket).unwrap();
    let started = std::time::Instant::now();
    // The whole attention read is forwarded, and a broker whose queue stays
    // full never accepts it: the call fails within its connect bound and
    // names the unavailable broker. Nothing was sent, so nothing ran.
    let error = try_cycle_attention_at_socket(
        &fx,
        &run,
        &socket,
        &path_with(&fx.repo),
        json!({"kind": ["review_delivery_stalled", "run_failed"]}),
    )
    .expect_err("a broker that never accepts fails the forwarded read");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(12),
        "{error}"
    );
    assert!(
        error.contains("plugin_broker_unavailable") && error.contains("connect to plugin broker"),
        "{error}"
    );
    assert!(!error.contains("outcome unknown"), "{error}");
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
}

/// A second registered workspace, its checkout a repository whose `origin` is
/// not on github.com.
fn add_covered_workspace(fx: &mut Fixture) -> (String, Run, tempfile::TempDir) {
    let (other_id, other, root) = super::drain_status_read::add_host_workspace(fx);
    let other_repo = other.base().paths().repo_root.clone();
    use orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget;
    let catalog = CoveredWorkspaces {
        targets: vec![
            FederatedWorkspaceTarget {
                workspace_id: fx.runtime.base().workspace_id().unwrap(),
                name: fx.runtime.base().workspace_label(),
                repo_root: fx.repo.clone(),
            },
            FederatedWorkspaceTarget {
                workspace_id: other_id.clone(),
                name: "other".into(),
                repo_root: other_repo.clone(),
            },
        ],
        runtimes: vec![fx.runtime.clone(), other.clone()],
    };
    fx.runtime = orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), Arc::new(catalog));
    git_in(&other_repo, &["init"]);
    git_in(
        &other_repo,
        &[
            "remote",
            "add",
            "origin",
            "git@enterprise.example:target/repo.git",
        ],
    );
    (other_id, other, root)
}

/// A granted mandate covering the home workspace and `other_id`.
fn cover_both(fx: &Fixture, other_id: &str) -> String {
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    let home = fx.runtime.base().workspace_id().unwrap();
    let body = json!({"schema":"resident.mandate/v1", "goal":"Observe both",
        "exit_criteria":["Done"],
        "workspaces":[home, other_id], "watch":{"tasks":[watched],"tags":[]}, "crew":"sol",
        "cadence":{"floor_minutes":10,"heartbeat_minutes":120}});
    fx.update_task(
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
    );
    fx.operator_call(
        "orbit.resident.grant",
        json!({"task_id":mandate,"add":["recover"],"workspaces":[home,other_id]}),
    );
    mandate
}

#[test]
fn brokered_review_is_bound_to_the_selected_workspace() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::brokered_review_attention::brokered_review_is_bound_to_the_selected_workspace",
    ) {
        return;
    }
    let mut fx = fixture();
    git_in(
        &fx.repo,
        &["remote", "add", "origin", "git@github.com:home/repo.git"],
    );
    let (other_id, other, _root) = add_covered_workspace(&mut fx);
    let other_repo = other.base().paths().repo_root.clone();
    let review = task::add_task(
        &other,
        TaskAddParams {
            title: "Target review".into(),
            description: "Review in the other workspace".into(),
            acceptance_criteria: vec!["Observe its own PR".into()],
            status: Some(TaskStatus::Review),
            external_refs: vec![orbit_types::task::ExternalRef::github_pr(PR).unwrap()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    fx.add_task(TaskAddParams {
        title: "Home review with same number".into(),
        status: Some(TaskStatus::Review),
        external_refs: vec![orbit_types::task::ExternalRef::github_pr(PR).unwrap()],
        ..Default::default()
    });
    let mandate = cover_both(&fx, &other_id);
    let run = fx.cycle_run(&mandate, "cross-workspace-review");
    fx.begin_cycle(&run, Utc::now());
    let state = fx._root.path().join("cross-state");
    std::fs::create_dir_all(&state).unwrap();
    let bin = fx._root.path().join("cross-bin");
    fake_gh(&bin, &state, "calls");
    let path = path_with(&bin);
    let wrong = json!({"data":{"repository":{
        "nameWithOwner":"home/repo", "pullRequest":{"state":"CLOSED"}
    }}});
    std::fs::write(state.join("pull.json"), wrong.to_string()).unwrap();
    let policy = ActivityToolDenyPolicy {
        activity: "resident_cycle".into(),
        disallow_list: fx.shipped_cycle_policy(&run).disallow_list.unwrap(),
    };
    let broker = host_broker(&fx, &mandate, &run, &path, Some(HOST_TOKEN), Some(policy));
    let input = json!({"kind":"review_delivery_stalled", "workspace":other_id});
    let response = cycle_attention_with_input(&fx, &run, &broker, &path, input.clone());
    assert_source_unavailable(&response, &review, "Cannot identify");
    assert!(read_calls(&state.join("calls")).is_empty());
    git_in(
        &other_repo,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:target/repo.git",
        ],
    );
    let response = cycle_attention_with_input(&fx, &run, &broker, &path, input);
    assert_source_unavailable(&response, &review, "repository mismatch");
    let calls = read_calls(&state.join("calls"));
    assert!(
        calls.contains("owner=target") && calls.contains("--hostname github.com"),
        "{calls}"
    );
    // A second read must reach the broker again; a cached closed reply would
    // otherwise silently clear the review condition.
    let response = cycle_attention_with_input(
        &fx,
        &run,
        &broker,
        &path,
        json!({"kind":"review_delivery_stalled", "workspace":other_id}),
    );
    assert_source_unavailable(&response, &review, "repository mismatch");
    assert_eq!(read_calls(&state.join("calls")).lines().count(), 2);
    let cached = orbit_core::app::attention::ResidentDueAttention(&fx.runtime)
        .query(
            json!({"kind":["review_delivery_stalled"],"workspace":other_id}),
            &BTreeSet::from([other_id]),
        )
        .unwrap();
    assert!(cached.items.is_empty());
    drop(broker);
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
}

/// One `gh run list --json` entry of `repository` on `main`.
fn ci_run(repository: &str, id: u64, workflow: u64, head: &str, conclusion: &str) -> Value {
    let at = Utc::now().to_rfc3339();
    let status = if conclusion.is_empty() {
        "in_progress"
    } else {
        "completed"
    };
    json!({
        "databaseId": id,
        "number": id,
        "workflowDatabaseId": workflow,
        "workflowName": format!("workflow-{workflow}"),
        "displayTitle": "CI",
        "status": status,
        "conclusion": conclusion,
        "event": "push",
        "headBranch": "main",
        "headSha": head,
        "createdAt": at,
        "startedAt": at,
        "updatedAt": at,
        "url": format!("https://github.com/{repository}/actions/runs/{id}"),
    })
}

#[test]
fn a_brokered_ci_read_names_the_covered_workspaces_repository() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::brokered_review_attention::a_brokered_ci_read_names_the_covered_workspaces_repository",
    ) {
        return;
    }
    let mut fx = fixture();
    git_in(
        &fx.repo,
        &["remote", "add", "origin", "git@github.com:home/repo.git"],
    );
    let (other_id, other, _root) = add_covered_workspace(&mut fx);
    let other_repo = other.base().paths().repo_root.clone();
    git_in(&other_repo, &["commit", "--allow-empty", "-m", "base"]);
    let head = git_in(&other_repo, &["rev-parse", "HEAD"]);
    git_in(
        &other_repo,
        &["update-ref", "refs/remotes/origin/main", &head],
    );
    let mandate = cover_both(&fx, &other_id);
    let run = fx.cycle_run(&mandate, "cross-workspace-ci");
    fx.begin_cycle(&run, Utc::now());

    // The host's `gh` answers for the named repository only; a read that names
    // none gets the run's own, as inferred from its checkout.
    let state = fx._root.path().join("ci-state");
    let (host_bin, local_bin) = (
        fx._root.path().join("ci-host-bin"),
        fx._root.path().join("ci-local-bin"),
    );
    std::fs::create_dir_all(&state).unwrap();
    for (bin, log) in [(&host_bin, "host-calls"), (&local_bin, "local-calls")] {
        std::fs::create_dir_all(bin).unwrap();
        let script = format!(
            "#!/bin/sh\nstate='{state}'\nprintf '%s\\n' \"$*\" >> \"$state/{log}\"\n\
             [ \"${{GH_TOKEN:-}}\" = '{HOST_TOKEN}' ] || exit 4\n\
             case \"$1 ${{2:-}}\" in\n  \"auth status\") exit 0 ;;\n  \"run list\") ;;\n  \
             *) exit 2 ;;\nesac\n\
             case \"$*\" in\n  \
             *'--repo github.com/target/repo'*'--limit'*) ;;\n  \
             *) cat \"$state/own.json\"; exit 0 ;;\nesac\n\
             case \"$*\" in\n  *'--workflow 7'*) cat \"$state/history.json\" ;;\n  \
             *) cat \"$state/listing.json\" ;;\nesac\n",
            state = state.display(),
        );
        let gh = bin.join("gh");
        std::fs::write(&gh, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let write = |name: &str, runs: Vec<Value>| {
        std::fs::write(state.join(name), Value::Array(runs).to_string()).unwrap();
    };
    write(
        "own.json",
        vec![ci_run("home/repo", 900, 9, &head, "failure")],
    );
    // A full branch page leaves workflow 7, pending on the head, without its
    // latest completed run: only its history read holds the failure.
    let mut listing = vec![ci_run("target/repo", 200, 7, &head, "")];
    listing.extend((1..100).map(|id| ci_run("target/repo", 200 + id, 8, &head, "success")));
    write(
        "history.json",
        vec![ci_run("target/repo", 100, 7, &"b".repeat(40), "failure")],
    );
    let policy = ActivityToolDenyPolicy {
        activity: "resident_cycle".into(),
        disallow_list: fx.shipped_cycle_policy(&run).disallow_list.unwrap(),
    };
    let broker = host_broker(
        &fx,
        &mandate,
        &run,
        &path_with(&host_bin),
        Some(HOST_TOKEN),
        Some(policy),
    );
    let local_path = path_with(&local_bin);
    let read = || {
        cycle_attention_with_input(
            &fx,
            &run,
            &broker,
            &local_path,
            json!({"kind": "ci_red", "workspace": other_id}),
        )
    };
    let unavailable = |response: &Value, reason: &str| {
        assert_eq!(response["items"], json!([]), "{response}");
        let degraded = response["degraded"].as_array().unwrap();
        assert_eq!(degraded.len(), 1, "{response}");
        assert_eq!(degraded[0]["kind"], "ci_red", "{response}");
        assert_eq!(degraded[0]["code"], "source_unavailable", "{response}");
        assert!(
            degraded[0]["message"].as_str().unwrap().contains(reason),
            "{response}"
        );
    };
    let host_calls = state.join("host-calls");

    // No github.com repository to name: nothing is asked of the broker.
    unavailable(&read(), "Cannot identify");
    assert!(read_calls(&host_calls).is_empty());
    git_in(
        &other_repo,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:target/repo.git",
        ],
    );

    // An answer holding another repository's runs is refused.
    write(
        "listing.json",
        vec![ci_run("home/repo", 900, 9, &head, "failure")],
    );
    unavailable(&read(), "repository mismatch");
    std::fs::write(&host_calls, "").unwrap();

    write("listing.json", listing);
    let response = read();
    assert_eq!(response["degraded"], json!([]), "{response}");
    let items = response["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{response}");
    assert_eq!(items[0]["kind"], "ci_red", "{response}");
    assert_eq!(items[0]["refs"]["run_id"], "100", "{response}");
    let calls = read_calls(&host_calls);
    let lists = calls
        .lines()
        .filter(|call| call.starts_with("run list"))
        .collect::<Vec<_>>();
    assert_eq!(lists.len(), 2, "{calls}");
    assert!(
        lists
            .iter()
            .all(|call| call.contains("--repo github.com/target/repo")),
        "{calls}"
    );
    assert!(lists[1].contains("--workflow 7"), "{calls}");
    assert!(read_calls(&state.join("local-calls")).is_empty());
    drop(broker);
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
}
