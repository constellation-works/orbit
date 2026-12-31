//! Claim/bind replay and settlement delivery: lost replies, owner refusals and backoff, outages and the clock sweep.

use orbit_core::app::agent::RankQuery;
use orbit_core::app::run::JobRunCancelOutcome;
use orbit_core::app::task;
use orbit_core::test_support::{deliver_recorded_pull_settlements, pending_pull_settlements};
use orbit_core::unit::crew_pool;
use orbit_engine::HostEnvironment;
use orbit_store::contract::InvocationInsertParams;
use orbit_types::identity::ReasoningEffort;
use orbit_types::telemetry::{AgentExecutionIdentity, InvocationTrace, TokenUsage};

use super::*;

/// The session machine fences bind/settle even when the caller knows the
/// claim and bound run. A refused attempt must leave the owner unchanged.
fn another_session_machine_cannot_bind_or_settle_a_followers_claim() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    let claims_before = crate::claim_read::without_age(pair.owner_claims());
    let task_before = pair.owner_task(&claim.task_id);
    let wrong_session = ToolSessionContext {
        caller_machine_id: Some("hm_other_follower".into()),
        process_machine_id: Some(OWNER.into()),
        transport: Some(McpTransport::SshMcp),
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    };
    let evidence = ClaimEvidence {
        summary: Some("executor returned this attempt".into()),
        ..Default::default()
    };
    for mutation in [
        ClaimMutation::Release(evidence.clone()),
        ClaimMutation::Fail(evidence.clone()),
    ] {
        let error = orbit_core::unit::distributed::serve_claim_settle(
            &pair.wire.owner,
            &wrong_session,
            &claim.claim_id,
            Some(&leaf),
            mutation,
            orbit_store::contract::ClaimAttribution::default(),
        )
        .expect_err("another session machine must not settle this claim");
        assert_eq!(
            error.claim_refusal(),
            Some(orbit_common::ClaimRefusalKind::StaleClaim),
            "the claim ownership fence must refuse the wrong session machine: {error}"
        );
    }
    let error = orbit_core::unit::distributed::serve_claim_bind(
        pair.wire.owner.host(),
        &wrong_session,
        &claim.claim_id,
        &leaf,
        record.request.ship.clone(),
    )
    .expect_err("another session machine must not replay the bound claim");
    assert!(
        matches!(&error, OrbitError::InvalidInput(message) if message == "mutation_mismatch"),
        "bind replay must refuse a change to its recorded session machine: {error}"
    );
    assert_eq!(
        crate::claim_read::without_age(pair.owner_claims()),
        claims_before
    );
    assert_eq!(pair.owner_task(&claim.task_id), task_before);

    // The claim is bound: it is ended neither without a run nor by another
    // one, from another machine or from its own.
    let own_machine = ToolSessionContext {
        caller_machine_id: Some(FOLLOWER.into()),
        ..wrong_session.clone()
    };
    for (session, run) in [
        (&wrong_session, None),
        (&own_machine, None),
        (&own_machine, Some("jrun-another-leaf")),
    ] {
        let error = orbit_core::unit::distributed::serve_claim_settle(
            &pair.wire.owner,
            session,
            &claim.claim_id,
            run,
            ClaimMutation::Fail(evidence.clone()),
            orbit_store::contract::ClaimAttribution::default(),
        )
        .expect_err("only the bound run of the claim's machine settles it");
        assert_eq!(
            error.claim_refusal(),
            Some(orbit_common::ClaimRefusalKind::StaleClaim),
            "run {run:?}: {error}"
        );
    }
    assert_eq!(
        crate::claim_read::without_age(pair.owner_claims()),
        claims_before
    );

    let matching_session = ToolSessionContext {
        caller_machine_id: Some(FOLLOWER.into()),
        ..wrong_session
    };
    let settled = orbit_core::unit::distributed::serve_claim_settle(
        &pair.wire.owner,
        &matching_session,
        &claim.claim_id,
        Some(&leaf),
        ClaimMutation::Release(evidence),
        orbit_store::contract::ClaimAttribution::default(),
    )
    .expect("the owning session machine can still settle its attempt");
    assert_eq!(
        settled.phase,
        orbit_store::contract::ExecutionClaimPhase::Revoked
    );
    assert_eq!(pair.owner_status(&claim.task_id), "backlog");
}

/// A host that cannot spawn a claimed leaf holds its task and stops pulling
/// immediately, rather than blocking several tasks to trip the breaker.
fn a_launch_failure_cancels_the_leaf_holds_the_task_and_suppresses_the_host() {
    let pair = Pair::new(3);
    let drain = pair.start_drain();
    let failed = pair.pass(&drain);
    assert!(launch_refused(&failed), "{failed}");
    assert_eq!(
        failed["consecutive_failures"], 0,
        "a launch failure releases: {failed}"
    );
    let leaf = pair.leaf_runs().pop().unwrap();
    assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);
    assert!(
        pair.follower_jobs
            .mark_job_run_running(&leaf, Utc::now(), std::process::id())
            .is_err(),
        "a cancelled queued leaf cannot start later"
    );
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    assert_eq!(
        settles[0]["settlement"]["Release"]["failure"]["class"],
        "environment"
    );
    assert_eq!(pair.owner_claim_for_leaf(&leaf)["claim"]["phase"], "failed");
    let claimed = pair.claimed_task(&leaf);
    assert_eq!(pair.owner_status(&claimed), "blocked");
    assert!(
        pair.tasks
            .iter()
            .filter(|task| **task != claimed)
            .all(|task| pair.owner_status(task) == "backlog")
    );
    let suppressed = pair.pass(&drain);
    assert_eq!(suppressed["admitting"], false, "{suppressed}");
    assert!(
        suppressed["crews"]["host_suppressed"].is_string(),
        "{suppressed}"
    );
    assert_eq!(
        pair.wire.calls("orbit.task.pull").len(),
        1,
        "the systemic spawn fault is not tried on another task"
    );
}

/// An operator cancellation of a launched claimed leaf reaches its owner as a
/// release, so the task keeps its candidate in backlog with the cancel reason.
fn operator_cancelled_claimed_leaf_returns_to_backlog_with_reason() {
    let cancel_reason = "preserve this candidate for later";
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let comments_before = pair.owner_task(&task)["comments"].as_array().unwrap().len();

    // Keep this fixture from signalling the test process used as the fake
    // worker. The run is still a launched claim and exercises final settlement.
    let mut run = pair.follower_jobs.get_job_run(&leaf).unwrap().unwrap();
    run.pid = None;
    run.pid_start_time = None;
    pair.follower
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&pair.follower.base().workspace_id().unwrap(), &run, None)
        })
        .unwrap();

    let cancelled = orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &pair.follower,
        &leaf,
        "operator",
        "cli",
        Some(cancel_reason),
        false,
        false,
    )
    .expect("cancel claimed leaf");
    assert_eq!(cancelled.outcome, JobRunCancelOutcome::Cancelled);
    assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);
    assert_eq!(pair.owner_status(&task), "backlog");
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    let failure = &settles[0]["settlement"]["Release"]["failure"];
    assert_eq!(failure["class"], "operator_cancel");
    assert!(
        failure["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(cancel_reason)),
        "settlement failure should preserve the operator reason: {failure:?}"
    );
    let owner_task = pair.owner_task(&task);
    let comments = owner_task["comments"].as_array().expect("owner comments");
    assert_eq!(comments.len(), comments_before + 1);
    assert!(
        comments.last().unwrap()["message"]
            .as_str()
            .is_some_and(|note| note.contains(cancel_reason)),
        "owner comment should preserve the operator reason: {comments:?}"
    );
    let claim = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .unwrap();
    assert_eq!(claim.settlement_phase, "settled");
}

/// A lost pull reply and then a lost bind reply are both retried under the
/// identity the owner already committed: one request, one claim, one leaf,
/// bound and launched once. A drain that gave up on the unanswered request
/// would pull the owner's second task as well.
fn lost_pull_and_bind_replies_recover_the_same_claim_and_leaf_exactly_once() {
    let pair = Pair::new(2);
    let drain = pair.start_drain();

    pair.wire.lose_next_reply("orbit.task.pull");
    let lost_pull = pair.pass(&drain);
    assert!(error_of(&lost_pull).contains("dropped"), "{lost_pull}");
    assert_eq!(pair.owner_claims().len(), 1, "the owner committed the pull");
    assert!(pair.leaf_runs().is_empty());

    pair.wire.lose_next_reply("orbit.drain.claim.bind");
    let lost_bind = pair.pass(&drain);
    assert!(error_of(&lost_bind).contains("dropped"), "{lost_bind}");
    let pulls = pair.wire.calls("orbit.task.pull");
    assert_eq!(pulls.len(), 2, "{pulls:?}");
    assert_eq!(
        pulls[0]["request_id"], pulls[1]["request_id"],
        "the unanswered request is re-sent, never replaced"
    );

    let recovered = pair.pass(&drain);
    assert!(launch_refused(&recovered), "{recovered}");
    let binds = pair.wire.calls("orbit.drain.claim.bind");
    assert_eq!(binds.len(), 2, "{binds:?}");
    assert_eq!(binds[0], binds[1], "the lost bind is replayed unchanged");

    let claims = pair.owner_claims();
    assert_eq!(claims.len(), 1, "{claims:#?}");
    let leaves = pair.leaf_runs();
    assert_eq!(leaves.len(), 1, "one leaf for the one claim: {leaves:?}");
    assert_eq!(claims[0]["bound_run"]["run_id"], leaves[0].as_str());
    assert_eq!(claims[0]["claim"]["phase"], "failed");
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    assert!(
        settles[0]["settlement"]["Release"]["failure"]["reason"]
            .as_str()
            .is_some_and(|summary| summary.starts_with("leaf launch failed")),
        "the bound leaf reached its launch: {settles:?}"
    );
    let claimed = claims[0]["claim"]["task_id"].as_str().unwrap();
    assert_eq!(pair.owner_status(claimed), "blocked");
    assert_eq!(pair.run_state(&leaves[0]), JobRunState::Cancelled);
    assert_eq!(
        settles[0]["settlement"]["Release"]["failure"]["class"],
        "environment"
    );
    let untouched = pair.tasks.iter().find(|id| *id != claimed).unwrap();
    assert_eq!(pair.owner_status(untouched), "backlog");
}

