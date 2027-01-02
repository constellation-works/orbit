//! Owner approval through the governed dashboard and the normal owner sweep.

use orbit_core::app::review::{
    self, Command, DashboardAction, DashboardWrite, DashboardWritten, DistributedClaimState,
    Outcome,
};
use orbit_types::task::TaskDecision;
use orbit_types::workflow::{COMPLETION_HELD_EVENT, DeliveryRefusal, current_completion_hold};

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

fn set_base_branch(forge: &Forge, branch: &str) {
    let mut st = forge.state();
    let pull = st.pull.as_mut().unwrap();
    pull.base_branch = branch.into();
    if let Some(base) = pull.blockers.merge_base.as_mut() {
        base.base_branch = branch.into();
    }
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

/// Another task bound to the delivery run, as a multi-task workflow leaves it.
fn bound_sibling(f: &Fixture) -> String {
    let primary = stored_task(f);
    let sibling = task::add_task(
        &f.runtime,
        task::TaskAddParams {
            title: "Sibling task on same run".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let reg = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
        &orbit_store::maintenance::task_registry::task_registry_path(
            &f.runtime.base().global_root(),
        ),
    )
    .unwrap();
    let docs = orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        reg,
        f.runtime.base().workspace_id().unwrap(),
        f.runtime.stored().sqlite_store().unwrap(),
    )
    .unwrap()
    .task
    .document;
    let bind = orbit_store::contract::TaskDocumentUpdateParams {
        actor: "fixture".into(),
        job_run_id: Some(primary.job_run_id.clone()),
        job_run_machine: Some(primary.job_run_machine.clone()),
        ..Default::default()
    };
    docs.update_task_document(&sibling, bind).unwrap();
    sibling
}

/// The files under `dir` that hold exactly `content`.
fn files_holding(dir: &std::path::Path, content: &[u8]) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files_holding(&path, content));
        } else if std::fs::read(&path).is_ok_and(|bytes| bytes == content) {
            found.push(path);
        }
    }
    found
}

/// How many merge intents and not-sent records the task carries.
fn merge_records(f: &Fixture) -> (usize, usize) {
    let history = history(f);
    let count = |event: &str| history.iter().filter(|e| e.event == event).count();
    (
        count("pr_completion_mutation_started"),
        count("pr_completion_operator_merge_refused"),
    )
}

fn run_input(f: &Fixture) -> String {
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            let sql = "SELECT input_json FROM job_runs WHERE run_id = ?1";
            let row = tx
                .connection()
                .query_row(sql, [&f.source.run_id], |row| row.get(0));
            Ok(row.unwrap())
        })
        .unwrap()
}

fn set_run_input(f: &Fixture, input: &str) {
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            let sql = "UPDATE job_runs SET input_json = ?1 WHERE run_id = ?2";
            let changed = tx.connection().execute(sql, [input, &f.source.run_id]);
            assert_eq!(changed.unwrap(), 1);
            Ok(())
        })
        .unwrap();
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
            assert_eq!(
                task::awaited_approval(&f.runtime, &stored_task(&f)).unwrap(),
                Some(task::AwaitedApproval {
                    pull_request: 17,
                    head: f.head.clone(),
                }),
                "unapproved held owner delivery asks a person"
            );
            let ap = press(&f, &v, "press", false).unwrap();
            assert_eq!(
                task::awaited_approval(&f.runtime, &stored_task(&f)).unwrap(),
                None,
                "approved held owner delivery stops asking a person"
            );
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
            assert!(
                history(&f).iter().all(|e| e.event != "merged_past_hold"),
                "approved owner landing must not record merged_past_hold: {:?}",
                history(&f)
            );
            assert_eq!(ap, press(&f, &v, "press", false).unwrap());
            assert_eq!(forge.state().sends, 1);
        });
    }
}

