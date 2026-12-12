//! A sandboxed resident cycle holds no forge credentials, so its direct
//! `orbit.attention` read of `review_delivery_stalled` reaches GitHub through
//! the host broker's `github.pr.delivery` read, never through a local `gh`. A
//! refused or failed broker read degrades the source instead of reporting an
//! all-clear, and the due check stays cache-only.

use orbit_core::runtime::plugin::broker::PluginBroker;
use orbit_engine::PluginBrokerHandle;
use orbit_types::workflow::ActivityToolDenyPolicy;
use std::collections::BTreeSet;
use std::path::Path;

use super::*;

/// The host account's credential: only the broker's environment holds it.
const HOST_TOKEN: &str = "ghp_hostonlyfixturecredential0000000000";

const PR: &str = "42";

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
        let env = orbit_common::Env::capture();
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
    let socket = broker.socket_path().to_str().unwrap().to_string();
    let vars = [
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_RUN_ID", Some(run)),
        ("ORBIT_PLUGIN_BROKER", Some(socket.as_str())),
        ("PATH", Some(local_path)),
        ("GH_TOKEN", None),
        ("GITHUB_TOKEN", None),
    ];
    with_env(fx, &vars, || {
        let env = orbit_common::Env::capture();
        assert!(env.var("GH_TOKEN").is_none() && env.var("GITHUB_TOKEN").is_none());
        call(&fx.runtime, "orbit.attention", input, McpCapability::Agent).unwrap()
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
    std::fs::write(
        state.join("pull.json"),
        super::would_wake::failed_review_pull(&head, &idle).to_string(),
    )
    .unwrap();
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
    let covered = BTreeSet::from([fx.runtime.workspace_id().unwrap()]);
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

    // A broker whose run may not call the read refuses it: the source
    // degrades, nothing is cached and no `gh` runs on either side.
    let run = fx.cycle_run(&mandate, "brokered-review-refused");
    fx.begin_cycle(&run, Utc::now());
    let broker = host_broker(&fx, &mandate, &run, &host_path, Some(HOST_TOKEN), None);
    let refused = cycle_attention(&fx, &run, &broker, &local_path);
    drop(broker);
    assert_source_unavailable(&refused, &review, "not in the activity allowlist");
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
    assert!(
        host_log.contains("api graphql") && host_log.contains("owner=acme"),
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