/// A settlement whose reply is lost stays recorded and is delivered again;
/// the owner replays the outcome it already applied rather than applying it
/// twice or refusing it, and a further replay changes nothing.
fn a_settlement_whose_reply_is_lost_is_redelivered_and_applied_once() {
    let pair = Pair::new(1);
    let drain = pair.start_drain();
    let task = pair.tasks[0].clone();

    // Both cancellation's terminal hook and the launch pass can deliver.
    // Lose both replies to leave the release pending for the next pass.
    pair.wire.lose_next_reply("orbit.drain.claim.settle");
    pair.wire.lose_next_reply("orbit.drain.claim.settle");
    let lost = pair.pass(&drain);
    assert!(error_of(&lost).contains("dropped"), "{lost}");
    assert_eq!(
        pair.owner_status(&task),
        "blocked",
        "the owner applied the prerequisite hold"
    );
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        1
    );
    assert_doctor_names_the_settle_only_stop(&pair.follower);
    let applied = pair.owner_task(&task);

    let redelivered = pair.pass(&drain);
    assert!(redelivered["error"].is_null(), "{redelivered}");
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 3);
    assert!(
        settles.iter().all(|settlement| *settlement == settles[0]),
        "the recorded settlement, re-sent unchanged"
    );
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
    let leaf = pair.leaf_runs().pop().expect("leaf");
    let claim = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .expect("claimed leaf");
    assert_eq!(claim.settlement_phase, "settled");
    assert_eq!(claim.refusal, None, "delivered, not closed as obsolete");

    let replay = pair
        .wire
        .call("", "orbit.drain.claim.settle", settles[0].clone())
        .expect("a replayed settlement answers with the recorded outcome");
    assert_eq!(replay["phase"], "failed", "{replay}");
    let after = pair.owner_task(&task);
    for field in ["status", "execution_summary", "comments", "history"] {
        assert_eq!(after[field], applied[field], "{field} changed on replay");
    }
    let blocked = after["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["to_status"] == "blocked")
        .count();
    assert_eq!(
        blocked, 1,
        "the launch prerequisite blocks exactly once: {after:#}"
    );
}

/// The refusal an owner answers a handoff with when its footprint widens onto
/// a path the owner's policy protects, until an operator changes that policy.
const PROTECTED_PATH_WIDENING: &str =
    "footprint widening refused protected path: .orbit/config.toml";

/// While a settlement waits, the doctor's pull-settlements remediation is one
/// Orbit call, the settle-only stop, and its card admits it as the operator.
fn assert_doctor_names_the_settle_only_stop(follower: &orbit_core::runtime::Run) {
    use orbit_core::app::doctor::{Command, Outcome, doctor_report_probes, exec};
    let env = orbit_common::Env::from_vars(Vec::<(String, String)>::new());
    let probe = doctor_report_probes()
        .find(|probe| probe.name == "pull-settlements")
        .expect("the doctor reports pull settlements");
    let rows = probe.run(follower, &env, false, &crate::attention_host_health::NoHost);
    let call = rows[0].call.as_ref().expect("the remediation is one call");
    assert_eq!(call.command, "orbit run auto --stop");
    assert!(
        rows[0]
            .remediation
            .as_deref()
            .is_some_and(|text| text.contains("`orbit run auto --stop`")),
        "{:?}",
        rows[0]
    );
    assert_eq!(call.tool, "orbit.workflow");
    assert_eq!(
        call.input,
        serde_json::json!({
            "action": "auto", "mode": "stop",
            "workspace": follower.base().workspace_id().unwrap(),
        })
    );
    let Outcome::Remediation(card) = exec(
        &orbit_core::composition::core_for_command(follower.clone()),
        Command::RemediationCard {
            check: "pull-settlements".into(),
            env,
            host: std::sync::Arc::new(crate::attention_host_health::NoHost),
        },
    )
    .unwrap() else {
        panic!("a remediation card");
    };
    assert_eq!(card["input"], call.input);
    assert_eq!(card["card"]["admission"]["allowed"], true, "{card}");
}

/// A recovered claim must be refused before observing the obsolete PR head:
/// otherwise a forge error hides the revocation and every sweep retries it.
fn a_recovered_claim_closes_its_pending_handoff_before_observing_the_pr() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let claim = pair.owner_claim_for_leaf(&leaf);
    pair.leaf_hands_off(&leaf);
    orbit_core::app::review::recover_claim_as_operator(
        &pair.wire.owner,
        claim["claim"]["claim_id"].as_str().unwrap(),
        "running",
        orbit_types::task::TaskStatus::Blocked,
        "operator",
        "The follower stopped; the PR was rescued by hand",
        ("operator-recover", "recover-pending-handoff"),
    )
    .unwrap();
    // Ended claims reach the real owner rather than the transport's fake PR.
    // This checkout has no published candidate, so observing it would fail.
    let log = pair._root.path().join("obsolete-settlement.log");
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::sync::Mutex::new(std::fs::File::create(&log).unwrap()))
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let settled = pair.pass(&drain);
    assert!(settled["error"].is_null(), "{settled}");
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
    let closed = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .unwrap();
    assert_eq!(closed.settlement_phase, "settled");
    assert!(closed.refusal.as_deref().unwrap().contains("already ended"));
    assert_eq!(pair.owner_status(&task), "blocked");
    let calls = pair.wire.calls("orbit.drain.claim.settle").len();
    pair.pass(&drain);
    assert_eq!(
        pair.wire.calls("orbit.drain.claim.settle").len(),
        calls,
        "a closed settlement is not sent again"
    );
    let warnings = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        warnings
            .matches("closing an undeliverable pull settlement")
            .count(),
        1,
        "{warnings}"
    );
}

impl Pair {
    /// Let `leaf`'s settlement backoff elapse, as the clock passing it would.
    pub(super) fn elapse_settlement_backoff(&self, leaf: &str) -> SettlementRefusal {
        let refused = self
            .admission(leaf)
            .settlement_refusal
            .expect("a refused settlement");
        self.advance(
            leaf,
            LocalPullMutation::DeferSettlement(SettlementRefusal {
                retry_after: Utc::now() - chrono::Duration::seconds(1),
                ..refused.clone()
            }),
        );
        refused
    }
}

/// [ORB-13979] An owner that refuses a handoff while it keeps the claim is
/// answering, not unreachable, and answers the same until an operator changes
/// it. The follower records the refusal once, requests no new claim, and
/// backs off — doubling to a 15 minute cap — instead of asking on every pass.
/// Once the owner accepts, the same recorded handoff settles and requests
/// resume.
fn a_settlement_the_owner_refuses_while_holding_its_claim_backs_off_until_it_accepts() {
    let pair = Pair::new(2);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    pair.leaf_hands_off(&leaf);
    *pair.wire.refuse_settle.lock().unwrap() = Some(PROTECTED_PATH_WIDENING.into());
    let pulls = pair.wire.calls("orbit.task.pull").len();

    for _ in 0..5 {
        // The pending settlement occupies only one of two slots. Even the
        // pass that first observes the policy refusal must hold new claims.
        let pass = pair.pass_with(&drain, 2);
        assert_eq!(
            pair.wire.calls("orbit.task.pull").len(),
            pulls,
            "a newly observed policy refusal must hold the free slot: {pass}"
        );
        assert!(
            pass["error"].is_null(),
            "a refusal is not a failed pass: {pass}"
        );
        assert_eq!(pass["admitting"], false, "{pass}");
        assert_eq!(pass["settlement_refused"], 1, "{pass}");
        assert_eq!(pass["settlement_refused_holding"], 1, "{pass}");
        assert_eq!(pass["degraded"], false, "{pass}");
        assert!(
            error_of(&pass).is_empty()
                && pass["refusal"]
                    .as_str()
                    .is_some_and(|refusal| refusal.starts_with("settlement_refused:")),
            "{pass}"
        );
    }
    deliver_recorded_pull_settlements(&pair.follower);
    assert_eq!(
        pair.wire.calls("orbit.drain.claim.settle").len(),
        1,
        "neither the drain's passes nor the clock sweep ask again before the backoff"
    );
    assert_eq!(
        pair.wire.calls("orbit.task.pull").len(),
        pulls,
        "no new claim is requested while the owner refuses what is owed"
    );
    let refused = orbit_core::unit::distributed::pull_drain_refused_settlements(
        pair.follower.stored(),
        &drain,
    )
    .unwrap();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].code.as_deref(), Some("policy_denied"));
    assert!(
        refused[0].reason.contains("refused protected path"),
        "{refused:?}"
    );
    assert!(!refused[0].remedy.is_empty());
    let claim = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .unwrap();
    assert_eq!(claim.settlement_phase, "settling");
    assert_eq!(claim.settlement_refusal.as_ref(), Some(&refused[0]));

    // Each refusal after the backoff elapses doubles it, up to the cap.
    let mut waits = Vec::new();
    for _ in 0..6 {
        let refused = pair.elapse_settlement_backoff(&leaf);
        waits.push((refused.retry_after - refused.last_refused_at).num_seconds());
        let pass = pair.pass(&drain);
        assert!(pass["error"].is_null(), "{pass}");
    }
    assert_eq!(waits, [60, 120, 240, 480, 900, 900]);
    assert_eq!(pair.wire.calls("orbit.drain.claim.settle").len(), 7);

    *pair.wire.refuse_settle.lock().unwrap() = None;
    pair.elapse_settlement_backoff(&leaf);
    let accepted = pair.pass(&drain);
    assert!(accepted["error"].is_null(), "{accepted}");
    assert_eq!(accepted["settlement_refused"], 0, "{accepted}");
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 8);
    assert!(
        settles.iter().all(|settle| *settle == settles[0]),
        "the recorded handoff is re-sent unchanged"
    );
    assert!(settles[0]["settlement"].get("AcceptHandoff").is_some());
    let claim = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .unwrap();
    assert_eq!(claim.settlement_phase, "settled");
    assert_eq!(claim.settlement_refusal, None);
    assert!(
        orbit_core::unit::distributed::pull_drain_refused_settlements(
            pair.follower.stored(),
            &drain
        )
        .unwrap()
        .is_empty()
    );
    pair.pass(&drain);
    assert!(
        pair.wire.calls("orbit.task.pull").len() > pulls,
        "requests resume once nothing owed is refused"
    );
}

