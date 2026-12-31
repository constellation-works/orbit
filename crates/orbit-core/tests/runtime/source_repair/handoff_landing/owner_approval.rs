//! Owner approval through the governed dashboard and the normal owner sweep.

use orbit_core::app::review;

use super::*;
use crate::task_delivery::source_repair::held_publication::hold_completion;

fn card(f: &Fixture) -> Value {
    let core = core_for_session(f.runtime.clone(), Session::new(true));
    let review::Outcome::ClaimConsole(data) = review::exec(
        &core,
        review::Command::ClaimConsole {
            task_id: Some(f.task.clone()),
            state: review::DistributedClaimState::All,
            detail: true,
        },
    )
    .unwrap() else {
        panic!("no console")
    };
    data["owner_delivery"].clone()
}

fn press(f: &Fixture, version: &Value, key: &str, withdraw: bool) -> Result<Value, String> {
    let core = core_for_session(f.runtime.clone(), Session::new(true));
    let action = review::DashboardAction {
        write_caller: None,
        write: review::DashboardWrite::OwnerDelivery {
            task_id: f.task.clone(),
            version: version.clone(),
            request_id: key.into(),
            withdraw,
            reason: withdraw.then(|| "Stop".into()),
        },
    };
    match review::exec(
        &core,
        review::Command::Dashboard(DashboardOrigin::default(), Box::new(action)),
    )
    .unwrap()
    {
        review::Outcome::Dashboard(review::DashboardWritten::Applied(value)) => Ok(value),
        review::Outcome::Dashboard(review::DashboardWritten::Failed(error)) => {
            Err(error.to_string())
        }
        review::Outcome::Dashboard(review::DashboardWritten::Refused { message, .. }) => {
            Err(message)
        }
        _ => panic!("missing owner result"),
    }
}

fn reopen(f: &mut Fixture, forge: &Forge) {
    f.runtime = orbit_core::runtime::with_task_pr_forge(
        orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots(
                &f._root.path().join("global"),
                &f.repo.join(".orbit"),
            )
            .unwrap(),
            Some("hm_fixture".into()),
        ),
        Arc::new(forge.clone()),
    );
}

fn fixture(tag: bool, second: bool) -> (Fixture, Forge, Value) {
    let (mut f, _) = stopped_review_publication();
    if tag {
        hold_completion(
            &mut f,
            orbit_types::workflow::DeliveryRefusal::CompletionHeld,
        );
    }
    let path = f.repo.join(".orbit/config.toml");
    let config = std::fs::read_to_string(&path).unwrap();
    let rule = if tag {
        "tags=['security']"
    } else {
        "paths=['source.txt']"
    };
    let additional = if second {
        "\n[[completion.hold]]\nname='another-rule'\npaths=['source.txt']"
    } else {
        ""
    };
    std::fs::write(
        &path,
        format!("{config}\n[[completion.hold]]\nname='protected'\n{rule}{additional}\n"),
    )
    .unwrap();
    let forge = Forge::for_fixture(&f);
    reopen(&mut f, &forge);
    if tag {
        task::update_task_as_human(
            &f.runtime,
            &f.task,
            task::TaskUpdateParams {
                tags: Some(vec!["security".into()]),
                ..Default::default()
            },
            "operator".into(),
        )
        .unwrap();
    }
    forge
        .state()
        .pull
        .as_mut()
        .unwrap()
        .blockers
        .merge_base
        .as_mut()
        .unwrap()
        .base_sha = f.base.clone();
    record_review_certificate(&f, &f.repo, &f.head, |_, _| {});
    let hold = orbit_engine::candidate_commit_completion_hold(
        f.runtime.base().env(),
        f.runtime.base().completion_hold_rules(),
        &stored_task(&f),
        &f.repo,
        &f.base,
        &f.head,
        &f.source.run_id,
    )
    .unwrap()
    .expect("protected source");
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        orbit_types::workflow::COMPLETION_HELD_EVENT,
                    )
                    .with_decision(Some(orbit_types::task::TaskDecision::CompletionHeld(hold))),
                ],
                ..Default::default()
            },
        )
        .unwrap();

    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    let held = card(&f);
    assert!(
        held["version"].is_object(),
        "{held} {:?}",
        history(&f).last()
    );
    (f, forge, held["version"].clone())
}

