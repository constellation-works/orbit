//! A claimed leaf whose implementer declared, typed, that a required check
//! needs another OS: the owner keeps the candidate, limits the task to that
//! OS and returns it to the backlog. A blocker naming this host's own OS, or
//! an OS outside the `os:` namespace, still blocks the task.

use orbit_core::app::task;
use orbit_types::task::{HostOs, TaskDecision};
use orbit_types::workflow::{
    AgentBlocker, OS_REQUIREMENT_REQUEUED_EVENT, agent_blocker_from_output,
};

use super::*;

/// The candidate branch and head the committed leaf leaves.
const BRANCH: &str = "orbit/claimed-candidate";

const HEAD: &str = "c0ffee0000000000000000000000000000000001";

const EVIDENCE: &str = "the plugin-backend regression is Linux-gated and cannot run here";

/// An OS this test host does not run.
fn foreign_os() -> HostOs {
    HostOs::ALL
        .into_iter()
        .find(|os| Some(*os) != HostOs::current())
        .expect("the namespace has more than one OS")
}

/// A claimed `sol` leaf that stopped on the implementer `blocker` its
/// envelope returned, after committing a candidate when `committed`; one
/// settle-only pass settles it. Returns the pair, drain, leaf and task.
///
/// Without a blocker that names a foreign OS, a committed candidate stopped
/// before `sync_base` settles as a base conflict, so the blocking cases
/// commit none, as a candidate failure does.
fn stopped_on(blocker: Value, committed: bool) -> (Pair, String, String, String) {
    let pair = Pair::with_crews(&[Some("sol")]);
    stopped_on_pair(pair, blocker, committed)
}

fn stopped_on_pair(pair: Pair, blocker: Value, committed: bool) -> (Pair, String, String, String) {
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    if committed {
        let mut state = orbit_core::app::run::read_run_state(pair.follower.stored(), &leaf)
            .unwrap()
            .expect("the leaf's pipeline state");
        state.pipeline["commit"] = json!({"commit_sha": HEAD});
        state.pipeline["prepare_branch"] =
            json!({"head": BRANCH, "head_sha": HEAD, "base": "main", "base_sha": "b0"});
        orbit_core::app::run::write_run_state(pair.follower.stored(), &leaf, &state).unwrap();
    }
    let blocker =
        agent_blocker_from_output(&json!({ "blocker": blocker })).expect("a well-formed blocker");
    pair.leaf_fails_with(&leaf, &blocker.step_failure_message());
    pair.pass_over(&drain, json!({"window_expired": true}));
    (pair, drain, leaf, task)
}

fn settlement_of(pair: &Pair, leaf: &str) -> Value {
    let claim_id = pair
        .admission(leaf)
        .receipt
        .and_then(|receipt| receipt.claim)
        .expect("claim")
        .claim_id;
    pair.wire
        .calls("orbit.drain.claim.settle")
        .into_iter()
        .rev()
        .find(|settle| settle["claim_id"] == claim_id.as_str())
        .map(|settle| settle["settlement"].clone())
        .expect("the leaf's settlement was delivered")
}

fn a_foreign_os_blocker_requeues_the_task_limited_to_that_os() {
    let os = foreign_os();
    let (mut pair, drain, leaf, task) = stopped_on(
        json!({
        "kind": "validation_unavailable",
        "evidence": EVIDENCE,
        "requires_os": os.as_str(),
        }),
        true,
    );
    assert_eq!(pair.owner_status(&task), "backlog");
    let shown = pair.owner_task(&task);
    assert!(
        shown["tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().any(|tag| *tag == os.tag().as_str())),
        "the task is limited to {os}: {shown}"
    );

    let release = &settlement_of(&pair, &leaf)["Release"];
    assert_eq!(release["failure"]["class"], "environment", "{release}");
    assert_eq!(
        release["failure"]["os_requirement"]["requires_os"],
        os.as_str(),
        "the OS rides typed on the release: {release}"
    );
    assert_eq!(
        release["failure"]["candidate"]["branch"], BRANCH,
        "{release}"
    );
    assert_eq!(
        release["failure"]["candidate"]["head_sha"], HEAD,
        "{release}"
    );
    let claim = pair.owner_claim_for_leaf(&leaf);
    assert_eq!(
        claim["preserved_candidate"]["candidate"]["head_sha"], HEAD,
        "the owner keeps the candidate: {claim}"
    );

    let history = task::get_task_history(pair.wire.owner.stored(), &task).unwrap();
    let entry = history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some())
        .expect("the requeue is recorded");
    assert_eq!(entry.event, OS_REQUIREMENT_REQUEUED_EVENT, "{entry:?}");
    assert_eq!(
        entry.to_status,
        Some(orbit_types::task::TaskStatus::Backlog)
    );
    assert_eq!(
        entry.decision,
        Some(TaskDecision::AgentBlocked {
            blocker: AgentBlocker {
                kind: "validation_unavailable".into(),
                evidence: EVIDENCE.into(),
                requires_os: Some(os),
            }
        }),
        "the requeue records the blocker typed"
    );
    assert!(
        history
            .iter()
            .any(|entry| entry.event == orbit_types::task::TAGS_CHANGED_EVENT),
        "the tag change is recorded: {history:?}"
    );

    let window = orbit_core::unit::distributed::pull_drain_crew_window(&pair.follower, &drain)
        .unwrap()
        .expect("a pull drain has a crew window");
    assert_eq!(window.host_suppressed, None, "the host is not at fault");
    assert!(
        window
            .excluded
            .iter()
            .all(|exclusion| exclusion.crew != "sol"),
        "nor is the crew: {:?}",
        window.excluded
    );
    let next = pair.run_drain();
    let pass = pair.pass(&next);
    assert_eq!(pass["admitted"], 0, "this host no longer takes it: {pass}");
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(os));
    let next = pair.start_drain();
    let next_leaf = pair.running_leaf(&next, 1);
    assert_eq!(pair.claimed_task(&next_leaf), task);
}