/// A newly refused settlement holds fresh admission without preventing the
/// same pass from reconciling the other pending records for that owner.
fn a_new_policy_refusal_holds_new_claims_but_reconciles_other_pending_records() {
    let pair = Pair::new(3);
    let drain = pair.run_drain();
    let first = pair.running_leaf(&drain, 1);
    let second = pair.running_leaf(&drain, 2);
    pair.leaf_hands_off(&first);
    pair.leaf_hands_off(&second);
    *pair.wire.refuse_settle.lock().unwrap() = Some(PROTECTED_PATH_WIDENING.into());
    let pulls = pair.wire.calls("orbit.task.pull").len();

    let pass = pair.pass_with(&drain, 3);
    assert_eq!(
        pair.wire.calls("orbit.task.pull").len(),
        pulls,
        "policy refusals must hold the spare slot: {pass}"
    );
    assert!(pass["error"].is_null(), "{pass}");
    assert_eq!(pass["settlement_refused_holding"], 2, "{pass}");
    assert_eq!(pair.wire.calls("orbit.drain.claim.settle").len(), 2);
    for leaf in [&first, &second] {
        let record = pair.admission(leaf);
        assert_eq!(record.phase, LocalPullPhase::Settling);
        assert_eq!(
            record.settlement_refusal.unwrap().code.as_deref(),
            Some("policy_denied"),
            "both pending records must reconcile in the held pass"
        );
    }
}

/// A delivery-evidence refusal (the PR head moved past the published
/// candidate) backs off its own settlement but does not hold the pass:
/// other work is still claimed, and once the owner ends the claim the
/// refused settlement closes as obsolete.
#[cfg(unix)]
fn a_delivery_refused_settlement_backs_off_closes_and_lets_other_work_proceed() {
    let pair = Pair::new(2);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 2);
    let task = pair.claimed_task(&leaf);
    pair.leaf_hands_off(&leaf);
    let bin = std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    let admission = pair.admission(&leaf);
    let candidate = handoff(&admission).candidate;
    let status = json!({
        "number": 42, "state": "OPEN", "headRefName": candidate.source_branch,
        "baseRefName": candidate.base_branch, "headRefOid": "moved-by-hand",
        "url": "https://github.com/owner/repository/pull/42"
    });
    std::fs::write(&gh, format!("#!/bin/sh\nprintf '%s' '{}'\n", status)).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Use the owner's real observation path; the provider reports a head
    // different from the candidate in the follower's handoff.
    *pair.wire.observe_handoffs.lock().unwrap() = true;
    let pulls = pair.wire.calls("orbit.task.pull").len();

    let pass = pair.pass_with(&drain, 2);
    assert_eq!(pass["settlement_refused"], 1, "{pass}");
    assert_eq!(pass["settlement_refused_holding"], 0, "{pass}");
    let refused = pair
        .admission(&leaf)
        .settlement_refusal
        .clone()
        .expect("refused");
    assert_eq!(
        refused.code.as_deref(),
        Some("delivery_head_changed"),
        "{refused:?}"
    );
    assert!(refused.retry_after > refused.last_refused_at, "{refused:?}");
    assert!(
        pair.wire.calls("orbit.task.pull").len() > pulls,
        "a delivery refusal must not stop other claims: {pass}"
    );
    assert_eq!(pair.leaf_runs().len(), 2, "other work was claimed");

    let handoff_settles = pair
        .wire
        .calls("orbit.drain.claim.settle")
        .iter()
        .filter(|call| call["settlement"].get("AcceptHandoff").is_some())
        .count();
    pair.pass_with(&drain, 2);
    assert_eq!(
        pair.wire
            .calls("orbit.drain.claim.settle")
            .iter()
            .filter(|call| call["settlement"].get("AcceptHandoff").is_some())
            .count(),
        handoff_settles,
        "no redelivery before the backoff elapses"
    );

    let claim = pair.owner_claim_for_leaf(&leaf);
    orbit_core::app::review::recover_claim_as_operator(
        &pair.wire.owner,
        claim["claim"]["claim_id"].as_str().unwrap(),
        "running",
        orbit_types::task::TaskStatus::Blocked,
        "operator",
        "The follower stopped; the PR was rescued by hand",
        ("operator-recover", "recover-delivery-refused-handoff"),
    )
    .unwrap();
    pair.elapse_settlement_backoff(&leaf);
    let closed = pair.pass_with(&drain, 2);
    assert!(
        closed["error"].is_null() || launch_refused(&closed),
        "{closed}"
    );
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
    let claim_view = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .unwrap();
    assert_eq!(claim_view.settlement_phase, "settled");
    assert!(
        claim_view
            .refusal
            .as_deref()
            .unwrap()
            .contains("already ended")
    );
    assert_eq!(pair.owner_status(&task), "blocked");
}

/// [ORB-13979] An operator who fixed the owner need not wait out the
/// backoff: `orbit run auto --stop` delivers a refused settlement at once.
fn an_operator_stop_delivers_a_refused_settlement_without_waiting_for_its_backoff() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    pair.leaf_hands_off(&leaf);
    *pair.wire.refuse_settle.lock().unwrap() = Some(PROTECTED_PATH_WIDENING.into());
    pair.pass(&drain);
    assert_eq!(pair.wire.calls("orbit.drain.claim.settle").len(), 1);

    *pair.wire.refuse_settle.lock().unwrap() = None;
    let stopped = orbit_core::test_support::EngineHost::new(&pair.follower)
        .run_tool_with_context(
            "orbit.workflow.auto",
            json!({
                "workspace": pair.follower.base().workspace_id().unwrap(),
                "action": "stop",
            }),
            ToolContext {
                session_context: ToolSessionContext {
                    transport: Some(McpTransport::Local),
                    effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                    ..ToolSessionContext::default()
                },
                ..ToolContext::default()
            },
        )
        .expect("stop");
    assert_eq!(
        pair.wire.calls("orbit.drain.claim.settle").len(),
        2,
        "{stopped:#}"
    );
    let claim = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .unwrap();
    assert_eq!(claim.settlement_phase, "settled", "{stopped:#}");
}

/// [ORB-13892] A settlement the owner could not take while it was down stays
/// pending, and the cancelling drain waits for it rather than ending; once
/// the owner answers again, the drain's next pass delivers it and the drain
/// ends. No new drain is needed.
fn a_pending_settlement_is_retried_after_an_owner_outage_before_the_drain_ends() {
    let pair = Pair::new(2);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let cancel = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        None,
        false,
    )
    .expect("cancel");
    assert_eq!(cancel.outcome, JobRunCancelOutcome::Cancelling);

    pair.leaf_hands_off(&leaf);
    *pair.wire.unreachable.lock().unwrap() = true;
    for _ in 0..3 {
        pair.pass(&drain);
    }
    let outage = pair.pass(&drain);
    assert_eq!(outage["degraded"], true, "{outage}");
    assert_eq!(outage["done"], false, "{outage}");
    assert!(
        error_of(&outage).contains("Connection timed out"),
        "{outage}"
    );
    assert_eq!(pair.run_state(&drain), JobRunState::Running);
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        1
    );

    *pair.wire.unreachable.lock().unwrap() = false;
    let recovered = pair.pass(&drain);
    assert_eq!(recovered["done"], true, "{recovered}");
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
    assert_eq!(pair.run_state(&drain), JobRunState::Cancelled);
    assert_eq!(
        pair.wire.calls("orbit.task.pull").len(),
        1,
        "no new request"
    );
    let claim = orbit_core::unit::distributed::pull_leaf_claim(pair.follower.stored(), &leaf)
        .unwrap()
        .expect("claimed leaf");
    assert_eq!(claim.settlement_phase, "settled");
    assert_eq!(claim.refusal, None, "delivered, not closed as obsolete");
}

