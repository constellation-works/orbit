use orbit_engine::run_private_vcs_operation as run_private_operation;
use orbit_types::workflow::ForgeUnavailableHold;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

use super::test_support::{read_count, with_stub_path, write_executable};

const PUSH_HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const PUSH_PREVIOUS_HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// The stderr GitHub returned for every push from about 16:52Z on
/// 2026-10-07, as captured by jrun-20261007-1552-c3 [ORB-14617].
const GITHUB_INTERNAL_SERVER_ERROR: &str = "remote: Internal Server Error        \n\
remote: Request ID CDCC:2CC602:119167:1D0D1D:6AC6792E        \n\
remote: Time 2026-10-07T16:54:08Z\n\
To https://github.com/constellation-works/orbit.git\n \
! [remote rejected]     orbit/ORB-14525-dd948970 -> orbit/ORB-14525-dd948970 (Internal Server Error)\n\
error: failed to push some refs to 'https://github.com/constellation-works/orbit.git'\n";

// Captured GitHub internal failures: the fatal line and ref rejection are
// separate lines, and `(failure)` alone does not identify a transient fault.
const GITHUB_COMMIT_REFS_FAILURES: [&str; 2] = [
    "remote: fatal error in commit_refs\n\
To https://github.com/example/orbit.git\n\
 ! [remote rejected] branch -> branch (failure)\n",
    "remote: fatal error in commit_refs_rules\n\
To https://github.com/example/orbit.git\n\
 ! [remote rejected] branch -> branch (failure)\n",
];

struct PushFixture {
    root: PathBuf,
}

impl PushFixture {
    fn new(root: &Path) -> Self {
        let bin = root.join("bin");
        write_executable(
            &bin.join("git"),
            &format!(
                r#"#!/bin/sh
while [ "$1" = -c ]; do shift 2; done
command=$1
shift
case "$command" in
  remote)
    [ "$1" = get-url ] && [ "$2" = --push ] && [ "$3" = --all ] && [ "$4" = origin ] || exit 2
    printf '%s\n' 'https://github.com/example/orbit.git'
    ;;
  rev-parse)
    [ "$1" = --verify ] && [ "$2" = refs/heads/branch ] || exit 2
    printf '%s\n' '{PUSH_HEAD}'
    ;;
  push)
    printf '%s\n' push >> calls
    [ "$1" = --no-verify ] || exit 2
    shift
    pack=thin
    if [ "$1" = --no-thin ]; then
      pack=no-thin
      shift
    fi
    printf '%s\n' "$pack" >> packs
    if [ -s lease ]; then
      [ "$1" = '--force-with-lease=refs/heads/branch:{PUSH_PREVIOUS_HEAD}' ] || exit 2
      shift
    fi
    [ "$1" = -- ] && [ "$2" = origin ] || exit 2
    case "$3" in
      branch) target=refs/heads/branch ;;
      '+{PUSH_HEAD}:refs/orbit/candidates/run') target=refs/orbit/candidates/run ;;
      *) exit 2 ;;
    esac
    count=$(cat count)
    count=$((count + 1))
    printf '%s\n' "$count" > count
    if [ "$(cat landed)" = true ]; then
      printf '%s\t%s\n' '{PUSH_HEAD}' "$target" > remote
    fi
    if [ "$count" -le "$(cat failures)" ]; then cat failure >&2; exit 1; fi
    printf '%s\n' pushed
    ;;
  ls-remote)
    printf '%s\n' ls-remote >> calls
    case "$1" in
      --get-url)
        case "$2" in
          https://github.com/example/orbit.git/.orbit-publication-probe)
            printf '%s\n' 'https://github.com/example/orbit.git'
            ;;
          *) exit 2 ;;
        esac
        ;;
      --refs)
        [ "$2" = -- ] && [ "$3" = 'https://github.com/example/orbit.git/.orbit-publication-probe' ] || exit 2
        case "$4" in refs/heads/branch|refs/orbit/candidates/run) ;; *) exit 2 ;; esac
        if [ -s lookup-failure ]; then cat lookup-failure >&2; exit 1; fi
        cat remote
        ;;
      *) exit 2 ;;
    esac
    ;;
  *) exit 2 ;;