/// A source repair can keep the prior hold as it was while the pull request
/// moves to a new head. The hold then still equals the approved one, so only
/// the head the approval names keeps it from landing the new one.
fn an_old_answer_releases_no_new_head_under_a_kept_hold() {
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve", false).unwrap();
        forge.set_head(&"b".repeat(40));
        land(&f);
        assert_eq!(forge.state().sends, 0, "{}", card(&f));
        assert_status(&f, TaskStatus::Review, "kept hold, new head");
        // The control: the same approval and hold land the approved head.
        forge.set_head(&f.head);
        squash_on_merge(&f, &forge, &f.head);
        land(&f);
        assert_eq!(forge.merges(), 1, "{} {:?}", card(&f), history(&f).last());
    });
    // `pr_promote` records a kept hold again, which voids the old approval and
    // leaves a card shown for the old head unanswerable on the new one.
    for approved in [true, false] {
        with_fixture(false, false, |f, forge, v| {
            if approved {
                press(&f, &v, "approve", false).unwrap();
            }
            let kept = current_completion_hold(TaskStatus::Review, &history(&f))
                .unwrap()
                .clone();
            let entry = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                .with_decision(Some(TaskDecision::CompletionHeld(kept)));
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .apply_task_automation_update(
                    &f.task,
                    TaskAutomationUpdate {
                        append_history: vec![entry],
                        ..Default::default()
                    },
                )
                .unwrap();
            forge.set_head(&"b".repeat(40));
            assert!(press(&f, &v, "late", false).is_err());
            land(&f);
            assert_eq!(forge.state().sends, 0, "{}", card(&f));
            assert_status(&f, TaskStatus::Review, "kept hold recorded again");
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
        assert!(press(&f, &json!({}), "bad-empty", false).is_err());
        let mut tampered = v.clone();
        tampered["extra"] = json!(true);
        assert!(press(&f, &tampered, "bad-extra", false).is_err());
        forge.set_head(&"b".repeat(40));
        assert!(press(&f, &v, "moved", false).is_err());
        forge.set_head(&f.head);
        press(&f, &v, "approve", false).unwrap();
        forge.state().pull.as_mut().unwrap().base_branch = "release".into();
        land(&f);
        assert_eq!(forge.merges(), 0);
        assert!(!reason(&f).is_empty());
        let w = press(&f, &v, "withdraw", true).unwrap();
        assert_eq!(w["reason"], json!("Stop"));
        assert_eq!(w, press(&f, &v, "withdraw", true).unwrap());
        forge.state().pull.as_mut().unwrap().base_branch = "main".into();
        assert_eq!(card(&f)["withdrawn"], json!(true));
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
        assert!(
            history(&f).iter().all(|e| e.event != "merged_past_hold"),
            "approved uncertain-send readback must not record merged_past_hold"
        );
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
        let c = card(&f);
        assert_eq!(c["refused"], json!(true));
        assert!(c["reason"].as_str().unwrap().contains("review dismissed"));
        assert!(c["reason"].as_str().unwrap().contains("Merge it on GitHub"));
        assert!(!reason(&f).starts_with("invalid input:"));
        assert!(press(&f, &v, "reapprove", false).is_err());
        land(&f);
        assert_eq!(forge.state().sends, 1);
    });
}