/// Discovery for a follower host with one replica checkout and no owner
/// checkout: nothing to schedule, only settlements to deliver.
struct ReplicaOnly(Run);

impl RoutineWorkspaceProvider for ReplicaOnly {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let workspace = Workspace {
            id: self.0.base().workspace_id()?,
            name: "replica".into(),
            retired_names: Vec::new(),
            owner_machine_id: Some(OWNER.into()),
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        Ok(DiscoveredWorkspaces {
            replicas: vec![(workspace, self.0.clone())],
            ..DiscoveredWorkspaces::default()
        })
    }
}

/// [ORB-13892] A forced release the owner was down for is retried by the
/// clock sweep once the leaf's worker and the drain are both gone: no new
/// drain, and the task returns to the owner's backlog.
fn a_forced_release_the_owner_missed_is_delivered_by_the_clock_sweep() {
    let pair = Pair::new(1);
    let drain_worker = Worker::spawn();
    let drain = pair.run_drain_with_worker(drain_worker.pid);
    let (leaf, worker) = pair.running_leaf_with_worker(&drain, 1);
    let task = pair.claimed_task(&leaf);

    *pair.wire.unreachable.lock().unwrap() = true;
    let cancel = orbit_core::app::run::cancel_job_run_with_options(
        &pair.follower,
        &drain,
        "operator",
        "cli",
        Some("host maintenance"),
        true,
    )
    .expect("forced cancel");
    assert_eq!(cancel.forced_runs, vec![leaf.clone()]);
    assert!(worker.stopped());
    assert_eq!(pair.run_state(&leaf), JobRunState::Cancelled);
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        1
    );
    assert_eq!(pair.owner_status(&task), "in-progress");

    *pair.wire.unreachable.lock().unwrap() = false;
    let sweep = orbit_core::test_support::run_sweep_at(
        &pair.follower.base().global_root(),
        SweepOptions::default(),
        RoutineMachineIdentity {
            machine_id: FOLLOWER.into(),
            machine_name: "follower".into(),
        },
        &ReplicaOnly(pair.follower.clone()),
        chrono::Utc::now(),
    )
    .expect("sweep");
    assert!(!sweep.lock_busy);
    assert_eq!(
        pending_pull_settlements(pair.follower.stored())
            .unwrap()
            .count,
        0
    );
    let owner = pair.owner_task(&task);
    assert_eq!(owner["status"], "backlog", "{owner:#}");
    assert!(
        comments_of(&owner).contains("host maintenance"),
        "{owner:#}"
    );
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert!(
        settles
            .iter()
            .all(|settle| settle["settlement"].get("Release").is_some()),
        "{settles:?}"
    );
    assert_eq!(
        pair.wire.calls("orbit.task.pull").len(),
        1,
        "no new request"
    );
    assert_eq!(
        pair.follower_jobs
            .list_job_runs("workspace_pull_pipeline")
            .unwrap()
            .len(),
        1,
        "no new drain"
    );
}

/// [ORB-19486] A replayed settlement returns its original receipt but must
/// not re-apply its crew attribution after an operator re-pinned the task.
fn replayed_settlement_leaves_newer_crew_unchanged(
    mutation: ClaimMutation,
    expected_phase: orbit_store::contract::ExecutionClaimPhase,
) {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    let session = ToolSessionContext {
        caller_machine_id: Some(FOLLOWER.into()),
        process_machine_id: Some(OWNER.into()),
        transport: Some(McpTransport::SshMcp),
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    };
    let attribution = orbit_store::contract::ClaimAttribution {
        crew: Some("luna".into()),
        ..Default::default()
    };
    let crew_entries_before = pair.owner_task(&task)["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["event"] == "crew_assigned")
        .count();
    let first = orbit_core::unit::distributed::serve_claim_settle(
        &pair.wire.owner,
        &session,
        &claim.claim_id,
        Some(&leaf),
        mutation.clone(),
        attribution.clone(),
    )
    .expect("first settlement");
    assert_eq!(first.phase, expected_phase);
    let after_first = pair.owner_task(&task);
    assert_eq!(after_first["crew"], "luna", "{after_first:#}");
    assert_eq!(
        after_first["crew_source"], "redraw:claimed_leaf",
        "{after_first:#}"
    );
    assert_eq!(
        after_first["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["event"] == "crew_assigned")
            .count(),
        crew_entries_before + 1,
        "first settlement writes its crew exactly once: {after_first:#}"
    );

    task::update_task_as_human(
        &pair.wire.owner,
        &task,
        orbit_core::app::task::TaskUpdateParams {
            crew: Some(Some("opus".into())),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .expect("operator crew update");
    let after_update = pair.owner_task(&task);
    assert_eq!(after_update["crew"], "opus", "{after_update:#}");

    let replay = orbit_core::unit::distributed::serve_claim_settle(
        &pair.wire.owner,
        &session,
        &claim.claim_id,
        Some(&leaf),
        mutation,
        attribution,
    )
    .expect("replayed settlement returns the original receipt");
    assert_eq!(replay, first);
    let after_replay = pair.owner_task(&task);
    for field in ["crew", "crew_source", "history"] {
        assert_eq!(
            after_replay[field], after_update[field],
            "{field} changed on replay"
        );
    }
    assert_eq!(
        after_replay["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["event"] == "crew_assigned")
            .count(),
        // The operator update may add its own entry; the first settlement
        // added exactly one and the replay added none.
        after_update["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["event"] == "crew_assigned")
            .count(),
        "{after_replay:#}"
    );
}

fn a_replayed_fail_settlement_after_a_crew_update_leaves_the_newer_crew_unchanged() {
    replayed_settlement_leaves_newer_crew_unchanged(
        ClaimMutation::Fail(ClaimEvidence {
            summary: Some("leaf failed".into()),
            ..Default::default()
        }),
        orbit_store::contract::ExecutionClaimPhase::Failed,
    );
}

fn a_replayed_release_settlement_after_a_crew_update_leaves_the_newer_crew_unchanged() {
    replayed_settlement_leaves_newer_crew_unchanged(
        ClaimMutation::Release(ClaimEvidence {
            summary: Some("leaf released".into()),
            ..Default::default()
        }),
        orbit_store::contract::ExecutionClaimPhase::Revoked,
    );
}

/// [ORB-19521] A replay that read the claim unsettled, then paused while
/// another identical call settled it and an operator re-pinned the crew,
/// returns the original receipt and leaves the newer crew alone.
fn an_overlapping_fail_replay_leaves_the_crew_chosen_after_the_settlement_unchanged() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let record = pair.admission(&leaf);
    let claim_id = record
        .receipt
        .as_ref()
        .unwrap()
        .claim
        .as_ref()
        .unwrap()
        .claim_id
        .clone();
    let session = ToolSessionContext {
        caller_machine_id: Some(FOLLOWER.into()),
        process_machine_id: Some(OWNER.into()),
        transport: Some(McpTransport::SshMcp),
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    };
    let attribution = orbit_store::contract::ClaimAttribution {
        crew: Some("luna".into()),
        ..Default::default()
    };
    let fail = ClaimMutation::Fail(ClaimEvidence {
        summary: Some("leaf failed".into()),
        ..Default::default()
    });
    let crew_entries = |task: &Value| {
        task["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["event"] == "crew_assigned")
            .count()
    };
    let crew_entries_before = crew_entries(&pair.owner_task(&task));

    // The other settlement's receipt, and the task once it settled and once
    // the operator re-pinned its crew.
    let settled = Rc::new(RefCell::new(None));
    let hook = {
        let owner = pair.wire.owner.clone();
        let (session, claim_id, leaf, task) = (
            session.clone(),
            claim_id.clone(),
            leaf.clone(),
            task.clone(),
        );
        let (fail, attribution, settled) = (fail.clone(), attribution.clone(), settled.clone());
        move || {
            let first = orbit_core::unit::distributed::serve_claim_settle(
                &owner,
                &session,
                &claim_id,
                Some(&leaf),
                fail,
                attribution,
            )
            .expect("the settlement that wins the commit");
            let show = |owner: &Run| {
                orbit_core::adapter::tool_execution::run_tool(
                    owner,
                    "orbit.task.show",
                    json!({"id": task}),
                )
                .expect("owner task")
            };
            let after_first = show(&owner);
            task::update_task_as_human(
                &owner,
                &task,
                orbit_core::app::task::TaskUpdateParams {
                    crew: Some(Some("opus".into())),
                    ..Default::default()
                },
                "human:fixture".into(),
            )
            .expect("operator crew update");
            *settled.borrow_mut() = Some((first, after_first, show(&owner)));
        }
    };
    let replay = orbit_core::test_support::with_claim_settle_checkpoint(hook, || {
        orbit_core::unit::distributed::serve_claim_settle(
            &pair.wire.owner,
            &session,
            &claim_id,
            Some(&leaf),
            fail,
            attribution,
        )
    })
    .expect("the overlapping replay returns the original receipt");

    let (first, after_first, after_update) = settled
        .borrow_mut()
        .take()
        .expect("the checkpoint ran the other settlement");
    assert_eq!(
        first.phase,
        orbit_store::contract::ExecutionClaimPhase::Failed
    );
    assert_eq!(after_first["crew"], "luna", "{after_first:#}");
    assert_eq!(
        after_first["crew_source"], "redraw:claimed_leaf",
        "{after_first:#}"
    );
    assert_eq!(
        crew_entries(&after_first),
        crew_entries_before + 1,
        "the winning settlement writes its crew exactly once: {after_first:#}"
    );
    assert_eq!(after_update["crew"], "opus", "{after_update:#}");

    assert_eq!(replay, first, "the replay returns the original receipt");
    let after_replay = pair.owner_task(&task);
    for field in ["crew", "crew_source", "history"] {
        assert_eq!(
            after_replay[field], after_update[field],
            "{field} changed on the overlapping replay: {after_replay:#}"
        );
    }
}

/// [ORB-19602] A claimed leaf whose crew the follower reported inside its
/// failure evidence, with no top-level attribution, still writes that crew
/// back: the evidence is the executor's report of the crew that ran.
fn a_fail_settlement_reporting_its_crew_in_evidence_writes_it_back() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    let session = ToolSessionContext {
        caller_machine_id: Some(FOLLOWER.into()),
        process_machine_id: Some(OWNER.into()),
        transport: Some(McpTransport::SshMcp),
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    };
    let settled = orbit_core::unit::distributed::serve_claim_settle(
        &pair.wire.owner,
        &session,
        &claim.claim_id,
        Some(&leaf),
        ClaimMutation::Fail(ClaimEvidence {
            summary: Some("leaf failed".into()),
            crew: Some("luna".into()),
            ..Default::default()
        }),
        orbit_store::contract::ClaimAttribution::default(),
    )
    .expect("a failure reporting its crew settles");
    assert_eq!(
        settled.phase,
        orbit_store::contract::ExecutionClaimPhase::Failed
    );
    let after = pair.owner_task(&task);
    assert_eq!(after["crew"], "luna", "{after:#}");
    assert_eq!(after["crew_source"], "redraw:claimed_leaf", "{after:#}");
}

/// [ORB-19602] The backfill recovers a settled claimed leaf's crew from the
/// owner's settlement record: the owner keeps no local delivery run for work
/// a follower executed, only the settlement's report of the crew that ran.
fn backfill_recovers_a_settled_claimed_leafs_crew_from_its_settlement() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    // Store the settlement without the settle write-back, like a claim that
    // settled before the owner wrote leaf crews back: the record keeps the
    // crew, the task keeps its own.
    let context = ClaimInvocation::trusted_worker(
        claim.task_id.clone(),
        claim.claim_id.clone(),
        claim.executed_on.machine_id.clone(),
        Some(ClaimRun {
            machine_id: claim.executed_on.machine_id.clone(),
            run_id: leaf.clone(),
        }),
    );
    task::mutate_execution_claim(
        pair.wire.owner.host(),
        Some(&context),
        "backfill-fixture-fail",
        &ClaimMutation::Fail(ClaimEvidence {
            summary: Some("leaf failed".into()),
            crew: Some("luna".into()),
            ..Default::default()
        }),
    )
    .expect("a direct claim failure stores its settlement");
    assert_eq!(pair.owner_task(&task)["crew"], "sol");
    let report = crew_pool::backfill_admitted_task_crews(pair.wire.owner.stored())
        .expect("backfill runs over settled claims");
    assert_eq!(report.changed, 1, "{report:?}");
    let after = pair.owner_task(&task);
    assert_eq!(after["crew"], "luna", "{after:#}");
    assert_eq!(after["crew_source"], "backfill:admission", "{after:#}");
}

/// [ORB-19624] The backfill leaves a task alone when its newest local run
/// selected no crew after its claimed leaf settled: the older settlement is
/// not the latest delivery, so its crew must not replace the task's.
fn backfill_ignores_a_settlement_older_than_a_newer_run_without_a_crew_selection() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    // Store the settlement without the settle write-back, like a claim that
    // settled before the owner wrote leaf crews back: the record keeps the
    // crew, the task keeps its own.
    let context = ClaimInvocation::trusted_worker(
        claim.task_id.clone(),
        claim.claim_id.clone(),
        claim.executed_on.machine_id.clone(),
        Some(ClaimRun {
            machine_id: claim.executed_on.machine_id.clone(),
            run_id: leaf.clone(),
        }),
    );
    task::mutate_execution_claim(
        pair.wire.owner.host(),
        Some(&context),
        "backfill-fixture-fail",
        &ClaimMutation::Fail(ClaimEvidence {
            summary: Some("leaf failed".into()),
            crew: Some("luna".into()),
            ..Default::default()
        }),
    )
    .expect("a direct claim failure stores its settlement");
    assert_eq!(pair.owner_task(&task)["crew"], "sol");
    let settled_at = task::inspect_execution_claims(pair.wire.owner.stored())
        .expect("owner claims")
        .into_iter()
        .find(|inspection| inspection.claim.task_id == task)
        .and_then(|inspection| inspection.settlement)
        .map(|settlement| {
            chrono::DateTime::parse_from_rfc3339(&settlement.settled_at)
                .expect("settlement timestamp")
                .with_timezone(&Utc)
        })
        .expect("the settled claim");
    // A newer owner-local delivery run that selected no crew: its input names
    // the task but carries no crew selection, and it keeps no run state.
    let store = orbit_core::runtime::JobRuns::shared(
        pair.wire
            .owner
            .stored()
            .sqlite_store()
            .expect("owner store"),
        pair.wire
            .owner
            .base()
            .workspace_id()
            .expect("owner workspace"),
    );
    let inserted = store
        .insert_job_run(
            "task_local_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_id": task})),
            None,
        )
        .expect("a newer owner-local run");
    // `insert_job_run` stamps `created_at` itself, so lift the run strictly
    // past the settlement when the clock did not move between the two writes.
    if inserted.created_at <= settled_at {
        let mut run = inserted.clone();
        run.created_at = settled_at + chrono::Duration::seconds(1);
        run.scheduled_at = run.created_at;
        pair.wire
            .owner
            .stored()
            .sqlite_store()
            .expect("owner store")
            .write(|tx| {
                tx.job_run().put(
                    &pair
                        .wire
                        .owner
                        .base()
                        .workspace_id()
                        .expect("owner workspace"),
                    &run,
                    None,
                )
            })
            .expect("the newer run stays newer");
    }
    let report = crew_pool::backfill_admitted_task_crews(pair.wire.owner.stored())
        .expect("backfill runs over the newer run");
    assert!(
        report.tasks.iter().all(|change| change.task_id != task),
        "{report:?}"
    );
    let after = pair.owner_task(&task);
    assert_eq!(after["crew"], "sol", "{after:#}");
    assert_ne!(
        after["crew_source"], "backfill:admission",
        "the older settlement must not write back: {after:#}"
    );
}