fn owner_lands_after_approval() {
    for tag in [true, false] {
        let (mut f, forge, v) = fixture(tag, false);
        assert_eq!(forge.merges(), 0);
        let approval = press(&f, &v, "press", false).unwrap();
        assert_eq!(approval["operator"], "human");
        assert_eq!(approval["version"]["hold"]["rule"], "protected");
        assert_eq!(approval, press(&f, &v, "press", false).unwrap());
        assert_eq!(approval, press(&f, &v, "again", false).unwrap());
        reopen(&mut f, &forge);
        forge
            .state()
            .pull
            .as_mut()
            .unwrap()
            .blockers
            .pending_required_checks
            .push("test".into());
        task::land_completion_authorized_tasks(&f.runtime).unwrap();
        assert_eq!(forge.merges(), 0);
        forge
            .state()
            .pull
            .as_mut()
            .unwrap()
            .blockers
            .pending_required_checks
            .clear();
        squash_on_merge(&f, &forge, &f.head);
        task::land_completion_authorized_tasks(&f.runtime).unwrap();
        assert_eq!(forge.merges(), 1, "{} {:?}", card(&f), history(&f).last());
        assert_status(&f, TaskStatus::Done, "approved");
        assert_eq!(approval, press(&f, &v, "press", false).unwrap());
        assert_eq!(forge.state().sends, 1);
    }
}

fn another_rule_and_changed_version_stop_the_send() {
    let (f, forge, v) = fixture(true, true);
    press(&f, &v, "approve", false).unwrap();
    assert!(
        card(&f)["reason"]
            .as_str()
            .unwrap()
            .contains("another-rule")
    );
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert_eq!(forge.merges(), 0);
    let (f, forge, v) = fixture(false, false);
    forge.set_head(&"b".repeat(40));
    assert!(press(&f, &v, "moved", false).is_err());
    forge.set_head(&f.head);
    press(&f, &v, "approve", false).unwrap();
    forge
        .state()
        .pull
        .as_mut()
        .unwrap()
        .blockers
        .merge_base
        .as_mut()
        .unwrap()
        .base_sha = "c".repeat(40);
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert_eq!(forge.merges(), 0);
    assert!(card(&f)["reason"].is_string());
    let withdrawn = press(&f, &v, "withdraw", true).unwrap();
    assert_eq!(withdrawn["reason"], "Stop");
    assert_eq!(withdrawn, press(&f, &v, "withdraw", true).unwrap());
    forge
        .state()
        .pull
        .as_mut()
        .unwrap()
        .blockers
        .merge_base
        .as_mut()
        .unwrap()
        .base_sha = f.base.clone();
    assert!(press(&f, &v, "new-key", false).is_err());
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert_eq!(forge.merges(), 0);
}

fn uncertain_send_survives_restart() {
    let (mut f, forge, v) = fixture(false, false);
    press(&f, &v, "approve", false).unwrap();
    forge.state().lost_merge_reply = true;
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    reopen(&mut f, &forge);
    forge.state().lost_merge_reply = false;
    assert!(press(&f, &v, "withdraw", true).is_err());
    assert!(
        card(&f)["reason"]
            .as_str()
            .unwrap()
            .contains("confirmation")
    );
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert_eq!(forge.merges(), 0);
    assert_eq!(forge.state().sends, 1);
    git(&f.repo, &["fetch", "-q", "origin"]);
    forge.state().merge_commit = squash_onto_main(&f.repo, &f.head);
    forge.merge();
    sweep(&f);
    assert_status(&f, TaskStatus::Done, "readback");
}

fn external_merge_and_refusal_are_not_resent() {
    let (f, forge, v) = fixture(false, false);
    forge.merge();
    assert!(press(&f, &v, "too-late", false).is_err());
    assert_eq!(forge.state().sends, 0);
    let (f, forge, v) = fixture(false, false);
    press(&f, &v, "approve", false).unwrap();
    forge.state().merge_refusal = Some("review dismissed".into());
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    forge.state().merge_refusal = None;
    assert!(
        card(&f)["reason"]
            .as_str()
            .unwrap()
            .contains("review dismissed")
    );
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert_eq!(forge.state().sends, 1);
}

crate::scenario_table!(
    owner_dashboard_landing,
    owner_lands_after_approval,
    another_rule_and_changed_version_stop_the_send,
    external_merge_and_refusal_are_not_resent,
    uncertain_send_survives_restart
);