fn awaited_approval_and_merged_past_hold_follow_approval_state() {
    let awaited = |f: &Fixture| task::awaited_approval(&f.runtime, &stored_task(f)).unwrap();
    // Withdrawn approval asks a person again.
    with_fixture(false, false, |f, _forge, v| {
        let asked = Some(task::AwaitedApproval {
            pull_request: 17,
            head: f.head.clone(),
        });
        assert_eq!(awaited(&f), asked);
        press(&f, &v, "approve-then-withdraw", false).unwrap();
        assert_eq!(awaited(&f), None);
        press(&f, &v, "withdraw-now", true).unwrap();
        assert_eq!(card(&f)["withdrawn"], json!(true));
        assert!(!reason(&f).starts_with("invalid input:"));
        assert_eq!(awaited(&f), asked);
    });
    // Refused approval asks a person again.
    with_fixture(false, false, |f, forge, v| {
        let asked = Some(task::AwaitedApproval {
            pull_request: 17,
            head: f.head.clone(),
        });
        press(&f, &v, "approve-then-refuse", false).unwrap();
        assert_eq!(awaited(&f), None);
        forge.state().merge_refusal = Some("branch rule blocked".into());
        land(&f);
        forge.state().merge_refusal = None;
        assert_eq!(card(&f)["refused"], json!(true));
        assert_eq!(awaited(&f), asked);
    });
    // A later hold asks a person again even after the first hold was approved.
    with_fixture(false, false, |f, _forge, v| {
        let asked = Some(task::AwaitedApproval {
            pull_request: 17,
            head: f.head.clone(),
        });
        press(&f, &v, "approve-first-hold", false).unwrap();
        assert_eq!(awaited(&f), None);
        let b = f.runtime.base();
        let later = orbit_engine::candidate_commit_completion_hold(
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
            .with_decision(Some(TaskDecision::CompletionHeld(later)));
        let upd = TaskAutomationUpdate {
            append_history: vec![ev],
            ..Default::default()
        };
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(&f.task, upd)
            .unwrap();
        assert_eq!(awaited(&f), asked);
    });
    // Moving an approved held owner pull request to a new accepted head asks a person again,
    // while the approved head itself still asks nobody (even after the new head is accepted).
    with_fixture(false, false, |f, forge, v| {
        let old_head = f.head.clone();
        let new_head = "b".repeat(40);
        press(&f, &v, "approve-old-head", false).unwrap();
        assert_eq!(awaited(&f), None);
        let mut accepted = TaskHistoryEntry::new(
            Utc::now(),
            "independent-reviewer",
            orbit_types::task::REVIEW_VERDICT_RECORDED_EVENT,
        )
        .with_decision(Some(TaskDecision::ReviewVerdict(
            orbit_types::task::RecordedReviewVerdict {
                decision: orbit_types::desktop::DesktopReviewDecision::Accept,
                head: new_head.clone(),
                pull_request: "https://github.com/owner/repository/pull/17".into(),
                reviewer: "independent-reviewer".into(),
            },
        )));
        let mut reviewer = orbit_types::identity::RecordActor::new(
            orbit_types::identity::RecordActorKind::AgentSession,
            "independent-reviewer",
        );
        reviewer.session_id = Some("reviewer-session".into());
        accepted.actor = Some(Box::new(reviewer));
        let upd = TaskAutomationUpdate {
            append_history: vec![accepted],
            implemented_by: stored_task(&f)
                .implemented_by
                .is_none()
                .then(|| "author".into()),
            ..Default::default()
        };
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(&f.task, upd)
            .unwrap();
        assert_eq!(awaited(&f), None);
        forge.set_head(&new_head);
        assert_eq!(
            awaited(&f),
            Some(task::AwaitedApproval {
                pull_request: 17,
                head: new_head,
            })
        );
        forge.set_head(&old_head);
        assert_eq!(awaited(&f), None);
    });
    // Another base branch name asks a person about the approved head again; a
    // newer commit on the approved base branch does not.
    with_fixture(false, false, |f, forge, v| {
        let asked = Some(task::AwaitedApproval {
            pull_request: 17,
            head: f.head.clone(),
        });
        press(&f, &v, "approve-then-retarget", false).unwrap();
        let identity_reads = forge.state().identity_reads;
        set_base(&forge, "c".repeat(40));
        assert_eq!(awaited(&f), None);
        set_base_branch(&forge, "release");
        assert_eq!(awaited(&f), asked);
        assert_eq!(
            forge.state().identity_reads,
            identity_reads,
            "base branch comes from the checks reading alone"
        );
        set_base_branch(&forge, "main");
        assert_eq!(awaited(&f), None);
    });
    // Without merge_base on the checks reading, an approved head shows nothing
    // instead of consulting a separate identity read.
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-missing-merge-base", false).unwrap();
        let identity_reads = forge.state().identity_reads;
        {
            let mut st = forge.state();
            let pull = st.pull.as_mut().unwrap();
            pull.base_branch = "release".into();
            pull.blockers.merge_base = None;
        }
        assert_eq!(awaited(&f), None);
        assert_eq!(forge.state().identity_reads, identity_reads);
    });
    // A merge made outside Orbit past an unapproved hold records merged_past_hold.
    with_fixture(false, false, |f, forge, _v| {
        git(&f.repo, &["fetch", "-q", "origin"]);
        forge.state().merge_commit = squash_onto_main(&f.repo, &f.head);
        forge.merge();
        sweep(&f);
        assert_status(&f, TaskStatus::Done, "external merge past hold");
        assert!(
            history(&f).iter().any(|e| e.event == "merged_past_hold"),
            "external merge past unapproved hold must record merged_past_hold: {:?}",
            history(&f)
        );
    });
}