/// [ORB-23825] A follower reports its leaf's reasoning effort beside the
/// settlement, and the owner's implementer scorecard counts the pulled
/// attempt, which has no local job run, under it: a wire name under that
/// name, `provider_default` under the provider default (a null effort), and
/// no field, as
/// an older follower sends, under `unknown`. The report is attribution only:
/// every variant settles to the same phase and task status.
fn settle_reporting_effort(effort: Option<Value>, expected: &Value) {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    let mut input = json!({
        "claim_id": claim.claim_id,
        "run_id": leaf,
        "settlement": ClaimMutation::Fail(ClaimEvidence {
            summary: Some("leaf failed".into()),
            ..Default::default()
        }),
        "crew": "sol",
        "crew_model": "model-pulled",
    });
    if let Some(effort) = effort {
        input["reasoning_effort"] = effort;
    }
    let settled = pair
        .wire
        .call("", "orbit.drain.claim.settle", input)
        .expect("the owner accepts the settlement");
    assert_eq!(settled["phase"], "failed", "{settled}");
    assert_eq!(pair.owner_status(&task), "blocked");

    let card = orbit_core::adapter::tool_execution::run_tool(
        &pair.wire.owner,
        "orbit.agents.scorecard",
        json!({"role": "implementers"}),
    )
    .expect("owner scorecard");
    let rows: Vec<&Value> = card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["model"] == "model-pulled")
        .collect();
    assert_eq!(rows.len(), 1, "one row for the pulled attempt: {card:#}");
    assert_eq!(rows[0]["reasoning_effort"], *expected, "{card:#}");
}

fn a_pulled_attempt_counts_under_the_effort_its_follower_reported() {
    settle_reporting_effort(Some(json!("high")), &json!("high"));
}

fn a_pulled_attempt_reported_at_the_provider_default_counts_under_a_null_effort() {
    settle_reporting_effort(Some(json!("provider_default")), &Value::Null);
}

fn a_pulled_attempt_whose_follower_reports_no_effort_stays_unknown() {
    settle_reporting_effort(None, &json!("unknown"));
}

/// [ORB-23825] A follower whose leaf launched its implementing agent at
/// `high` reports that effort when it settles the claim, from its own launch
/// record, and the owner's implementer scorecard counts the pulled attempt
/// under it.
fn a_follower_reports_its_leafs_recorded_effort_on_settlement() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);

    // Keep this fixture from signalling the test process used as the fake
    // worker, as the operator cancel scenario does.
    let mut run = pair.follower_jobs.get_job_run(&leaf).unwrap().unwrap();
    run.pid = None;
    run.pid_start_time = None;
    let workspace = pair.follower.base().workspace_id().unwrap();
    let store = pair.follower.stored().sqlite_store().unwrap();
    store
        .write(|tx| tx.job_run().put(&workspace, &run, None))
        .unwrap();
    store
        .write(|tx| {
            tx.invocation().insert_agent_execution(
                &workspace,
                &leaf,
                "implement_one",
                "fixture",
                run.crew_model.as_deref(),
                &orbit_types::telemetry::AgentExecutionIdentity {
                    crew: Some("sol".into()),
                    reasoning_effort: Some(orbit_types::identity::ReasoningEffort::High),
                },
            )
        })
        .unwrap();

    orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &pair.follower,
        &leaf,
        "operator",
        "cli",
        None,
        false,
        false,
    )
    .expect("cancel claimed leaf");
    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    assert_eq!(settles[0]["reasoning_effort"], "high", "{:#}", settles[0]);
    assert_eq!(pair.owner_status(&task), "backlog");

    let card = orbit_core::adapter::tool_execution::run_tool(
        &pair.wire.owner,
        "orbit.agents.scorecard",
        json!({"role": "implementers"}),
    )
    .expect("owner scorecard");
    let efforts: Vec<&Value> = card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| &row["reasoning_effort"])
        .collect();
    assert_eq!(efforts, [&json!("high")], "{card:#}");
}

