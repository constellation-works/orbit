//! A claimed worker's keyed call carries its key on to the owner, which
//! claims it in its own store under the worker's claim binding, with the
//! call's reservation. When the owner's reply is lost, the worker's host
//! holds only an unsettled record of the call and its error names the key;
//! asked by key, the worker's host asks the owner, whose claim says what
//! became of the call. The owner refuses the key again, and answers for it
//! only under the binding that claimed it.

use orbit_core::runtime::plugin::broker::{ForwardCallError, call_state, forward_call_with_status};
use orbit_engine::PluginBrokerHandle;
use std::sync::atomic::{AtomicBool, Ordering};

use super::claimed_review::{ReviewedLeaf, ToOwner};
use super::*;

const ADD: &str = "orbit.task.add";

/// The owner in process, whose answer to the first follow-up it files is
/// lost after it filed it. It keeps what it last received.
struct LosingOwner {
    owner: ToOwner,
    lose_next: AtomicBool,
    received: Mutex<Option<(Value, ToolSessionContext)>>,
}

impl OwnerCoordinator for LosingOwner {
    fn call(
        &self,
        name: &str,
        input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        if name == ADD {
            *self.received.lock().unwrap() = Some((input.clone(), session.clone()));
        }
        let answer = self.owner.call(name, input, session);
        if answer.is_ok() && name == ADD && self.lose_next.swap(false, Ordering::SeqCst) {
            return Err(OrbitError::OutcomeUnknown {
                mcp_call_id: "lost".into(),
                message: "the owner session ended before answering".into(),
            });
        }
        answer
    }
}

#[test]
fn a_lost_owner_reply_is_answered_by_the_owners_claim_of_the_key() {
    let leaf = ReviewedLeaf::admit_for_broker();
    let owner = leaf.pair.wire.owner.clone();
    let binding = leaf.bound.claim_owner().unwrap().binding().clone();
    let losing = Arc::new(LosingOwner {
        owner: ToOwner(owner.clone()),
        lose_next: AtomicBool::new(true),
        received: Mutex::new(None),
    });
    let bound = orbit_core::runtime::with_worker_invocation(
        leaf.pair.follower.clone(),
        binding.clone(),
        losing.clone(),
    )
    .unwrap();
    let worktree = leaf.pair.follower_repo.clone();
    let broker = orbit_core::test_support::start_test_agent_run_broker(
        &bound,
        &leaf.leaf,
        &leaf.task,
        &[ADD],
        &worktree,
    )
    .unwrap();
    let owner_tasks = || task::list_tasks(owner.stored()).unwrap().len();
    let before = owner_tasks();

    let error = forward_call_with_status(
        broker.socket_path(),
        ADD,
        json!({
            "title": "Follow up on the claimed work",
            "description": "Found while implementing the claimed task.",
            "complexity": "low", "model": "codex",
            "relations": [{"type": "spawned_from", "target": leaf.task}],
        }),
        &worktree,
        None,
        "cli",
    )
    .unwrap_err();
    let ForwardCallError::BrokerAudit(OrbitError::RemoteTool {
        code,
        message,
        payload,
    }) = error
    else {
        panic!("the broker answers with the lost reply");
    };
    assert_eq!(
        code.as_str(),
        orbit_common::OUTCOME_UNKNOWN_ERROR_CODE,
        "{message}: {payload}"
    );
    let key = payload["call_key"]
        .as_str()
        .expect("the error names the key");
    assert!(
        message.contains(&format!("orbit tool call-state --key {key}")),
        "{message}"
    );
    assert_eq!(owner_tasks(), before + 1, "the owner filed the follow-up");

    // The worker's host knows only that its delivery's outcome is unknown;
    // the owner's claim of the key settles it.
    let answer = call_state(broker.socket_path(), Some(key), &worktree).unwrap();
    let call = &answer["calls"][0];
    assert_eq!(call["state"], "unsettled", "{answer}");
    assert_eq!(call["owner"]["state"], "completed", "{answer}");
    assert_eq!(call["owner"]["status"], "success", "{answer}");
    assert_eq!(call["owner"]["key"], key, "{answer}");

    // A worker that lost its own record and sends the call again under its
    // key is refused by the owner before the call runs, and a different
    // call under the key is refused too.
    let (received, session) = losing.received.lock().unwrap().clone().unwrap();
    assert_eq!(session.call_key.as_deref(), Some(key));
    let resend = |input: Value| {
        ToOwner(owner.clone())
            .call(ADD, input, session.clone())
            .unwrap_err()
    };
    assert_eq!(resend(received.clone()).wire_code(), "call_key_reused");
    let mut changed = received.clone();
    changed["title"] = json!("Another follow-up");
    assert_eq!(resend(changed).wire_code(), "call_key_mismatch");
    assert_eq!(owner_tasks(), before + 1, "nothing else was filed");

    // The owner answers for the key only under the run that claimed it.
    let ask = |binding: &orbit_types::tool::WorkerInvocation| {
        ToOwner(owner.clone())
            .call(
                "orbit.task.show",
                json!({"id": leaf.task, "_worker_read": "call_state", "key": key}),
                ToolSessionContext {
                    worker_invocation: Some(binding.clone()),
                    worker_host_call: true,
                    ..Default::default()
                },
            )
            .unwrap()
    };
    assert_eq!(ask(&binding)["state"], "completed");
    let other_run = orbit_types::tool::WorkerInvocation {
        bound_run_id: format!("{}-other", binding.bound_run_id),
        ..binding.clone()
    };
    assert_eq!(ask(&other_run), Value::Null);
}