fn moved_base_and_unsent_refusals_keep_approval_usable() {
    // 1. Base branch moves before the press and again before the send:
    // version records the publication base commit, approval survives, and
    // confirm_forge_merge_base refusing between the two last reads leaves
    // the approval usable for the next sweep.
    with_fixture(false, false, |f, forge, _| {
        set_base(&forge, "c".repeat(40));
        let shown = card(&f)["version"].clone();
        assert_eq!(shown["base"], json!(f.base));
        press(&f, &shown, "approve-moved", false).unwrap();
        set_base(&forge, "d".repeat(40));
        // auto_land reads blockers once, merge_delivery_pull_request reads blockers once,
        // then confirm_forge_merge_base reads blockers a 3rd time right before the send.
        let next_read = forge.state().blocker_reads + 3;
        forge.state().advance_base_on_blocker_read = Some((next_read, "e".repeat(40)));
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 0));
        let paused = card(&f);
        assert_eq!(paused["approved"], json!(true));
        assert!(paused["reason"].is_null(), "{paused}");
        squash_on_merge(&f, &forge, &f.head);
        land(&f);
        assert_eq!(forge.merges(), 1, "next sweep merges after base settles");
        assert_status(&f, TaskStatus::Done, "moved base landed");
    });

    // 2. Second matching rule still stops a moved base against the publication base commit.
    with_fixture(true, true, |f, forge, _| {
        set_base(&forge, "c".repeat(40));
        let shown = card(&f)["version"].clone();
        assert_eq!(shown["base"], json!(f.base));
        press(&f, &shown, "approve-second", false).unwrap();
        assert!(reason(&f).contains("another-rule"));
        land(&f);
        assert_eq!(forge.merges(), 0);
    });

    // 3. TaskHeld in clear_delivery_merge after reserve settles the intent,
    // shows why instead of "Waiting for confirmation", and keeps the approval usable.
    with_fixture(false, false, |f, forge, v| {
        let sibling = bound_sibling(&f);
        task::update_task_as_human(
            &f.runtime,
            &sibling,
            task::TaskUpdateParams {
                hold: Some(orbit_types::task::TaskHoldInput::Set(
                    orbit_types::task::TaskHoldText {
                        reason: "paused for check".into(),
                        until: "operator clears".into(),
                    },
                )),
                ..Default::default()
            },
            "operator".into(),
        )
        .unwrap();
        press(&f, &v, "approve-held", false).unwrap();
        land(&f);
        let once = merge_records(&f);
        assert_eq!(once, (1, 1));
        land(&f);
        land(&f);
        assert_eq!(merge_records(&f), once, "a standing hold is recorded once");
        assert_eq!((forge.merges(), forge.state().sends), (0, 0));
        let c = card(&f);
        assert_eq!(c["approved"], json!(true), "{c}");
        let msg = c["reason"].as_str().unwrap_or_default();
        assert!(
            msg.contains("Release the hold") && !msg.contains("settle-merged"),
            "{c}"
        );
        task::update_task_as_human(
            &f.runtime,
            &sibling,
            task::TaskUpdateParams {
                hold: Some(orbit_types::task::TaskHoldInput::Release),
                ..Default::default()
            },
            "operator".into(),
        )
        .unwrap();
        squash_on_merge(&f, &forge, &f.head);
        land(&f);
        assert_eq!(forge.merges(), 1, "resumes after sibling hold clears");
        assert_status(&f, TaskStatus::Done, "task hold cleared");
    });

    // A run whose record is gone by the send gets the same refusal, but there
    // is no hold to release: the recorded reason names the manual merge.
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-run-gone", false).unwrap();
        // The record disappears with the write of the merge intent, the
        // sweep's first, so every earlier read of the run found it.
        f.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                tx.connection()
                    .execute_batch(&format!(
                        "CREATE TRIGGER lose_run AFTER UPDATE ON task_bundle_generations
                         BEGIN
                             DELETE FROM job_runs WHERE run_id = '{}';
                         END",
                        f.source.run_id
                    ))
                    .unwrap();
                Ok(())
            })
            .unwrap();
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 0));
        let not_sent = history(&f)
            .iter()
            .rev()
            .find(|e| e.event == "pr_completion_operator_merge_refused")
            .and_then(|e| serde_json::from_str::<Value>(e.note.as_deref()?).ok())
            .map(|note| note["owner_approval"]["not_sent"].clone())
            .expect("the unsent approval is recorded");
        let msg = not_sent.as_str().unwrap_or_default();
        for part in ["no record on this host", "orbit task settle-merged"] {
            assert!(msg.contains(part), "{part}: {msg}");
        }
        assert!(!msg.contains("Release"), "{msg}");
    });

    // 4. LocalMergeQuotaRefused between reserve and send settles the intent,
    // shows the reason, keeps approval usable, and next sweep merges.
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-quota", false).unwrap();
        forge.state().merge_quota_refusal = true;
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 0));
        let c = card(&f);
        assert_eq!(c["approved"], json!(true), "{c}");
        let msg = c["reason"].as_str().unwrap_or_default();
        assert!(
            msg.contains("quota") && !msg.contains("confirmation"),
            "{c}"
        );
        forge.state().merge_quota_refusal = false;
        squash_on_merge(&f, &forge, &f.head);
        land(&f);
        assert_eq!(forge.merges(), 1, "resumes after quota clears");
        assert_status(&f, TaskStatus::Done, "quota cleared");
    });

    // 5. DeliveryMergeOutcome::NotSent settles the intent, keeps approval usable,
    // and still lets the operator withdraw (and once withdrawn, stays withdrawn).
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-not-sent", false).unwrap();
        forge.state().merge_not_sent = Some("TLS handshake timeout".into());
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 0));
        let c = card(&f);
        assert_eq!(c["approved"], json!(true), "{c}");
        let msg = c["reason"].as_str().unwrap_or_default();
        assert!(
            msg.contains("TLS handshake timeout") && !msg.contains("confirmation"),
            "{c}"
        );
        let w = press(&f, &v, "withdraw-after-not-sent", true).unwrap();
        assert_eq!(w["withdrawn"], json!(true));
        assert!(press(&f, &v, "reapprove-after-withdraw", false).is_err());
        forge.state().merge_not_sent = None;
        land(&f);
        assert_eq!(forge.merges(), 0);
    });

    // 6. GitHub 'Base branch was modified' (BaseModified) keeps the approval usable,
    // and the next sweep merges once.
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-base-mod", false).unwrap();
        forge.state().merge_base_modified = true;
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 1));
        let c = card(&f);
        assert_eq!(c["approved"], json!(true), "{c}");
        let msg = c["reason"].as_str().unwrap_or_default();
        assert!(
            msg.contains("Base branch was modified") && !msg.contains("confirmation"),
            "{c}"
        );
        forge.state().merge_base_modified = false;
        squash_on_merge(&f, &forge, &f.head);
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (1, 2));
        assert_status(&f, TaskStatus::Done, "merged after base modified");
    });

    // 7. card() caches forge reads for a short TTL while press and sweep always read fresh.
    with_fixture(false, false, |f, forge, v| {
        // with_fixture already called card(&f) once, populating the short-TTL cache.
        let before = forge.state().identity_reads;
        assert!(before >= 1, "initial card read must have hit the forge");
        let first = card(&f);
        let second = card(&f);
        assert_eq!(first, second);
        assert_eq!(
            forge.state().identity_reads,
            before,
            "repeated card reads within TTL must not hit the forge again"
        );
        forge.set_head(&"b".repeat(40));
        assert!(
            press(&f, &v, "press-reads-fresh", false).is_err(),
            "press must always read the forge fresh"
        );
        assert!(
            forge.state().identity_reads > before,
            "press must read the forge fresh"
        );
        forge.set_head(&f.head);
        press(&f, &v, "press-valid", false).unwrap();
        let before_land = forge.state().identity_reads;
        squash_on_merge(&f, &forge, &f.head);
        land(&f);
        assert!(
            forge.state().identity_reads > before_land,
            "sweep must always read the forge fresh"
        );
        assert_eq!(forge.merges(), 1);
    });
}