fn scorecard_stat<'a>(row: &'a Value, key: &str) -> &'a Value {
    &row["stats"]
        .as_array()
        .expect("row stats")
        .iter()
        .find(|stat| stat["key"] == key)
        .unwrap_or_else(|| panic!("missing stat {key} in {row:#}"))["value"]
}

fn record_follower_invocation(
    pair: &Pair,
    (leaf, task_id): (&str, &str),
    (activity_id, model, effort): (&str, &str, ReasoningEffort),
    usage: TokenUsage,
    provider_cost_usd: Option<f64>,
) {
    record_invocation(
        &pair.follower,
        (leaf, task_id),
        (activity_id, model, effort),
        usage,
        provider_cost_usd,
    );
}

fn record_invocation(
    runtime: &orbit_core::runtime::Run,
    (leaf, task_id): (&str, &str),
    (activity_id, model, effort): (&str, &str, ReasoningEffort),
    usage: TokenUsage,
    provider_cost_usd: Option<f64>,
) {
    let workspace = runtime.base().workspace_id().unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let execution_id = store
        .write(|tx| {
            tx.invocation().insert_agent_execution(
                &workspace,
                leaf,
                activity_id,
                "claude",
                Some(model),
                &AgentExecutionIdentity {
                    crew: Some("sol".into()),
                    reasoning_effort: Some(effort),
                },
            )
        })
        .unwrap();
    store
        .write(|tx| {
            tx.invocation().insert(
                &workspace,
                &InvocationInsertParams {
                    agent_execution_id: Some(execution_id),
                    job_run_id: leaf.to_string(),
                    activity_id: activity_id.to_string(),
                    agent: "claude".into(),
                    provider: Some("claude".into()),
                    account: None,
                    model: Some(model.to_string()),
                    task_ids: vec![task_id.to_string()],
                    trace: InvocationTrace {
                        duration_ms: 12_345,
                        usage,
                        tool_calls: Vec::new(),
                        tool_calls_incomplete: false,
                        provider_cost_usd,
                        provider_model: None,
                        long_prompt_requests: None,
                    },
                },
            )
        })
        .unwrap();
}

/// Complete landing of a follower-handed-off leaf on the owner so it counts
/// as a landed delivery on scorecards and Rank.
fn land_handed_off_leaf(pair: &Pair, delivered: TaskHandoff) {
    let owner = &pair.wire.owner;
    let claim = &orbit_core::app::review::distributed_claim_console(owner).unwrap()["claims"][0];
    let handoff_id = claim["handoff"]["handoff_id"].as_str().unwrap().to_string();
    let context = ClaimInvocation::trusted_operator(
        delivered.task_id.clone(),
        delivered.claim_id.clone(),
        "owner-landing".into(),
    )
    .with_handoff_observation(HandoffObservation {
        candidate: delivered.candidate.clone(),
        footprint_widening: vec![],
        required_commands: vec![],
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        light_delivery: Vec::new(),
    });
    task::mutate_execution_claim(
        owner.host(),
        Some(&context),
        "approve-landing",
        &ClaimMutation::ApproveHandoff {
            handoff_id: handoff_id.clone(),
            candidate: delivered.candidate.clone(),
        },
    )
    .unwrap();
    task::mutate_execution_claim(
        owner.host(),
        Some(&context),
        "dispatch-landing",
        &ClaimMutation::DispatchLanding {
            handoff_id: handoff_id.clone(),
            job_run_id: None,
        },
    )
    .unwrap();
    record_legacy_pr_completion(owner, &context, handoff_id);
    assert_eq!(pair.owner_status(&delivered.task_id), "done");
}

/// A follower-settled delivery reports its leaf run's invocation token and
/// cost telemetry idempotently on settlement, populating implementer
/// `cost_per_weighted_landed`, Rank cost coverage, `task_token_totals`, and
/// `orchestrator_invocation_metrics` on the owner without double-counting on
/// replay or mixing review spend into implementer cost.
fn a_follower_settled_delivery_populates_implementer_cost_and_rank_coverage() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task_id = pair.claimed_task(&leaf);
    let model = "claude-sonnet-5-6";

    // Stamp the leaf's resolved crew model to match the recorded invocation.
    let mut run = pair.follower_jobs.get_job_run(&leaf).unwrap().unwrap();
    run.crew_model = Some(model.into());
    let follower_ws = pair.follower.base().workspace_id().unwrap();
    pair.follower
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&follower_ws, &run, None))
        .unwrap();

    record_follower_invocation(
        &pair,
        (&leaf, &task_id),
        ("implement_one", model, ReasoningEffort::High),
        TokenUsage {
            input: 10_000,
            cache_read: 5_000,
            cache_create: 2_000,
            cache_create_1h: 0,
            output: 1_500,
        },
        Some(1.75),
    );
    // Review invocation must appear in task_tokens / Cost, but never inflate
    // implementer `cost_per_weighted_landed` or Rank cost per task.
    record_follower_invocation(
        &pair,
        (&leaf, &task_id),
        ("review", model, ReasoningEffort::High),
        TokenUsage {
            input: 4_000,
            cache_read: 1_000,
            cache_create: 0,
            cache_create_1h: 0,
            output: 500,
        },
        Some(0.50),
    );

    // A different local task can have the same host-local run ID.
    record_invocation(
        &pair.wire.owner,
        (&leaf, "unrelated-owner-task"),
        ("implement_one", model, ReasoningEffort::Low),
        TokenUsage {
            input: 100,
            output: 50,
            ..Default::default()
        },
        Some(100.0),
    );

    let delivered = handoff(&pair.admission(&leaf));
    pair.leaf_hands_off(&leaf);
    let settled = pair.pass(&drain);
    assert!(settled["error"].is_null(), "{settled}");

    let settles = pair.wire.calls("orbit.drain.claim.settle");
    assert_eq!(settles.len(), 1, "{settles:?}");
    let reported = settles[0]["invocations"]
        .as_array()
        .expect("settlement must carry invocations");
    assert_eq!(reported.len(), 2, "{:#}", settles[0]);
    assert_eq!(reported[0]["activity_id"], "implement_one");
    assert_eq!(reported[0]["provider_cost_usd"], 1.75);
    assert_eq!(reported[1]["activity_id"], "review");
    assert_eq!(reported[1]["provider_cost_usd"], 0.50);

    // Replaying the settlement must be idempotent and never duplicate cost or tokens.
    let replay = pair
        .wire
        .call("", "orbit.drain.claim.settle", settles[0].clone())
        .expect("replayed settlement succeeds");
    assert_eq!(replay["phase"], "handed_off", "{replay}");

    land_handed_off_leaf(&pair, delivered);

    // Implementers scorecard: cost_per_weighted_landed populated, zero missing
    // telemetry, and truthful follower_report effort provenance preserved.
    let card = orbit_core::adapter::tool_execution::run_tool(
        &pair.wire.owner,
        "orbit.agents.scorecard",
        json!({"role": "implementers"}),
    )
    .expect("owner implementers scorecard");
    let row = card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["model"] == model && row["reasoning_effort"] == "high")
        .unwrap_or_else(|| panic!("expected row for {model} @ high in {card:#}"));
    assert_eq!(
        scorecard_stat(row, "cost_missing_run_attempts"),
        &json!(0),
        "{row:#}"
    );
    assert_eq!(
        scorecard_stat(row, "cost_measured_attempts"),
        &json!(1),
        "{row:#}"
    );
    assert_eq!(
        scorecard_stat(row, "cost_per_weighted_landed"),
        &json!(1.75),
        "{row:#}"
    );
    assert_eq!(row["effort_sources"], json!({"follower_report": 1}));

    // Agents Rank: full cost coverage and cost_unknown = false.
    let rank_query = RankQuery::parse(Some("30d"), None, None, None, true).unwrap();
    let rank = orbit_core::app::agent::rank(&pair.wire.owner, &rank_query).expect("owner rank");
    let rank_row = rank["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["model"] == model)
        .unwrap_or_else(|| panic!("expected Rank row for {model} in {rank:#}"));
    assert_eq!(rank_row["cost"]["coverage"], json!(1.0), "{rank_row:#}");
    assert_eq!(
        rank_row["cost"]["cost_unknown"],
        json!(false),
        "{rank_row:#}"
    );
    assert_eq!(rank_row["cost"]["per_task"], json!(1.75), "{rank_row:#}");

    // task_tokens & Cost accounting include both follower invocations once.
    let tokens = pair
        .wire
        .owner
        .stored()
        .task_token_totals(None)
        .expect("task_token_totals");
    let task_totals = tokens
        .get(&task_id)
        .unwrap_or_else(|| panic!("missing task_token_totals for {task_id}: {tokens:#?}"));
    assert_eq!(task_totals.implement.invocation_count, 1);
    assert_eq!(task_totals.implement.normalized_token_total, 18_500);
    assert_eq!(task_totals.all.invocation_count, 2);
    assert_eq!(task_totals.all.normalized_token_total, 24_000);

    let metrics = pair
        .wire
        .owner
        .stored()
        .orchestrator_invocation_metrics(None, None)
        .expect("orchestrator_invocation_metrics");
    let total_invocations: u64 = metrics.buckets.iter().map(|b| b.invocation_count).sum();
    let total_provider_cost: f64 = metrics.buckets.iter().map(|b| b.provider_cost_usd).sum();
    assert_eq!(total_invocations, 3, "{metrics:#?}");
    assert!((total_provider_cost - 102.25).abs() < 1e-9, "{metrics:#?}");
    assert_eq!(
        tokens["unrelated-owner-task"]
            .implement
            .normalized_token_total,
        150
    );
}

