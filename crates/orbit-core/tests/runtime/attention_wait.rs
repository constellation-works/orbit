//! A shell may wait on attention only through a grant a capability-holding
//! session minted, and only for the workspaces that session read.

use orbit_common::OrbitError;
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::attention::AttentionWaitStatus;
use orbit_core::app::attention::wait_with_grant as wait_with_core;
use orbit_core::app::attention::wait_with_workspace_timeout_for_test;
use orbit_core::composition::core_for_command;
use orbit_core::runtime::Run;
use orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::attention_host_fleet::{Gate, HostFleet, StalledWorkspace, setup_flagged_home};

const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

/// The read deadline of the stalled-workspace rows. It sits far above a granted
/// read's worst case, so a granted read answers inside it even when its open is
/// slow; the stalled read is held at its gate, so it still reaches the deadline.
const STALLED_READ_DEADLINE: Duration = Duration::from_secs(2);

/// A host whose `stalled` workspace holds its read at a gate, with a grant
/// minted over `granted` while the gate is open.
struct StalledGrant {
    _root: tempfile::TempDir,
    runtime: Run,
    gate: Gate,
    token: String,
    cursor: String,
}

impl StalledGrant {
    fn new(names: &[&str], stalled: &str, granted: &[&str]) -> Self {
        let (root, home) = setup_flagged_home();
        let gate = Gate::default();
        set_released(&gate, true);
        let catalog = Arc::new(HostFleet {
            targets: names
                .iter()
                .map(|name| FederatedWorkspaceTarget {
                    workspace_id: format!("ws_{name}"),
                    name: (*name).into(),
                    repo_root: root.path().join("repo"),
                })
                .collect(),
            runtime: home.clone(),
            cost_ms: AtomicU64::new(0),
            stalled: Some(StalledWorkspace {
                selector: format!("ws_{stalled}"),
                gate: Arc::clone(&gate),
            }),
            stalled_doctor: None,
            fail_selector: None,
            opens: AtomicU64::new(0),
        });
        let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog);
        let workspaces: Vec<String> = granted.iter().map(|name| format!("ws_{name}")).collect();
        let minted = attention(
            &runtime,
            json!({"wait_grant": true, "workspace": workspaces}),
            session(&[McpCapability::Agent]),
        )
        .unwrap();
        Self {
            _root: root,
            runtime,
            gate,
            token: minted["wait_grant"]["token"].as_str().unwrap().to_owned(),
            cursor: minted["cursor"]["next"].as_str().unwrap().to_owned(),
        }
    }

    /// One wait over `input`, with the stalled read held for its whole length.
    fn wait(
        &self,
        input: Value,
    ) -> Result<orbit_core::app::attention::AttentionWaitOutcome, OrbitError> {
        set_released(&self.gate, false);
        let outcome = wait_with_workspace_timeout_for_test(
            &core_for_command(self.runtime.clone()),
            &self.token,
            input,
            "1s",
            STALLED_READ_DEADLINE,
        );
        set_released(&self.gate, true);
        outcome
    }
}

fn session(capabilities: &[McpCapability]) -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: capabilities.iter().copied().collect(),
        ..Default::default()
    }
}

fn attention(
    runtime: &Run,
    input: Value,
    session: ToolSessionContext,
) -> Result<Value, OrbitError> {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        "orbit.attention",
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        session,
    )
    .map(|outcome| outcome.value)
}

/// A shell wait for `token`, run the way the command line runs it.
pub(crate) fn wait_with_grant(
    runtime: &Run,
    token: &str,
    input: Value,
    timeout: &str,
    interval: Option<&str>,
) -> Result<orbit_core::app::attention::AttentionWaitOutcome, OrbitError> {
    wait_with_core(
        &core_for_command(runtime.clone()),
        token,
        input,
        timeout,
        interval,
    )
}

fn runtime() -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    (root, runtime)
}

fn is_denied(result: Result<impl std::fmt::Debug, OrbitError>) -> bool {
    matches!(result, Err(OrbitError::CapabilityDenied(_)))
}