/// Approve, then run three passes while the delivery cannot be read: one
/// record that names `cause` and no hold, and an approval still standing.
fn assert_unread_is_named_once(f: &Fixture, forge: &Forge, cause: &str) {
    land(f);
    let once = merge_records(f);
    assert_eq!(once, (1, 1), "{cause}: {:?}", history(f).last());
    land(f);
    land(f);
    assert_eq!(merge_records(f), once, "{cause}");
    assert_eq!((forge.merges(), forge.state().sends), (0, 0), "{cause}");
    let c = card(f);
    assert_eq!(c["approved"], json!(true), "{c}");
    let msg = c["reason"].as_str().unwrap_or_default();
    assert!(
        msg.contains(cause)
            && msg.contains("Orbit will try again")
            && !msg.contains("Release the hold"),
        "{cause}: {msg}"
    );
}

/// A delivery that cannot be read is not a held one: the reason names what
/// could not be read, and the first pass that reads it merges.
fn unread_delivery_is_named_once_and_merges_when_read() {
    // Another task of the delivery cannot be read.
    with_fixture(false, false, |f, forge, v| {
        let sibling = bound_sibling(&f);
        let content = "evidence of the sibling task";
        task::update_task_as_human(
            &f.runtime,
            &sibling,
            task::TaskUpdateParams {
                upsert_artifacts: vec![orbit_types::task::TaskArtifact::from_text(
                    "evidence.txt",
                    content.to_string(),
                )],
                ..Default::default()
            },
            "operator".into(),
        )
        .unwrap();
        press(&f, &v, "approve-unread-task", false).unwrap();
        let blobs = files_holding(f._root.path(), content.as_bytes());
        assert!(!blobs.is_empty(), "the artifact is stored");
        for blob in &blobs {
            std::fs::write(blob, "tampered").unwrap();
        }
        assert_unread_is_named_once(&f, &forge, &format!("task {sibling} could not be read"));
        for blob in &blobs {
            std::fs::write(blob, content).unwrap();
        }
        squash_on_merge(&f, &forge, &f.head);
        land(&f);
        assert_eq!(forge.merges(), 1, "merges once the task is read");
        assert_status(&f, TaskStatus::Done, "task read again");
    });

    // The run record names no task the merge can read.
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-unread-run", false).unwrap();
        let recorded = run_input(&f);
        let mut input: Value = serde_json::from_str(&recorded).unwrap();
        // The approved task stays named, so the run stays its delivery.
        input["task_id"] = json!(f.task);
        input["task_ids"] = json!([f.task, 7]);
        set_run_input(&f, &input.to_string());
        assert_unread_is_named_once(&f, &forge, "recorded task_ids contains an invalid task");
        set_run_input(&f, &recorded);
        squash_on_merge(&f, &forge, &f.head);
        land(&f);
        assert_eq!(forge.merges(), 1, "merges once the run is read");
        assert_status(&f, TaskStatus::Done, "run read again");
    });
}

