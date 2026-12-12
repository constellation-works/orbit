//! [ORB-34288] A candidate `sync_base` rewrote carries post-sync receipts ahead
//! of the required ones, and the unchanged completion retry authenticates the
//! whole ordered list.

use orbit_core::app::task;

use super::*;

const POST_SYNC: &str = "test -f source.txt";

/// A published candidate whose sync rewrote the branch, validated with
/// `post_sync` ahead of the workspace's required commands (`["true"]` unless
/// `required_commands` is false).
fn rewritten_fixture(required_commands: bool, post_sync: &str) -> (Fixture, PathBuf) {
    let (mut f, checkout) = fixture_with(true, required_commands, false);
    configure_post_sync(&mut f, post_sync);
    validate_after_sync(&f, &checkout, true);
    (f, checkout)
}

fn configure_post_sync(f: &mut Fixture, post_sync: &str) {
    let config = f.repo.join(".orbit/config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let text = text
        .lines()
        .filter(|line| !line.starts_with("post_sync_check_commands"))
        .collect::<Vec<_>>()
        .join("\n");
    let setting = if post_sync.is_empty() {
        String::new()
    } else {
        format!("post_sync_check_commands = [{post_sync:?}]\n")
    };
    std::fs::write(
        config,
        text.replacen("[workflow]\n", &format!("[workflow]\n{setting}"), 1),
    )
    .unwrap();
    super::policy::reload(f);
}

/// Record the native validation of the synced candidate, as the pipeline
/// would with `base_synchronized` taken from the rewriting `sync_base`.
fn validate_after_sync(f: &Fixture, checkout: &std::path::Path, synchronized: bool) {
    let sync = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap()
        .pipeline["sync_base"]
        .clone();
    let validation = f.action(
        "candidate_validate",
        json!({
            "job_run_id":f.source.run_id,"completed_task_ids":[f.task],
            "workspace_path":checkout,"base_sha":sync["base_sha"],
            "base_synchronized":synchronized,
        }),
    );
    published_owner::checkpoint(f, &f.source.run_id, 4, "validate", validation);
}

fn authenticate(f: &Fixture) -> Result<bool, orbit_common::OrbitError> {
    orbit_core::test_support::EngineHost::new(f.runtime.run()).authenticate_completion_tail(
        &f.source.run_id,
        &f.task,
        "complete_pr",
    )
}

/// A workspace with no required command still produces receipts for its
/// post-sync checks, and a lost status read retries the unchanged completion.
pub(crate) fn rewritten_candidate_with_only_post_sync_checks_retries_completion() {
    let (f, checkout) = rewritten_fixture(false, POST_SYNC);
    let validation = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap()
        .pipeline["validate"]
        .clone();
    assert_eq!(validation["decision"], "passed");
    assert_eq!(validation["commands"], json!([POST_SYNC]));
    let calls = tail_forge(&f, "lost_read");
    let (outcome, _) = run_tail(&f);
    assert!(outcome.as_ref().is_ok_and(|o| o.success), "{outcome:?}");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), f.head);
    let requests = std::fs::read_to_string(calls).unwrap();
    assert_eq!(
        requests
            .lines()
            .filter(|l| l.starts_with("api repos/"))
            .count(),
        1,
        "one merge of the authenticated head"
    );
}

/// Post-sync receipts come first, then the required ones. A missing or
/// mismatched receipt, a reordered list and a changed post-sync policy keep
/// the governed recovery refusal.
pub(crate) fn rewritten_candidate_with_both_command_kinds_validates_the_ordered_list() {
    {
        let (f, _checkout) = rewritten_fixture(true, POST_SYNC);
        let validation = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
            .unwrap()
            .unwrap()
            .pipeline["validate"]
            .clone();
        assert_eq!(validation["commands"], json!([POST_SYNC, "true"]));
        let calls = tail_forge(&f, "lost_read");
        let (outcome, _) = run_tail(&f);
        assert!(outcome.as_ref().is_ok_and(|o| o.success), "{outcome:?}");
        assert_eq!(
            std::fs::read_to_string(calls)
                .unwrap()
                .lines()
                .filter(|l| l.starts_with("api repos/"))
                .count(),
            1
        );
    }

    for case in [
        "unchanged",
        "missing_post_sync_receipt",
        "changed_post_sync_policy",
        "removed_post_sync_policy",
        "forged_receipt",
    ] {
        let (mut f, checkout) = rewritten_fixture(true, POST_SYNC);
        admit(&f);
        match case {
            "unchanged" => {
                assert!(authenticate(&f).unwrap(), "control");
                continue;
            }
            // The run validated without the post-sync prefix a rewrite owes.
            "missing_post_sync_receipt" => validate_after_sync(&f, &checkout, false),
            "changed_post_sync_policy" => configure_post_sync(&mut f, "test -d ."),
            "removed_post_sync_policy" => configure_post_sync(&mut f, ""),
            "forged_receipt" => orbit_core::test_support::EngineHost::new(f.runtime.run())
                .attach_task_validation_log(
                    &f.task,
                    &f.source.run_id,
                    &format!("validation/{}/0.json", f.source.run_id),
                    b"{}".to_vec(),
                )
                .unwrap(),
            _ => unreachable!(),
        }
        let refusal = authenticate(&f).expect_err(case).to_string();
        assert!(refusal.contains("native validation"), "{case}: {refusal}");
    }
}