fn shell_without_a_session_grant_is_refused() {
    let (_root, runtime) = runtime();
    let since = "atc1.unused";
    let input = || json!({"since": since});
    assert!(is_denied(wait_with_grant(
        &runtime,
        "",
        input(),
        "1s",
        None
    )));
    assert!(is_denied(wait_with_grant(
        &runtime,
        "oatw_00",
        input(),
        "1s",
        None
    )));
    assert!(is_denied(wait_with_grant(
        &runtime,
        &format!("oatw_{}", "0".repeat(64)),
        input(),
        "1s",
        None
    )));
    // A caller that asserts no capability cannot mint one for itself.
    assert!(
        attention(
            &runtime,
            json!({"wait_grant": true}),
            ToolSessionContext::default()
        )
        .is_err()
    );
}

fn add_open_friction(runtime: &Run) {
    orbit_core::runtime::stored::friction::store_for(runtime.stored())
        .unwrap()
        .add(orbit_store::contract::FrictionAddParams {
            actor: None,
            model: "test".into(),
            title: Some("Wait delta".into()),
            body: "Appears after the cursor.".into(),
            tags: vec!["other".into()],
            status: orbit_types::record::FrictionStatus::Open,
            during_task: None,
            applicable_workspace_ids: Vec::new(),
            created_at: chrono::Utc::now(),
        })
        .unwrap();
}

fn minted_grant_waits_for_a_delta_and_stays_inside_its_scope() {
    let (_root, runtime) = runtime();
    let minted = attention(
        &runtime,
        json!({"wait_grant": true}),
        session(&[McpCapability::Agent]),
    )
    .unwrap();
    let token = minted["wait_grant"]["token"].as_str().unwrap().to_owned();
    assert!(
        minted["filters"].get("wait_grant").is_none(),
        "the grant is not echoed as a filter"
    );
    let cursor = minted["cursor"]["next"].as_str().unwrap().to_owned();

    // Nothing changed: the wait times out, and says what it could not read.
    let outcome = wait_with_grant(&runtime, &token, json!({"since": cursor}), "1s", None).unwrap();
    assert_eq!(outcome.status, AttentionWaitStatus::TimedOut);
    let response = outcome.response.unwrap();
    assert!(
        response["degraded"]
            .as_array()
            .is_some_and(|degraded| !degraded.is_empty()),
        "an agent-capability read still reports the kinds it cannot read: {response}"
    );
    let cursor = response["cursor"]["next"].as_str().unwrap().to_owned();

    // A new open friction record is a delta.
    add_open_friction(&runtime);
    let outcome = wait_with_grant(&runtime, &token, json!({"since": cursor}), "30s", None).unwrap();
    assert_eq!(outcome.status, AttentionWaitStatus::Changed);
    assert_eq!(
        outcome.response.unwrap()["items"][0]["kind"],
        "friction_untriaged"
    );

    // The grant covers what was read, and nothing wider.
    for widening in [
        json!({"since": "x", "all": true}),
        json!({"since": "x", "host": "elsewhere"}),
        json!({"since": "x", "workspace": "not-granted"}),
        json!({"since": "x", "wait_grant": true}),
    ] {
        assert!(
            is_denied(wait_with_grant(
                &runtime,
                &token,
                widening.clone(),
                "1s",
                None
            )),
            "{widening} must be refused"
        );
    }
}

fn grant_dir_of(runtime: &Run) -> std::path::PathBuf {
    runtime.base().global_root().join("attention-wait-grants")
}

fn grant_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_str().is_some_and(|name| {
                    name.len() == 69 && name.ends_with(".json") && !name.starts_with('.')
                })
            })
        })
        .collect();
    files.sort();
    files
}

