//! [ORB-21837] An implementer that declares the typed
//! `implementation_incomplete` signal gets a bounded continuation in the same
//! worktree, within its own wall-clock budget; every other declared failure,
//! and every continuation the bounds refuse, keeps its truthful failure and
//! the uncommitted candidate.
//!
//! The provider is a scripted `claude` that numbers its invocations, saves
//! each prompt, and edits a Git worktree the way an implementer would.

use orbit_engine::test_support::{impl_test_host, with_cli_continuation_clock};
use orbit_engine::{Dispatch, HostEnvironment, Recovery};
use orbit_types::workflow::activity_job::IncompleteContinuationPolicy;
use serde_json::json;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::*;

const INCOMPLETE: &str = r#"{"schemaVersion":1,"status":"failed","result":{"remaining_work":["wire the evaluator","add the integration test"]},"error":{"code":"implementation_incomplete","message":"The evaluator and its integration test were not implemented."}}"#;

const SUCCESS: &str =
    r#"{"schemaVersion":1,"status":"success","result":{"summary":"done"},"error":null}"#;

const MISSING_PARTIAL: &str = r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"lost_candidate","message":"the partial edit was gone"}}"#;

struct ContinuationHost {
    cli: ScriptHost,
    terminal: bool,
    task_unavailable: bool,
    artifacts_dir: PathBuf,
    artifact_error: bool,
    after_artifact_read: Option<Box<dyn Fn() + Send + Sync>>,
}

impl_test_host! {
    impl Dispatch for ContinuationHost {
        fn run_deterministic(
            &self,
            action: &str,
            config: &Value,
            input: &Value,
            tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            Dispatch::run_deterministic(&self.cli, action, config, input, tool_context)
        }

        fn resolve_cli_executor(
            &self,
            provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            Dispatch::resolve_cli_executor(&self.cli, provider)
        }

        fn task_context_for_agent_input(
            &self,
            _run_id: &str,
            _step_id: &str,
            _input: &Value,
        ) -> Result<Option<Value>, DispatchError> {
            if self.task_unavailable {
                return Ok(None);
            }
            Ok(Some(json!({
                "id": "fixture-task",
                "title": "Fixture",
                "status": if self.terminal { "done" } else { "in-progress" },
                "terminal": self.terminal,
            })))
        }
    }
}

