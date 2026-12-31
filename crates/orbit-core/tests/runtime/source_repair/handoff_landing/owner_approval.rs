//! Owner approval through the governed dashboard and the normal owner sweep.

use orbit_core::app::review::{
    self, Command, DashboardAction, DashboardWrite, DashboardWritten, DistributedClaimState,
    Outcome,
};
use orbit_types::task::TaskDecision;
use orbit_types::workflow::{COMPLETION_HELD_EVENT, DeliveryRefusal};

use super::*;
use crate::task_delivery::source_repair::held_publication::hold_completion;

const EXTRA_RULE: &str = "\n[[completion.hold]]\nname='another-rule'\npaths=['source.txt']";

fn run_rev(f: &Fixture, cmd: Command) -> Outcome {
    review::exec(
        &core_for_session(f.runtime.clone(), Session::new(true)),
        cmd,
    )
    .unwrap()
}

fn card(f: &Fixture) -> Value {
    let cmd = Command::ClaimConsole {
        task_id: Some(f.task.clone()),
        state: DistributedClaimState::All,
        detail: true,
    };
    let Outcome::ClaimConsole(d) = run_rev(f, cmd) else {
        panic!("no console")
    };
    d["owner_delivery"].clone()
}

fn reason(f: &Fixture) -> String {
    card(f)["reason"].as_str().unwrap().into()
}

fn press(f: &Fixture, v: &Value, key: &str, withdraw: bool) -> Result<Value, String> {
    let write = DashboardWrite::OwnerDelivery {
        task_id: f.task.clone(),
        version: v.clone(),
        request_id: key.into(),
        withdraw,
        reason: withdraw.then(|| "Stop".into()),
    };
    let act = Box::new(DashboardAction {
        write_caller: None,
        write,
    });
    match run_rev(f, Command::Dashboard(DashboardOrigin::default(), act)) {
        Outcome::Dashboard(DashboardWritten::Applied(v)) => Ok(v),
        Outcome::Dashboard(DashboardWritten::Failed(e)) => Err(e.to_string()),
        Outcome::Dashboard(DashboardWritten::Refused { message, .. }) => Err(message),
        _ => panic!("missing owner result"),
    }
}

fn reopen(f: &mut Fixture, forge: &Forge) {
    let global = f._root.path().join("global");
    let rt = orbit_core::composition::from_roots(&global, &f.repo.join(".orbit")).unwrap();
    let rt = orbit_core::runtime::with_automation_machine_identity(rt, Some("hm_fixture".into()));
    f.runtime = orbit_core::runtime::with_task_pr_forge(rt, Arc::new(forge.clone()));
}

fn set_base(forge: &Forge, sha: String) {
    let mut st = forge.state();
    st.pull
        .as_mut()
        .unwrap()
        .blockers
        .merge_base
        .as_mut()
        .unwrap()
        .base_sha = sha;
}

fn set_check(forge: &Forge, check: Option<&str>) {
    let mut st = forge.state();
    let c = &mut st.pull.as_mut().unwrap().blockers.pending_required_checks;
    c.clear();
    c.extend(check.map(str::to_string));
}

fn land(f: &Fixture) {
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
}

fn with_fixture(tag: bool, second: bool, body: impl FnOnce(Fixture, Forge, Value)) {
    let (mut f, _) = stopped_review_publication();
    if tag {
        hold_completion(&mut f, DeliveryRefusal::CompletionHeld);
    }
    let path = f.repo.join(".orbit/config.toml");
    let cfg = std::fs::read_to_string(&path).unwrap();
    let rule = ["paths=['source.txt']", "tags=['security']"][usize::from(tag)];
    let extra = ["", EXTRA_RULE][usize::from(second)];
    std::fs::write(
        &path,
        format!("{cfg}\n[[completion.hold]]\nname='protected'\n{rule}{extra}\n"),
    )
    .unwrap();
    let forge = Forge::for_fixture(&f);
    reopen(&mut f, &forge);
    if tag {
        let p = task::TaskUpdateParams {
            tags: Some(vec!["security".into()]),
            ..Default::default()
        };
        task::update_task_as_human(&f.runtime, &f.task, p, "operator".into()).unwrap();
    }
    set_base(&forge, f.base.clone());
    record_review_certificate(&f, &f.repo, &f.head, |_, _| {});
    let b = f.runtime.base();
    let hold = orbit_engine::candidate_commit_completion_hold(
        b.env(),
        b.completion_hold_rules(),
        &stored_task(&f),
        &f.repo,
        &f.base,
        &f.head,
        &f.source.run_id,
    )
    .unwrap()
    .expect("protected source");
    let ev = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
        .with_decision(Some(TaskDecision::CompletionHeld(hold)));
    let upd = TaskAutomationUpdate {
        append_history: vec![ev],
        ..Default::default()
    };
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(&f.task, upd)
        .unwrap();
    land(&f);
    let held = card(&f);
    assert!(
        held["version"].is_object(),
        "{held} {:?}",
        history(&f).last()
    );
    body(f, forge, held["version"].clone());
}

