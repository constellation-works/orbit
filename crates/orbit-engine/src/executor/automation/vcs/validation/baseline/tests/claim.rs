#[cfg(unix)]
use orbit_common::test_env::{
    SupervisorSeam, canonical_temp_dir, with_supervision_clock, with_supervisor_seam,
};
#[cfg(unix)]
use serde_json::json;
#[cfg(unix)]
use std::cell::Cell;
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::rc::Rc;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use crate::executor::automation::vcs::validation::baseline::cache::cached_base_check;
#[cfg(unix)]
use crate::executor::automation::vcs::validation::baseline::compare::known_red;
use crate::executor::automation::vcs::validation::command::failure_identities;
#[cfg(unix)]
use crate::executor::automation::vcs::validation::command::{
    Command as ValidationCommand, VALIDATION_TIMEOUT_MS,
};
#[cfg(unix)]
use crate::executor::automation::vcs::validation::{
    BaseFailureCheck, BaseFailureVerdict, BaseReplay, ReplayBudget, verify_base_failure,
};
#[cfg(unix)]
use crate::test_support::impl_test_host;

// These comparisons exercise verdicts and caches, not host scheduling speed.
// Allow real setup time instead of requiring a one-second base checkout.
// Intentional cuts advance only the owning subprocess supervisor after readiness;
// Git preparation, subsequent base runs and cleanup still use real time.
#[cfg(unix)]
const COMPARISON_WINDOW: Duration = Duration::from_secs(60);

#[cfg(unix)]
const GUIDE_DIAGNOSTIC: &str =
    "crates/orbit-store/AGENTS.md and its CLAUDE.md are 4237 bytes; the budget is 4000";

#[cfg(unix)]
const RATCHET_DIAGNOSTIC: &str = "orbit_runtime_ref_param_fns 2803 below baseline 2804";

#[cfg(unix)]
const INDEX_DIAGNOSTIC: &str =
    "error: docs/design/FEATURES.md is stale; run scripts/docs/generate-doc-indexes.sh";

#[cfg(unix)]
struct Host;

#[cfg(unix)]
impl_test_host! { impl HostEnvironment for Host {} }

#[cfg(unix)]
impl_test_host! { impl RuntimeHostRunSettings for Host {} }

#[cfg(unix)]
fn cut_ready_process<T>(ready: PathBuf, operation: impl FnOnce() -> T) -> T {
    let offset = Rc::new(Cell::new(Duration::ZERO));
    let clock_offset = Rc::clone(&offset);
    let wait_offset = Rc::clone(&offset);
    let seam = SupervisorSeam {
        wait: Some(Box::new(move |child| {
            if ready.exists() {
                fs::remove_file(&ready).unwrap();
                // The wait hook runs after the supervisor's initial clock
                // sample, so even an already-ready child reaches its deadline.
                wait_offset.set(COMPARISON_WINDOW);
                return Ok(None);
            }
            child.try_wait()
        })),
        ..SupervisorSeam::default()
    };
    let result = with_supervision_clock(
        move || Instant::now() + clock_offset.get(),
        || with_supervisor_seam(seam, operation),
    );
    assert_eq!(
        offset.get(),
        COMPARISON_WINDOW,
        "the stalled subprocess reached readiness before its deadline cut"
    );
    result
}