/// A malformed nonempty member is not a second task. The card names it and
/// the merge stays unsent. A real sibling task stays ineligible for this path.
fn malformed_membership_is_named_and_a_sibling_stays_ineligible() {
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-malformed-member", false).unwrap();
        let mut input: Value = serde_json::from_str(&run_input(&f)).unwrap();
        input["task_id"] = json!(f.task);
        input["task_ids"] = json!([f.task, "not-a-task"]);
        set_run_input(&f, &input.to_string());
        land(&f);
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 0));
        let c = card(&f);
        assert_eq!(c["approved"], json!(true), "{c}");
        let msg = c["reason"].as_str().unwrap_or_default();
        assert!(
            msg.contains("not-a-task")
                && msg.contains("not a task")
                && msg.contains("Correct the recorded membership")
                && msg.contains("orbit task settle-merged")
                && !msg.contains("Release the hold"),
            "ORB-45662: malformed membership must be named with a recovery: {msg}"
        );
    });

    with_fixture(false, false, |f, forge, v| {
        let sibling = task::add_task(
            &f.runtime,
            task::TaskAddParams {
                title: "Valid sibling task".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string();
        press(&f, &v, "approve-valid-sibling", false).unwrap();
        let mut input: Value = serde_json::from_str(&run_input(&f)).unwrap();
        input["task_id"] = json!(f.task);
        input["task_ids"] = json!([f.task, sibling]);
        set_run_input(&f, &input.to_string());
        let c = card(&f);
        let msg = c["reason"].as_str().unwrap_or_default();
        assert!(
            msg.contains("no longer current or authorized") && !msg.contains("not a task"),
            "ORB-45662: a valid sibling stays ineligible: {c}"
        );
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 0));
    });
}