esac
"#
            ),
        );
        Self {
            root: root.to_path_buf(),
        }
    }

    fn write(&self, name: &str, contents: &str) {
        fs::write(self.root.as_path().join(name), contents).expect("write push fixture state");
    }

    fn reset(&self, failure: &str, failures: usize, landed: bool) {
        self.write("count", "0");
        self.write("calls", "");
        self.write("failure", failure);
        self.write("failures", &failures.to_string());
        self.write("landed", if landed { "true" } else { "false" });
        self.write("remote", "");
        self.write("lookup-failure", "");
        self.write("lease", "");
        self.write("packs", "");
    }

    fn input(&self, operation: &str, lease: bool) -> serde_json::Value {
        if operation == "push.candidate_ref" {
            json!({
                "repo_root": self.root.as_path(),
                "head_sha": PUSH_HEAD,
                "target_ref": "refs/orbit/candidates/run",
            })
        } else {
            self.write("lease", if lease { "true" } else { "" });
            json!({
                "repo_root": self.root.as_path(),
                "branch": "branch",
                "force_with_lease": lease,
                "expected_remote_sha": PUSH_PREVIOUS_HEAD,
            })
        }
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.as_path().join("calls"))
            .expect("read git calls")
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn push_count(&self) -> usize {
        read_count(&self.root.as_path().join("count"))
    }

    /// `thin` or `no-thin` for each push, in order.
    fn packs(&self) -> Vec<String> {
        fs::read_to_string(self.root.as_path().join("packs"))
            .expect("read pack modes")
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// A budget short enough for a test, at the same shape as production.
fn fast_retry(max_attempts: u64) -> serde_json::Value {
    json!({"max_attempts": max_attempts, "initial_backoff_ms": 4, "backoff_cap_ms": 8})
}

// Fault injection at the private operation boundary forces lost push replies
// and server refusals without involving GitHub or the shipment pipeline.
#[test]
fn pushes_recover_from_transient_remote_failures() {
    with_stub_path(
        concat!(
            module_path!(),
            "::pushes_recover_from_transient_remote_failures"
        ),
        |root| {
            let fixture = PushFixture::new(root);
            let mut failures = Vec::new();
            for operation in ["push", "push.candidate_ref"] {
                for message in [
                    GITHUB_INTERNAL_SERVER_ERROR,
                    "! [remote rejected] branch -> branch (Service Unavailable)",
                    "! [remote rejected] branch -> branch (Bad Gateway)",
                    "! [remote rejected] branch -> branch (Gateway Timeout)",
                    "! [remote rejected] branch -> branch (failed)",
                    "fatal: unable to access origin: The requested URL returned error: 500",
                    "fatal: HTTP 503 Service Unavailable",
                    "error: RPC failed; curl 56 receive error",
                    "fatal: early EOF",
                    "fatal: connection reset by peer",
                    "fatal: TLS handshake timeout",
                ]
                .into_iter()
                .chain(GITHUB_COMMIT_REFS_FAILURES)
                {
                    fixture.reset(message, 1, false);
                    // A matching SHA on a different ref does not confirm this push.
                    fixture.write("remote", &format!("{PUSH_HEAD}\trefs/heads/another\n"));
                    let mut input = fixture.input(operation, false);
                    input["forge_retry"] = fast_retry(3);
                    let output = match run_private_operation(
                        &orbit_common::EnvSnapshot::capture(),
                        operation,
                        &input,
                    ) {
                        Ok(output) => output,
                        Err(error) => {
                            failures.push(format!("{operation}: {message}: {error}"));
                            continue;
                        }
                    };
                    assert_eq!(output["stdout"], "pushed\n", "{operation}: {message}");
                    assert_eq!(output["attempts"], 2, "{operation}: {message}");
                    assert_eq!(fixture.calls(), ["push", "ls-remote", "ls-remote", "push"]);
                    assert_eq!(fixture.push_count(), 2, "{operation}: {message}");
                    assert_eq!(
                        fixture.packs(),
                        ["thin", "thin"],
                        "{operation}: {message} keeps the default thin pack"
                    );
                }
            }
            assert!(
                failures.is_empty(),
                "transient pushes did not recover: {failures:#?}"
            );
        },
    );
}

/// GitHub can reject a thin pack with `missing necessary objects` while the
/// bases it advertised move out from under the pack [ORB-16529]. The next
/// attempt must land when the remote accepts, and it must not reuse those bases.
#[test]
fn pushes_retry_a_missing_necessary_objects_rejection_with_a_self_contained_pack() {
    with_stub_path(
        concat!(
            module_path!(),
            "::pushes_retry_a_missing_necessary_objects_rejection_with_a_self_contained_pack"
        ),
        |root| {
            let fixture = PushFixture::new(root);
            const MISSING_OBJECTS: &str = "\
 ! [remote rejected]     branch -> branch (missing necessary objects)\n\
error: failed to push some refs to 'https://github.com/example/orbit.git'\n";

            for (operation, lease) in [
                ("push", false),
                ("push", true),
                ("push.candidate_ref", false),
            ] {
                fixture.reset(MISSING_OBJECTS, 1, false);
                let mut input = fixture.input(operation, lease);
                input["forge_retry"] = fast_retry(3);
                let output =
                    run_private_operation(&orbit_common::EnvSnapshot::capture(), operation, &input)
                        .expect("a missing-objects refusal must be retried");
                assert_eq!(output["stdout"], "pushed\n", "{operation} lease={lease}");
                assert_eq!(
                    output["attempts"], 2,
                    "{operation}: the push output records the retry"
                );
                let waited = output["waited_ms"].as_u64().expect("waited_ms");
                assert!(
                    (2..=4).contains(&waited),
                    "{operation}: retry wait {waited} ms was not recorded"
                );
                assert_eq!(fixture.calls(), ["push", "ls-remote", "ls-remote", "push"]);
                assert_eq!(
                    fixture.packs(),
                    ["thin", "no-thin"],
                    "{operation}: only the retry drops the thin pack"
                );
            }

            for operation in ["push", "push.candidate_ref"] {
                for message in [
                    "fatal: Authentication failed for origin",
                    "! [rejected] branch -> branch (non-fast-forward)",
                    "remote: error: GH006: Protected branch update failed",
                    "! [remote rejected] branch -> branch (pre-receive hook declined)",
                ] {
                    let mixed = format!(
                        "{message}\n! [remote rejected] branch -> branch (missing necessary objects)\n"
                    );
                    fixture.reset(&mixed, 9, false);
                    let error = run_private_operation(
                        &orbit_common::EnvSnapshot::capture(),
                        operation,
                        &fixture.input(operation, false),
                    )
                    .expect_err("a permanent refusal beside missing objects stops immediately");
                    assert!(error.to_string().contains(message), "{operation}: {error}");
                    assert_eq!(fixture.calls(), ["push"], "{operation}: {message}");
                    assert_eq!(fixture.push_count(), 1, "{operation}: {message}");
                    assert_eq!(fixture.packs(), ["thin"], "{operation}: {message}");
                }
            }
        },
    );
}

#[test]
fn pushes_do_not_retry_permanent_refusals_even_with_transport_diagnostics() {
    with_stub_path(
        concat!(
            module_path!(),
            "::pushes_do_not_retry_permanent_refusals_even_with_transport_diagnostics"
        ),
        |root| {
            let fixture = PushFixture::new(root);
            for operation in ["push", "push.candidate_ref"] {
                for message in [
                    "fatal: Authentication failed for origin",
                    "git@github.com: Permission denied (publickey).",
                    "remote: Write access to repository not granted.",
                    "fatal: unable to access origin: The requested URL returned error: 403",
                    "fatal: could not read Username for origin: terminal prompts disabled",
                    "! [rejected] branch -> branch (non-fast-forward)",
                    "! [rejected] branch -> branch (fetch first)",
                    "! [remote rejected] branch -> branch (pre-receive hook declined)",
                    "remote: error: GH006: Protected branch update failed",
                    "remote: error: GH013: Repository rule violations found",
                    "remote: error: rule violation: unsigned commit",
                    "! [rejected] branch -> branch (stale info)",
                    "! [remote rejected] branch -> branch (unexpected reason)",
                    "! [remote rejected] branch -> branch (failure)",
                    "remote: fatal error in commit_refs_other\n! [remote rejected] branch -> branch (failure)",
                    "fatal error in commit_refs\n! [remote rejected] branch -> branch (failure)",
                ] {
                    let mixed = format!(
                        "{message}\nerror: RPC failed; HTTP 503\n\
                     ! [remote rejected] branch -> branch (Internal Server Error)\n{}\n{}",
                        GITHUB_COMMIT_REFS_FAILURES[0], GITHUB_COMMIT_REFS_FAILURES[1]
                    );
                    // An unknown rejection alone is permanent; the other cases must
                    // dominate even an additional transient transport diagnostic.
                    let failure = if message.ends_with("(unexpected reason)")
                        || message.ends_with("(failure)")
                    {
                        message
                    } else {
                        &mixed
                    };
                    fixture.reset(failure, 9, false);
                    let error = run_private_operation(
                        &orbit_common::EnvSnapshot::capture(),
                        operation,
                        &fixture.input(operation, true),
                    )
                    .expect_err("permanent refusals must fail immediately");
                    assert!(error.to_string().contains(message), "{operation}: {error}");
                    assert_eq!(fixture.calls(), ["push"], "{operation}: {message}");
                    assert_eq!(fixture.push_count(), 1);
                }
            }
        },
    );
}

#[test]
fn pushes_confirm_lost_replies_without_reusing_a_consumed_lease() {
    with_stub_path(
        concat!(
            module_path!(),
            "::pushes_confirm_lost_replies_without_reusing_a_consumed_lease"
        ),
        |root| {
            let fixture = PushFixture::new(root);
            for (operation, lease) in [
                ("push", false),
                ("push", true),
                ("push.candidate_ref", false),
            ] {
                for message in ["error: RPC failed; connection reset by peer"]
                    .into_iter()
                    .chain(GITHUB_COMMIT_REFS_FAILURES)
                {
                    fixture.reset(message, 1, true);
                    let output = run_private_operation(
                        &orbit_common::EnvSnapshot::capture(),
                        operation,
                        &fixture.input(operation, lease),
                    )
                    .expect("the exact remote head proves the failed reply hid a successful push");
                    assert!(output["stdout"].as_str().unwrap().starts_with(PUSH_HEAD));
                    assert_eq!(fixture.calls(), ["push", "ls-remote", "ls-remote"]);
                    assert_eq!(fixture.push_count(), 1, "{operation}: lease={lease}");
                }
            }
        },
    );
}

/// [ORB-14617] A forge outage shorter than the budget costs waits, not a
/// failure: the push lands on the attempt after the last refusal, and the
/// output reports how many attempts and how long they waited.
#[test]
fn a_push_outlasts_a_forge_outage_that_fits_its_backoff_budget() {
    with_stub_path(
        concat!(
            module_path!(),
            "::a_push_outlasts_a_forge_outage_that_fits_its_backoff_budget"
        ),
        |root| {
            let fixture = PushFixture::new(root);
            for refusals in [1, 3, 5] {
                fixture.reset(GITHUB_INTERNAL_SERVER_ERROR, refusals, false);
                let mut input = fixture.input("push", false);
                input["forge_retry"] = fast_retry(6);
                let output =
                    run_private_operation(&orbit_common::EnvSnapshot::capture(), "push", &input)
                        .expect("an outage inside the budget must not fail the push");
                assert_eq!(output["stdout"], "pushed\n");
                assert_eq!(output["attempts"], refusals as u64 + 1);
                assert_eq!(fixture.push_count(), refusals + 1);
                // Each wait is between half and all of its capped exponential step.
                let waited = output["waited_ms"].as_u64().expect("waited_ms is reported");
                let steps = (1..=refusals as u32).map(|attempt| (4_u64 << (attempt - 1)).min(8));
                let floor: u64 = steps.clone().map(|step| step / 2).sum();
                let ceiling: u64 = steps.sum();
                assert!(
                    (floor..=ceiling).contains(&waited),
                    "{refusals} refusals waited {waited} ms, outside {floor}..={ceiling}"
                );
            }
        },
    );
}

#[test]
fn pushes_bound_retries_and_stop_when_remote_confirmation_fails() {
    with_stub_path(
        concat!(
            module_path!(),
            "::pushes_bound_retries_and_stop_when_remote_confirmation_fails"
        ),
        |root| {
            let fixture = PushFixture::new(root);
            for operation in ["push", "push.candidate_ref"] {
                for message in [GITHUB_INTERNAL_SERVER_ERROR]
                    .into_iter()
                    .chain(GITHUB_COMMIT_REFS_FAILURES)
                {
                    fixture.reset(message, 9, false);
                    let mut input = fixture.input(operation, true);
                    input["forge_retry"] = fast_retry(3);
                    let error = run_private_operation(
                        &orbit_common::EnvSnapshot::capture(),
                        operation,
                        &input,
                    )
                    .expect_err("repeated transient failures must exhaust the push budget");
                    assert!(
                        error.to_string().contains(message.trim()),
                        "{operation}: {error}"
                    );
                    assert_eq!(fixture.push_count(), 3);
                    assert_eq!(
                        fixture.calls(),
                        [
                            "push",
                            "ls-remote",
                            "ls-remote",
                            "push",
                            "ls-remote",
                            "ls-remote",
                            "push",
                            "ls-remote",
                            "ls-remote"
                        ]
                    );
                    // Only the delivery push holds; a carried candidate ref is pushed by
                    // a failure activity, which has no later step to hold at.
                    let legacy = ForgeUnavailableHold::from_text(&error.to_string());
                    if operation == "push" {
                        let failure = error
                            .forge_push_hold()
                            .expect("an exhausted delivery push carries a typed forge hold");
                        let hold = &failure.hold;
                        assert_eq!(
                            legacy.as_ref(),
                            Some(hold),
                            "the rendered error still carries the same hold for legacy readers"
                        );
                        assert_eq!(
                            error.to_string(),
                            format!("execution failed: {}", failure.message)
                        );
                        assert_eq!(
                            serde_json::to_value(&error).unwrap(),
                            json!({"Execution": failure.message}),
                            "the error wire shape must remain Execution(string)"
                        );
                        assert_eq!(hold.target_ref, "refs/heads/branch");
                        assert_eq!(hold.head_sha, PUSH_HEAD);
                        assert_eq!(hold.attempts, 3);
                        assert!(hold.waited_ms <= 4 + 8, "{hold:?}");
                        assert!(hold.diagnostic.contains(message.trim()), "{hold:?}");
                        let redacted = orbit_common::security::redaction::redact_all_error(error);
                        assert_eq!(
                            redacted
                                .forge_push_hold()
                                .map(|failure| &failure.hold.head_sha[..]),
                            Some(PUSH_HEAD),
                            "redaction keeps the typed hold"
                        );
                    } else {
                        assert_eq!(error.forge_push_hold(), None, "{error}");
                        assert_eq!(legacy, None, "{error}");
                    }
                }

                fixture.reset("fatal: early EOF", 1, false);
                fixture.write("lookup-failure", "fatal: unable to read remote ref");
                let error = run_private_operation(
                    &orbit_common::EnvSnapshot::capture(),
                    operation,
                    &fixture.input(operation, false),
                )
                .expect_err("a failed remote read must not trigger another mutation");
                assert_eq!(error.forge_push_hold(), None, "{error}");
                assert_eq!(ForgeUnavailableHold::from_text(&error.to_string()), None);
                assert!(error.to_string().contains("unable to read remote ref"));
                assert_eq!(fixture.calls(), ["push", "ls-remote", "ls-remote"]);
                assert_eq!(fixture.push_count(), 1);
            }
        },
    );
}