fn an_unreadable_invocation_does_not_block_settlement() {
    assert_settlement_drops_only_one_invocation(
        json!({"crew": "sol", "reasoning_effort": "future-effort"}),
        "unreadable_entry",
        "invocations",
    );
}

fn an_invocation_with_an_overlong_crew_does_not_block_settlement() {
    assert_settlement_drops_only_one_invocation(
        json!({"crew": "é".repeat(101), "reasoning_effort": "high"}),
        "invalid_field",
        "execution.crew",
    );
}

fn assert_settlement_drops_only_one_invocation(execution: Value, kind: &str, field: &str) {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    let invocation = json!({
        "ts": chrono::Utc::now(),
        "activity_id": "implement_one",
        "provider": "claude",
        "model": "claude-sonnet-5-6",
        "input_tokens": 123,
        "execution": {"crew": "sol", "reasoning_effort": "high"},
    });
    let mut dropped = invocation.clone();
    dropped["input_tokens"] = json!(321);
    dropped["execution"] = execution;
    let input = json!({
        "claim_id": claim.claim_id,
        "run_id": leaf,
        "settlement": ClaimMutation::Fail(ClaimEvidence {
            summary: Some("follower leaf failed".into()),
            ..Default::default()
        }),
        "invocations": [dropped, invocation],
    });
    let mut wrong_run = input.clone();
    wrong_run["run_id"] = json!("jrun-another-leaf");
    let error = pair
        .wire
        .call("", "orbit.drain.claim.settle", wrong_run)
        .expect_err("discarded telemetry must not allow a mismatched run to settle");
    assert_eq!(
        error.claim_refusal(),
        Some(orbit_common::ClaimRefusalKind::StaleClaim)
    );

    let settled = pair
        .wire
        .call("", "orbit.drain.claim.settle", input)
        .expect("the bound follower should settle with its readable invocation");
    assert_eq!(settled["phase"], "failed");
    assert_eq!(
        settled["dropped_invocations"],
        json!([{"index": 0, "kind": kind, "field": field}])
    );
    let tokens = pair.wire.owner.stored().task_token_totals(None).unwrap();
    let usage = &tokens[&claim.task_id].implement;
    assert_eq!(usage.invocation_count, 1);
    assert_eq!(usage.normalized_token_total, 123);
}

crate::scenario_table!(
    settlement_drops_invalid_invocation_scenarios,
    an_unreadable_invocation_does_not_block_settlement,
    an_invocation_with_an_overlong_crew_does_not_block_settlement,
);

/// An older follower that omits `invocations` on settlement still settles
/// cleanly; the attempt remains counted as missing telemetry rather than
/// failing the settlement.
fn an_older_follower_omitting_invocations_still_settles_cleanly() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task_id = pair.claimed_task(&leaf);
    record_invocation(
        &pair.wire.owner,
        (&leaf, "unrelated-owner-task"),
        ("implement_one", "claude-sonnet-5-6", ReasoningEffort::Low),
        TokenUsage {
            input: 100,
            ..Default::default()
        },
        Some(100.0),
    );
    let record = pair.admission(&leaf);
    let claim = record.receipt.as_ref().unwrap().claim.as_ref().unwrap();
    let input = json!({
        "claim_id": claim.claim_id,
        "run_id": leaf,
        "settlement": ClaimMutation::Fail(ClaimEvidence {
            summary: Some("legacy follower failed".into()),
            ..Default::default()
        }),
        "crew": "sol",
        "crew_model": "claude-sonnet-5-6",
        "reasoning_effort": "high",
    });
    let settled = pair
        .wire
        .call("", "orbit.drain.claim.settle", input)
        .expect("older follower settlement without invocations must succeed");
    assert_eq!(settled["phase"], "failed", "{settled}");
    assert_eq!(pair.owner_status(&task_id), "blocked");

    let card = orbit_core::adapter::tool_execution::run_tool(
        &pair.wire.owner,
        "orbit.agents.scorecard",
        json!({"role": "implementers"}),
    )
    .expect("owner scorecard");
    let row = card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["model"] == "claude-sonnet-5-6")
        .unwrap_or_else(|| panic!("expected row in {card:#}"));
    assert_eq!(row["reasoning_effort"], "high");
    assert_eq!(row["effort_sources"], json!({"follower_report": 1}));
    assert_eq!(scorecard_stat(row, "cost_missing_run_attempts"), &json!(1));
    assert_eq!(
        scorecard_stat(row, "cost_per_weighted_landed"),
        &Value::Null
    );
}

/// An in-flight pulled attempt has no settlement record, so the bare
/// drain run id its `pulled_by` note names must not resolve to an
/// owner-local run that happens to share it: the attempt keeps the
/// displayed run id, but neither that run's effort nor its cost.
fn an_unsettled_pulled_attempt_does_not_inherit_a_colliding_owner_runs_effort_or_cost() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let _claimed = pair.claimed_task(&leaf);

    // The claim is still in flight: nothing settles it, so the owner's
    // scorecard claims hold no runner for it. An owner-local delivery
    // run sharing the follower drain's bare run id records its own
    // implementing invocation at low effort for a different task.
    record_invocation(
        &pair.wire.owner,
        (&drain, "unrelated-owner-task"),
        ("implement_one", "claude-sonnet-5-6", ReasoningEffort::Low),
        TokenUsage {
            input: 100,
            output: 50,
            ..Default::default()
        },
        Some(100.0),
    );

    let card = orbit_core::adapter::tool_execution::run_tool(
        &pair.wire.owner,
        "orbit.agents.scorecard",
        json!({"role": "implementers"}),
    )
    .expect("owner scorecard");
    let rows: Vec<&Value> = card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["model"] == "model unknown")
        .collect();
    assert_eq!(rows.len(), 1, "one row for the pulled attempt: {card:#}");
    let row = rows[0];
    assert_eq!(row["reasoning_effort"], json!("unknown"), "{row:#}");
    assert_eq!(
        scorecard_stat(row, "cost_measured_attempts"),
        &json!(0),
        "{row:#}"
    );
    assert_eq!(
        scorecard_stat(row, "cost_missing_run_attempts"),
        &json!(1),
        "{row:#}"
    );
    assert_eq!(
        scorecard_stat(row, "cost_per_weighted_landed"),
        &Value::Null,
        "{row:#}"
    );
}

/// A follower's late report (`orbit.drain.claim.effort` via
/// `backfill_claimed_leaf_effort`) backfills invocation telemetry for a
/// settled claim idempotently, derives USD cost from token buckets when
/// `provider_cost_usd` is absent, and refuses conflicting telemetry.
fn a_followers_late_report_backfills_invocations_with_derived_cost_idempotently() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task_id = pair.claimed_task(&leaf);
    let claim_id = pair
        .admission(&leaf)
        .receipt
        .unwrap()
        .claim
        .unwrap()
        .claim_id;
    let model = "claude-sonnet-5-6";

    let mut run = pair.follower_jobs.get_job_run(&leaf).unwrap().unwrap();
    run.pid = None;
    run.pid_start_time = None;
    run.crew_model = Some(model.into());
    let follower_ws = pair.follower.base().workspace_id().unwrap();
    pair.follower
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&follower_ws, &run, None))
        .unwrap();

    // Settle before the invocation is recorded (simulating a claim settled by
    // an older follower before invocation telemetry existed).
    orbit_core::app::run::cancel_job_run_with_options_and_policy(
        &pair.follower,
        &leaf,
        "operator",
        "cli",
        None,
        false,
        false,
    )
    .expect("cancel claimed leaf");

    // Record an invocation with token buckets and NO provider_cost_usd so the
    // owner must derive cost from the price table (`claude-sonnet-5-6`).
    record_follower_invocation(
        &pair,
        (&leaf, &task_id),
        ("implement_one", model, ReasoningEffort::High),
        TokenUsage {
            input: 1_000_000,
            cache_read: 0,
            cache_create: 0,
            cache_create_1h: 0,
            output: 100_000,
        },
        None,
    );

    let first = orbit_core::app::agent::backfill_claimed_leaf_effort(&pair.follower)
        .expect("first late backfill");
    assert_eq!((first.recorded, first.replayed), (1, 0), "{first:#?}");

    // Second run is a clean idempotent replay.
    let second = orbit_core::app::agent::backfill_claimed_leaf_effort(&pair.follower)
        .expect("second late backfill");
    assert_eq!((second.recorded, second.replayed), (0, 1), "{second:#?}");

    let card = orbit_core::adapter::tool_execution::run_tool(
        &pair.wire.owner,
        "orbit.agents.scorecard",
        json!({"role": "implementers"}),
    )
    .expect("owner scorecard");
    let row = card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["model"] == model && row["reasoning_effort"] == "high")
        .unwrap_or_else(|| panic!("expected row for {model} @ high in {card:#}"));
    assert_eq!(
        scorecard_stat(row, "cost_missing_run_attempts"),
        &json!(0),
        "{row:#}"
    );
    assert_eq!(
        scorecard_stat(row, "cost_measured_attempts"),
        &json!(1),
        "{row:#}"
    );

    // Conflicting invocations for the same claim are refused and leave held
    // telemetry untouched.
    let conflict = pair
        .wire
        .call(
            "",
            "orbit.drain.claim.effort",
            json!({
                "claim_id": claim_id,
                "run_id": leaf,
                "reasoning_effort": "high",
                "crew": "sol",
                "crew_model": model,
                "invocations": [{
                    "ts": Utc::now().to_rfc3339(),
                    "activity_id": "implement_one",
                    "provider": "claude",
                    "model": model,
                    "duration_ms": 999,
                    "input_tokens": 1,
                    "output_tokens": 1,
                    "provider_cost_usd": 99.0,
                }],
            }),
        )
        .expect_err("conflicting invocations must be refused");
    assert!(
        conflict.to_string().contains("invocations_conflict"),
        "{conflict}"
    );
}