fn refuses_agent_resident_managed_run_and_retry_reason() {
    use orbit_core::app::resident;
    use orbit_core::composition::core_for_command;
    use orbit_core::runtime::JobRuns;
    use orbit_engine::PluginBrokerHandle as _;
    use orbit_store::contract::KeyedJobRunAdmission;
    use orbit_types::task::TaskArtifact;
    use orbit_types::tool::McpCapability;

    with_fixture(false, false, |f, forge, v| {
        let make_cmd = |key: &str| {
            Command::Dashboard(
                DashboardOrigin::default(),
                Box::new(DashboardAction {
                    write_caller: None,
                    write: DashboardWrite::OwnerDelivery {
                        task_id: f.task.clone(),
                        version: v.clone(),
                        request_id: key.into(),
                        withdraw: false,
                        reason: None,
                    },
                }),
            )
        };

        // 1. Agent: non-operator session and agent MCP land/update are refused.
        let agent_rt =
            orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::agent("codex"));
        assert!(
            matches!(
                review::exec(
                    &core_for_session(agent_rt.clone(), Session::new(false)),
                    make_cmd("agent-press"),
                ),
                Err(OrbitError::AuthorizationDenied(_))
            ),
            "agent session must be denied"
        );
        assert!(task::land_task_pull_request(&agent_rt, &f.task, Some("codex")).is_err());

        // 2. Resident: a resident cycle with grant cannot approve, land, or resume the held PR.
        let workspace = f.runtime.base().workspace_id().unwrap();
        let mandate = task::add_task(
            &f.runtime,
            task::TaskAddParams {
                title: "[orchestration]: delivery watch".into(),
                tags: vec!["resident".into()],
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string();
        let body = json!({
            "schema": "resident.mandate/v1", "goal": "Watch held deliveries",
            "exit_criteria": ["Held delivery is settled"],
            "workspaces": [workspace], "watch": {"tasks": [f.task]},
            "crew": "fixture", "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        });
        task::update_task_as_human(
            &f.runtime,
            &mandate,
            task::TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "resident/mandate.json",
                    body.to_string(),
                )],
                ..Default::default()
            },
            "human:operator".into(),
        )
        .unwrap();
        crate::resident_cycle::call(
            &f.runtime,
            "orbit.resident.grant",
            json!({
                "task_id": mandate,
                "add": ["recover", "answer_triage"],
                "workspaces": [workspace],
            }),
            McpCapability::Operator,
        )
        .unwrap();
        let jobs = JobRuns::shared(
            f.runtime.stored().sqlite_store().unwrap(),
            workspace.clone(),
        );
        let KeyedJobRunAdmission::Admitted(cycle) = jobs
            .insert_automation_job_run(
                "resident_cycle_pipeline",
                json!({"task_ids": [mandate]}),
                "resident-cycle-owner-hold",
            )
            .unwrap()
        else {
            panic!("expected admitted resident cycle");
        };
        resident::begin_resident_cycle(&f.runtime, &cycle.run_id, Utc::now()).unwrap();
        let cycle_env = |socket: Option<&str>| {
            let inherited = std::env::vars_os().filter(|(name, _)| name != "ORBIT_OPERATOR");
            let managed = [
                ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
                ("ORBIT_RUN_ID", Some(cycle.run_id.as_str())),
                ("ORBIT_PLUGIN_BROKER", socket),
            ]
            .into_iter()
            .filter_map(|(name, value)| Some((name.into(), value?.into())));
            orbit_common::Env::from_vars(inherited.chain(managed))
        };
        let broker = crate::resident_cycle::resident_test_broker(
            &orbit_core::test_support::with_runtime_env(f.runtime.clone(), cycle_env(None)),
            &mandate,
            &cycle.run_id,
        );
        let res_env = cycle_env(broker.socket_path().to_str());
        let res_rt = orbit_core::test_support::with_runtime_env(f.runtime.clone(), res_env.clone());
        assert!(
            crate::resident_cycle::agent_call_in(
                &res_rt,
                res_env.clone(),
                "orbit.workflow.land",
                json!({"task_id": f.task, "workspace": workspace}),
            )
            .is_err(),
            "resident cannot land held owner delivery"
        );
        assert!(
            matches!(
                review::exec(
                    &core_for_command(res_rt.clone()),
                    make_cmd("resident-press"),
                ),
                Err(OrbitError::CapabilityDenied(_))
            ),
            "resident cycle cannot invoke dashboard owner approval"
        );

        // 3. Managed run: managed env strips operator authority and refuses owner approval.
        let managed_env = orbit_common::Env::from_vars([
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_OPERATOR", "1"),
        ]);
        let managed_rt = orbit_core::test_support::with_runtime_env(f.runtime.clone(), managed_env);
        assert!(
            matches!(
                review::exec(
                    &core_for_command(managed_rt.clone()),
                    make_cmd("managed-press"),
                ),
                Err(OrbitError::CapabilityDenied(_))
            ),
            "managed run cannot invoke owner approval"
        );
        assert!(
            task::land_task_pull_request(&managed_rt, &f.task, Some("worker")).is_err(),
            "managed run cannot land held owner delivery"
        );

        // 4. Retry with any reason text does not bypass the hold.
        for text in [
            "retry: approved by operator",
            "approve and merge this PR",
            "override completion hold",
        ] {
            task::update_task_as_human(
                &f.runtime,
                &f.task,
                task::TaskUpdateParams {
                    comment: Some(text.into()),
                    ..Default::default()
                },
                "operator".into(),
            )
            .unwrap();
        }
        assert!(
            task::land_task_pull_request(&f.runtime, &f.task, Some("operator")).is_err(),
            "direct land still refuses held delivery"
        );
        land(&f);
        assert_eq!((forge.merges(), forge.state().sends), (0, 0));
        assert!(card(&f)["approved"].is_null(), "no approval was recorded");
    });
}