/// A mint's prune must never remove another mint's in-flight staging file:
/// the atomic store stages the record in a sibling temp name in this same
/// directory, and an unlink between staging and hard_link fails that mint
/// (ORB-25420).
fn prune_leaves_another_mints_staging_file_alone() {
    let (_root, runtime) = runtime();
    let dir = grant_dir_of(&runtime);
    std::fs::create_dir_all(&dir).unwrap();
    // Another mint's staging file: the atomic store's temp name for a grant
    // target, with only part of the record written so far.
    let staging = dir.join(format!(
        ".{}.json.{}.{}.tmp",
        "a".repeat(64),
        1_700_000_000_000_000_000u128,
        0
    ));
    std::fs::write(&staging, "{\"workspace_ids\": [\"un").unwrap();
    // An unparseable grant-named file: a newer binary's record shape, never
    // this binary's expired grant.
    let foreign = dir.join(format!("{}.json", "b".repeat(64)));
    std::fs::write(&foreign, "not a grant record").unwrap();

    for _ in 0..2 {
        let minted = attention(
            &runtime,
            json!({"wait_grant": true}),
            session(&[McpCapability::Agent]),
        )
        .unwrap();
        assert!(
            minted["wait_grant"]["token"].as_str().is_some(),
            "a mint that prunes over another mint's staging file still mints"
        );
    }

    assert_eq!(
        std::fs::read_to_string(&staging).unwrap(),
        "{\"workspace_ids\": [\"un",
        "a prune during another mint's staging write must never remove that file"
    );
    assert!(
        foreign.exists(),
        "an unparseable grant-named file must survive a mint's prune"
    );
}

/// A stray entry whose 64th byte falls inside a multibyte character is not a
/// grant record. Slicing its name at byte 64 panics there, and that panic would
/// fail every mint until the entry was removed by hand.
fn mint_ignores_a_multibyte_stray_filename() {
    let (_root, runtime) = runtime();
    let dir = grant_dir_of(&runtime);
    std::fs::create_dir_all(&dir).unwrap();
    // 63 ASCII bytes, then `é` (bytes 63 and 64), then `.jsn`: 69 bytes in all,
    // with byte 64 inside `é`.
    let stray = dir.join(format!("{}é.jsn", "a".repeat(63)));
    assert_eq!(stray.file_name().unwrap().len(), 69);
    std::fs::write(&stray, "not a grant record").unwrap();

    let minted = attention(
        &runtime,
        json!({"wait_grant": true}),
        session(&[McpCapability::Agent]),
    )
    .unwrap();
    assert!(
        minted["wait_grant"]["token"].as_str().is_some(),
        "a mint over a multibyte stray filename still mints"
    );
    assert_eq!(
        std::fs::read_to_string(&stray).unwrap(),
        "not a grant record",
        "a non-grant entry must survive a mint's prune untouched"
    );
}

/// Expired grant records are still pruned on mint, and the expired token is
/// still refused with capability_denied on redeem.
fn expired_grants_are_still_pruned_and_refused() {
    let (_root, runtime) = runtime();
    let minted = attention(
        &runtime,
        json!({"wait_grant": true}),
        session(&[McpCapability::Agent]),
    )
    .unwrap();
    let token = minted["wait_grant"]["token"].as_str().unwrap().to_owned();
    let dir = grant_dir_of(&runtime);
    assert_eq!(grant_files(&dir).len(), 1);
    let grant_file = grant_files(&dir).pop().unwrap();

    // Age the grant past its expiry.
    let mut record: Value =
        serde_json::from_str(&std::fs::read_to_string(&grant_file).unwrap()).unwrap();
    record["expires_at"] = Value::String(
        (chrono::Utc::now() - chrono::Duration::hours(1))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    );
    std::fs::write(&grant_file, serde_json::to_string(&record).unwrap()).unwrap();

    // The next mint prunes the expired record and still mints.
    let minted = attention(
        &runtime,
        json!({"wait_grant": true}),
        session(&[McpCapability::Agent]),
    )
    .unwrap();
    let fresh_token = minted["wait_grant"]["token"].as_str().unwrap().to_owned();
    let cursor = minted["cursor"]["next"].as_str().unwrap().to_owned();
    assert!(
        !grant_file.exists(),
        "an expired grant record is pruned on mint"
    );
    assert!(
        is_denied(wait_with_grant(
            &runtime,
            &token,
            json!({"since": "atc1.unused"}),
            "1s",
            None
        )),
        "an expired token is refused with capability_denied"
    );

    // The fresh grant still redeems: it times out, it is not denied.
    let outcome =
        wait_with_grant(&runtime, &fresh_token, json!({"since": cursor}), "1s", None).unwrap();
    assert_eq!(outcome.status, AttentionWaitStatus::TimedOut);
}

