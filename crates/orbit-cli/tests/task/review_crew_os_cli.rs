//! After-landing review crews and the review task's `os:` tags: a pool member
//! whose executor cannot run under the `delivery-code-review` definition's
//! `os:` tags is never drawn, and a pool with no member left holds the
//! claimed batch as one visible stall that clears itself once configuration
//! admits a crew. A batch an earlier mint failure left claimed with no action
//! is minted by the next tick.

use chrono::{Duration, Utc};
use orbit_core::app::automation::{consumer_key, evaluate_auto_task};
use orbit_core::app::task;
use orbit_types::workflow::automation::BatchState;
use serde_json::{Value, json};
use std::fs;
use std::io::Write as _;

use crate::auto_task_lifecycle_cli::git;
use crate::isolated_cli_fixture::Fixture;
use crate::review_after_landing_cli::{
    commit, enable_review_crew, in_isolated_child, land_and_evaluate, open_runtime, retag,
    retarget, set_policy, toggle, trigger,
};

const CONSUMER: &str = "delivery-code-review";

const POOL_KEY: &str = "workflow.purpose_crews.review";

/// A second crew on the `muse` executor beside the seeded `muse-wonder`; the
/// fixture explicitly pins that executor to `host_os: macos` (the shipped muse
/// asset itself is unrestricted).
const MUSE_CREWS: &str = r#"
[crews.muse-calm]
model = "muse-spark-1.3"
provider = "muse"
"#;

/// A workspace whose after-landing consumer mints review tasks tagged
/// `os:linux`, with the muse crews defined and `haiku` and `sonnet` enabled.
/// Pin the seeded `muse` executor to macOS only, so these cases exercise the
/// general crew→OS contract with a constrained executor.
fn pin_muse_macos_only(fixture: &Fixture) {
    let runtime = open_runtime(fixture);
    let mut muse = runtime
        .stored()
        .list_executor_defs()
        .expect("list executors")
        .into_iter()
        .find(|def| def.name == "muse")
        .expect("muse seeded");
    muse.host_os = Some(std::collections::BTreeSet::from([
        orbit_types::task::HostOs::Macos,
    ]));
    runtime
        .stored()
        .upsert_executor_def(&muse)
        .expect("pin muse host_os");
}

fn linux_tagged_consumer() -> Fixture {
    let fixture = Fixture::new();
    pin_muse_macos_only(&fixture);
    enable_review_crew(&fixture);
    set_policy(&fixture, "crews.haiku.enabled", "true");
    set_policy(&fixture, "crews.muse-wonder.enabled", "true");
    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(fixture.root.join("config.toml"))
        .unwrap()
        .write_all(MUSE_CREWS.as_bytes())
        .unwrap();
    retag(
        &fixture,
        &["delivery-code-review", "no-diff-expected", "os:linux"],
    );
    git(&fixture, &["checkout", "-b", "fixture-delivery"]);
    commit(&fixture, "baseline\n");
    retarget(&fixture, &trigger());
    toggle(&fixture, "on");
    fixture
}

/// Put the consumer's batch back in the shape a failed mint leaves: claimed
/// under `action_key`, with no action.
pub(super) fn reclaim(runtime: &orbit_core::runtime::Run, action_key: &str) {
    let consumer = consumer_key(runtime.stored(), "auto-task", CONSUMER).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let before = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))
        .unwrap()
        .unwrap();
    let mut claimed = before.clone();
    claimed.generation += 1;
    let attempt = claimed.active.as_mut().expect("a batch is active");
    attempt.action_key = action_key.to_string();
    attempt.action_id = None;
    attempt.state = BatchState::Claimed;
    assert!(
        store
            .write(
                |tx| orbit_core::test_support::automation_checkpoint::commit_state(
                    tx, &before, &claimed, None
                )
            )
            .unwrap()
    );
}