/// Changing the base branch between the checks read and any follow-up
/// identity read must not turn the old target's green checks into a signal.
fn base_change_between_observations_shows_no_signal() {
    let awaited = |f: &Fixture| task::awaited_approval(&f.runtime, &stored_task(f)).unwrap();
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-race-base", false).unwrap();
        let identity_reads = forge.state().identity_reads;
        forge.state().after_blocker_read = Some(Box::new(|st| {
            let pull = st.pull.as_mut().unwrap();
            pull.base_branch = "release".into();
            if let Some(base) = pull.blockers.merge_base.as_mut() {
                base.base_branch = "release".into();
            }
        }));
        assert_eq!(awaited(&f), None);
        assert_eq!(forge.state().identity_reads, identity_reads);
    });
}

/// Changing the head (along with the base branch, so the second observation
/// describes a different target and revision) between the checks read and any
/// follow-up identity read must not synthesize a signal for the stale head.
fn head_change_between_observations_shows_no_signal() {
    let awaited = |f: &Fixture| task::awaited_approval(&f.runtime, &stored_task(f)).unwrap();
    with_fixture(false, false, |f, forge, v| {
        press(&f, &v, "approve-race-head", false).unwrap();
        let identity_reads = forge.state().identity_reads;
        let next_head = "b".repeat(40);
        forge.state().after_blocker_read = Some(Box::new(move |st| {
            let pull = st.pull.as_mut().unwrap();
            pull.base_branch = "release".into();
            if let Some(base) = pull.blockers.merge_base.as_mut() {
                base.base_branch = "release".into();
            }
            pull.blockers.head_sha = next_head;
        }));
        assert_eq!(awaited(&f), None);
        assert_eq!(forge.state().identity_reads, identity_reads);
    });
}

fn current_completion_hold_rules_reloads_and_preserves_run_settings() {
    use orbit_engine::{HostEnvironment, RuntimeHostRunSettings};

    with_fixture(false, false, |f, _forge, _v| {
        let host = orbit_core::test_support::EngineHost::new(&f.runtime);
        let initial_settings = host.run_settings();
        let initial_count = initial_settings.completion_hold_rules.len();

        let config_path = f.runtime.base().shared_root().join("config.toml");
        std::fs::write(
            &config_path,
            r#"
[workflow]
base_branch = "other-branch"

[[completion.hold]]
name = "late-rule"
tags = ["late"]
"#,
        )
        .expect("write workspace config");

        let reloaded = host
            .current_completion_hold_rules()
            .expect("reload valid config");
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].name.as_deref(), Some("late-rule"));
        assert_eq!(reloaded[0].tags, vec!["late".to_string()]);

        // Other settings and the startup snapshot stay as they were at start.
        let after_settings = host.run_settings();
        assert_eq!(after_settings.completion_hold_rules.len(), initial_count);
        assert_eq!(
            after_settings.workspace_base_branch,
            initial_settings.workspace_base_branch
        );
        assert_ne!(after_settings.workspace_base_branch, "other-branch");

        // An unreadable or malformed config returns an error.
        std::fs::write(&config_path, "[[completion.hold]\nname = \"broken\n")
            .expect("write malformed config");
        assert!(
            host.current_completion_hold_rules().is_err(),
            "malformed config must fail reload"
        );
    });
}

crate::scenario_table!(
    owner_dashboard_landing,
    an_old_answer_releases_no_new_head_under_a_kept_hold,
    owner_lands_after_approval,
    awaited_approval_and_merged_past_hold_follow_approval_state,
    base_change_between_observations_shows_no_signal,
    head_change_between_observations_shows_no_signal,
    guards_withdraw_refusal_and_uncertain_send,
    moved_base_and_unsent_refusals_keep_approval_usable,
    unread_delivery_is_named_once_and_merges_when_read,
    malformed_membership_is_named_and_a_sibling_stays_ineligible,
    refuses_agent_resident_managed_run_and_retry_reason,
    current_completion_hold_rules_reloads_and_preserves_run_settings
);