/// Concurrent mints race each mint's prune against the others' staging
/// writes; every mint must still succeed with a distinct grant.
fn concurrent_mints_all_succeed() {
    let (_root, runtime) = runtime();
    let barrier = std::sync::Barrier::new(4);
    let tokens = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    attention(
                        &runtime,
                        json!({"wait_grant": true}),
                        session(&[McpCapability::Agent]),
                    )
                    .unwrap()["wait_grant"]["token"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut sorted = tokens.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        tokens.len(),
        "concurrent mints must mint distinct grants: {tokens:?}"
    );
    assert_eq!(
        grant_files(&grant_dir_of(&runtime)).len(),
        tokens.len(),
        "every concurrent mint leaves its grant record behind"
    );
    // One of the grants redeems, so the concurrent mints are usable.
    let cursor = attention(
        &runtime,
        json!({"wait_grant": true}),
        session(&[McpCapability::Agent]),
    )
    .unwrap()["cursor"]["next"]
        .as_str()
        .unwrap()
        .to_owned();
    let outcome =
        wait_with_grant(&runtime, &tokens[0], json!({"since": cursor}), "1s", None).unwrap();
    assert_eq!(outcome.status, AttentionWaitStatus::TimedOut);
}

fn set_released(gate: &Gate, released: bool) {
    *gate.0.lock().unwrap() = released;
    gate.1.notify_all();
}

/// A poll whose workspace read times out before any source answers read
/// nothing outside the grant: the wait retries it to its own deadline instead
/// of ending with `capability_denied` (ORB-41020).
fn a_timed_out_workspace_read_is_retried_not_denied() {
    let (root, home) = setup_flagged_home();
    let target = |name: &str| FederatedWorkspaceTarget {
        workspace_id: format!("ws_{name}"),
        name: name.into(),
        repo_root: root.path().join("repo"),
    };
    let gate = Gate::default();
    set_released(&gate, true);
    let catalog = Arc::new(HostFleet {
        targets: vec![target("stalled"), target("ungranted")],
        runtime: home.clone(),
        cost_ms: AtomicU64::new(0),
        stalled: Some(StalledWorkspace {
            selector: "ws_stalled".into(),
            gate: Arc::clone(&gate),
        }),
        stalled_doctor: None,
        fail_selector: None,
        opens: AtomicU64::new(0),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog);
    let minted = attention(
        &runtime,
        json!({"wait_grant": true, "workspace": ["ws_stalled"]}),
        session(&[McpCapability::Agent]),
    )
    .unwrap();
    let token = minted["wait_grant"]["token"].as_str().unwrap().to_owned();
    let cursor = minted["cursor"]["next"].as_str().unwrap().to_owned();

    set_released(&gate, false);
    let outcome = wait_with_workspace_timeout_for_test(
        &core_for_command(runtime.clone()),
        &token,
        json!({"since": cursor, "workspace": ["ws_stalled"]}),
        "1s",
        Duration::from_millis(100),
    );
    set_released(&gate, true);
    let outcome = outcome.expect("a timed-out read must not be refused");
    assert_eq!(outcome.status, AttentionWaitStatus::Unreadable);
    assert!(
        outcome.waited_seconds >= 1,
        "the wait must poll until its own deadline: {outcome:?}"
    );
    assert!(
        outcome
            .error
            .as_deref()
            .is_some_and(|error| error.contains("did not complete")),
        "{outcome:?}"
    );

    // With no selector the read spans a workspace the grant does not name.
    assert!(is_denied(wait_with_grant(
        &runtime,
        &token,
        json!({"since": cursor}),
        "1s",
        None
    )));
}

/// An omitted-selector wait reads the whole host. The granted workspace
/// answers while the ungranted one stalls past the read timeout, so the
/// stalled workspace is named only in `degraded`: the wait must refuse that
/// poll, not return it (ORB-41029).
fn a_stalled_ungranted_workspace_beside_a_granted_answer_is_denied() {
    let grant = StalledGrant::new(&["granted", "ungranted"], "ungranted", &["granted"]);
    let outcome = grant.wait(json!({"since": grant.cursor}));
    assert!(
        matches!(&outcome, Err(OrbitError::CapabilityDenied(_))),
        "a stalled workspace outside the grant must be refused: {outcome:?}"
    );
}

/// A granted workspace that stalls beside a granted one that answers is a
/// timed-out read the wait keeps polling, not a refusal (ORB-41029). The granted
/// read answers, and the stalled one is named only in `degraded`.
fn a_stalled_granted_workspace_beside_a_granted_answer_is_not_denied() {
    let grant = StalledGrant::new(&["granted", "slow"], "slow", &["granted", "slow"]);
    let outcome = grant
        .wait(json!({"since": grant.cursor, "workspace": ["ws_granted", "ws_slow"]}))
        .expect("a timed-out granted workspace must not be refused");
    assert_eq!(outcome.status, AttentionWaitStatus::TimedOut, "{outcome:?}");
    let response = outcome.response.expect("a timed-out poll returns its read");
    let echoed = response["filters"]["workspace"].as_array().unwrap();
    assert_eq!(
        echoed.len(),
        1,
        "only the granted workspace answered: {response}"
    );
    assert_eq!(echoed[0]["id"], "ws_granted", "{response}");
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        degraded.iter().any(|entry| {
            entry["scope"] == "workspace:ws_slow" && entry["code"] == "source_timeout"
        }),
        "the stalled workspace must be reported as source_timeout: {response}"
    );
}