/// Evaluate once, which must not fail, and return the crew of the review
/// task the resumed claim minted.
pub(super) fn minted_crew(fixture: &Fixture, runtime: &orbit_core::runtime::Run) -> String {
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    let diagnostic = evaluate_auto_task(runtime, &definition, false, Utc::now())
        .expect("a resumed claim evaluates without an error");
    let task_id = diagnostic
        .state
        .and_then(|state| state.active)
        .and_then(|active| active.action_id)
        .unwrap_or_else(|| panic!("the resumed claim mints: {}", diagnostic.reason));
    let task = fixture.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(task["crew_source"], POOL_KEY, "{task}");
    task["crew"].as_str().unwrap().to_string()
}

/// Evaluate the consumer one hour after its last held tick, so the stall it has
/// held since then escalates, and return the body of the friction filed for it.
pub(super) fn escalated_hold_body(fixture: &Fixture, runtime: &orbit_core::runtime::Run) -> String {
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    let later = Utc::now() + Duration::minutes(61);
    let held = evaluate_auto_task(runtime, &definition, false, later)
        .expect("a held batch does not fail the tick");
    assert_eq!(held.reason, "stalled: crew_os_ineligible");
    let frictions = fixture.json(&["friction", "list", "--status", "all", "--json"]);
    let filed = frictions
        .as_array()
        .unwrap()
        .iter()
        .find(|friction| {
            friction["title"]
                .as_str()
                .is_some_and(|title| title.contains("is stalled on delivery-code-review"))
        })
        .unwrap_or_else(|| panic!("the escalated hold is filed as a friction: {frictions}"));
    let id = filed["id"].as_str().unwrap().to_string();
    let shown = fixture.json(&["friction", "show", &id, "--json"]);
    shown["body"].as_str().unwrap().to_string()
}

/// [ORB-17104] The owner's pool drew `muse-wonder` for a batch whose review
/// task is tagged `os:linux`, and every retry of that batch drew it again, so
/// its mint failed on every tick. Weighted far above the other members, it is
/// still never drawn, for any batch, and a batch left claimed with no action
/// by such a failure is minted on the next tick.
#[test]
fn a_review_crew_no_host_can_run_under_the_tags_is_never_drawn() {
    const TEST: &str =
        "review_crew_os_cli::a_review_crew_no_host_can_run_under_the_tags_is_never_drawn";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = linux_tagged_consumer();
    set_policy(
        &fixture,
        "workflow.purpose_crews.review",
        r#"["muse-wonder:1000", "sonnet:1", "haiku:1"]"#,
    );
    let runtime = open_runtime(&fixture);
    let first = land_and_evaluate(&fixture, &runtime, "landed\n")
        .expect("a pool with eligible members mints the batch");
    let task = fixture.json(&["task", "show", &first, "--json"]);
    assert_ne!(task["crew"], "muse-wonder", "{task}");

    let mut drawn = std::collections::BTreeSet::new();
    for batch in 0..12 {
        let key = format!("automation:fixture-batch-{batch}:1");
        reclaim(&runtime, &key);
        let crew = minted_crew(&fixture, &runtime);
        assert!(
            crew == "sonnet" || crew == "haiku",
            "batch {key} carries a crew a linux host can run, not {crew}"
        );

        // The same batch drawn again, once its first task is gone, carries
        // the same crew.
        let consumer = consumer_key(runtime.stored(), "auto-task", CONSUMER).unwrap();
        let minted = runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .and_then(|state| state.active)
            .and_then(|active| active.action_id)
            .unwrap();
        task::delete_task(runtime.stored(), &minted).unwrap();
        reclaim(&runtime, &key);
        assert_eq!(
            minted_crew(&fixture, &runtime),
            crew,
            "a retried draw for {key} is deterministic"
        );
        drawn.insert(crew);
    }
    assert_eq!(
        drawn.len(),
        2,
        "the draw still spreads over every eligible member: {drawn:?}"
    );
}