/// A legacy `LeafInvocations` row stored before crew names were capped at 200
/// bytes may retain an overlong-crew entry alongside valid entries. Replaying
/// that report (either raw or already sanitized) must stay idempotent without
/// altering historical usage totals or blocking late model reporting, while
/// genuinely different current telemetry is still refused as
/// `invocations_conflict`.
fn a_legacy_mixed_crew_invocation_row_replays_idempotently_and_rejects_conflicts() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task_id = pair.claimed_task(&leaf);
    let claim_id = pair
        .admission(&leaf)
        .receipt
        .unwrap()
        .claim
        .unwrap()
        .claim_id;
    let model = "claude-sonnet-5-6";

    let settled = pair
        .wire
        .call(
            "",
            "orbit.drain.claim.settle",
            json!({
                "claim_id": claim_id,
                "run_id": leaf,
                "settlement": ClaimMutation::Fail(ClaimEvidence {
                    summary: Some("legacy follower failed".into()),
                    ..Default::default()
                }),
                "crew": "sol",
                "reasoning_effort": "high",
            }),
        )
        .expect("settle without model or invocations");
    assert_eq!(settled["phase"], "failed", "{settled}");

    let ts = Utc::now().to_rfc3339();
    let overlong_crew = "c".repeat(205);
    let legacy_overlong = json!({
        "ts": ts,
        "activity_id": "implement_one",
        "provider": "claude",
        "model": model,
        "duration_ms": 500,
        "input_tokens": 300,
        "output_tokens": 50,
        "provider_cost_usd": 0.25,
        "execution": {"crew": overlong_crew, "reasoning_effort": "high"},
    });
    let valid_entry = json!({
        "ts": ts,
        "activity_id": "implement_one",
        "provider": "claude",
        "model": model,
        "duration_ms": 1200,
        "input_tokens": 1000,
        "output_tokens": 200,
        "provider_cost_usd": 0.75,
        "execution": {"crew": "sol", "reasoning_effort": "high"},
    });

    // Seed the immutable legacy row as saved under the previous sanitizer.
    let owner_ws = pair.wire.owner.base().workspace_id().unwrap();
    let legacy_payload = json!({
        "machine_id": FOLLOWER,
        "run_id": leaf,
        "task_id": task_id,
        "invocations": [legacy_overlong, valid_entry],
        "recorded_at": ts,
    });
    let conn =
        rusqlite::Connection::open(pair.wire.owner.base().global_root().join("orbit.db")).unwrap();
    conn.execute(
        "INSERT INTO task_coordination_rows \
         (workspace_id, kind, row_id, payload_json, journal_id, created_at) \
         VALUES (?1, 'distributed-leaf-invocations-v1', ?2, ?3, 'fixture', ?4)",
        rusqlite::params![owner_ws, claim_id, legacy_payload.to_string(), ts],
    )
    .unwrap();

    let totals_before = pair.wire.owner.stored().task_token_totals(None).unwrap();
    let usage_before = &totals_before[&task_id].implement;
    assert_eq!(usage_before.invocation_count, 2);
    assert_eq!(usage_before.normalized_token_total, 1550);

    // 1. Replaying the original mixed list (un-upgraded follower) succeeds
    //    idempotently and allows admissible late model reporting to commit.
    let raw_replay = pair
        .wire
        .call(
            "",
            "orbit.drain.claim.effort",
            json!({
                "claim_id": claim_id,
                "run_id": leaf,
                "reasoning_effort": "high",
                "crew": "sol",
                "crew_model": model,
                "invocations": [legacy_overlong, valid_entry],
            }),
        )
        .expect("replaying legacy mixed invocation list must succeed");
    assert_eq!(raw_replay["outcome"], "replayed", "{raw_replay}");
    assert_eq!(raw_replay["model_outcome"], "recorded", "{raw_replay}");
    assert_eq!(
        raw_replay["invocations_outcome"], "replayed",
        "{raw_replay}"
    );

    // 2. Replaying the sanitized bounded subset (upgraded follower) also stays
    //    idempotent and leaves historical usage totals unaltered.
    let sanitized_replay = pair
        .wire
        .call(
            "",
            "orbit.drain.claim.effort",
            json!({
                "claim_id": claim_id,
                "run_id": leaf,
                "reasoning_effort": "high",
                "crew": "sol",
                "crew_model": model,
                "invocations": [valid_entry],
            }),
        )
        .expect("replaying sanitized invocation subset must succeed");
    assert_eq!(
        sanitized_replay["invocations_outcome"], "replayed",
        "{sanitized_replay}"
    );
    assert_eq!(
        sanitized_replay["model_outcome"], "replayed",
        "{sanitized_replay}"
    );

    let totals_after = pair.wire.owner.stored().task_token_totals(None).unwrap();
    let usage_after = &totals_after[&task_id].implement;
    assert_eq!(usage_after.invocation_count, usage_before.invocation_count);
    assert_eq!(
        usage_after.normalized_token_total,
        usage_before.normalized_token_total
    );

    // 3. Genuinely different current telemetry is still refused.
    let mut different_entry = valid_entry.clone();
    different_entry["input_tokens"] = json!(9999);
    let conflict = pair
        .wire
        .call(
            "",
            "orbit.drain.claim.effort",
            json!({
                "claim_id": claim_id,
                "run_id": leaf,
                "reasoning_effort": "high",
                "crew": "sol",
                "crew_model": model,
                "invocations": [different_entry],
            }),
        )
        .expect_err("genuinely different telemetry must still conflict");
    assert!(
        conflict.to_string().contains("invocations_conflict"),
        "{conflict}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    another_session_machine_cannot_bind_or_settle_a_followers_claim_scenarios,
    another_session_machine_cannot_bind_or_settle_a_followers_claim,
    a_launch_failure_cancels_the_leaf_holds_the_task_and_suppresses_the_host,
    operator_cancelled_claimed_leaf_returns_to_backlog_with_reason,
    lost_pull_and_bind_replies_recover_the_same_claim_and_leaf_exactly_once,
    a_settlement_whose_reply_is_lost_is_redelivered_and_applied_once,
    a_recovered_claim_closes_its_pending_handoff_before_observing_the_pr,
    a_settlement_the_owner_refuses_while_holding_its_claim_backs_off_until_it_accepts,
    a_new_policy_refusal_holds_new_claims_but_reconciles_other_pending_records,
    an_operator_stop_delivers_a_refused_settlement_without_waiting_for_its_backoff,
    a_pending_settlement_is_retried_after_an_owner_outage_before_the_drain_ends,
    a_forced_release_the_owner_missed_is_delivered_by_the_clock_sweep,
    a_replayed_fail_settlement_after_a_crew_update_leaves_the_newer_crew_unchanged,
    a_replayed_release_settlement_after_a_crew_update_leaves_the_newer_crew_unchanged,
    an_overlapping_fail_replay_leaves_the_crew_chosen_after_the_settlement_unchanged,
    a_fail_settlement_reporting_its_crew_in_evidence_writes_it_back,
    backfill_recovers_a_settled_claimed_leafs_crew_from_its_settlement,
    backfill_ignores_a_settlement_older_than_a_newer_run_without_a_crew_selection,
    a_pulled_attempt_counts_under_the_effort_its_follower_reported,
    a_pulled_attempt_reported_at_the_provider_default_counts_under_a_null_effort,
    a_pulled_attempt_whose_follower_reports_no_effort_stays_unknown,
    a_follower_reports_its_leafs_recorded_effort_on_settlement,
    a_follower_settled_delivery_populates_implementer_cost_and_rank_coverage,
    an_older_follower_omitting_invocations_still_settles_cleanly,
    an_unsettled_pulled_attempt_does_not_inherit_a_colliding_owner_runs_effort_or_cost,
    a_followers_late_report_backfills_invocations_with_derived_cost_idempotently,
    a_legacy_mixed_crew_invocation_row_replays_idempotently_and_rejects_conflicts
);

#[cfg(unix)]
crate::scenario_table!(
    delivery_refused_settlement_scenarios,
    a_delivery_refused_settlement_backs_off_closes_and_lets_other_work_proceed,
);