// Fault injection [ORB-15590]: a small capture ceiling forces a genuine
// supervisor stop without generating large output or load. Its process-wide
// environment needs a child; the settlement boundary covers a real signal.
#[test]
#[cfg(unix)]
fn supervisor_stops_never_classify_partial_failures_as_known_red() {
    const MARKER: &str = "ORBIT_TEST_BASE_CLAIM_STOP_CHILD";
    let test = concat!(
        module_path!(),
        "::supervisor_stops_never_classify_partial_failures_as_known_red"
    )
    .split_once("::")
    .unwrap()
    .1;
    if std::env::var(MARKER).as_deref() != Ok(test) {
        let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        orbit_common::test_env::clear_inherited_authority(|key| {
            child.env_remove(key);
        });
        child
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(MARKER, test)
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .current_dir(root.path());
        let output = orbit_common::test_env::run_child_test(&mut child, test, root.path());
        orbit_common::test_env::assert_child_test_passed(
            test,
            output.status,
            &output.stdout,
            &output.stderr,
        );
        return;
    }

    for (case, stop, cause) in [
        (
            "signal",
            "kill -TERM $$",
            Some("process terminated with signal:"),
        ),
        (
            "capture",
            "printf '%2048s' ''",
            Some("process output capture limit exceeded on stdout"),
        ),
        ("completed", ":", None),
    ] {
        let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        fs::write(
            repo.join("check.sh"),
            format!(
                "#!/bin/sh\n\
                 selection=\"$ORBIT_VALIDATION_SELECTION\"\n\
                 [ -n \"$selection\" ] || selection='{{\"packages\":[\"suite\"]}}'\n\
                 printf '{{\"schema_version\":1,\"selection\":%s,\"executed_tests\":[\"suite::broken\"],\"tests_run\":1}}' \"$selection\" \
                 > \"$ORBIT_VALIDATION_SUMMARY\"\n\
                 echo 'test suite::broken ... FAILED'\n\
                 if [ -f candidate.txt ]; then {stop}; fi\n\
                 exit 1\n"
            ),
        )
        .unwrap();
        git_ok(&repo, &["add", "check.sh"]);
        git_ok(&repo, &["commit", "-q", "-m", "base"]);
        let base = String::from_utf8(
            crate::git_test_support::command()
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        fs::write(repo.join("candidate.txt"), "after\n").unwrap();
        git_ok(&repo, &["add", "candidate.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "candidate"]);

        let _env = orbit_common::test_env::scoped([(
            "ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES",
            Some("1024"),
        )]);
        let command = "exec sh check.sh";
        let failures = ["test suite::broken".to_string()].into_iter().collect();
        let run = ValidationCommand::bind(&Host)
            .run_required_command(&repo, command, None, VALIDATION_TIMEOUT_MS)
            .unwrap();
        assert!(!run.timed_out && !run.passed, "{case}: a failed, uncut run");
        assert_eq!(run.failures, failures, "{case}: printed failures survive");
        assert_eq!(
            known_red(&run, &failures),
            cause.is_none(),
            "[ORB-15590] the shared predicate refuses supervisor-stopped partial failures: {case}"
        );

        let check = verify_base_failure(
            &Host,
            &repo,
            base.trim(),
            command,
            &["suite::broken".to_string()],
            "jrun-fixture",
            ReplayBudget::new(Duration::from_secs(60)),
        )
        .unwrap();
        assert_eq!(check.cut, None, "{case}: not a reserve cut");
        match cause {
            Some(cause) => {
                assert!(
                    run.infrastructure_failure
                        .as_deref()
                        .unwrap()
                        .starts_with(cause),
                    "{case}: the supervisor supplied the stop cause"
                );
                assert!(
                    matches!(
                        &check.verdict,
                        BaseFailureVerdict::Inconclusive(reason) if reason.contains(cause)
                    ),
                    "[ORB-15590] {case}: partial failures stay inconclusive: {:?}",
                    check.verdict
                );
                assert_eq!(
                    check.base_replay, None,
                    "{case}: no replay of partial failures"
                );
                assert_eq!(
                    check.base_log,
                    serde_json::Value::Null,
                    "{case}: no base run"
                );
            }
            None => {
                assert_eq!(
                    check.verdict,
                    BaseFailureVerdict::KnownRed {
                        failures: failures.into_iter().collect()
                    }
                );
                assert_eq!(check.base_replay, Some(BaseReplay::FailingTests));
                let mut baseline = cached_base_check(
                    &ValidationCommand::bind(&Host),
                    &repo,
                    base.trim(),
                    command,
                    check.base_log["summary"].get("selection"),
                )
                .unwrap();
                let mut run = run;
                assert!(baseline.reproduces(&run));
                for (candidate_timeout, base_timeout) in
                    [(true, false), (false, true), (true, true)]
                {
                    run.timed_out = candidate_timeout;
                    baseline.result.as_mut().unwrap().timed_out = base_timeout;
                    assert!(
                        !baseline.reproduces(&run),
                        "timeouts cannot confirm matching failures"
                    );
                }
            }
        }
    }
}

#[cfg(unix)]
fn git_ok(repo: &Path, args: &[&str]) {
    let mut command = crate::git_test_support::command();
    command
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(repo);
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("spawn {command:?}: {error}"));
    assert!(
        output.status.success(),
        "{command:?} failed ({}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

// The output grammars of each runner meet the combinatorial pure-logic
// unit-test criterion: the boundary test drives one of them.
#[test]
fn failure_identities_name_each_failed_test_and_located_error_across_runners() {
    let root = Path::new("/work/run-a");
    let output = "\
running 3 tests
test suite::ok ... ok
test suite::broken ... FAILED
\u{1b}[31m        FAIL\u{1b}[0m [   0.004s] (2/9) orbit-core runtime::red
     TIMEOUT [  60.001s] orbit-core runtime::slow
       PASS [   0.002s] orbit-core runtime::fine
error[E0308]: mismatched types
  --> /work/run-a/src/lib.rs:4:9
warning: unused variable
  --> src/lib.rs:7:1
error: an error with no location
error: this `if` has identical blocks
   --> src/main.rs:10:5
";
    let found = failure_identities(output, root);
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        vec![
            "src/lib.rs:4:9: error[E0308]: mismatched types",
            "src/main.rs:10:5: error: this `if` has identical blocks",
            "test orbit-core runtime::red",
            "test orbit-core runtime::slow",
            "test suite::broken",
        ],
        "an error is located under its own root; warnings and passes are not failures"
    );
    // The same failures from another checkout are the same identities.
    assert_eq!(
        failure_identities(
            &output.replace("/work/run-a", "/base/tree"),
            Path::new("/base/tree")
        ),
        failure_identities(output, root)
    );
}

// Fault injection: the candidate's check prints a failure and then stalls, so
// only the budget's reserve stops it. A real budget is minutes of review time;
// this fixture advances the subprocess clock only after its failure is printed,
// keeping the production relation (the candidate stops a quarter of the window
// early) without spending that window asleep. The boundary test drives
// the uncut paths [ORB-15328].
#[test]
#[cfg(unix)]
fn a_candidate_rerun_stopped_at_the_reserve_still_attributes_its_failures_to_the_base() {
    let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    // Reports the selection it is handed (its own otherwise) before it runs,
    // fails `suite::broken` everywhere, and stalls only on the candidate.
    fs::write(
        repo.join("check.sh"),
        "#!/bin/sh\n\
         selection=\"$ORBIT_VALIDATION_SELECTION\"\n\
         [ -n \"$selection\" ] || selection='{\"packages\":[\"suite\"]}'\n\
         printf '{\"schema_version\":1,\"selection\":%s,\"executed_tests\":[\"suite::broken\"],\"tests_run\":1}' \"$selection\" \
         > \"$ORBIT_VALIDATION_SUMMARY\"\n\
         echo 'test suite::broken ... FAILED'\n\
         if [ -f candidate.txt ]; then : > candidate-ready; exec sleep 600; fi\n\
         exit 1\n",
    )
    .unwrap();
    fs::set_permissions(repo.join("check.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    git_ok(&repo, &["add", "check.sh"]);
    git_ok(&repo, &["commit", "-q", "-m", "base"]);
    let base = String::from_utf8(
        crate::git_test_support::command()
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    fs::write(repo.join("candidate.txt"), "after\n").unwrap();
    git_ok(&repo, &["add", "candidate.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "candidate"]);

    let budget = ReplayBudget::new(COMPARISON_WINDOW);
    let started = Instant::now();
    let check = cut_ready_process(repo.join("candidate-ready"), || {
        verify_base_failure(
            &Host,
            &repo,
            base.trim(),
            "./check.sh",
            &["suite::broken".to_string()],
            "jrun-fixture",
            budget,
        )
        .unwrap()
    });
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the stalled candidate run was stopped"
    );
    assert_eq!(
        check.verdict,
        BaseFailureVerdict::Cut {
            reason: check.cut.clone().expect("the check names the cut"),
            failures: vec!["test suite::broken".to_string()],
        },
        "the failure the cut run printed is attributed to the base, and nothing is confirmed"
    );
    assert_eq!(check.base_replay, Some(BaseReplay::FailingTests));
    assert_eq!(
        check.base_log["summary"]["selection"],
        json!({"packages": ["suite"], "failing_tests": ["suite::broken"]}),
        "the base replayed only the failing test"
    );
    assert_eq!(check.candidate_log["timed_out"], true);
    assert_eq!(check.base_log["timed_out"], false);
    assert_eq!(
        check.base_log["cached"], false,
        "the reserve covers a real base replay"
    );
}

// Fault injection: a base replay cut by a shortened review deadline is
// inconclusive and not cached, so it cannot suppress a later completed run.
// Completed comparable results remain reusable.
// [ORB-15350]
#[test]
#[cfg(unix)]
fn a_base_replay_cut_by_a_shortened_deadline_is_inconclusive_and_not_cached() {
    let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    // Both sides fail with `suite::broken`. Only the first base run stalls,
    // after it publishes readiness; later comparisons execute normally.
    let stall = root.path().join("stall-base");
    let ready = root.path().join("base-ready");
    fs::write(&stall, "").unwrap();
    fs::write(
        repo.join("check.sh"),
        format!("#!/bin/sh\n\
         selection=\"$ORBIT_VALIDATION_SELECTION\"\n\
         [ -n \"$selection\" ] || selection='{{\"packages\":[\"suite\"]}}'\n\
         printf '{{\"schema_version\":1,\"selection\":%s,\"executed_tests\":[\"suite::broken\"],\"tests_run\":1}}' \"$selection\" \
         > \"$ORBIT_VALIDATION_SUMMARY\"\n\
         if [ ! -f candidate.txt ] && [ -f '{}' ]; then : > '{}'; exec sleep 600; fi\n\
         echo 'test suite::broken ... FAILED'\n\
         exit 1\n", stall.display(), ready.display()),
    )
    .unwrap();
    fs::set_permissions(repo.join("check.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    git_ok(&repo, &["add", "check.sh"]);
    git_ok(&repo, &["commit", "-q", "-m", "base"]);
    let base = String::from_utf8(
        crate::git_test_support::command()
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    fs::write(repo.join("candidate.txt"), "after\n").unwrap();
    git_ok(&repo, &["add", "candidate.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "candidate"]);

    // (a) Cut the first base subprocess after it starts, under a deadline
    // shorter than the normal validation ceiling. Checkout speed cannot decide
    // whether the subprocess reaches the timeout path.
    let budget = ReplayBudget::new(COMPARISON_WINDOW);
    let check = cut_ready_process(ready, || {
        verify_base_failure(
            &Host,
            &repo,
            base.trim(),
            "./check.sh",
            &["suite::broken".to_string()],
            "jrun-fixture-1",
            budget,
        )
        .unwrap()
    });
    assert!(
        matches!(check.verdict, BaseFailureVerdict::Inconclusive(_)),
        "the deadline-cut base replay was inconclusive: {:?}",
        check.verdict
    );
    assert!(
        check.base_log["inconclusive"]
            .as_str()
            .unwrap()
            .contains("timed out before the comparison deadline"),
        "the base log records the cut timeout: {:?}",
        check.base_log
    );
    assert!(
        cached_base_check(
            &ValidationCommand::bind(&Host),
            &repo,
            base.trim(),
            "./check.sh",
            None
        )
        .is_none(),
        "no conclusive base result was cached"
    );

    // (b) A subsequent attempt can complete now. The timeout must not have
    // poisoned the cache: this is a fresh run, with the same budget and command.
    fs::remove_file(&stall).unwrap();
    let check_retry = verify_base_failure(
        &Host,
        &repo,
        base.trim(),
        "./check.sh",
        &["suite::broken".to_string()],
        "jrun-fixture-2",
        budget,
    )
    .unwrap();
    assert_eq!(
        check_retry.verdict,
        BaseFailureVerdict::KnownRed {
            failures: vec!["test suite::broken".to_string()],
        },
        "once the injected stall is released, the base failure is reproduced"
    );
    assert_eq!(check_retry.base_log["cached"], false);
    assert_eq!(check_retry.base_log["timed_out"], false);

    // (c) A subsequent call reuses the completed base result from the cache.
    let check_cached = verify_base_failure(
        &Host,
        &repo,
        base.trim(),
        "./check.sh",
        &["suite::broken".to_string()],
        "jrun-fixture-3",
        budget,
    )
    .unwrap();
    assert_eq!(
        check_cached.verdict,
        BaseFailureVerdict::KnownRed {
            failures: vec!["test suite::broken".to_string()],
        },
        "the cached base failure is reused"
    );
    assert_eq!(check_cached.base_log["cached"], true);
}

// Fault injection: reviewer comparisons preserve candidate-only identities,
// including against failed and unidentified bases and cached full results,
// and for a diff-selecting lint gate's located diagnostics.
#[test]
#[cfg(unix)]
fn a_candidate_only_failure_yields_base_passes_and_completed_result_is_cached() {
    lint_base_replays_confirm_only_the_same_selection_and_diagnostics();
    lint_base_replays_confirm_only_the_same_warning();
    for (case, candidate_output, base_output, verdict) in [
        (
            "base-passes",
            "test suite::broken ... FAILED",
            None,
            "base_passes",
        ),
        (
            "shared-plus-new",
            "test suite::broken ... FAILED\ntest suite::added ... FAILED",
            Some("test suite::broken ... FAILED"),
            "candidate_adds",
        ),
        (
            "disjoint",
            "test suite::added ... FAILED",
            Some("test suite::broken ... FAILED"),
            "candidate_adds",
        ),
        (
            "noncomparable",
            "test suite::broken ... FAILED",
            Some("test suite::broken ... FAILED"),
            "not_comparable",
        ),
        (
            "base-unknown",
            "test suite::added ... FAILED",
            Some("unknown failure"),
            "inconclusive",
        ),
        (
            "unsolicited-narrow",
            "test suite::broken ... FAILED",
            Some("test suite::broken ... FAILED"),
            "contradicted",
        ),
        (
            "both-unknown",
            "unknown failure",
            Some("unknown failure"),
            "reproduced",
        ),
        (
            "complete-truncated-diagnostic",
            "error: release archive is truncated",
            Some("error: release archive is truncated"),
            "reproduced",
        ),
        (
            "output-omission-marker",
            "[stderr truncated: 120 bytes omitted]",
            Some("[stderr truncated: 120 bytes omitted]"),
            "inconclusive",
        ),
    ] {
        let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        // Preserve the original narrowed passing-base case. A mismatched
        // reported selection refuses even identical identities; the other
        // rows exercise full-selection comparisons and their cache.
        let summary = if case == "base-passes" {
            "selection=\"$ORBIT_VALIDATION_SELECTION\"; [ -n \"$selection\" ] || selection='{\"packages\":[\"suite\"]}'; printf '{\"schema_version\":1,\"selection\":%s,\"executed_tests\":[\"suite::broken\"],\"tests_run\":1}' \"$selection\" > \"$ORBIT_VALIDATION_SUMMARY\"\n"
        } else if case == "noncomparable" {
            "if [ -f candidate.txt ]; then selection='{\"packages\":[\"suite\"]}'; else selection='{\"packages\":[\"other\"]}'; fi; printf '{\"schema_version\":1,\"selection\":%s,\"executed_tests\":[\"suite::broken\"],\"tests_run\":1}' \"$selection\" > \"$ORBIT_VALIDATION_SUMMARY\"\n"
        } else if case == "unsolicited-narrow" {
            "if [ ! -f candidate.txt ]; then printf '%s' '{\"schema_version\":1,\"selection\":{\"packages\":[\"suite\"],\"failing_tests\":[\"suite::broken\"]},\"tests_run\":1,\"executed_tests\":[\"suite::broken\"]}' > \"$ORBIT_VALIDATION_SUMMARY\"; fi\n"
        } else {
            ""
        };
        let candidate_exit = if case == "unsolicited-narrow" { 2 } else { 1 };
        let base_script = base_output.map_or_else(
            || "exit 0".to_string(),
            |output| format!("printf '%s\\n' '{output}'; exit 1"),
        );
        fs::write(repo.join("check.sh"), format!(
            "#!/bin/sh\n{summary}if [ -f candidate.txt ]; then printf '%s\\n' '{candidate_output}'; exit {candidate_exit}; fi\n{base_script}\n"
        )).unwrap();
        fs::set_permissions(repo.join("check.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        git_ok(&repo, &["add", "check.sh"]);
        git_ok(&repo, &["commit", "-q", "-m", "base"]);
        let base = String::from_utf8(
            crate::git_test_support::command()
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        fs::write(repo.join("candidate.txt"), "after\n").unwrap();
        git_ok(&repo, &["add", "candidate.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "candidate"]);
        for cached in [false, true] {
            let check = verify_base_failure(
                &Host,
                &repo,
                base.trim(),
                "./check.sh",
                &[],
                "jrun-fixture",
                ReplayBudget::new(COMPARISON_WINDOW),
            )
            .unwrap();
            match verdict {
                "base_passes" => assert!(
                    matches!(check.verdict, BaseFailureVerdict::BasePasses(_)),
                    "{case}: {:?}",
                    check.verdict
                ),
                "candidate_adds" => assert_eq!(
                    check.verdict,
                    BaseFailureVerdict::CandidateAdds {
                        failures: vec!["test suite::added".to_string()]
                    },
                    "{case}"
                ),
                "inconclusive" => {
                    assert!(
                        matches!(&check.verdict, BaseFailureVerdict::Inconclusive(reason)
                        if reason.contains("failure identities are missing")),
                        "{case}: {:?}",
                        check.verdict
                    );
                    if case == "output-omission-marker" {
                        assert!(check.candidate_log["diagnostic_fingerprint"].is_null());
                        assert!(check.base_log["diagnostic_fingerprint"].is_null());
                    }
                }
                "reproduced" => {
                    let BaseFailureVerdict::Reproduced { failures } = &check.verdict else {
                        panic!("{case}: {:?}", check.verdict);
                    };
                    assert_eq!(failures.len(), 1);
                    assert!(failures[0].starts_with("diagnostic fingerprint sha256:"));
                    assert!(
                        check.candidate_log["failures"]
                            .as_array()
                            .unwrap()
                            .is_empty()
                    );
                    assert_eq!(
                        check.candidate_log["diagnostic_fingerprint"],
                        check.base_log["diagnostic_fingerprint"]
                    );
                    if case == "complete-truncated-diagnostic" {
                        assert_eq!(
                            check.candidate_log["exit_code"], check.base_log["exit_code"],
                            "the identity-less diagnostic reproduces at equal exit status"
                        );
                    }
                }
                "contradicted" => assert!(
                    matches!(check.verdict, BaseFailureVerdict::Contradicted(_)),
                    "{case}: a full comparison still requires equal exit status"
                ),
                "not_comparable" => assert!(
                    matches!(&check.verdict, BaseFailureVerdict::NotComparable(_)),
                    "{case}: {:?}",
                    check.verdict
                ),
                _ => unreachable!(),
            }
            assert_eq!(
                check.base_log["cached"],
                cached && case != "noncomparable",
                "{case}: invalid narrow evidence is replayed"
            );
            assert_eq!(
                check.base_replay,
                Some(if matches!(case, "base-passes" | "noncomparable") {
                    BaseReplay::FailingTests
                } else if cached {
                    BaseReplay::CachedFailureSet
                } else {
                    BaseReplay::FullSelection
                }),
                "{case}"
            );
            if verdict == "candidate_adds" {
                assert!(
                    check.candidate_log["failures"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("test suite::added"))
                );
                assert_eq!(check.base_log["failures"], json!(["test suite::broken"]));
            }
        }
        if case == "both-unknown" {
            // Persisted caches from before diagnostic fingerprints remain
            // readable, but their bounded output cannot establish reproduction.
            let mut edited = 0;
            for entry in fs::read_dir(repo.join(".git/orbit-baseline")).unwrap() {
                let path = entry.unwrap().path();
                if path
                    .extension()
                    .is_some_and(|extension| extension == "json")
                {
                    let mut record: serde_json::Value =
                        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                    if record["command"] == "./check.sh" {
                        record
                            .as_object_mut()
                            .unwrap()
                            .remove("diagnostic_fingerprint");
                        fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
                        edited += 1;
                    }
                }
            }
            assert_eq!(edited, 1);
            let legacy = verify_base_failure(
                &Host,
                &repo,
                base.trim(),
                "./check.sh",
                &[],
                "jrun-legacy-cache",
                ReplayBudget::new(COMPARISON_WINDOW),
            )
            .unwrap();
            assert!(matches!(
                legacy.verdict,
                BaseFailureVerdict::Inconclusive(_)
            ));
            assert_eq!(legacy.base_log["cached"], true);
            assert!(legacy.base_log["diagnostic_fingerprint"].is_null());
        }
    }
}

// A diff-selecting lint gate (`make ci-lint-affected`) reports its crate
// selection and lint passes in its summary. Its base replay confirms a
// compiler diagnostic only when it linted the candidate's same, non-empty
// selection and failed with the same located diagnostics. Every other base
// outcome refuses the claim or leaves the failure the candidate's.
#[cfg(unix)]
fn lint_base_replays_confirm_only_the_same_selection_and_diagnostics() {
    const SELECTION: &str = r#"{"crates":["orbit-core"]}"#;
    const DIAGNOSTIC: &str = "error[E0599]: no method named `note` found\n  \
        --> crates/orbit-core/tests/runtime/pilot_note.rs:448:10";
    const OTHER: &str = "error[E0425]: cannot find value `gone`\n  \
        --> crates/orbit-core/src/lib.rs:12:5";
    let honours = "selection=\"$ORBIT_VALIDATION_SELECTION\"";
    let summary = |selection: &str, passes: &str| {
        format!(
            "printf '{{\"schema_version\":1,\"selection\":%s,\"tests_run\":{passes}}}' \
             \"{selection}\" > \"$ORBIT_VALIDATION_SUMMARY\""
        )
    };
    let fails = |output: &str| format!("printf '%s\\n' '{output}'; exit 101");
    for (case, base_script, verdict) in [
        (
            "confirmed",
            format!(
                "{honours}\n{}\n{}",
                summary("$selection", "1"),
                fails(DIAGNOSTIC)
            ),
            "reproduced",
        ),
        (
            // The old gate: the base diff selects nothing and lints nothing.
            "empty-selection",
            format!("{}\nexit 0", summary(r#"{\"crates\":[]}"#, "0")),
            "not_comparable",
        ),
        (
            "different-selection",
            format!(
                "{}\n{}",
                summary(r#"{\"crates\":[\"orbit-web\"]}"#, "1"),
                fails(DIAGNOSTIC)
            ),
            "not_comparable",
        ),
        ("no-summary", fails(DIAGNOSTIC), "not_comparable"),
        (
            "base-passes",
            format!("{honours}\n{}\nexit 0", summary("$selection", "3")),
            "base_passes",
        ),
        (
            "base-missing-diagnostic",
            format!(
                "{honours}\n{}\n{}",
                summary("$selection", "1"),
                fails(OTHER)
            ),
            "candidate_adds",
        ),
        (
            "stopped",
            format!(
                "{honours}\n{}\nkill -TERM $$",
                summary("$selection", "null")
            ),
            "inconclusive",
        ),
    ] {
        let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        let candidate = format!(
            "{}\n{}",
            summary(&SELECTION.replace('"', "\\\""), "1"),
            fails(DIAGNOSTIC)
        );
        fs::write(
            repo.join("lint.sh"),
            format!("#!/bin/sh\nif [ -f candidate.txt ]; then\n{candidate}\nfi\n{base_script}\n"),
        )
        .unwrap();
        git_ok(&repo, &["add", "lint.sh"]);
        git_ok(&repo, &["commit", "-q", "-m", "base"]);
        let base = String::from_utf8(
            crate::git_test_support::command()
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        fs::write(repo.join("candidate.txt"), "after\n").unwrap();
        git_ok(&repo, &["add", "candidate.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "candidate"]);
        let command = "exec sh lint.sh";

        let run = ValidationCommand::bind(&Host)
            .run_required_command(&repo, command, None, VALIDATION_TIMEOUT_MS)
            .unwrap();
        let diagnostic = "crates/orbit-core/tests/runtime/pilot_note.rs:448:10: \
            error[E0599]: no method named `note` found";
        assert_eq!(
            run.failures.iter().map(String::as_str).collect::<Vec<_>>(),
            [diagnostic],
            "{case}: the candidate names its located diagnostic"
        );
        assert_eq!(
            run.selection(),
            Some(&serde_json::from_str::<serde_json::Value>(SELECTION).unwrap())
        );

        let check = verify_base_failure(
            &Host,
            &repo,
            base.trim(),
            command,
            &[],
            "jrun-fixture",
            ReplayBudget::new(COMPARISON_WINDOW),
        )
        .unwrap();
        assert_eq!(
            check.base_replay,
            Some(BaseReplay::FullSelection),
            "{case}: diagnostics are replayed with the whole selection"
        );
        match verdict {
            "reproduced" => {
                assert_eq!(
                    check.verdict,
                    BaseFailureVerdict::Reproduced {
                        failures: vec![diagnostic.to_string()]
                    },
                    "{case}"
                );
                assert_eq!(
                    check.base_log["summary"]["selection"]["crates"],
                    json!(["orbit-core"])
                );
                // Delivery validation reads the same cached base run.
                let baseline = cached_base_check(
                    &ValidationCommand::bind(&Host),
                    &repo,
                    base.trim(),
                    command,
                    run.selection(),
                )
                .unwrap();
                assert!(
                    baseline.reproduces(&run),
                    "{case}: delivery confirms it too"
                );
                assert!(
                    !known_red(&run, &baseline.result.as_ref().unwrap().failures),
                    "{case}: a diagnostic is a red base, never a known-red test"
                );
            }
            "not_comparable" => assert!(
                matches!(&check.verdict, BaseFailureVerdict::NotComparable(_)),
                "{case}: {:?}",
                check.verdict
            ),
            "base_passes" => assert!(
                matches!(check.verdict, BaseFailureVerdict::BasePasses(_)),
                "{case}: {:?}",
                check.verdict
            ),
            "candidate_adds" => assert_eq!(
                check.verdict,
                BaseFailureVerdict::CandidateAdds {
                    failures: vec![diagnostic.to_string()]
                },
                "{case}"
            ),
            "inconclusive" => assert!(
                matches!(&check.verdict, BaseFailureVerdict::Inconclusive(reason)
                    if reason.contains("was stopped")),
                "{case}: {:?}",
                check.verdict
            ),
            _ => unreachable!(),
        }
        if verdict != "reproduced" {
            // No other outcome confirms the candidate's failure as the base's.
            let delivery = cached_base_check(
                &ValidationCommand::bind(&Host),
                &repo,
                base.trim(),
                command,
                run.selection(),
            );
            assert!(
                delivery.is_none_or(|baseline| !baseline.reproduces(&run)),
                "{case}: delivery never reads it as a red base"
            );
        }
    }
}

// A lint gate that fails on warnings alone prints no located error, so Orbit
// compares the complete output. The same selection and warning on the base is
// a red base, never known-red tests; a changed warning or an incomparable or
// stopped replay confirms nothing.
#[cfg(unix)]
fn lint_base_replays_confirm_only_the_same_warning() {
    const SELECTION: &str = r#"{"crates":["orbit-core"]}"#;
    const BANNER: &str = "ci-lint-affected: crates=orbit-core\n\
        ci-lint-affected: orbit-core (production)";
    const WARNING: &str = "warning: unused import: `std::fmt`\n  \
        --> crates/orbit-core/src/lib.rs:3:5";
    const OTHER: &str = "warning: unused variable: `gone`\n  \
        --> crates/orbit-core/src/lib.rs:12:5";
    // Cargo's own progress, as captured from `cargo check`: a build on a cold
    // target directory prints `Checking`; a rerun that replays the cached
    // warning prints only `Finished`. The candidate builds cold, its base
    // replay warm.
    const COLD_PROGRESS: &str =
        "    Checking orbit-core v0.1.0 (/work/candidate/crates/orbit-core)";
    const COLD_FINISHED: &str =
        "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 4.21s";
    const WARM_FINISHED: &str =
        "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.03s";
    let honours = "selection=\"$ORBIT_VALIDATION_SELECTION\"";
    let summary = |selection: &str, passes: &str| {
        format!(
            "printf '{{\"schema_version\":1,\"selection\":%s,\"tests_run\":{passes}}}' \
             \"{selection}\" > \"$ORBIT_VALIDATION_SUMMARY\""
        )
    };
    let fails = |output: &str| format!("printf '%s\\n' '{BANNER}\n{output}'; exit 1");
    let cold = |output: &str| format!("{COLD_PROGRESS}\n{output}\n{COLD_FINISHED}");
    let warm = |output: &str| format!("{output}\n{WARM_FINISHED}");
    for (case, base_script, reproduced) in [
        (
            "same-warning",
            format!(
                "{honours}\n{}\n{}",
                summary("$selection", "1"),
                fails(&warm(WARNING))
            ),
            true,
        ),
        (
            "changed-warning",
            format!(
                "{honours}\n{}\n{}",
                summary("$selection", "1"),
                fails(&warm(OTHER))
            ),
            false,
        ),
        (
            // Not Cargo progress: a diagnostic line that only starts with a
            // Cargo verb still distinguishes the base from the candidate.
            "lookalike-diagnostic",
            format!(
                "{honours}\n{}\n{}",
                summary("$selection", "1"),
                fails(&warm(&format!("Checking policy B\n{WARNING}")))
            ),
            false,
        ),
        (
            "different-selection",
            format!(
                "{}\n{}",
                summary(r#"{\"crates\":[\"orbit-web\"]}"#, "1"),
                fails(WARNING)
            ),
            false,
        ),
        (
            "stopped",
            format!(
                "{honours}\n{}\nkill -TERM $$",
                summary("$selection", "null")
            ),
            false,
        ),
    ] {
        let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        let candidate = format!(
            "{}\n{}",
            summary(&SELECTION.replace('"', "\\\""), "1"),
            fails(&cold(WARNING))
        );
        fs::write(
            repo.join("lint.sh"),
            format!("#!/bin/sh\nif [ -f candidate.txt ]; then\n{candidate}\nfi\n{base_script}\n"),
        )
        .unwrap();
        git_ok(&repo, &["add", "lint.sh"]);
        git_ok(&repo, &["commit", "-q", "-m", "base"]);
        let base = String::from_utf8(
            crate::git_test_support::command()
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        fs::write(repo.join("candidate.txt"), "after\n").unwrap();
        git_ok(&repo, &["add", "candidate.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "candidate"]);
        let command = "exec sh lint.sh";

        let run = ValidationCommand::bind(&Host)
            .run_required_command(&repo, command, None, VALIDATION_TIMEOUT_MS)
            .unwrap();
        assert!(
            run.failures.is_empty(),
            "{case}: a warning has no located identity: {:?}",
            run.failures
        );
        let check = verify_base_failure(
            &Host,
            &repo,
            base.trim(),
            command,
            &[],
            "jrun-fixture",
            ReplayBudget::new(COMPARISON_WINDOW),
        )
        .unwrap();
        let baseline = cached_base_check(
            &ValidationCommand::bind(&Host),
            &repo,
            base.trim(),
            command,
            run.selection(),
        );
        if reproduced {
            assert!(
                matches!(check.verdict, BaseFailureVerdict::Reproduced { .. }),
                "{case}: {:?}",
                check.verdict
            );
            let baseline = baseline.unwrap();
            assert!(
                baseline.reproduces(&run),
                "{case}: delivery confirms it too"
            );
            assert!(
                !known_red(&run, &baseline.result.as_ref().unwrap().failures),
                "{case}: a warning is a red base, never a known-red test"
            );
        } else {
            assert!(
                !matches!(check.verdict, BaseFailureVerdict::Reproduced { .. }),
                "{case}: {:?}",
                check.verdict
            );
            assert!(
                baseline.is_none_or(|baseline| !baseline.reproduces(&run)),
                "{case}: delivery never reads it as a red base"
            );
        }
    }
}

/// The stderr `scripts/ci/ci-guardrails.sh` prints: per guard its own lines, its
/// timing line and, when it failed, the FAILED line; then the phase records.
#[cfg(unix)]
fn guard_stderr(guards: &[(&str, &str, &str, bool)]) -> String {
    let mut text = String::new();
    for (name, diagnostic, seconds, failed) in guards {
        if !diagnostic.is_empty() {
            text.push_str(diagnostic);
            text.push('\n');
        }
        text.push_str(&format!("ci-guardrails: {name} {seconds} s\n"));
        if *failed {
            text.push_str(&format!("ci-guardrails: FAILED {name} (exit 1)\n"));
        }
    }
    text.push_str("ci-guardrails-phase: guard-pool wall_seconds=12 exit=1\n");
    text.push_str("ci-guardrails-phase: repository-guards wall_seconds=13 exit=1\n");
    text
}

// Compare real command captures and the cached base, including guard output
// that varies independently of the failing guard.
#[test]
#[cfg(unix)]
fn named_guard_failure_requires_matching_complete_diagnostics() {
    let guide = "check-crate-agent-guides.sh";
    let ratchet = "check-architecture-ratchet.py";
    let index = "generate-doc-indexes.sh";
    let base_guide = guard_stderr(&[
        ("check-a.sh", "", "0.111", false),
        (guide, GUIDE_DIAGNOSTIC, "0.222", true),
    ]);
    let base_index = guard_stderr(&[
        ("check-a.sh", "", "0.111", false),
        (index, INDEX_DIAGNOSTIC, "1.234", true),
    ]);
    let incomplete_guard_failure = format!(
        "{GUIDE_DIAGNOSTIC}\nci-guardrails: FAILED {guide} (exit 1)\n\
         ci-guardrails-phase: guard-pool wall_seconds=12 exit=1\n"
    );
    let advisory_warning = "warning: STD-09 §R34: guides naming no reader or no question: 29";
    let advisory_notice = "canon check: notice: baseline can be lowered";
    let std11_fatal = "STD-11 §R10: tool-surface-pilot.md names no reader";
    let std11_diagnostic = format!("{advisory_warning}\n{advisory_notice}\n{std11_fatal}");
    let std11_incidental = format!(
        "{advisory_warning}\n{advisory_notice}\n{std11_fatal}\n\
         note: history was truncated for display but the run is complete"
    );
    for (case, base_stderr, candidate_stderr, candidate_stdout, reproduced) in [
        (
            "same guard and diagnostic, other successful guards",
            base_guide.clone(),
            guard_stderr(&[
                ("check-a.sh", "", "0.432", false),
                ("check-b.py", "warning: unrelated", "9.876", false),
                (guide, GUIDE_DIAGNOSTIC, "0.333", true),
            ]),
            "checked 42 changed files",
            true,
        ),
        (
            "feature index",
            base_index.clone(),
            guard_stderr(&[
                ("check-a.sh", "", "0.432", false),
                (index, INDEX_DIAGNOSTIC, "2.345", true),
            ]),
            "checked 42 changed files",
            true,
        ),
        (
            "advisory warnings before fatal STD-11 share a fingerprint",
            guard_stderr(&[("check-standards.sh", &std11_diagnostic, "0.222", true)]),
            guard_stderr(&[
                ("check-a.sh", "", "0.432", false),
                ("check-standards.sh", &std11_diagnostic, "0.333", true),
            ]),
            "checked 42 changed files",
            true,
        ),
        (
            "incidental truncated prose still reproduces",
            guard_stderr(&[("check-standards.sh", &std11_incidental, "0.222", true)]),
            guard_stderr(&[("check-standards.sh", &std11_incidental, "0.333", true)]),
            "checked 42 changed files",
            true,
        ),
        (
            "mixed scope",
            base_guide.clone(),
            guard_stderr(&[
                (guide, GUIDE_DIAGNOSTIC, "0.222", true),
                (ratchet, RATCHET_DIAGNOSTIC, "0.5", true),
            ]),
            "",
            false,
        ),
        (
            "different guard",
            base_guide.clone(),
            guard_stderr(&[(ratchet, RATCHET_DIAGNOSTIC, "0.5", true)]),
            "",
            false,
        ),
        (
            "different diagnostic",
            base_guide.clone(),
            guard_stderr(&[(
                guide,
                "crates/orbit-store/AGENTS.md and its CLAUDE.md are 4300 bytes; the budget is 4000",
                "0.222",
                true,
            )]),
            "",
            false,
        ),
        (
            "truncated",
            base_guide.clone(),
            format!(
                "[stderr truncated: kept 1+2 of 9 bytes, 6 omitted]\n{}",
                guard_stderr(&[(guide, GUIDE_DIAGNOSTIC, "0.222", true)])
            ),
            "",
            false,
        ),
        (
            "failed guard without a diagnostic",
            guard_stderr(&[(guide, "", "0.222", true)]),
            guard_stderr(&[(guide, "", "0.222", true)]),
            "",
            false,
        ),
        (
            "failure line without its guard's timing",
            incomplete_guard_failure.clone(),
            incomplete_guard_failure,
            "checked 3 changed files",
            false,
        ),
    ] {
        let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join("Makefile"), "ci-guards:\n\t@./check.sh\n").unwrap();
        fs::write(repo.join("base.err"), &base_stderr).unwrap();
        fs::write(repo.join("candidate.err"), &candidate_stderr).unwrap();
        fs::write(repo.join("candidate.out"), format!("{candidate_stdout}\n")).unwrap();
        fs::write(repo.join("base.out"), "checked 3 changed files\n").unwrap();
        let script = r##"#!/bin/sh
if [ -f candidate.txt ]; then
  cat candidate.out
  cat candidate.err >&2
else
  cat base.out
  cat base.err >&2
fi
exit 1
"##;
        fs::write(repo.join("check.sh"), script).unwrap();
        fs::set_permissions(repo.join("check.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-q", "-m", "base"]);
        let base = String::from_utf8(
            crate::git_test_support::command()
                .args(["rev-parse", "HEAD"])
                .current_dir(&repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        fs::write(repo.join("candidate.txt"), "candidate\n").unwrap();
        git_ok(&repo, &["add", "candidate.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "candidate"]);
        for _ in 0..2 {
            let check = verify_base_failure(
                &Host,
                &repo,
                base.trim(),
                "make ci-guards",
                &[],
                "jrun-guard-fixture",
                ReplayBudget::new(COMPARISON_WINDOW),
            )
            .unwrap();
            if case == "failure line without its guard's timing" {
                assert!(check.candidate_log["diagnostic_fingerprint"].is_null());
                assert!(check.base_log["diagnostic_fingerprint"].is_null());
            }
            assert_eq!(
                matches!(check.verdict, BaseFailureVerdict::Reproduced { .. }),
                reproduced,
                "{case}: {:?}",
                check.verdict
            );
        }
    }
    assert_named_guard_cache_ignores_stale_evidence();
    assert_named_guard_failure_names_guard_and_first_diagnostic();
}

// Cached base evidence from an older cache version or another base commit is
// never reused for a named guard failure.
#[cfg(unix)]
fn assert_named_guard_cache_ignores_stale_evidence() {
    let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("Makefile"), "ci-guards:\n\t@./check.sh\n").unwrap();
    let stderr = guard_stderr(&[("check-crate-agent-guides.sh", GUIDE_DIAGNOSTIC, "0.2", true)]);
    fs::write(repo.join("guard.err"), stderr).unwrap();
    fs::write(
        repo.join("check.sh"),
        "#!/bin/sh\ncat guard.err >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(repo.join("check.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "base"]);
    let head = |repo: &Path| {
        String::from_utf8(
            crate::git_test_support::command()
                .args(["rev-parse", "HEAD"])
                .current_dir(repo)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string()
    };
    let base = head(&repo);
    fs::write(repo.join("candidate.txt"), "candidate\n").unwrap();
    git_ok(&repo, &["add", "candidate.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "candidate"]);
    let candidate = head(&repo);
    let command = "make ci-guards";
    let check = verify_base_failure(
        &Host,
        &repo,
        &base,
        command,
        &[],
        "jrun-guard-fixture",
        ReplayBudget::new(COMPARISON_WINDOW),
    )
    .unwrap();
    assert!(matches!(
        check.verdict,
        BaseFailureVerdict::Reproduced { .. }
    ));
    let run = ValidationCommand::bind(&Host)
        .run_required_command(&repo, command, None, VALIDATION_TIMEOUT_MS)
        .unwrap();
    assert!(
        run.diagnostic_fingerprint.is_some(),
        "a named guard failure has a fingerprint"
    );
    let cached =
        cached_base_check(&ValidationCommand::bind(&Host), &repo, &base, command, None).unwrap();
    assert!(cached.reproduces(&run), "current evidence is reused");
    assert!(
        cached_base_check(
            &ValidationCommand::bind(&Host),
            &repo,
            &candidate,
            command,
            None
        )
        .is_none(),
        "another base commit has no cached result"
    );
    let dir = repo.join(".git/orbit-baseline");
    let result = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && !path.to_string_lossy().contains("inconclusive")
        })
        .unwrap();
    let mut recorded: serde_json::Value =
        serde_json::from_slice(&fs::read(&result).unwrap()).unwrap();
    let version = recorded["schema_version"].as_u64().unwrap();
    recorded["schema_version"] = json!(version - 1);
    fs::write(&result, serde_json::to_vec(&recorded).unwrap()).unwrap();
    assert!(
        cached_base_check(&ValidationCommand::bind(&Host), &repo, &base, command, None).is_none(),
        "an older cache version is not reused"
    );
}

// The step error names each failed guard and one of its diagnostic lines, not
// the last guards' timings: its first `canon check: FAIL:` line, which
// `canon.baseline` allowances print before, else its first non-advisory line.
// Leading `warning:` and `canon check: notice:` lines are skipped in favor of
// the fatal finding, falling back to the first line only when every line is
// advisory.
#[cfg(unix)]
fn assert_named_guard_failure_names_guard_and_first_diagnostic() {
    let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join("Makefile"), "ci-guards:\n\t@./check.sh\n").unwrap();
    let fatal = "STD-11 §R10: tool-surface-pilot.md names no reader";
    let advisory_warning = "warning: STD-09 §R34: guides naming no reader or no question: 29";
    let advisory_notice = "canon check: notice: baseline can be lowered";
    // check.sh prints every finding, allowed ones included, before the FAIL
    // line that names the finding over its baseline allowance.
    let allowed = "STD-12 §R13 crates/orbit-store/src/bundle_io/mod.rs:7: 108 characters, over 100";
    let over_allowance = concat!(
        "canon check: FAIL: STD-12 §R27 crates/orbit-store/src/bundle_io/mod.rs: ",
        "3 findings, canon.baseline allows 2",
    );
    let advisory_only = "warning: STD-09 §R40: advisory line with no fatal finding";
    let stderr = guard_stderr(&[
        (
            "check-architecture-ratchet.py",
            &format!("{RATCHET_DIAGNOSTIC}\nsecond ratchet line"),
            "0.5",
            true,
        ),
        (
            "check-standards.sh",
            &format!("{advisory_warning}\n{advisory_notice}\n{fatal}"),
            "0.3",
            true,
        ),
        (
            "check-vendored-canon.sh",
            &format!("{allowed}\n{over_allowance}"),
            "0.4",
            true,
        ),
        ("check-advisory-only.sh", advisory_only, "0.2", true),
        ("check-z.sh", "", "0.1", false),
    ]);
    fs::write(repo.join("guard.err"), stderr).unwrap();
    fs::write(
        repo.join("check.sh"),
        "#!/bin/sh\ncat guard.err >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(repo.join("check.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let run = ValidationCommand::bind(&Host)
        .run_required_command(&repo, "make ci-guards", None, VALIDATION_TIMEOUT_MS)
        .unwrap();
    assert!(!run.passed);
    let message = run
        .failure("candidate-sha", "base verdict", "logs")
        .to_string();
    assert!(
        message.contains(&format!(
            "failed guards: check-architecture-ratchet.py (exit 1): {RATCHET_DIAGNOSTIC}"
        )),
        "{message}"
    );
    assert!(!message.contains("second ratchet line"), "{message}");
    assert!(
        message.contains(&format!("check-standards.sh (exit 1): {fatal}")),
        "the fatal STD-11 finding is reported instead of the advisories: {message}"
    );
    assert!(!message.contains(advisory_warning), "{message}");
    assert!(!message.contains(advisory_notice), "{message}");
    assert!(
        message.contains(&format!(
            "check-vendored-canon.sh (exit 1): {over_allowance}"
        )),
        "the FAIL line is reported instead of the allowed finding printed before it: {message}"
    );
    assert!(!message.contains(allowed), "{message}");
    assert!(
        message.contains(&format!("check-advisory-only.sh (exit 1): {advisory_only}")),
        "a guard with only advisory lines still names its first line: {message}"
    );
}

/// Findings large enough that the stored validation log keeps only a head and
/// a tail. The path contains `failed`, which the guardrail mirrors onto stderr.
#[cfg(unix)]
fn oversized_check_findings() -> String {
    let path = "crates/orbit-engine/src/executor/automation/vcs/operations/failed_workflow.rs";
    let mut findings = String::new();
    let mut row = 1u32;
    while findings.len() <= 140 * 1024 {
        let line = format!("STD-12 §R13 {path}:{row}: 120 characters, over 100");
        findings.push_str(&line);
        findings.push('\n');
        row += 1;
    }
    findings
}

/// Run `make ci-guards` whose `check.sh` prints the supplied streams.
#[cfg(unix)]
fn compare_guard_streams(
    base_stdout: &str,
    base_stderr: &str,
    candidate_stdout: &str,
    candidate_stderr: &str,
) -> BaseFailureCheck {
    compare_make_target_streams(
        "ci-guards",
        base_stdout,
        base_stderr,
        candidate_stdout,
        candidate_stderr,
    )
}

/// Run `make <target>` whose `check.sh` prints the supplied streams.
#[cfg(unix)]
fn compare_make_target_streams(
    target: &str,
    base_stdout: &str,
    base_stderr: &str,
    candidate_stdout: &str,
    candidate_stderr: &str,
) -> BaseFailureCheck {
    let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("Makefile"), format!("{target}:\n\t@./check.sh\n")).unwrap();
    fs::write(repo.join("base.out"), base_stdout).unwrap();
    fs::write(repo.join("base.err"), base_stderr).unwrap();
    fs::write(repo.join("candidate.out"), candidate_stdout).unwrap();
    fs::write(repo.join("candidate.err"), candidate_stderr).unwrap();
    let script = r##"#!/bin/sh
if [ -f candidate.txt ]; then
  cat candidate.out
  cat candidate.err >&2
else
  cat base.out
  cat base.err >&2
fi
exit 1
"##;
    fs::write(repo.join("check.sh"), script).unwrap();
    fs::set_permissions(repo.join("check.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "base"]);
    let base = String::from_utf8(
        crate::git_test_support::command()
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    fs::write(repo.join("candidate.txt"), "candidate\n").unwrap();
    git_ok(&repo, &["add", "candidate.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "candidate"]);
    verify_base_failure(
        &Host,
        &repo,
        base.trim(),
        &format!("make {target}"),
        &[],
        "jrun-guard-fixture",
        ReplayBudget::new(COMPARISON_WINDOW),
    )
    .unwrap()
}

// A check.sh failure larger than the validation log's per-stream budget still
// has a fingerprint when both sides emit the same findings. A finding only the
// candidate emits does not match. An error line that the guardrail did not
// mirror stays fail-closed even when display truncation omits it.
#[test]
#[cfg(unix)]
fn oversized_named_guard_failure_fingerprints_across_the_capture_budget() {
    let findings = oversized_check_findings();
    assert!(
        findings.len() > 128 * 1024,
        "the fixture must exceed the 128 KiB display share"
    );
    let base_stderr = guard_stderr(&[("check.sh", &findings, "0.222", true)]);
    let candidate_stderr = guard_stderr(&[("check.sh", &findings, "9.876", true)]);
    let matched = compare_guard_streams(&findings, &base_stderr, &findings, &candidate_stderr);
    let matched_output = matched.candidate_log["output"].as_str().unwrap();
    assert!(
        matched_output.contains("[stdout truncated:"),
        "the stored log must show that stdout was display-truncated"
    );
    assert!(
        matched_output.contains("[stderr truncated:"),
        "the stored log must show that stderr was display-truncated"
    );
    let fingerprint = matched.candidate_log["diagnostic_fingerprint"]
        .as_str()
        .expect("matching oversized guards have a fingerprint");
    assert!(fingerprint.starts_with("diagnostic fingerprint sha256:"));
    assert_eq!(
        matched.candidate_log["diagnostic_fingerprint"],
        matched.base_log["diagnostic_fingerprint"]
    );
    assert!(
        matches!(matched.verdict, BaseFailureVerdict::Reproduced { .. }),
        "identical oversized findings reproduce: {:?}",
        matched.verdict
    );

    let added = "STD-12 §R13 crates/added.rs:1: 101 characters, over 100\n";
    let mut candidate_findings = findings.clone();
    candidate_findings.push_str(added);
    let added_stderr = guard_stderr(&[("check.sh", &candidate_findings, "9.876", true)]);
    let added_case =
        compare_guard_streams(&findings, &base_stderr, &candidate_findings, &added_stderr);
    assert!(
        added_case.candidate_log["diagnostic_fingerprint"].is_string(),
        "a candidate-only finding still has a fingerprint"
    );
    assert_ne!(
        added_case.candidate_log["diagnostic_fingerprint"],
        added_case.base_log["diagnostic_fingerprint"]
    );
    assert!(
        !matches!(added_case.verdict, BaseFailureVerdict::Reproduced { .. }),
        "an added finding is not base-red: {:?}",
        added_case.verdict
    );

    let marker = "error: only on stdout, absent from the guard mirror";
    let mut hidden = String::new();
    let mut rest = findings.as_str();
    while hidden.len() < 70 * 1024 {
        let Some((line, tail)) = rest.split_once('\n') else {
            break;
        };
        hidden.push_str(line);
        hidden.push('\n');
        rest = tail;
    }
    hidden.push_str(marker);
    hidden.push('\n');
    hidden.push_str(rest);
    let hidden_case = compare_guard_streams(&hidden, &base_stderr, &hidden, &base_stderr);
    let hidden_output = hidden_case.candidate_log["output"].as_str().unwrap();
    assert!(
        !hidden_output.contains(marker),
        "the unattributable line must sit in the omitted middle of the log"
    );
    assert!(hidden_case.candidate_log["diagnostic_fingerprint"].is_null());
    assert!(hidden_case.base_log["diagnostic_fingerprint"].is_null());
    assert!(
        !matches!(hidden_case.verdict, BaseFailureVerdict::Reproduced { .. }),
        "an unattributable stdout error is not base-red: {:?}",
        hidden_case.verdict
    );
}

/// Prefix `stderr` with the live `ci-guardrails-progress:` lines that
/// `scripts/ci/ci-guardrails.sh` writes ahead of the buffered guard output.
#[cfg(unix)]
fn with_guard_progress(progress: &[&str], stderr: &str) -> String {
    let mut text = String::new();
    for line in progress {
        text.push_str(&format!("ci-guardrails-progress: {line}\n"));
    }
    text.push_str(stderr);
    text
}

/// The failure message of `make ci-guards` whose `check.sh` prints `stderr`.
#[cfg(unix)]
fn guard_failure_message(stderr: &str) -> String {
    let root = tempfile::tempdir_in(canonical_temp_dir()).unwrap();
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join("Makefile"), "ci-guards:\n\t@./check.sh\n").unwrap();
    fs::write(repo.join("guard.err"), stderr).unwrap();
    fs::write(
        repo.join("check.sh"),
        "#!/bin/sh\ncat guard.err >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(repo.join("check.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let run = ValidationCommand::bind(&Host)
        .run_required_command(&repo, "make ci-guards", None, VALIDATION_TIMEOUT_MS)
        .unwrap();
    assert!(!run.passed);
    run.failure("candidate-sha", "base verdict", "logs")
        .to_string()
}

// `ci-guardrails.sh` prints live progress to stderr before the buffered guard
// output, and its ticks depend on scheduling. A progress line is no guard's
// own output: it must not be attributed to the first guard, named in the
// failure, or change that guard's fingerprint. A silent first guard still has
// no fingerprint.
#[test]
#[cfg(unix)]
fn guard_progress_lines_are_not_the_first_guards_diagnostics() {
    let diagnostic = "STD-11 §R10: check-orphan-modules finding";
    let guards = [
        ("check-orphan-modules.sh", diagnostic, "31.2", true),
        ("check-standards.sh", "", "2.1", false),
    ];
    let base_stderr = with_guard_progress(
        &[
            "still running: check-orphan-modules.sh check-standards.sh",
            "check-standards.sh finished in 2 s",
            "still running: check-orphan-modules.sh",
            "check-orphan-modules.sh finished in 31 s",
        ],
        &guard_stderr(&guards),
    );
    let candidate_stderr = with_guard_progress(
        &[
            "still running: check-orphan-modules.sh",
            "check-standards.sh finished in 2 s",
            "check-orphan-modules.sh finished in 32 s",
        ],
        &guard_stderr(&guards),
    );

    let message = guard_failure_message(&base_stderr);
    assert!(
        message.contains(&format!("check-orphan-modules.sh (exit 1): {diagnostic}")),
        "the first guard names its own diagnostic: {message}"
    );
    assert!(!message.contains("ci-guardrails-progress"), "{message}");

    let matched = compare_guard_streams("", &base_stderr, "", &candidate_stderr);
    let fingerprint = matched.candidate_log["diagnostic_fingerprint"]
        .as_str()
        .expect("progress ticks do not stop a complete guard failure from fingerprinting");
    assert!(fingerprint.starts_with("diagnostic fingerprint sha256:"));
    assert_eq!(
        matched.candidate_log["diagnostic_fingerprint"], matched.base_log["diagnostic_fingerprint"],
        "different progress ticks leave the guard fingerprint unchanged"
    );
    assert!(
        matches!(matched.verdict, BaseFailureVerdict::Reproduced { .. }),
        "the same guard failure reproduces across progress ticks: {:?}",
        matched.verdict
    );

    let silent_stderr = with_guard_progress(
        &[
            "still running: check-orphan-modules.sh check-standards.sh",
            "check-orphan-modules.sh finished in 1 s",
        ],
        &guard_stderr(&[
            ("check-orphan-modules.sh", "", "1.0", true),
            ("check-standards.sh", diagnostic, "2.1", true),
        ]),
    );
    let silent_message = guard_failure_message(&silent_stderr);
    assert!(
        silent_message.contains("check-orphan-modules.sh (exit 1): no diagnostic line"),
        "a silent first guard reports no diagnostic line: {silent_message}"
    );
    assert!(
        !silent_message.contains("ci-guardrails-progress"),
        "{silent_message}"
    );
    let silent = compare_guard_streams("", &silent_stderr, "", &silent_stderr);
    assert!(silent.candidate_log["diagnostic_fingerprint"].is_null());
    assert!(silent.base_log["diagnostic_fingerprint"].is_null());
    assert!(
        !matches!(silent.verdict, BaseFailureVerdict::Reproduced { .. }),
        "a silent guard failure is not base-red: {:?}",
        silent.verdict
    );
}

// `make ci-fast` also runs `ci-guardrails.sh`, but its output takes the generic
// whole-output fingerprint. Live progress must not change that fingerprint.
#[test]
#[cfg(unix)]
fn generic_fingerprint_ignores_guard_progress_for_other_commands() {
    let guards = [(
        "check-standards.sh",
        "STD-11 §R10: check-standards finding",
        "2.1",
        true,
    )];
    let base_stderr = with_guard_progress(
        &["still running: check-standards.sh"],
        &guard_stderr(&guards),
    );
    let candidate_stderr = with_guard_progress(
        &[
            "still running: check-standards.sh check-z.sh",
            "check-z.sh finished in 30 s",
        ],
        &guard_stderr(&guards),
    );
    let matched = compare_make_target_streams("ci-fast", "", &base_stderr, "", &candidate_stderr);
    let fingerprint = matched.candidate_log["diagnostic_fingerprint"]
        .as_str()
        .expect("the generic fingerprint covers the output");
    assert!(fingerprint.starts_with("diagnostic fingerprint sha256:"));
    assert_eq!(
        matched.candidate_log["diagnostic_fingerprint"], matched.base_log["diagnostic_fingerprint"],
        "different progress ticks leave the generic fingerprint unchanged"
    );
    assert!(
        matches!(matched.verdict, BaseFailureVerdict::Reproduced { .. }),
        "the same failure reproduces across progress ticks: {:?}",
        matched.verdict
    );
}