/// [ORB-17104] With every pool member excluded by the tags, ticks report one
/// typed stall instead of failing, every read surface names the excluded
/// crews, and changing the pool or the tags mints the held batch with no
/// operator recovery. The definition's own crew never replaces the pool, and
/// `update` and `show` say so.
#[test]
fn a_pool_no_host_can_run_holds_the_batch_until_configuration_admits_a_crew() {
    const TEST: &str = "review_crew_os_cli::a_pool_no_host_can_run_holds_the_batch_until_configuration_admits_a_crew";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = linux_tagged_consumer();
    set_policy(
        &fixture,
        "workflow.purpose_crews.review",
        r#"["muse-wonder", "muse-calm"]"#,
    );

    // The definition names its own crew; the pool still decides.
    if crate::confined_answer::defer_confined_answer(TEST) {
        return;
    }
    let updated =
        fixture.json_as_operator(&["auto-task", "update", CONSUMER, "--crew", "haiku", "--json"]);
    let warnings = updated["warnings"].as_array().cloned().unwrap_or_default();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.as_str().is_some_and(|text| text.contains(POOL_KEY))),
        "update says the pool replaces the definition's crew: {updated}"
    );
    let text = fixture
        .command(&["auto-task", "update", CONSUMER, "--crew", "haiku"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&text.get_output().stdout).into_owned();
    assert!(stdout.contains(POOL_KEY), "{stdout}");

    let runtime = open_runtime(&fixture);
    assert_eq!(
        land_and_evaluate(&fixture, &runtime, "landed\n"),
        None,
        "no review task is minted with a crew no host can run"
    );
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    for _ in 0..2 {
        let held = evaluate_auto_task(&runtime, &definition, false, Utc::now())
            .expect("a held batch does not fail the tick");
        assert_eq!(held.reason, "stalled: crew_os_ineligible");
    }

    let shown = fixture.json(&["auto-task", "show", CONSUMER, "--json"]);
    assert!(
        shown["crew_overridden"]
            .as_str()
            .is_some_and(|note| note.contains(POOL_KEY)),
        "{shown}"
    );
    assert_eq!(shown["automation"]["reason"], "stalled: crew_os_ineligible");
    let stall = &shown["automation"]["state"]["stall"];
    assert_eq!(stall["reason"], "crew_os_ineligible", "{shown}");
    let hold = &stall["crew_hold"];
    assert_eq!(hold["definition"], CONSUMER);
    assert_eq!(hold["pool_key"], POOL_KEY);
    assert_eq!(hold["os_tags"], json!(["os:linux"]));
    let mut excluded = hold["excluded"].as_array().unwrap().clone();
    excluded.sort_by_key(|crew| crew["crew"].as_str().unwrap().to_string());
    assert_eq!(
        Value::Array(excluded),
        json!([
            {"crew": "muse-calm", "executor": "muse", "host_os": ["macos"]},
            {"crew": "muse-wonder", "executor": "muse", "host_os": ["macos"]},
        ])
    );
    let text = fixture
        .command(&["auto-task", "show", CONSUMER])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&text.get_output().stdout).into_owned();
    let stalled = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("stalled:"))
        .unwrap_or_else(|| panic!("show prints the stall: {stdout}"));
    for named in ["muse-wonder", "muse-calm", "macos", "os:linux", POOL_KEY] {
        assert!(stalled.contains(named), "{named} in {stalled}");
    }

    let config = fixture.json(&["config", "show", "--json"]);
    let health = &config["review"]["after_landing"]["health"];
    assert!(
        health["stall"]
            .as_str()
            .is_some_and(|stall| stall.contains("muse-wonder") && stall.contains("os:linux")),
        "{config}"
    );
    assert!(
        health["problems"]
            .as_array()
            .is_some_and(|problems| problems
                .iter()
                .any(|problem| problem.as_str().unwrap().contains("muse-calm"))),
        "{config}"
    );

    // Past the escalation window the same hold is filed with the way out an OS
    // exclusion needs, and names no refused model.
    let body = escalated_hold_body(&fixture, &runtime);
    assert!(
        body.contains("change the definition's `os:` tags"),
        "{body}"
    );
    assert!(body.contains("os:linux"), "{body}");
    assert!(
        !body.contains("refused until"),
        "an OS-only hold names no refused model: {body}"
    );

    // Adding a crew a linux host can run to the pool mints the held batch on
    // the next tick.
    set_policy(
        &fixture,
        "workflow.purpose_crews.review",
        r#"["muse-wonder", "sonnet"]"#,
    );
    let runtime = open_runtime(&fixture);
    assert_eq!(
        minted_crew(&fixture, &runtime),
        "sonnet",
        "the pool, not haiku"
    );
    let consumer = consumer_key(runtime.stored(), "auto-task", CONSUMER).unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .unwrap()
            .stall
            .is_none()
    );

    // Held again, retagging the definition so the muse crews can run is
    // adopted over the never-minted claim, which is minted in the same tick.
    set_policy(
        &fixture,
        "workflow.purpose_crews.review",
        r#"["muse-wonder", "muse-calm"]"#,
    );
    let runtime = open_runtime(&fixture);
    reclaim(&runtime, "automation:fixture-held:1");
    let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    let held = evaluate_auto_task(&runtime, &definition, false, Utc::now()).unwrap();
    assert_eq!(held.reason, "stalled: crew_os_ineligible");
    retag(
        &fixture,
        &["delivery-code-review", "no-diff-expected", "os:macos"],
    );
    let runtime = open_runtime(&fixture);
    let crew = minted_crew(&fixture, &runtime);
    assert!(crew.starts_with("muse-"), "a pool member: {crew}");
    assert!(
        store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .unwrap()
            .stall
            .is_none()
    );
}