fn owner_lands_after_approval() {
    for tag in [true, false] {
        with_fixture(tag, false, |mut f, forge, v| {
            let p = task::TaskUpdateParams {
                comment: Some("retry: approve held PR".into()),
                ..Default::default()
            };
            task::update_task_as_human(&f.runtime, &f.task, p, "operator".into()).unwrap();
            land(&f);
            assert_eq!(forge.merges(), 0);
            let ap = press(&f, &v, "press", false).unwrap();
            assert_eq!(ap["operator"], json!("human"));
            assert_eq!(ap["version"]["hold"]["rule"], json!("protected"));
            assert!(ap["at"].is_string());
            for key in ["press", "again"] {
                assert_eq!(ap, press(&f, &v, key, false).unwrap());
            }
            reopen(&mut f, &forge);
            set_check(&forge, Some("test"));
            land(&f);
            assert_eq!(forge.merges(), 0);
            set_check(&forge, None);
            squash_on_merge(&f, &forge, &f.head);
            land(&f);
            assert_eq!(forge.merges(), 1, "{} {:?}", card(&f), history(&f).last());
            assert_status(&f, TaskStatus::Done, "approved");
            assert_eq!(ap, press(&f, &v, "press", false).unwrap());
            assert_eq!(forge.state().sends, 1);
        });
    }
}

fn guards_withdraw_refusal_and_uncertain_send() {
    with_fixture(true, true, |f, forge, v| {
        press(&f, &v, "approve", false).unwrap();
        assert!(reason(&f).contains("another-rule"));
        land(&f);
        assert_eq!(forge.merges(), 0);
    });
    with_fixture(false, false, |f, forge, v| {
        forge.set_head(&"b".repeat(40));
        assert!(press(&f, &v, "moved", false).is_err());
        forge.set_head(&f.head);
        press(&f, &v, "approve", false).unwrap();
        set_base(&forge, "c".repeat(40));
        land(&f);
        assert_eq!(forge.merges(), 0);
        assert!(!reason(&f).is_empty());
        let w = press(&f, &v, "withdraw", true).unwrap();
        assert_eq!(w["reason"], json!("Stop"));
        assert_eq!(w, press(&f, &v, "withdraw", true).unwrap());
        set_base(&forge, f.base.clone());
        assert!(press(&f, &v, "new-key", false).is_err());
        land(&f);
        assert_eq!(forge.merges(), 0);
    });
    with_fixture(false, false, |mut f, forge, v| {
        press(&f, &v, "approve", false).unwrap();
        forge.state().lost_merge_reply = true;
        land(&f);
        reopen(&mut f, &forge);
        forge.state().lost_merge_reply = false;
        assert!(press(&f, &v, "withdraw", true).is_err());
        assert!(reason(&f).contains("confirmation"));
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 1));
        git(&f.repo, &["fetch", "-q", "origin"]);
        forge.state().merge_commit = squash_onto_main(&f.repo, &f.head);
        forge.merge();
        sweep(&f);
        assert_status(&f, TaskStatus::Done, "readback");
    });
    with_fixture(false, false, |f, forge, v| {
        forge.merge();
        assert!(press(&f, &v, "too-late", false).is_err());
        assert_eq!(forge.state().sends, 0);
    });
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve", false).unwrap();
        forge.state().merge_refusal = Some("review dismissed".into());
        land(&f);
        forge.state().merge_refusal = None;
        assert!(reason(&f).contains("review dismissed"));
        assert!(press(&f, &v, "reapprove", false).is_err());
        land(&f);
        assert_eq!(forge.state().sends, 1);
    });
}

crate::scenario_table!(
    owner_dashboard_landing,
    owner_lands_after_approval,
    guards_withdraw_refusal_and_uncertain_send
);