impl_test_host! {
    impl HostEnvironment for ContinuationHost {
        fn agent_subprocess_environment(
            &self,
            required_env_vars: &[&str],
        ) -> Vec<(String, String)> {
            HostEnvironment::agent_subprocess_environment(&self.cli, required_env_vars)
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for ContinuationHost {} }

impl_test_host! {
    impl RunLifecycle for ContinuationHost {
        fn get_task_artifacts(
            &self,
            _task_id: &str,
        ) -> Result<Vec<orbit_types::task::TaskArtifact>, orbit_common::OrbitError> {
            if self.artifact_error {
                return Err(orbit_common::OrbitError::Io(
                    "simulated artifact lookup failure".to_string(),
                ));
            }
            if !self.artifacts_dir.exists() {
                return Ok(Vec::new());
            }
            let mut entries = fs::read_dir(&self.artifacts_dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.is_file())
                .collect::<Vec<_>>();
            entries.sort();
            let artifacts = entries
                .into_iter()
                .map(|path| {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    let bytes = fs::read(&path).unwrap();
                    orbit_types::task::TaskArtifact::from_bytes(name, bytes)
                })
                .collect();
            if let Some(after_read) = &self.after_artifact_read {
                after_read();
            }
            Ok(artifacts)
        }
    }
}

impl_test_host! {
    impl Recovery for ContinuationHost {
        fn tool_context_for_activity(
            &self,
            run_id: Option<&str>,
            fs_profile: Option<&str>,
            fs_audit: Option<Arc<dyn orbit_tools::FsAuditLogger>>,
            proc_allowed_programs: Option<&[String]>,
        ) -> orbit_tools::ToolContext {
            Recovery::tool_context_for_activity(
                &self.cli,
                run_id,
                fs_profile,
                fs_audit,
                proc_allowed_programs,
            )
        }
    }
}

impl_test_host! { impl ReviewGate for ContinuationHost {} }

struct Fixture {
    temp: TempDir,
    _fake: FakeCli,
}

impl Fixture {
    /// A scripted implementer: invocation 1 writes a partial edit and prints
    /// `first`; each later invocation prints `later` (a shell fragment).
    fn new(first: &str, later: &str) -> Self {
        Self::new_with_first_action("", first, later)
    }

    fn new_with_first_action(first_action: &str, first: &str, later: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path();
        let worktree = state.join("worktree");
        fs::create_dir_all(&worktree).unwrap();
        fs::create_dir_all(state.join("artifacts")).unwrap();
        git(&worktree, &["init", "-q"]);
        fs::write(worktree.join("feature.txt"), "base\n").unwrap();
        git(&worktree, &["add", "feature.txt"]);
        git(
            &worktree,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "-m",
                "base",
            ],
        );
        let script = format!(
            "#!/bin/sh\n\
             state='{state}'\n\
             n=$(cat \"$state/count\" 2>/dev/null || echo 0)\n\
             n=$((n+1))\n\
             echo \"$n\" > \"$state/count\"\n\
             cat > \"$state/prompt-$n\"\n\
             if [ \"$n\" = 1 ]; then\n\
             echo partial >> \"$state/worktree/feature.txt\"\n\
             {first_action}\n\
             echo '{first}'\n\
             else\n\
             {later}\n\
             fi\n",
            state = state.display(),
        );
        let fake = fake_cli("claude", &script).unwrap();
        Self { temp, _fake: fake }
    }

    fn invocations(&self) -> usize {
        fs::read_to_string(self.temp.path().join("count"))
            .map(|count| count.trim().parse().unwrap())
            .unwrap_or(0)
    }

    fn envelope(&self, invocation: usize) -> Value {
        let prompt =
            fs::read_to_string(self.temp.path().join(format!("prompt-{invocation}"))).unwrap();
        let envelope = prompt
            .split_once("Execution envelope:\n")
            .expect("the prompt carries an execution envelope")
            .1;
        serde_json::from_str(envelope.trim()).expect("the envelope is JSON")
    }

    fn worktree(&self) -> PathBuf {
        self.temp.path().join("worktree")
    }

    fn feature(&self) -> String {
        fs::read_to_string(self.worktree().join("feature.txt")).unwrap()
    }

    /// The commits on the worktree's branch and its uncommitted paths.
    fn git_state(&self) -> (String, String) {
        (
            git(&self.worktree(), &["rev-list", "--count", "HEAD"]),
            git(&self.worktree(), &["status", "--short"]),
        )
    }

    fn dispatch(
        &self,
        policy: Option<IncompleteContinuationPolicy>,
        terminal: bool,
    ) -> orbit_engine::DispatchOutcome {
        self.dispatch_with_options(policy, terminal, false, false, None)
    }

    fn dispatch_with_options(
        &self,
        policy: Option<IncompleteContinuationPolicy>,
        terminal: bool,
        task_unavailable: bool,
        artifact_error: bool,
        after_artifact_read: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> orbit_engine::DispatchOutcome {
        let run_id = "incomplete-continuation";
        let (writer, _store) = build_writer(self.temp.path(), run_id).unwrap();
        let host = ContinuationHost {
            cli: ScriptHost::new(self._fake.cli_path()),
            terminal,
            task_unavailable,
            artifacts_dir: self.temp.path().join("artifacts"),
            artifact_error,
            after_artifact_read,
        };
        let mut spec = cli_agent_loop_spec(None);
        spec.wall_clock_timeout_seconds = 30;
        spec.incomplete_continuation = policy;
        dispatch_v2_activity(V2DispatchInput {
            activity_name: "agent_implement",
            spec: &ActivityV2Spec::AgentLoop(spec),
            fs_profile: None,
            input: json!({ "task_id": "fixture-task" }),
            audit: writer,
            run_id,
            host: Some(&host),
        })
        .expect("the dispatch returns an outcome")
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn admitted(max_rounds: u32) -> Option<IncompleteContinuationPolicy> {
    Some(IncompleteContinuationPolicy {
        max_rounds,
        min_remaining_seconds: 5,
    })
}

/// Finish only when the earlier session's partial edit is still there.
fn finish_from_partial() -> String {
    format!(
        "if grep -q partial \"$state/worktree/feature.txt\"; then echo finished >> \"$state/worktree/feature.txt\"; echo '{SUCCESS}'; else echo '{MISSING_PARTIAL}'; fi"
    )
}

#[test]
fn an_incomplete_declaration_without_a_policy_fails_on_its_first_handoff() {
    let fixture = Fixture::new(INCOMPLETE, &finish_from_partial());
    let started = Instant::now();
    let outcome = fixture.dispatch(None, false);

    assert!(!outcome.success, "the declared failure stays a failure");
    assert_eq!(fixture.invocations(), 1, "no continuation is started");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the activity still had admitted budget when it failed"
    );
    let message = outcome.message.as_deref().unwrap();
    assert!(message.contains("implementation_incomplete"), "{message}");
    assert!(!message.contains("continuation"), "{message}");
    assert_eq!(
        fixture.feature(),
        "base\npartial\n",
        "the partial candidate"
    );
}

#[test]
fn an_admitted_continuation_finishes_the_same_candidate_without_committing() {
    let fixture = Fixture::new(INCOMPLETE, &finish_from_partial());
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(outcome.success, "{:?}", outcome.message);
    assert_eq!(fixture.invocations(), 2, "exactly one continuation");
    assert_eq!(fixture.feature(), "base\npartial\nfinished\n");
    assert_eq!(
        fixture.git_state(),
        ("1".to_string(), "M feature.txt".to_string()),
        "the candidate stays uncommitted on the worktree's base"
    );
    assert_eq!(outcome.output["incomplete_continuation"]["rounds"], 1);
    assert_eq!(
        outcome.output["incomplete_continuation"]["refusal"],
        Value::Null
    );

    let first = fixture.envelope(1);
    let second = fixture.envelope(2);
    assert!(first["input"].get("implementation_continuation").is_none());
    let continuation = &second["input"]["implementation_continuation"];
    assert_eq!(continuation["round"], 1);
    assert_eq!(continuation["max_rounds"], 2);
    assert_eq!(
        continuation["remaining_work"],
        json!(["wire the evaluator", "add the integration test"])
    );
    assert!(
        continuation["previous_error"]
            .as_str()
            .unwrap()
            .contains("The evaluator and its integration test were not implemented.")
    );
    assert!(continuation["remaining_budget_seconds"].as_u64().unwrap() <= 30);
    // The continuation runs under the same task, instruction and tool grant.
    for key in ["instruction", "task", "tools"] {
        assert_eq!(first.get(key), second.get(key), "{key}");
    }
    assert_eq!(first["input"]["task_id"], second["input"]["task_id"]);
}

#[test]
fn exhausted_continuation_rounds_keep_the_original_failure_and_candidate() {
    let fixture = Fixture::new(INCOMPLETE, &format!("echo '{INCOMPLETE}'"));
    let outcome = fixture.dispatch(admitted(1), false);

    assert!(!outcome.success, "unfinished work earns no success");
    assert_eq!(fixture.invocations(), 2, "one continuation, then stop");
    let message = outcome.message.as_deref().unwrap();
    assert!(
        message.contains(
            "after 1 implementation continuation(s) (continuation refused: rounds_exhausted)"
        ),
        "{message}"
    );
    assert!(
        message.contains("original error before continuation:"),
        "{message}"
    );
    assert_eq!(
        outcome.output["incomplete_continuation"]["refusal"],
        "rounds_exhausted"
    );
    assert_eq!(fixture.feature(), "base\npartial\n");
    assert_eq!(fixture.git_state().0, "1", "nothing was committed");
}

#[test]
fn a_failed_continuation_without_another_request_has_no_refusal_reason() {
    let continuation_failure = json!({
        "schemaVersion": 1,
        "status": "failed",
        "result": {},
        "error": {
            "code": "validation_failed",
            "message": "The continuation did not request another attempt."
        }
    })
    .to_string();
    let fixture = Fixture::new(INCOMPLETE, &format!("echo '{continuation_failure}'"));
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(!outcome.success);
    assert_eq!(fixture.invocations(), 2, "one continuation, then stop");
    let message = outcome.message.as_deref().unwrap();
    assert!(
        message.contains("after 1 implementation continuation(s)"),
        "{message}"
    );
    assert!(
        message.contains("original error before continuation:"),
        "{message}"
    );
    assert!(
        message.contains("error.code=validation_failed"),
        "{message}"
    );
    assert!(
        message.contains("error.code=implementation_incomplete"),
        "{message}"
    );
    assert!(!message.contains("continuation refused"), "{message}");
    assert_eq!(
        outcome.output["incomplete_continuation"],
        json!({
            "rounds": 1,
            "max_rounds": 2,
            "max_progress_rounds": 6,
            "refusal": null
        })
    );
}

/// An incomplete declaration naming `items` unfinished entries.
fn incomplete_with(items: usize) -> String {
    let work = (1..=items)
        .map(|index| format!("\"item {index}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"schemaVersion":1,"status":"failed","result":{{"remaining_work":[{work}]}},"error":{{"code":"implementation_incomplete","message":"{items} items are left."}}}}"#
    )
}

/// The shell fragment for invocations 2 and later: each prints the reply
/// scripted for its number (`replies[0]` is invocation 2), and any later
/// invocation finishes from the partial edit.
fn scripted_replies(replies: &[String]) -> String {
    let mut script = String::from("case \"$n\" in\n");
    for (index, reply) in replies.iter().enumerate() {
        script.push_str(&format!("{}) echo '{reply}';;\n", index + 2));
    }
    script.push_str(&format!("*) {};;\nesac", finish_from_partial()));
    script
}

#[test]
fn a_shrinking_chain_continues_past_max_rounds_and_records_the_rounds_used() {
    let fixture = Fixture::new(
        &incomplete_with(3),
        &scripted_replies(&[incomplete_with(2), incomplete_with(1)]),
    );
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(outcome.success, "{:?}", outcome.message);
    assert_eq!(fixture.invocations(), 4, "three continuations");
    assert_eq!(fixture.feature(), "base\npartial\nfinished\n");
    assert_eq!(
        outcome.output["incomplete_continuation"],
        json!({
            "rounds": 3,
            "max_rounds": 2,
            "max_progress_rounds": 6,
            "refusal": Value::Null
        })
    );
    let third = fixture.envelope(4);
    let continuation = &third["input"]["implementation_continuation"];
    assert_eq!(continuation["round"], 3);
    assert_eq!(continuation["remaining_work"], json!(["item 1"]));
    assert_eq!(
        fixture.git_state(),
        ("1".to_string(), "M feature.txt".to_string()),
        "nothing was committed between rounds"
    );
}

#[test]
fn a_chain_that_does_not_shrink_stops_at_max_rounds() {
    let fixture = Fixture::new(
        &incomplete_with(3),
        &scripted_replies(&[incomplete_with(2), incomplete_with(2), incomplete_with(1)]),
    );
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(!outcome.success, "unfinished work earns no success");
    assert_eq!(fixture.invocations(), 3, "two continuations, then stop");
    let message = outcome.message.as_deref().unwrap();
    assert!(
        message.contains(
            "after 2 implementation continuation(s) (continuation refused: rounds_exhausted)"
        ),
        "{message}"
    );
    assert_eq!(
        outcome.output["incomplete_continuation"]["refusal"],
        "rounds_exhausted"
    );
    assert_eq!(fixture.feature(), "base\npartial\n");
    assert_eq!(fixture.git_state().0, "1", "nothing was committed");
}

#[test]
fn a_chain_that_grows_again_stops_at_max_rounds() {
    let fixture = Fixture::new(
        &incomplete_with(3),
        &scripted_replies(&[incomplete_with(2), incomplete_with(1), incomplete_with(2)]),
    );
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(!outcome.success);
    assert_eq!(fixture.invocations(), 4, "progress admitted round three");
    assert_eq!(
        outcome.output["incomplete_continuation"]["refusal"],
        "rounds_exhausted"
    );
    assert_eq!(outcome.output["incomplete_continuation"]["rounds"], 3);
}

#[test]
fn the_round_ceiling_stops_a_shrinking_chain_under_its_own_name() {
    // Seven items shrinking by one each round never completes inside the
    // ceiling: six continuations run, and the seventh request is refused.
    let replies = (1..=6).rev().map(incomplete_with).collect::<Vec<_>>();
    let fixture = Fixture::new(&incomplete_with(7), &scripted_replies(&replies));
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(!outcome.success, "unfinished work earns no success");
    assert_eq!(fixture.invocations(), 7, "six continuations, then stop");
    let message = outcome.message.as_deref().unwrap();
    assert!(
        message.contains(
            "after 6 implementation continuation(s) (continuation refused: round_ceiling)"
        ),
        "{message}"
    );
    assert_eq!(
        outcome.output["incomplete_continuation"],
        json!({
            "rounds": 6,
            "max_rounds": 2,
            "max_progress_rounds": 6,
            "refusal": "round_ceiling"
        })
    );
    assert_eq!(fixture.feature(), "base\npartial\n");
    assert_eq!(fixture.git_state().0, "1", "nothing was committed");
}

#[test]
fn policies_at_or_above_the_ceiling_refuse_a_shrinking_chain_as_rounds_exhausted() {
    // The progress ceiling is max(max_rounds, 6): a policy of 6 or 7 reports
    // even a still-shrinking chain at its own bound as `rounds_exhausted`.
    // Only a smaller policy can reach `round_ceiling` (see the test above).
    for (max_rounds, start_items, expected_rounds) in [(6u32, 7usize, 6u32), (7u32, 8usize, 7u32)] {
        let replies = (1..start_items)
            .rev()
            .map(incomplete_with)
            .collect::<Vec<_>>();
        let fixture = Fixture::new(&incomplete_with(start_items), &scripted_replies(&replies));
        let outcome = fixture.dispatch(admitted(max_rounds), false);

        assert!(
            !outcome.success,
            "max_rounds={max_rounds}: unfinished work earns no success"
        );
        assert_eq!(
            fixture.invocations(),
            expected_rounds as usize + 1,
            "max_rounds={max_rounds}: one initial run plus refused bound"
        );
        let message = outcome.message.as_deref().unwrap();
        assert!(
            message.contains(&format!(
                "after {expected_rounds} implementation continuation(s) \
                 (continuation refused: rounds_exhausted)"
            )),
            "max_rounds={max_rounds}: {message}"
        );
        assert_eq!(
            outcome.output["incomplete_continuation"],
            json!({
                "rounds": expected_rounds,
                "max_rounds": max_rounds,
                "max_progress_rounds": max_rounds.max(6),
                "refusal": "rounds_exhausted"
            }),
            "max_rounds={max_rounds}"
        );
        assert_eq!(fixture.feature(), "base\npartial\n");
        assert_eq!(fixture.git_state().0, "1", "nothing was committed");
    }
}

#[test]
fn a_spent_wall_clock_budget_refuses_continuation() {
    let fixture = Fixture::new(INCOMPLETE, &finish_from_partial());
    // The whole 30s budget must remain: any time the first session spent
    // leaves less, so the refusal does not depend on how long it ran.
    let policy = Some(IncompleteContinuationPolicy {
        max_rounds: 2,
        min_remaining_seconds: 30,
    });
    let outcome = fixture.dispatch(policy, false);

    assert!(!outcome.success);
    assert_eq!(fixture.invocations(), 1);
    assert_eq!(
        outcome.output["incomplete_continuation"],
        json!({
            "rounds": 0,
            "max_rounds": 2,
            "max_progress_rounds": 6,
            "refusal": "wall_clock_exhausted"
        })
    );
    let message = outcome.message.as_deref().unwrap();
    assert!(message.contains("implementation_incomplete"), "{message}");
    assert_eq!(fixture.feature(), "base\npartial\n");
}

#[test]
fn artifact_snapshot_time_counts_against_the_continuation_budget() {
    // The dispatch admits 30 seconds and continuation needs at least five.
    for (read_seconds, should_continue) in [(26, false), (25, true)] {
        let fixture = Fixture::new_with_first_action(
            "echo 'round 1' > \"$state/artifacts/partial.json\"",
            INCOMPLETE,
            &finish_from_partial(),
        );
        let start = Instant::now();
        let elapsed_seconds = Arc::new(AtomicU64::new(0));
        let clock = Arc::clone(&elapsed_seconds);
        let outcome = with_cli_continuation_clock(
            move || start + Duration::from_secs(clock.load(Ordering::Relaxed)),
            || {
                fixture.dispatch_with_options(
                    admitted(2),
                    false,
                    false,
                    false,
                    Some(Box::new(move || {
                        elapsed_seconds.store(read_seconds, Ordering::Relaxed);
                    })),
                )
            },
        );

        assert_eq!(outcome.success, should_continue, "{:?}", outcome.message);
        if should_continue {
            assert_eq!(fixture.invocations(), 2);
            let second = fixture.envelope(2);
            assert_eq!(
                second["input"]["implementation_continuation"]["remaining_budget_seconds"],
                5
            );
        } else {
            assert_eq!(fixture.invocations(), 1);
            assert_eq!(outcome.output["incomplete_continuation"]["rounds"], 0);
            assert_eq!(
                outcome.output["incomplete_continuation"]["refusal"],
                "wall_clock_exhausted"
            );
            assert_eq!(fixture.feature(), "base\npartial\n");
        }
    }
}

#[test]
fn a_terminal_task_refuses_continuation() {
    let fixture = Fixture::new(INCOMPLETE, &finish_from_partial());
    let outcome = fixture.dispatch(admitted(2), true);

    assert!(!outcome.success);
    assert_eq!(fixture.invocations(), 1);
    assert_eq!(
        outcome.output["incomplete_continuation"]["refusal"],
        "task_terminal"
    );
    assert_eq!(fixture.feature(), "base\npartial\n");
}

#[test]
fn blockers_and_malformed_declarations_are_not_continuation_requests() {
    let cases = [
        (
            "a declared blocker",
            r#"{"schemaVersion":1,"status":"failed","result":{"remaining_work":["wire the evaluator"],"blocker":{"kind":"missing_dependency","evidence":"crate absent"}},"error":{"code":"implementation_incomplete","message":"blocked"}}"#,
        ),
        (
            "no remaining_work",
            r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"implementation_incomplete","message":"unfinished"}}"#,
        ),
        (
            "an empty remaining_work",
            r#"{"schemaVersion":1,"status":"failed","result":{"remaining_work":[]},"error":{"code":"implementation_incomplete","message":"unfinished"}}"#,
        ),
        (
            "a non-string remaining_work entry",
            r#"{"schemaVersion":1,"status":"failed","result":{"remaining_work":[7]},"error":{"code":"implementation_incomplete","message":"unfinished"}}"#,
        ),
        (
            "another error code",
            r#"{"schemaVersion":1,"status":"failed","result":{"remaining_work":["wire the evaluator"]},"error":{"code":"validation_failed","message":"implementation incomplete"}}"#,
        ),
        (
            "a timeout status",
            r#"{"schemaVersion":1,"status":"timeout","result":{"remaining_work":["wire the evaluator"]},"error":{"code":"implementation_incomplete","message":"unfinished"}}"#,
        ),
        (
            "prose without an envelope",
            "implementation_incomplete: remaining_work wire the evaluator",
        ),
    ];
    for (case, first) in cases {
        let fixture = Fixture::new(first, &finish_from_partial());
        let outcome = fixture.dispatch(admitted(2), false);
        assert!(!outcome.success, "{case}: stays failed");
        assert_eq!(fixture.invocations(), 1, "{case}: no continuation");
        assert!(
            outcome.output.get("incomplete_continuation").is_none(),
            "{case}: nothing was requested"
        );
        assert!(
            !outcome.message.as_deref().unwrap().contains("continuation"),
            "{case}: the original failure is unchanged"
        );
        assert_eq!(
            fixture.feature(),
            "base\npartial\n",
            "{case}: candidate kept"
        );
    }
}

#[test]
fn a_failed_provider_exit_is_not_a_continuation_request() {
    // The typed envelope alone does not admit a continuation when the
    // provider process itself failed.
    let fixture = Fixture::new(
        &format!("{INCOMPLETE}'; exit 3; echo '"),
        &finish_from_partial(),
    );
    let outcome = fixture.dispatch(admitted(2), false);
    assert!(!outcome.success);
    assert_eq!(fixture.invocations(), 1);
    assert!(
        outcome
            .message
            .as_deref()
            .unwrap()
            .contains("exited with code 3"),
        "{:?}",
        outcome.message
    );
}

#[test]
fn constant_remaining_work_with_new_artifacts_continues_past_max_rounds() {
    let constant = incomplete_with(3);
    let later = format!(
        "case \"$n\" in\n\
         2) echo 'round 2' > \"$state/artifacts/cont-1.json\"; echo '{constant}';;\n\
         3) echo 'round 3' > \"$state/artifacts/cont-2.json\"; echo '{constant}';;\n\
         *) echo 'round 4' > \"$state/artifacts/cont-3.json\"; {finish};;\n\
         esac",
        finish = finish_from_partial()
    );
    let fixture = Fixture::new_with_first_action(
        "echo 'round 1' > \"$state/artifacts/partial.json\"",
        &constant,
        &later,
    );
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(outcome.success, "{:?}", outcome.message);
    assert_eq!(fixture.invocations(), 4, "three continuations");
    assert_eq!(fixture.feature(), "base\npartial\nfinished\n");
    assert_eq!(
        outcome.output["incomplete_continuation"],
        json!({
            "rounds": 3,
            "max_rounds": 2,
            "max_progress_rounds": 6,
            "refusal": Value::Null
        })
    );
    assert_eq!(
        fixture.git_state(),
        ("1".to_string(), "M feature.txt".to_string()),
        "nothing was committed between rounds"
    );
}

#[test]
fn constant_remaining_work_with_updated_artifact_continues_past_max_rounds() {
    let constant = incomplete_with(3);
    // Every update keeps the same path and byte length so progress must come
    // from the content digest.
    let later = format!(
        "case \"$n\" in\n\
         2) printf '{{\"round\":2}}' > \"$state/artifacts/progress.json\"; echo '{constant}';;\n\
         3) printf '{{\"round\":3}}' > \"$state/artifacts/progress.json\"; echo '{constant}';;\n\
         *) {finish};;\n\
         esac",
        finish = finish_from_partial()
    );
    let fixture = Fixture::new_with_first_action(
        "printf '{\"round\":1}' > \"$state/artifacts/progress.json\"",
        &constant,
        &later,
    );
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(outcome.success, "{:?}", outcome.message);
    assert_eq!(fixture.invocations(), 4, "three continuations");
    assert_eq!(fixture.feature(), "base\npartial\nfinished\n");
    assert_eq!(
        outcome.output["incomplete_continuation"],
        json!({
            "rounds": 3,
            "max_rounds": 2,
            "max_progress_rounds": 6,
            "refusal": Value::Null
        })
    );
}

#[test]
fn constant_remaining_work_without_artifact_changes_stops_at_max_rounds() {
    let constant = incomplete_with(3);
    let fixture = Fixture::new_with_first_action(
        "echo 'round 1' > \"$state/artifacts/partial.json\"",
        &constant,
        &format!("echo '{constant}'"),
    );
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(!outcome.success, "unfinished work earns no success");
    assert_eq!(fixture.invocations(), 3, "two continuations, then stop");
    let message = outcome.message.as_deref().unwrap();
    assert!(
        message.contains(
            "after 2 implementation continuation(s) (continuation refused: rounds_exhausted)"
        ),
        "{message}"
    );
    assert_eq!(
        outcome.output["incomplete_continuation"]["refusal"],
        "rounds_exhausted"
    );
    assert_eq!(fixture.feature(), "base\npartial\n");
    assert_eq!(fixture.git_state().0, "1", "nothing was committed");
}

#[test]
fn the_round_ceiling_stops_an_artifact_progressing_chain_under_its_own_name() {
    let constant = incomplete_with(3);
    let later = format!("echo \"round $n\" > \"$state/artifacts/part-$n.json\"; echo '{constant}'");
    let fixture = Fixture::new_with_first_action(
        "echo 'round 1' > \"$state/artifacts/part-1.json\"",
        &constant,
        &later,
    );
    let outcome = fixture.dispatch(admitted(2), false);

    assert!(!outcome.success, "unfinished work earns no success");
    assert_eq!(fixture.invocations(), 7, "six continuations, then stop");
    let message = outcome.message.as_deref().unwrap();
    assert!(
        message.contains(
            "after 6 implementation continuation(s) (continuation refused: round_ceiling)"
        ),
        "{message}"
    );
    assert_eq!(
        outcome.output["incomplete_continuation"],
        json!({
            "rounds": 6,
            "max_rounds": 2,
            "max_progress_rounds": 6,
            "refusal": "round_ceiling"
        })
    );
    assert_eq!(fixture.feature(), "base\npartial\n");
    assert_eq!(fixture.git_state().0, "1", "nothing was committed");
}

#[test]
fn an_unavailable_task_refuses_continuation() {
    let fixture = Fixture::new(INCOMPLETE, &finish_from_partial());
    let outcome = fixture.dispatch_with_options(admitted(2), false, true, false, None);

    assert!(!outcome.success);
    assert_eq!(fixture.invocations(), 1);
    assert_eq!(
        outcome.output["incomplete_continuation"]["refusal"],
        "task_unavailable"
    );
    assert_eq!(fixture.feature(), "base\npartial\n");
}

#[test]
fn artifact_lookup_failure_falls_back_to_remaining_work_progress() {
    // Even with new artifacts written every round, a failed artifact lookup
    // falls back to `remaining_work` length without becoming `task_unavailable`.
    let constant = incomplete_with(3);
    let constant_later =
        format!("echo \"round $n\" > \"$state/artifacts/part-$n.json\"; echo '{constant}'");
    let constant_fixture = Fixture::new_with_first_action(
        "echo 'round 1' > \"$state/artifacts/part-1.json\"",
        &constant,
        &constant_later,
    );
    let constant_outcome =
        constant_fixture.dispatch_with_options(admitted(2), false, false, true, None);

    assert!(!constant_outcome.success);
    assert_eq!(constant_fixture.invocations(), 3);
    assert_eq!(
        constant_outcome.output["incomplete_continuation"]["refusal"],
        "rounds_exhausted"
    );

    let shrinking_fixture = Fixture::new(
        &incomplete_with(3),
        &scripted_replies(&[incomplete_with(2), incomplete_with(1)]),
    );
    let shrinking_outcome =
        shrinking_fixture.dispatch_with_options(admitted(2), false, false, true, None);

    assert!(shrinking_outcome.success, "{:?}", shrinking_outcome.message);
    assert_eq!(shrinking_fixture.invocations(), 4);
    assert_eq!(
        shrinking_outcome.output["incomplete_continuation"]["rounds"],
        3
    );
}