/// [ORB-17129] A parked compatible crew cannot admit a batch or clear an
/// existing OS hold. Adding a selectable compatible crew resumes that same
/// batch while the parked member stays out of the draw.
#[test]
fn parked_compatible_crews_hold_the_batch_until_a_positive_member_is_added() {
    const TEST: &str = "review_crew_os_cli::parked_compatible_crews_hold_the_batch_until_a_positive_member_is_added";
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = linux_tagged_consumer();
    set_policy(&fixture, POOL_KEY, r#"["muse-wonder:1", "sonnet:0"]"#);
    let runtime = open_runtime(&fixture);
    assert_eq!(
        land_and_evaluate(&fixture, &runtime, "landed\n"),
        None,
        "a parked compatible crew does not mint a review"
    );
    let initial = fixture.json(&["auto-task", "show", CONSUMER, "--json"]);
    assert_eq!(
        initial["automation"]["reason"],
        "stalled: crew_os_ineligible"
    );
    let active = initial["automation"]["state"]["active"].clone();
    assert_eq!(active["state"], "claimed", "{initial}");
    assert!(active["action_id"].is_null(), "{initial}");
    let stall = initial["automation"]["state"]["stall"].clone();
    assert_eq!(
        stall["crew_hold"]["excluded"],
        json!([{"crew": "muse-wonder", "executor": "muse", "host_os": ["macos"]}]),
        "only selectable crews contribute to the OS exclusion: {initial}"
    );

    // Exercise both repeated ticks and replacing an already-held pool with
    // one that adds a parked, OS-compatible crew.
    for pool in [
        r#"["muse-wonder:1", "sonnet:0"]"#,
        r#"["muse-wonder:1"]"#,
        r#"["muse-wonder:1", "sonnet:0"]"#,
    ] {
        set_policy(&fixture, POOL_KEY, pool);
        let runtime = open_runtime(&fixture);
        let definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
            .unwrap()
            .unwrap();
        let held = evaluate_auto_task(&runtime, &definition, false, Utc::now())
            .expect("parked crews neither fail a tick nor clear an existing OS hold");
        assert_eq!(held.reason, "stalled: crew_os_ineligible");
        let shown = fixture.json(&["auto-task", "show", CONSUMER, "--json"]);
        assert_eq!(shown["automation"]["state"]["active"], active);
        assert_eq!(shown["automation"]["state"]["stall"], stall);
    }
    let config = fixture.json(&["config", "show", "--json"]);
    assert!(
        config["review"]["after_landing"]["health"]["stall"]
            .as_str()
            .is_some_and(|text| text.contains("crew_os_ineligible")),
        "the hold is visible in review health: {config}"
    );

    set_policy(
        &fixture,
        POOL_KEY,
        r#"["muse-wonder:1", "sonnet:0", "haiku:1"]"#,
    );
    let runtime = open_runtime(&fixture);
    assert_eq!(minted_crew(&fixture, &runtime), "haiku");
    let resumed = fixture.json(&["auto-task", "show", CONSUMER, "--json"]);
    let state = &resumed["automation"]["state"];
    assert!(state["stall"].is_null(), "{resumed}");
    assert_eq!(state["active"]["batch"], active["batch"]);
    assert_eq!(state["active"]["action_key"], active["action_key"]);
    assert!(state["active"]["action_id"].is_string(), "{resumed}");
}

#[test]
fn crew_os_ineligible_stalls_scope_by_consumer_and_reopen_after_resolution() {
    const TEST: &str = concat!(
        "review_crew_os_cli::",
        "crew_os_ineligible_stalls_scope_by_consumer_and_reopen_after_resolution",
    );
    if !in_isolated_child(TEST) {
        return;
    }

    let fixture = linux_tagged_consumer();
    set_policy(&fixture, POOL_KEY, r#"["muse-wonder", "muse-calm"]"#);
    let runtime = open_runtime(&fixture);
    assert_eq!(
        land_and_evaluate(&fixture, &runtime, "landed\n"),
        None,
        "no review task is minted when every pool member is excluded"
    );

    let alpha_def = orbit_core::app::auto_task::auto_task_show(runtime.base(), CONSUMER)
        .unwrap()
        .unwrap();
    let t0 = Utc::now();
    let held_alpha_1 =
        evaluate_auto_task(&runtime, &alpha_def, false, t0).expect("initial hold must not fail");
    assert_eq!(held_alpha_1.reason, "stalled: crew_os_ineligible");

    let alpha_escalated_at = t0 + Duration::minutes(61);
    let esc_alpha_1 = evaluate_auto_task(&runtime, &alpha_def, false, alpha_escalated_at)
        .expect("escalated hold must not fail");
    assert_eq!(esc_alpha_1.reason, "stalled: crew_os_ineligible");
    let alpha_1 = esc_alpha_1
        .state
        .as_ref()
        .and_then(|state| state.stall.as_ref())
        .and_then(|stall| stall.friction_id.clone())
        .expect("escalated alpha stall files a friction");

    // Retrying alpha during the open episode reuses the same friction.
    let retry_alpha_1 = evaluate_auto_task(
        &runtime,
        &alpha_def,
        false,
        alpha_escalated_at + Duration::minutes(1),
    )
    .expect("retry hold must not fail");
    assert_eq!(
        retry_alpha_1
            .state
            .as_ref()
            .and_then(|state| state.stall.as_ref())
            .and_then(|stall| stall.friction_id.as_deref()),
        Some(alpha_1.as_str()),
        "retries during an open episode must reuse the open friction"
    );

    // A distinct consumer (second owning machine on the same repo/branch and
    // workspace friction store) files a separate friction instead of conflating.
    let beta_runtime = orbit_core::runtime::with_automation_machine_identity(
        open_runtime(&fixture),
        Some("second-host".into()),
    );
    let mut beta_def = alpha_def.clone();
    if let orbit_types::workflow::AutoTaskSchedule::Deliveries {
        deliveries_landed, ..
    } = &mut beta_def.schedule
    {
        deliveries_landed.owner_machine = Some("second-host".into());
    }
    let beta_base = evaluate_auto_task(&beta_runtime, &beta_def, false, t0).expect("beta baseline");
    assert_eq!(beta_base.reason, "baselined", "{beta_base:?}");
    let beta_state = beta_base.state.as_ref().expect("beta state");
    let beta_landed = commit(&fixture, "beta landed\n");
    beta_runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.automation()
                .insert_delivery_intent(&orbit_types::workflow::automation::Delivery {
                    key: format!(
                        "direct:{}:fixture-delivery:{}",
                        beta_state.repository, beta_landed.commit
                    ),
                    repository: beta_state.repository.clone(),
                    branch: "fixture-delivery".into(),
                    before: beta_state.observed.clone(),
                    after: beta_landed.clone(),
                    commits: vec![beta_landed.commit.clone()],
                    task_ids: vec![],
                    unattributed: Some(
                        orbit_types::workflow::automation::UNATTRIBUTED_NO_LANDING_TASK.into(),
                    ),
                    evidence_reference: format!("run:beta-fixture:{}", beta_landed.commit),
                    evidence_digest: "beta-fixture-digest".into(),
                    landed_at: t0 + Duration::seconds(10),
                })
        })
        .unwrap();
    let beta_held = evaluate_auto_task(&beta_runtime, &beta_def, false, t0 + Duration::seconds(10))
        .expect("beta hold");
    assert_eq!(
        beta_held.reason, "stalled: crew_os_ineligible",
        "{beta_held:?}"
    );
    let esc_beta = evaluate_auto_task(&beta_runtime, &beta_def, false, alpha_escalated_at)
        .expect("beta escalated hold");
    assert_eq!(
        esc_beta.reason, "stalled: crew_os_ineligible",
        "{esc_beta:?}"
    );
    let beta_1 = esc_beta
        .state
        .as_ref()
        .and_then(|state| state.stall.as_ref())
        .and_then(|stall| stall.friction_id.clone())
        .expect("escalated beta stall files a friction");
    assert_ne!(
        alpha_1, beta_1,
        "distinct consumers on the same repo/branch must not conflate non-divergence holds"
    );

    // Resolving alpha's first friction and clearing/re-triggering the hold
    // means the recurring stall episode must open a fresh open friction instead
    // of silently reusing the resolved record.
    fixture
        .command(&["friction", "update", &alpha_1, "--status", "resolved"])
        .assert()
        .success();
    set_policy(&fixture, POOL_KEY, r#"["muse-wonder", "sonnet"]"#);
    let runtime = open_runtime(&fixture);
    assert_eq!(minted_crew(&fixture, &runtime), "sonnet");
    set_policy(&fixture, POOL_KEY, r#"["muse-wonder", "muse-calm"]"#);
    let runtime = open_runtime(&fixture);
    reclaim(&runtime, "automation:fixture-recurring-held:1");
    let t2 = alpha_escalated_at + Duration::minutes(5);
    let held_alpha_2 = evaluate_auto_task(&runtime, &alpha_def, false, t2).expect("recurring hold");
    assert_eq!(held_alpha_2.reason, "stalled: crew_os_ineligible");
    let esc_alpha_2 = evaluate_auto_task(&runtime, &alpha_def, false, t2 + Duration::minutes(61))
        .expect("recurring escalated hold must not fail");
    let alpha_2 = esc_alpha_2
        .state
        .as_ref()
        .and_then(|state| state.stall.as_ref())
        .and_then(|stall| stall.friction_id.clone())
        .expect("recurring alpha stall files a fresh friction");
    assert_ne!(
        alpha_1, alpha_2,
        "recurring non-divergence stall must not reuse a resolved friction"
    );
    let retry_alpha_2 = evaluate_auto_task(&runtime, &alpha_def, false, t2 + Duration::minutes(62))
        .expect("retry of recurring episode");
    assert_eq!(
        retry_alpha_2
            .state
            .as_ref()
            .and_then(|state| state.stall.as_ref())
            .and_then(|stall| stall.friction_id.as_deref()),
        Some(alpha_2.as_str()),
        "retries of the new episode must reuse the new open friction"
    );

    let shown_alpha_2 = fixture.json(&["friction", "show", &alpha_2, "--json"]);
    assert_eq!(shown_alpha_2["status"], "open", "{shown_alpha_2}");
    let all = fixture.json(&["friction", "list", "--status", "all", "--json"]);
    assert_eq!(
        all.as_array().unwrap().len(),
        3,
        "expected alpha_1 (resolved), beta_1 (open), alpha_2 (open): {all}"
    );
}