fn an_incompatible_assigned_crew_holds_the_candidate() {
    let mut pair = Pair::with_crews(&[Some("sol")]);
    let current = HostOs::current().expect("supported test host");
    let executor = ExecutorDef {
        name: "codex".into(),
        executor_type: ExecutorType::DirectAgent,
        command: Some("codex".into()),
        args: Vec::new(),
        inspection_args: None,
        image_input: None,
        stdout_format: None,
        model_pair_override: None,
        model_flag: None,
        timeout_seconds: None,
        auth_probe: None,
        env: Default::default(),
        sandbox: None,
        allow_fallback: false,
        host_os: Some(BTreeSet::from([current])),
        created_at: None,
        updated_at: None,
    };
    pair.wire
        .owner
        .stored()
        .upsert_executor_def(&executor)
        .unwrap();
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(current));
    let os = foreign_os();
    let (pair, _, leaf, task) = stopped_on_pair(
        pair,
        json!({
            "kind": "validation_unavailable", "evidence": EVIDENCE, "requires_os": os.as_str()
        }),
        true,
    );
    assert_eq!(pair.owner_status(&task), "blocked");
    let shown = pair.owner_task(&task);
    assert_eq!(shown["crew"], "sol");
    assert!(
        !shown["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tag| tag == &os.tag())
    );
    let claim = pair.owner_claim_for_leaf(&leaf);
    assert_eq!(claim["claim"]["phase"], "failed", "{claim}");
    assert_eq!(claim["preserved_candidate"]["candidate"]["head_sha"], HEAD);
    let history = task::get_task_history(pair.wire.owner.stored(), &task).unwrap();
    assert!(
        history.iter().any(|entry| entry
            .note
            .as_deref()
            .is_some_and(|note| note.contains("sol") && note.contains(os.as_str()))),
        "{history:?}"
    );
}

fn conflicting_os_tags_hold_and_suppress_the_host() {
    let pair = Pair::with_crews(&[Some("sol"), Some("sol")]);
    let current = HostOs::current().expect("supported test host");
    let tag = current.tag();
    let task_id = pair.tasks[0].clone();
    task::update_task_as_human(
        &pair.wire.owner,
        &task_id,
        orbit_core::app::task::TaskUpdateParams {
            tags: Some(vec![tag.clone()]),
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
    let os = foreign_os();
    let (pair, drain, leaf, task) = stopped_on_pair(
        pair,
        json!({
            "kind": "validation_unavailable", "evidence": EVIDENCE, "requires_os": os.as_str()
        }),
        true,
    );
    assert_eq!(task, task_id);
    assert_eq!(pair.owner_status(&task), "blocked");
    let shown = pair.owner_task(&task);
    assert_eq!(shown["tags"], json!([tag]));
    let comments = comments_of(&shown);
    assert!(
        comments.contains("Placement conflict") && comments.contains(os.as_str()),
        "{comments}"
    );
    assert!(
        !comments.contains("returns it to the backlog"),
        "{comments}"
    );
    assert_eq!(pair.owner_claim_for_leaf(&leaf)["claim"]["phase"], "failed");
    let window = orbit_core::unit::distributed::pull_drain_crew_window(&pair.follower, &drain)
        .unwrap()
        .unwrap();
    assert!(window.host_suppressed.is_some(), "{window:?}");
    assert!(
        window.excluded.iter().any(|item| item.crew == "sol"),
        "{window:?}"
    );
    let mut request = pair.wire.calls("orbit.task.pull")[0].clone();
    request["request_id"] = json!("conflict-prebuilt-request");
    let replay = pair.wire.call("", "orbit.task.pull", request).unwrap();
    assert!(replay["receipt"]["claim"].is_null(), "{replay}");
    assert!(
        replay["receipt"]["crew_unavailable"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["task_id"] == pair.tasks[1]
                && item["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("host is suppressed"))),
        "{replay}"
    );
}

fn a_matching_or_unknown_os_blocker_still_blocks_the_task() {
    let mut named = vec!["solaris".to_string()];
    named.extend(HostOs::current().map(|os| os.as_str().to_string()));
    for requires_os in named {
        let (pair, _, leaf, task) = stopped_on(
            json!({
            "kind": "validation_unavailable",
            "evidence": EVIDENCE,
            "requires_os": requires_os,
            }),
            false,
        );
        assert_eq!(pair.owner_status(&task), "blocked", "{requires_os}");
        let failed = &settlement_of(&pair, &leaf)["Fail"];
        assert_eq!(
            failed["failure"]["class"], "candidate",
            "{requires_os}: {failed}"
        );
        assert!(
            failed["failure"]["os_requirement"].is_null(),
            "{requires_os}: {failed}"
        );
        let tags = pair.owner_task(&task)["tags"].clone();
        assert!(
            tags.as_array().is_none_or(|tags| tags
                .iter()
                .all(|tag| !tag.as_str().is_some_and(|tag| tag.starts_with("os:")))),
            "{requires_os}: no OS tag: {tags}"
        );
    }
}

crate::scenario_table!(
    os_requirement_scenarios,
    a_foreign_os_blocker_requeues_the_task_limited_to_that_os,
    an_incompatible_assigned_crew_holds_the_candidate,
    conflicting_os_tags_hold_and_suppress_the_host,
    a_matching_or_unknown_os_blocker_still_blocks_the_task
);