/// No poll starts at or after the deadline, and `waited_seconds` includes the
/// read that ended the wait.
fn a_wait_starts_no_poll_at_its_deadline_and_times_its_last_read() {
    let (root, home) = setup_flagged_home();
    let catalog = Arc::new(HostFleet {
        targets: vec![FederatedWorkspaceTarget {
            workspace_id: "ws_granted".into(),
            name: "granted".into(),
            repo_root: root.path().join("repo"),
        }],
        runtime: home.clone(),
        cost_ms: AtomicU64::new(0),
        stalled: None,
        stalled_doctor: None,
        fail_selector: None,
        opens: AtomicU64::new(0),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog.clone());
    let minted = attention(
        &runtime,
        json!({"wait_grant": true, "workspace": ["ws_granted"]}),
        session(&[McpCapability::Agent]),
    )
    .unwrap();
    let token = minted["wait_grant"]["token"].as_str().unwrap().to_owned();
    let cursor = minted["cursor"]["next"].as_str().unwrap().to_owned();
    let input = |since: &str| json!({"since": since, "workspace": ["ws_granted"]});

    let opened = catalog.opens.load(Ordering::Relaxed);
    let outcome = wait_with_grant(&runtime, &token, input(&cursor), "1s", None).unwrap();
    assert_eq!(outcome.status, AttentionWaitStatus::TimedOut, "{outcome:?}");
    assert_eq!(
        catalog.opens.load(Ordering::Relaxed) - opened,
        1,
        "the sleep to the deadline is followed by no poll"
    );
    assert!(outcome.waited_seconds >= 1, "{outcome:?}");
    let cursor = outcome.response.unwrap()["cursor"]["next"]
        .as_str()
        .unwrap()
        .to_owned();

    add_open_friction(&runtime);
    catalog.cost_ms.store(1_100, Ordering::Relaxed);
    let outcome = wait_with_grant(&runtime, &token, input(&cursor), "30s", None).unwrap();
    assert_eq!(outcome.status, AttentionWaitStatus::Changed, "{outcome:?}");
    assert!(
        outcome.waited_seconds >= 1,
        "the read that found the change is timed: {outcome:?}"
    );
}

crate::scenario_table!(
    attention_wait,
    shell_without_a_session_grant_is_refused,
    minted_grant_waits_for_a_delta_and_stays_inside_its_scope,
    prune_leaves_another_mints_staging_file_alone,
    mint_ignores_a_multibyte_stray_filename,
    expired_grants_are_still_pruned_and_refused,
    concurrent_mints_all_succeed,
    a_timed_out_workspace_read_is_retried_not_denied,
    a_stalled_ungranted_workspace_beside_a_granted_answer_is_denied,
    a_stalled_granted_workspace_beside_a_granted_answer_is_not_denied,
    a_wait_starts_no_poll_at_its_deadline_and_times_its_last_read,
);
