//! [ORB-14696] After every Codex or Claude run, the host records the
//! provider's own reading of each usage window. Run through
//! `dispatch_v2_activity` against fake provider CLIs that print recorded
//! output.
//!
//! Fixtures under `fixtures/provider_usage/`:
//!
//! - `codex_exec_stdout.jsonl`: a real `codex exec --json` run (codex-cli
//!   0.161.0), and `codex_rollout.jsonl` its session rollout, kept to the
//!   `session_meta` and `event_msg` lines with the cwd and credit balance
//!   scrubbed and `primary.used_percent` set to the 21 seen in the incident.
//! - `claude_stream.jsonl`: a real `claude -p --json-schema … --output-format
//!   stream-json --verbose` run (Claude Code 2.1.293), with the init message
//!   cut to its identifying fields, the thinking signature redacted, the
//!   envelope set to Orbit's, and the window utilizations set to 0.91 and
//!   0.42.

use chrono::{DateTime, Local, Utc};
use orbit_common::model::pricing::derive_cost_usd;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{Dispatch, HostEnvironment};
use orbit_engine::{
    DispatchError, DispatchOutcome, ResolvedCliExecutor, V2DispatchInput, dispatch_v2_activity,
};
use orbit_types::telemetry::{
    InvocationTrace, ProviderLimitObservation, ProviderLimitSource, TokenUsage,
};
use orbit_types::workflow::activity_job::{ActivityV2Spec, Provider};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::provider_capacity::{CapacityHost, FakeProvider, agent_spec, outcome_writer};

const CODEX_STDOUT: &str = include_str!("fixtures/provider_usage/codex_exec_stdout.jsonl");

const CODEX_ROLLOUT: &str = include_str!("fixtures/provider_usage/codex_rollout.jsonl");

const CODEX_THREAD: &str = "01a11e3d-4d1d-7102-a520-fcba3210177d";

const CLAUDE_STREAM: &str = include_str!("fixtures/provider_usage/claude_stream.jsonl");

/// Exercise the real provider-limit persistence boundary during dispatch.
struct UsageHost {
    provider: CapacityHost,
    store: orbit_store::Store,
    cli_command: Option<String>,
    cli_args: Vec<String>,
}

impl_test_host! {
    impl Dispatch for UsageHost {
        fn resolve_cli_executor(
            &self,
            provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            let mut executor = Dispatch::resolve_cli_executor(&self.provider, provider)?;
            if let Some(command) = &self.cli_command {
                executor.command = command.clone();
            }
            if !self.cli_args.is_empty() {
                executor.args = self.cli_args.clone();
            }
            Ok(executor)
        }
    }
}

impl_test_host! {
    impl HostEnvironment for UsageHost {
        fn agent_subprocess_environment(&self, names: &[&str]) -> Vec<(String, String)> {
            HostEnvironment::agent_subprocess_environment(&self.provider, names)
        }

        fn record_provider_limit(
            &self,
            reading: &ProviderLimitObservation,
        ) -> Result<(), orbit_common::OrbitError> {
            self.store
                .write(|tx| tx.provider_limit().put(reading))
                .map(|_| ())
        }

        fn record_provider_usage_reading(
            &self,
            readings: &[ProviderLimitObservation],
        ) -> Result<(), orbit_common::OrbitError> {
            self.store
                .write(|tx| tx.provider_limit().put_reading(readings))
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for UsageHost {} }

impl_test_host! { impl RunLifecycle for UsageHost {} }

impl_test_host! { impl Recovery for UsageHost {} }

impl_test_host! { impl ReviewGate for UsageHost {} }

struct DispatchOptions<'a> {
    stderr: &'a str,
    exit_code: i32,
    /// Runs under the fake's `usage --json` quota read only.
    prelude: &'a str,
    /// Runs on every model-turn invocation of the fake.
    before: &'a str,
    launcher: Option<(&'a str, &'a [String])>,
    conversation_ref: Option<&'a str>,
}

/// Dispatch a fake `binary` that prints `stdout`, with `agent_env` in the
/// child's environment, and return the outcome and the limits recorded.
fn dispatch(
    binary: &str,
    provider: Provider,
    stdout: &str,
    agent_env: &[(&str, &Path)],
) -> (DispatchOutcome, Vec<ProviderLimitObservation>) {
    dispatch_with_prelude(binary, provider, stdout, agent_env, "")
}

fn dispatch_with_prelude(
    binary: &str,
    provider: Provider,
    stdout: &str,
    agent_env: &[(&str, &Path)],
    prelude: &str,
) -> (DispatchOutcome, Vec<ProviderLimitObservation>) {
    dispatch_with_prelude_and_launcher(binary, provider, stdout, agent_env, prelude, None, None)
}

fn dispatch_with_prelude_and_launcher(
    binary: &str,
    provider: Provider,
    stdout: &str,
    agent_env: &[(&str, &Path)],
    prelude: &str,
    launcher: Option<(&str, &[String])>,
    conversation_ref: Option<&str>,
) -> (DispatchOutcome, Vec<ProviderLimitObservation>) {
    dispatch_with_options(
        binary,
        provider,
        stdout,
        agent_env,
        DispatchOptions {
            stderr: "",
            exit_code: 0,
            prelude,
            before: "",
            launcher,
            conversation_ref,
        },
    )
}

fn dispatch_with_streams(
    binary: &str,
    provider: Provider,
    stdout: &str,
    stderr: &str,
    agent_env: &[(&str, &Path)],
) -> (DispatchOutcome, Vec<ProviderLimitObservation>) {
    dispatch_with_options(
        binary,
        provider,
        stdout,
        agent_env,
        DispatchOptions {
            stderr,
            exit_code: 0,
            prelude: "",
            before: "",
            launcher: None,
            conversation_ref: None,
        },
    )
}

fn dispatch_with_options(
    binary: &str,
    provider: Provider,
    stdout: &str,
    agent_env: &[(&str, &Path)],
    options: DispatchOptions<'_>,
) -> (DispatchOutcome, Vec<ProviderLimitObservation>) {
    dispatch_into_store(
        orbit_store::Store::open_in_memory().unwrap(),
        binary,
        provider,
        stdout,
        agent_env,
        options,
    )
}

/// Dispatch against `store`, so a later run sees what an earlier one stored.
fn dispatch_into_store(
    store: orbit_store::Store,
    binary: &str,
    provider: Provider,
    stdout: &str,
    agent_env: &[(&str, &Path)],
    options: DispatchOptions<'_>,
) -> (DispatchOutcome, Vec<ProviderLimitObservation>) {
    let fake = FakeProvider::with_usage_command(
        binary,
        stdout,
        options.stderr,
        options.exit_code,
        options.before,
        options.prelude,
    );
    let audit = tempfile::tempdir().unwrap();
    let mut host = CapacityHost::new(&fake.path, audit.path());
    host.agent_env = agent_env
        .iter()
        .map(|(key, value)| (key.to_string(), value.display().to_string()))
        .collect();
    let (cli_command, cli_args) = if let Some((interpreter, extra_args)) = options.launcher {
        let mut args = vec![fake.path.display().to_string()];
        args.extend(extra_args.iter().cloned());
        (Some(interpreter.to_string()), args)
    } else {
        (None, Vec::new())
    };
    let host = UsageHost {
        provider: host,
        store,
        cli_command,
        cli_args,
    };
    let mut spec = agent_spec(provider);
    spec.require_response_envelope = true;
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: "usage_window_fixture",
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: json!({ "prompt": "implement", "crew": "fixture-crew", "conversation_ref":options.conversation_ref }),
        audit: outcome_writer("usage-run"),
        run_id: "usage-run",
        host: Some(&host),
    })
    .unwrap();
    let limits = host.store.read().unwrap().provider_limit().list().unwrap();
    (outcome, limits)
}

/// Set the supervisor's output limit only inside the isolated fixture process.
fn with_capture_limit<T>(limit: usize, operation: impl FnOnce() -> T) -> T {
    const CAPTURE_LIMIT_ENV: &str = "ORBIT_CLI_RUNNER_OUTPUT_CAPTURE_LIMIT_BYTES";

    struct RestoreCaptureLimit(Option<OsString>);
    impl Drop for RestoreCaptureLimit {
        fn drop(&mut self) {
            // SAFETY: this test runs alone in its own nextest process (.config/nextest.toml),
            // so no other thread reads CAPTURE_LIMIT_ENV while it is restored here.
            unsafe {
                match self.0.take() {
                    Some(previous) => std::env::set_var(CAPTURE_LIMIT_ENV, previous),
                    None => std::env::remove_var(CAPTURE_LIMIT_ENV),
                }
            }
        }
    }

    let previous = std::env::var_os(CAPTURE_LIMIT_ENV);
    // SAFETY: same single-test process as the Drop above; `_restore` puts the prior value back.
    unsafe { std::env::set_var(CAPTURE_LIMIT_ENV, limit.to_string()) };
    let _restore = RestoreCaptureLimit(previous);
    operation()
}

fn antigravity_records_native_quota_and_unavailable_readings_are_advisory() {
    let home = tempfile::tempdir().unwrap();
    let response = home.path().join("usage.json");
    let fixture = include_str!(
        "../../../orbit-agent/tests/provider_invocation/fixtures/antigravity_usage.json"
    );
    fs::write(&response, fixture).unwrap();
    // Same launcher and child's HOME, with a fixed native command and no prompt.
    let prelude = r#"
if [ "$1" = 'usage' ]; then
  [ "$#" = 2 ] && [ "$2" = '--json' ] || exit 9
  cat "$HOME/usage.json"
  exit $?
fi
"#;
    let success = json!({"event":"result", "result": {
        "status":"SUCCESS", "response":super::provider_capacity::SUCCESS_ENVELOPE,
        "usage":{"input_tokens":12, "output_tokens":4}
    }})
    .to_string();
    let env = [("HOME", home.path())];
    let run =
        |stdout: &str| dispatch_with_prelude("agy", Provider::Antigravity, stdout, &env, prelude);
    let (outcome, limits) = run(&success);
    assert!(outcome.success, "{:?}", outcome.message);
    assert_eq!(limits.len(), 15);
    for reading in &limits {
        assert_eq!(reading.provider, "antigravity");
        assert_eq!(reading.source, ProviderLimitSource::Event);
        assert_eq!(reading.run_id.as_deref(), Some("usage-run"));
        assert_eq!(reading.crew.as_deref(), Some("fixture-crew"));
        assert!(
            reading.used_percent.is_some()
                && reading.window_minutes.is_some()
                && reading.resets_at.is_some()
        );
    }
    let flash = limits
        .iter()
        .find(|reading| {
            reading.model.as_deref() == Some("flash")
                && reading.window.as_deref() == Some("gemini-5h")
        })
        .unwrap();
    assert_eq!(flash.used_percent, Some(9.81));
    assert_eq!(flash.window_minutes, Some(300));
    assert_eq!(
        flash.resets_at,
        Some("2026-10-24T08:49:02Z".parse().unwrap())
    );
    let (failed, failed_limits) = run("no completion envelope");
    assert!(!failed.success);
    assert_eq!(failed_limits.len(), 15, "failed runs also record usage");
    for body in ["not json".to_string(), "{}".to_string(), "x".repeat(65537)] {
        fs::write(&response, body).unwrap();
        let (outcome, limits) = run(&success);
        assert!(
            outcome.success,
            "advisory quota read: {:?}",
            outcome.message
        );
        assert!(limits.is_empty());
    }
    fs::rename(&response, home.path().join("saved-usage.json")).unwrap();
    let (outcome, limits) = run(&success);
    assert!(
        outcome.success,
        "an unavailable quota command cannot fail a run"
    );
    assert!(limits.is_empty());
}

/// [ORB-25967] The same account's `/usage` first carries a separate Argon
/// bucket, so the shared Gemini quota is split into family scopes, then does
/// not. Windows the later reading no longer reports stop showing and gating at
/// once; an error-sourced limit keeps its own expiry.
fn antigravity_later_usage_reading_retires_windows_it_no_longer_reports() {
    let home = tempfile::tempdir().unwrap();
    let response = home.path().join("usage.json");
    let full: Value = serde_json::from_str(include_str!(
        "../../../orbit-agent/tests/provider_invocation/fixtures/antigravity_usage_1_5_13.json"
    ))
    .unwrap();
    let mut without_argon = full.clone();
    without_argon["command"]["data"]["groups"]
        .as_array_mut()
        .unwrap()
        .retain(|group| group["name"] != "Gemini 4 Argon");
    let prelude = r#"
if [ "$1" = 'usage' ]; then
  cat "$HOME/usage.json"
  exit $?
fi
"#;
    let success = json!({"event":"result", "result": {
        "status":"SUCCESS", "response":super::provider_capacity::SUCCESS_ENVELOPE,
        "usage":{"input_tokens":12, "output_tokens":4}
    }})
    .to_string();
    let env = [("HOME", home.path())];
    let store = orbit_store::Store::open_in_memory().unwrap();
    let run = |usage: &Value| {
        fs::write(&response, usage.to_string()).unwrap();
        let (outcome, limits) = dispatch_into_store(
            store.clone(),
            "agy",
            Provider::Antigravity,
            &success,
            &env,
            DispatchOptions {
                stderr: "",
                exit_code: 0,
                prelude,
                before: "",
                launcher: None,
                conversation_ref: None,
            },
        );
        assert!(outcome.success, "{:?}", outcome.message);
        limits
    };
    let scopes = |limits: &[ProviderLimitObservation]| {
        let mut scopes = limits
            .iter()
            .map(|limit| {
                format!(
                    "{}/{}",
                    limit.model.as_deref().unwrap_or_default(),
                    limit.window.as_deref().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>();
        scopes.sort();
        scopes
    };

    let split = run(&full);
    assert!(
        scopes(&split).contains(&"argon/gemini-argon-wtu-weekly".to_string())
            && scopes(&split).contains(&"flash/gemini-5h".to_string()),
        "the first reading splits the shared quota: {:?}",
        scopes(&split)
    );

    // A usage-limit failure of the same provider, with its own reset.
    let error = ProviderLimitObservation {
        model: Some("neon".to_string()),
        window: Some("failure".to_string()),
        exhausted: true,
        source: ProviderLimitSource::Error,
        resets_at: Some("2026-11-20T09:30:00Z".parse().unwrap()),
        used_percent: None,
        window_minutes: None,
        ..split[0].clone()
    };
    store.write(|tx| tx.provider_limit().put(&error)).unwrap();

    let latest = run(&without_argon);
    assert_eq!(
        scopes(&latest),
        [
            "claude/3p-5h",
            "claude/3p-weekly",
            "gemini/gemini-5h",
            "gemini/gemini-weekly",
            "gpt/3p-5h",
            "gpt/3p-weekly",
            "neon/failure",
        ],
        "only the latest reading's windows and the error's own expiry remain"
    );
    let kept = latest
        .iter()
        .find(|limit| limit.source == ProviderLimitSource::Error)
        .unwrap();
    assert_eq!(kept.resets_at, error.resets_at);

    // [ORB-26000] A still-present known bucket with an unreadable field keeps
    // its previous reading while its readable sibling updates.
    let mut partly_unreadable = without_argon.clone();
    for group in partly_unreadable["command"]["data"]["groups"]
        .as_array_mut()
        .unwrap()
    {
        for bucket in group["buckets"].as_array_mut().unwrap() {
            match bucket["id"].as_str().unwrap() {
                "gemini-5h" => bucket["reset_time"] = json!("not a time"),
                "3p-weekly" => bucket["remaining_fraction"] = json!(0.5),
                _ => {}
            }
        }
    }
    let mixed = run(&partly_unreadable);
    assert_eq!(
        scopes(&mixed),
        scopes(&latest),
        "the unreadable bucket's window is kept, not retired"
    );
    let used = |limits: &[ProviderLimitObservation], model: &str, window: &str| {
        limits
            .iter()
            .find(|limit| {
                limit.model.as_deref() == Some(model) && limit.window.as_deref() == Some(window)
            })
            .and_then(|limit| limit.used_percent)
    };
    assert_eq!(used(&mixed, "claude", "3p-weekly"), Some(50.0));
    assert_eq!(
        used(&mixed, "gemini", "gemini-5h"),
        used(&latest, "gemini", "gemini-5h"),
        "the unreadable bucket keeps its previous reading"
    );
    // The corrupted field is `reset_time`, so a rewrite of the bucket would
    // show in `resets_at`, not in `used_percent`.
    let resets_at = |limits: &[ProviderLimitObservation]| {
        limits
            .iter()
            .find(|limit| {
                limit.model.as_deref() == Some("gemini")
                    && limit.window.as_deref() == Some("gemini-5h")
            })
            .map(|limit| limit.resets_at)
    };
    assert!(
        matches!(resets_at(&latest), Some(Some(_))),
        "the earlier reading carries a reset time"
    );
    assert_eq!(
        resets_at(&mixed),
        resets_at(&latest),
        "the unreadable bucket keeps its previous reset time"
    );

    // A fully readable reading that lacks the bucket retires it.
    let mut removed = without_argon.clone();
    for group in removed["command"]["data"]["groups"].as_array_mut().unwrap() {
        group["buckets"]
            .as_array_mut()
            .unwrap()
            .retain(|bucket| bucket["id"] != "gemini-5h");
    }
    let retired = run(&removed);
    assert!(
        !scopes(&retired).contains(&"gemini/gemini-5h".to_string()),
        "{:?}",
        scopes(&retired)
    );
}

fn antigravity_preserves_launcher_prefix_arguments_in_quota_reads() {
    let home = tempfile::tempdir().unwrap();
    let response = home.path().join("usage.json");
    let fixture = include_str!(
        "../../../orbit-agent/tests/provider_invocation/fixtures/antigravity_usage.json"
    );
    fs::write(&response, fixture).unwrap();
    let prelude = r#"
if [ "$1" = 'usage' ]; then
  [ "$#" = 2 ] && [ "$2" = '--json' ] || exit 9
  cat "$HOME/usage.json"
  exit $?
fi
"#;
    let success = json!({"event":"result", "result": {
        "status":"SUCCESS", "response":super::provider_capacity::SUCCESS_ENVELOPE,
        "usage":{"input_tokens":12, "output_tokens":4}
    }})
    .to_string();
    let env = [("HOME", home.path())];
    // Configured executor uses an interpreter (/bin/sh) with the provider script
    // prefix as well as turn-specific flags that must be replaced by quota flags.
    let run = |stdout: &str| {
        dispatch_with_prelude_and_launcher(
            "agy-wrapper.sh",
            Provider::Antigravity,
            stdout,
            &env,
            prelude,
            Some((
                "/bin/sh",
                &[
                    "--output-format".to_string(),
                    "stream-json".to_string(),
                    "--print-timeout".to_string(),
                    "10m".to_string(),
                    "--dangerously-skip-permissions".to_string(),
                    "--prompt=ignored".to_string(),
                    "-p".to_string(),
                    "ignored".to_string(),
                ],
            )),
            None,
        )
    };
    let (outcome, limits) = run(&success);
    assert!(outcome.success, "{:?}", outcome.message);
    // The prelude exits 9 on any `usage` call that is not exactly the fixed
    // quota command, so these readings prove the launcher's turn flags were replaced.
    assert_eq!(limits.len(), 15);
}

/// A `CODEX_HOME` holding `rollout` as the session rollout of `thread_id`,
/// under today's local date as Codex files it.
fn codex_home(thread_id: &str, rollout: Option<&str>) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let day = home
        .path()
        .join("sessions")
        .join(Local::now().format("%Y/%m/%d").to_string());
    fs::create_dir_all(&day).unwrap();
    if let Some(rollout) = rollout {
        fs::write(
            day.join(format!("rollout-2026-10-08T18-18-16-{thread_id}.jsonl")),
            rollout,
        )
        .unwrap();
    }
    home
}

/// The recorded rollout with its `token_count` carrying no rate limits.
fn rollout_without_rate_limits() -> String {
    CODEX_ROLLOUT
        .lines()
        .map(|line| {
            let mut frame: Value = serde_json::from_str(line).unwrap();
            if frame["payload"]["type"] == "token_count" {
                frame["payload"]["rate_limits"] = Value::Null;
            }
            frame.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn codex_long_prompt_fixture() -> (String, String, TokenUsage) {
    let usage = TokenUsage {
        input: 300_000,
        cache_read: 280_000,
        cache_create: 0,
        cache_create_1h: 0,
        output: 900,
    };
    let provider_usage = json!({
        "input_tokens": usage.input,
        "cached_input_tokens": usage.cache_read,
        "output_tokens": usage.output,
    });
    let stdout = [
        json!({"type":"thread.started", "thread_id":CODEX_THREAD}),
        json!({"type":"turn.started"}),
        json!({
            "type":"item.completed",
            "item":{
                "id":"tool_1",
                "type":"command_execution",
                "aggregated_output":"ordinary tool output ".repeat(512),
                "exit_code":0,
                "status":"completed"
            }
        }),
        json!({
            "type":"item.completed",
            "item":{"id":"answer_1", "type":"agent_message", "text":super::provider_capacity::SUCCESS_ENVELOPE}
        }),
        json!({"type":"turn.completed", "usage":provider_usage.clone()}),
    ]
    .into_iter()
    .map(|frame| frame.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let rollout = format!(
        "{}\n{}",
        json!({"type":"event_msg", "payload":{"type":"task_started", "turn_id":"original"}}),
        json!({
            "timestamp":"2026-10-29T01:18:19.662Z",
            "ordinal":13,
            "type":"event_msg",
            "payload":{
                "type":"token_count",
                "info":{
                    "total_token_usage":provider_usage.clone(),
                    "last_token_usage":provider_usage
                }
            }
        })
    );
    (stdout, rollout, usage)
}

fn codex_prompt_tier_cost(trace: &InvocationTrace) -> Option<f64> {
    let at = "2026-10-30T00:00:00Z".parse().unwrap();
    derive_cost_usd(
        "gpt-6.1-sol",
        at,
        &trace.usage,
        trace.long_prompt_requests.as_deref(),
    )
}

fn invocation_trace(outcome: &DispatchOutcome) -> &InvocationTrace {
    &outcome
        .invocation
        .as_ref()
        .expect("dispatch records invocation telemetry")
        .trace
}

fn resumed_codex_prices_only_current_turn_requests() {
    let (original_stdout, mut rollout, original_usage) = codex_long_prompt_fixture();
    let home = codex_home(CODEX_THREAD, Some(&rollout));
    let day = home
        .path()
        .join("sessions")
        .join(Local::now().format("%Y/%m/%d").to_string());
    let path = day.join(format!("rollout-2026-10-08T18-18-16-{CODEX_THREAD}.jsonl"));
    let (original, _) = dispatch(
        "codex",
        Provider::Codex,
        &original_stdout,
        &[("CODEX_HOME", home.path())],
    );
    let original_trace = invocation_trace(&original);
    assert_eq!(
        original_trace.long_prompt_requests,
        Some(vec![original_usage.clone()])
    );
    let long_cost = codex_prompt_tier_cost(original_trace).unwrap();
    let mut total_input = original_usage.input;
    let mut total_output = original_usage.output;
    for (turn, input, cached) in [
        ("short", 1_000, 0),
        ("long", 300_000, 280_000),
        ("short-again", 1_000, 0),
    ] {
        let usage = TokenUsage {
            input,
            cache_read: cached,
            output: 900,
            ..Default::default()
        };
        rollout.push_str(&format!(
            "\n{}",
            json!({"type":"event_msg", "payload":{"type":"task_started", "turn_id":turn}})
        ));
        // A refresh immediately after resume repeats the previous request.
        let last_count: Value =
            serde_json::from_str(rollout.lines().rev().nth(1).unwrap()).unwrap();
        rollout.push_str(&format!("\n{last_count}"));
        total_input += input;
        total_output += usage.output;
        rollout.push_str(&format!("\n{}", json!({"type":"event_msg", "payload":{"type":"token_count", "info":{
            "total_token_usage":{"input_tokens":total_input, "output_tokens":total_output},
            "last_token_usage":{"input_tokens":input, "cached_input_tokens":cached, "output_tokens":usage.output}
        }}})));
        fs::write(&path, &rollout).unwrap();
        let mut frames: Vec<Value> = original_stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        frames.last_mut().unwrap()["usage"] = json!({"input_tokens":input, "cached_input_tokens":cached, "output_tokens":usage.output});
        let stdout = frames
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let (resumed, _) = with_capture_limit(2_048, || {
            dispatch_with_options(
                "codex",
                Provider::Codex,
                &stdout,
                &[("CODEX_HOME", home.path())],
                DispatchOptions {
                    stderr: "",
                    exit_code: 0,
                    prelude: "",
                    // Exit 9 unless dispatch took the `codex exec … resume` path.
                    before: r#"case " $* " in *" resume "*) ;; *) exit 9 ;; esac"#,
                    launcher: None,
                    conversation_ref: Some(CODEX_THREAD),
                },
            )
        });
        assert!(resumed.success, "resume {turn}: {:?}", resumed.message);
        let trace = invocation_trace(&resumed);
        assert_eq!(trace.usage, usage);
        let expected_requests = if input >= 100_000 {
            vec![usage.clone()]
        } else {
            vec![]
        };
        assert_eq!(
            trace.long_prompt_requests,
            Some(expected_requests),
            "resume {turn}"
        );
        let cost = codex_prompt_tier_cost(trace).unwrap();
        if turn == "long" {
            assert_eq!(cost, long_cost);
        } else {
            let at = "2026-10-30T00:00:00Z".parse().unwrap();
            assert_eq!(
                Some(cost),
                derive_cost_usd("gpt-6.1-sol", at, &usage, Some(&[]))
            );
            assert!(cost < long_cost);
        }
    }
}

fn codex_long_prompt_telemetry_survives_truncated_stdout() {
    const SMALL_CAPTURE_LIMIT: usize = 2_048;
    let (stdout, rollout, expected_usage) = codex_long_prompt_fixture();
    assert!(stdout.len() > SMALL_CAPTURE_LIMIT);
    let home = codex_home(CODEX_THREAD, Some(&rollout));

    let (untruncated, _) = with_capture_limit(stdout.len() + 1_024, || {
        dispatch(
            "codex",
            Provider::Codex,
            &stdout,
            &[("CODEX_HOME", home.path())],
        )
    });
    assert_eq!(untruncated.output["stdout_capture_truncated"], json!(false));
    let untruncated_trace = invocation_trace(&untruncated);
    assert_eq!(
        untruncated_trace.long_prompt_requests,
        Some(vec![expected_usage.clone()])
    );

    let (truncated, _) = with_capture_limit(SMALL_CAPTURE_LIMIT, || {
        dispatch(
            "codex",
            Provider::Codex,
            &stdout,
            &[("CODEX_HOME", home.path())],
        )
    });
    assert!(truncated.success, "{:?}", truncated.message);
    assert_eq!(
        truncated.output["stdout_capture_truncated"],
        json!(true),
        "the small capture limit truncates the stream"
    );
    let truncated_trace = invocation_trace(&truncated);
    assert_eq!(
        truncated_trace.long_prompt_requests,
        Some(vec![expected_usage])
    );
    assert_eq!(
        truncated.output["final_message"],
        json!(super::provider_capacity::SUCCESS_ENVELOPE),
        "assistant response projection stays on the protocol tail"
    );
    let untruncated_cost = codex_prompt_tier_cost(untruncated_trace).unwrap();
    let truncated_cost = codex_prompt_tier_cost(truncated_trace).unwrap();
    assert_eq!(truncated_cost, untruncated_cost);

    let without_thread = stdout.split_once('\n').unwrap().1.to_string();
    let (missing_thread, _) = with_capture_limit(SMALL_CAPTURE_LIMIT, || {
        dispatch(
            "codex",
            Provider::Codex,
            &without_thread,
            &[("CODEX_HOME", home.path())],
        )
    });
    assert!(
        invocation_trace(&missing_thread)
            .long_prompt_requests
            .is_none()
    );

    let mut ambiguous_frames: Vec<_> = stdout.lines().map(str::to_string).collect();
    ambiguous_frames.insert(
        1,
        json!({
            "type":"thread.started",
            "thread_id":"01a11e3d-0000-7000-8000-000000000000"
        })
        .to_string(),
    );
    let ambiguous_stdout = ambiguous_frames.join("\n");
    let (ambiguous_thread, _) = with_capture_limit(SMALL_CAPTURE_LIMIT, || {
        dispatch(
            "codex",
            Provider::Codex,
            &ambiguous_stdout,
            &[("CODEX_HOME", home.path())],
        )
    });
    assert!(
        invocation_trace(&ambiguous_thread)
            .long_prompt_requests
            .is_none()
    );

    let missing_rollout = codex_home(CODEX_THREAD, None);
    let (unreadable, _) = with_capture_limit(SMALL_CAPTURE_LIMIT, || {
        dispatch(
            "codex",
            Provider::Codex,
            &stdout,
            &[("CODEX_HOME", missing_rollout.path())],
        )
    });
    assert!(invocation_trace(&unreadable).long_prompt_requests.is_none());

    let mut claude_frames: Vec<_> = CLAUDE_STREAM.lines().map(str::to_string).collect();
    let result = claude_frames.pop().unwrap();
    claude_frames.push(
        json!({
            "type":"tool_result",
            "content":"ordinary tool output ".repeat(2_048)
        })
        .to_string(),
    );
    claude_frames.push(result);
    let claude_stdout = claude_frames.join("\n");
    const CLAUDE_CAPTURE_LIMIT: usize = 16_384;
    assert!(claude_stdout.len() > CLAUDE_CAPTURE_LIMIT);
    let (truncated_claude, _) = with_capture_limit(CLAUDE_CAPTURE_LIMIT, || {
        dispatch("claude", Provider::Claude, &claude_stdout, &[])
    });
    assert!(
        invocation_trace(&truncated_claude)
            .long_prompt_requests
            .is_none()
    );
}

fn a_codex_run_records_the_window_its_own_rollout_reports() {
    let home = codex_home(CODEX_THREAD, Some(CODEX_ROLLOUT));
    let (outcome, limits) = dispatch(
        "codex",
        Provider::Codex,
        CODEX_STDOUT,
        &[("CODEX_HOME", home.path())],
    );
    // The recorded answer is `OK`, not an envelope: the step fails, and the
    // reading is recorded all the same.
    assert!(!outcome.success, "{:?}", outcome.message);
    let [reading] = limits.as_slice() else {
        panic!("one window, one observation: {limits:?}");
    };
    assert_eq!(reading.provider, "codex");
    assert_eq!(reading.source, ProviderLimitSource::Event);
    assert_eq!(reading.model, None, "codex windows are account-wide");
    assert_eq!(reading.window.as_deref(), Some("primary"));
    assert_eq!(reading.used_percent, Some(21.0));
    assert_eq!(reading.window_minutes, Some(10080));
    assert_eq!(
        reading.resets_at,
        DateTime::from_timestamp(1_791_948_575, 0),
        "the reset codex reported"
    );
    assert!(!reading.exhausted);
    assert!(reading.gating);
    assert_eq!(
        reading.observed_at,
        "2026-10-09T01:18:19.662Z".parse::<DateTime<Utc>>().unwrap(),
        "observed when codex wrote the reading"
    );
    assert_eq!(reading.run_id.as_deref(), Some("usage-run"));
    assert_eq!(reading.crew.as_deref(), Some("fixture-crew"));
    assert_eq!(reading.detail, "limit_id=codex plan_type=prolite");

    let other_thread = codex_home("01a11e3d-0000-7000-8000-000000000000", Some(CODEX_ROLLOUT));
    let missing = codex_home(CODEX_THREAD, None);
    let without_rate_limits = rollout_without_rate_limits();
    let null_limits = codex_home(CODEX_THREAD, Some(&without_rate_limits));
    for (label, home) in [
        ("another thread's rollout", &other_thread),
        ("no rollout", &missing),
        ("rate_limits null", &null_limits),
    ] {
        let (outcome, limits) = dispatch(
            "codex",
            Provider::Codex,
            CODEX_STDOUT,
            &[("CODEX_HOME", home.path())],
        );
        assert!(!outcome.success, "{label}: {:?}", outcome.message);
        assert!(limits.is_empty(), "{label} records nothing: {limits:?}");
    }
}

/// The values a run's outcome carries that the response and usage
/// projection decide.
fn projected(outcome: &DispatchOutcome) -> (Value, TokenUsage) {
    let output = &outcome.output;
    let response = json!({
        "success": outcome.success,
        "message": outcome.message,
        "response_envelope_valid": output["response_envelope_valid"],
        "response_envelope_status": output["response_envelope_status"],
        "response_result_fields": output["response_result_fields"],
        "completion_envelope_satisfied": output["completion_envelope_satisfied"],
        "final_message": output["final_message"],
    });
    let usage = outcome
        .invocation
        .as_ref()
        .expect("the invocation is traced")
        .trace
        .usage
        .clone();
    (response, usage)
}

// ORB-23935: real partial-message output exceeded the 1 MiB capture limit.
// Replay its usage frames with redundant content volume at the public dispatch
// boundary; completion and final per-request output must both survive.
fn claude_final_usage_survives_partial_content_over_capture_limit() {
    let recorded = include_str!(
        "../../../orbit-agent/tests/provider_invocation/fixtures/claude_final_usage.jsonl"
    );
    let mut frames: Vec<Value> = recorded
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let result = frames.pop().unwrap();
    let delta = json!({"type":"stream_event", "event":{"type":"content_block_delta",
        "index":0, "delta":{"type":"text_delta", "text":"rain ".repeat(1000)}}});
    let mut stdout = frames[0].to_string();
    stdout.push('\n');
    for _ in 0..240 {
        stdout.push_str(&delta.to_string());
        stdout.push('\n');
    }
    for frame in &frames[1..] {
        stdout.push_str(&frame.to_string());
        stdout.push('\n');
    }
    stdout.push_str(&result.to_string());
    stdout.push('\n');
    assert!(stdout.len() > 1024 * 1024);
    let (outcome, _) = with_capture_limit(1024 * 1024, || {
        dispatch("claude", Provider::Claude, &stdout, &[])
    });
    assert!(
        outcome.success,
        "terminal result survives partial content: {outcome:?}"
    );
    // The redundant partial content is discarded before capture, so the capture
    // itself is not marked truncated; the observed stream still exceeds what
    // the limit kept.
    let observed = outcome.output["stdout_text_original_bytes"]
        .as_u64()
        .unwrap();
    let captured = outcome.output["stdout_text_captured_bytes"]
        .as_u64()
        .unwrap();
    assert!(
        observed > 1024 * 1024 && captured < observed,
        "the capture limit applied: observed {observed}, captured {captured}"
    );
    let trace = invocation_trace(&outcome);
    assert_eq!(
        trace.long_prompt_requests,
        Some(vec![TokenUsage {
            input: 2,
            cache_read: 2438,
            cache_create: 0,
            cache_create_1h: 360090,
            output: 14159,
        }])
    );
    assert_eq!(trace.usage.output, 14159);
    assert!(
        !trace.tool_calls_incomplete,
        "discarding redundant partial content loses no tool calls"
    );
}

fn a_claude_stream_records_both_windows_and_projects_as_its_result_alone() {
    let (outcome, limits) = dispatch("claude", Provider::Claude, CLAUDE_STREAM, &[]);
    assert!(outcome.success, "{:?}", outcome.message);
    let argv = outcome.output["argv_redacted"].as_array().unwrap();
    let flags: Vec<_> = argv.iter().filter_map(Value::as_str).collect();
    assert!(
        flags
            .windows(3)
            .any(|flags| flags == ["--output-format", "stream-json", "--verbose"]),
        "the stream exposes rate_limit_event: {flags:?}"
    );

    let windows: Vec<_> = limits
        .iter()
        .map(|reading| {
            assert_eq!(reading.provider, "claude");
            assert_eq!(reading.source, ProviderLimitSource::Event);
            assert_eq!(reading.model, None);
            assert!(!reading.exhausted && reading.gating, "{reading:?}");
            assert_eq!(reading.run_id.as_deref(), Some("usage-run"));
            (
                reading.window.as_deref().unwrap(),
                reading.used_percent,
                reading.window_minutes,
                reading.resets_at.map(|at| at.timestamp()),
            )
        })
        .collect();
    assert_eq!(
        windows,
        [
            ("five_hour", Some(91.0), Some(300), Some(1_791_525_000)),
            ("seven_day", Some(42.0), Some(10080), Some(1_791_554_400)),
        ]
    );

    // The terminal `result` alone is what `--output-format json` printed.
    let result = CLAUDE_STREAM.lines().last().unwrap();
    let (single, single_limits) = dispatch("claude", Provider::Claude, result, &[]);
    assert!(single_limits.is_empty(), "the result frame has no windows");
    let (stream_response, stream_usage) = projected(&outcome);
    assert_eq!((stream_response, stream_usage.clone()), projected(&single));
    assert_eq!(
        stream_usage,
        TokenUsage {
            input: 2,
            cache_read: 0,
            cache_create: 0,
            cache_create_1h: 7875,
            output: 137,
        },
        "the result's totals, without the assistant message's own usage \
         (ORB-10906 / F2026-08-031 cache double-count)"
    );
}

/// A rejected window is exhausted. An overage window is recorded but does
/// not gate, and the top-level window adds a reading only for a window
/// `unifiedWindows` lacks, with its model scope.
fn a_claude_rate_limit_event_marks_rejected_and_overage_windows() {
    let event = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "rejected",
            "resetsAt": 1_791_561_600,
            "rateLimitType": "seven_day_sonnet",
            "utilization": 1.02,
            "unifiedWindows": {
                "five_hour": { "utilization": 0.5, "resetsAt": 1_791_525_000 },
                "seven_day_overage_included": { "utilization": 0.25, "resetsAt": 1_791_554_400 },
            },
        },
    });
    let stdout = format!("{event}\n{}", CLAUDE_STREAM.lines().last().unwrap());
    let (_, limits) = dispatch("claude", Provider::Claude, &stdout, &[]);
    let windows: Vec<_> = limits
        .iter()
        .map(|reading| {
            (
                reading.window.as_deref().unwrap(),
                reading.model.as_deref(),
                reading.used_percent,
                reading.exhausted,
                reading.gating,
            )
        })
        .collect();
    assert_eq!(
        windows,
        [
            ("five_hour", None, Some(50.0), false, true),
            ("seven_day_overage_included", None, Some(25.0), false, false),
            ("seven_day_sonnet", Some("sonnet"), Some(102.0), true, true),
        ]
    );
}

/// [ORB-40666] A Claude `rate_limit_event` carrying a complete `unifiedWindows`
/// snapshot removes earlier `event` readings of the same account for windows it
/// no longer reports, except a model's window. A limiting-window-only event, or
/// one with an unreadable `unifiedWindows` entry, removes none. Another
/// account's rows stay untouched.
fn a_claude_unified_windows_event_replaces_earlier_event_readings_only_when_complete() {
    let store = orbit_store::Store::open_in_memory().unwrap();
    let result = CLAUDE_STREAM.lines().last().unwrap();
    let earlier = "2026-12-21T20:48:00Z".parse().unwrap();
    let reset = Some("2026-12-25T14:00:00Z".parse().unwrap());
    let seed =
        |account: Option<&str>, window: &str, used: f64, gating: bool| ProviderLimitObservation {
            provider: "claude".to_string(),
            account: account.map(str::to_string),
            model: None,
            window: Some(window.to_string()),
            exhausted: false,
            source: ProviderLimitSource::Event,
            resets_at: reset,
            observed_at: earlier,
            run_id: Some("old-run".to_string()),
            crew: Some("opus".to_string()),
            detail: "status=allowed".to_string(),
            used_percent: Some(used),
            window_minutes: Some(10080),
            gating,
            partial: false,
        };
    for obs in [
        seed(None, "five_hour", 60.0, true),
        seed(None, "seven_day_overage_included", 95.0, false),
        seed(
            Some("other-account"),
            "seven_day_overage_included",
            80.0,
            false,
        ),
    ] {
        store.write(|tx| tx.provider_limit().put(&obs)).unwrap();
    }

    let run = |event: Value| {
        let stdout = format!("{event}\n{result}");
        let (outcome, limits) = dispatch_into_store(
            store.clone(),
            "claude",
            Provider::Claude,
            &stdout,
            &[],
            DispatchOptions {
                stderr: "",
                exit_code: 0,
                prelude: "",
                before: "",
                launcher: None,
                conversation_ref: None,
            },
        );
        assert!(outcome.success, "{:?}", outcome.message);
        limits
    };
    let rows = |limits: &[ProviderLimitObservation]| {
        let mut out: Vec<_> = limits
            .iter()
            .map(|r| {
                (
                    r.account.as_deref().unwrap_or("").to_string(),
                    r.window.as_deref().unwrap_or("").to_string(),
                    r.used_percent,
                )
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        out
    };

    // 1. Limiting-window-only event (no `unifiedWindows`) updates its window
    //    and removes no earlier event readings.
    let limiting_only = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "allowed",
            "resetsAt": 1_798_207_200,
            "rateLimitType": "five_hour",
            "utilization": 0.25,
        },
    });
    assert_eq!(
        rows(&run(limiting_only)),
        [
            ("".into(), "five_hour".into(), Some(25.0)),
            ("".into(), "seven_day_overage_included".into(), Some(95.0)),
            (
                "other-account".into(),
                "seven_day_overage_included".into(),
                Some(80.0)
            ),
        ],
        "limiting-window-only event must remove none"
    );

    // 2. Event with an unreadable `unifiedWindows` entry updates readable
    //    entries and removes no earlier event readings.
    let partial_unified = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "allowed",
            "resetsAt": 1_798_207_200,
            "rateLimitType": "five_hour",
            "unifiedWindows": {
                "five_hour": { "utilization": 0.3, "resetsAt": 1_798_207_200 },
                "seven_day": { "resetsAt": 1_798_207_200 },
            },
        },
    });
    assert_eq!(
        rows(&run(partial_unified)),
        [
            ("".into(), "five_hour".into(), Some(30.0)),
            ("".into(), "seven_day_overage_included".into(), Some(95.0)),
            (
                "other-account".into(),
                "seven_day_overage_included".into(),
                Some(80.0)
            ),
        ],
        "unreadable unifiedWindows entry must remove none"
    );

    // 3. Complete `unifiedWindows` event replaces the account's earlier event
    //    readings, removing `seven_day_overage_included` for the default login
    //    while keeping `other-account`'s row.
    let complete_unified = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "allowed",
            "resetsAt": 1_798_207_200,
            "rateLimitType": "seven_day",
            "unifiedWindows": {
                "five_hour": { "utilization": 0.35, "resetsAt": 1_798_207_200 },
                "seven_day": { "utilization": 0.12, "resetsAt": 1_798_207_200 },
            },
        },
    });
    assert_eq!(
        rows(&run(complete_unified)),
        [
            ("".into(), "five_hour".into(), Some(35.0)),
            ("".into(), "seven_day".into(), Some(12.0)),
            (
                "other-account".into(),
                "seven_day_overage_included".into(),
                Some(80.0)
            ),
        ],
        "complete unifiedWindows event removes unreported windows of the same account only"
    );

    // 4. A model window named only as the limiting one is not retired by a
    //    later complete snapshot that does not name it.
    let rejected_opus = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "rejected",
            "resetsAt": 1_798_207_200,
            "rateLimitType": "seven_day_opus",
            "utilization": 1.0,
            "unifiedWindows": {
                "five_hour": { "utilization": 0.4, "resetsAt": 1_798_207_200 },
                "seven_day": { "utilization": 0.2, "resetsAt": 1_798_207_200 },
            },
        },
    });
    run(rejected_opus);
    let allowed_five_hour = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "allowed",
            "resetsAt": 1_798_207_200,
            "rateLimitType": "five_hour",
            "unifiedWindows": {
                "five_hour": { "utilization": 0.45, "resetsAt": 1_798_207_200 },
                "seven_day": { "utilization": 0.21, "resetsAt": 1_798_207_200 },
            },
        },
    });
    let limits = run(allowed_five_hour);
    let opus = limits
        .iter()
        .find(|limit| limit.window.as_deref() == Some("seven_day_opus"))
        .expect("the exhausted model window is kept");
    assert_eq!(opus.model.as_deref(), Some("opus"));
    assert_eq!(opus.used_percent, Some(100.0));
    assert!(opus.exhausted && opus.gating);
    assert_eq!(opus.resets_at, DateTime::from_timestamp(1_798_207_200, 0));
}

fn grok_completes_without_querying_billing() {
    let home = tempfile::tempdir().unwrap();
    let curl = home.path().join("curl");
    let marker = home.path().join("called");
    fs::write(
        &curl,
        format!("#!/bin/sh\nprintf x > '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        home.path().display(),
        std::env::var("PATH").unwrap()
    );
    fs::write(
        home.path().join("auth.json"),
        r#"{"https://accounts.x.ai/sign-in":{"key":"fixture"}}"#,
    )
    .unwrap();
    let success =
        json!({"text": super::provider_capacity::SUCCESS_ENVELOPE, "stopReason": "end_turn"})
            .to_string();
    let env = [("GROK_HOME", home.path()), ("PATH", Path::new(&path))];
    let (outcome, limits) = dispatch("grok", Provider::Grok, &success, &env);
    assert!(outcome.success, "{:?}", outcome.message);
    assert!(limits.is_empty());
    assert!(!marker.exists());
}

/// [ORB-24019] The `agent_output` relay must drop the same redundant Claude
/// partial content events the bounded capture drops, while relaying every
/// other frame and still counting the dropped bytes as observed.
fn claude_partial_content_events_are_not_relayed_as_agent_output() {
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Default)]
    struct RelayedLine {
        line: Option<String>,
        stream: Option<String>,
        agent_output: bool,
    }
    impl tracing::field::Visit for RelayedLine {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            if field.name() == "line" {
                self.line = Some(value.to_string());
            }
            if field.name() == "stream" {
                self.stream = Some(value.to_string());
            }
        }
        fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
            if field.name() == "agent_output" {
                self.agent_output = value;
            }
        }
        fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
    }
    struct Capture(Arc<Mutex<Vec<(String, String)>>>);
    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() == "orbit_engine::activity_job::cli_runner::supervisor" {
                let mut line = RelayedLine::default();
                event.record(&mut line);
                if line.agent_output
                    && let (Some(stream), Some(line)) = (line.stream, line.line)
                {
                    self.0.lock().unwrap().push((stream, line));
                }
            }
        }
    }

    let recorded = include_str!(
        "../../../orbit-agent/tests/provider_invocation/fixtures/claude_final_usage.jsonl"
    );
    let recorded_lines: Vec<&str> = recorded.lines().collect();
    // message_start, assistant, message_delta, message_stop, result.
    let (message_start, assistant, message_delta, message_stop, result) = (
        recorded_lines[0],
        recorded_lines[1],
        recorded_lines[2],
        recorded_lines[3],
        recorded_lines[4],
    );
    let rate_limit_event = CLAUDE_STREAM
        .lines()
        .find(|line| line.contains("\"rate_limit_event\""))
        .unwrap();
    let content_start = json!({"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}).to_string();
    let content_delta = json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"fragment"}}}).to_string();
    let content_stop =
        json!({"type":"stream_event","event":{"type":"content_block_stop","index":0}}).to_string();
    let user = json!({"type":"user","message":{"role":"user","content":"next"}}).to_string();
    let frames: [&str; 10] = [
        message_start,
        content_start.as_str(),
        content_delta.as_str(),
        content_stop.as_str(),
        assistant,
        user.as_str(),
        message_delta,
        message_stop,
        rate_limit_event,
        result,
    ];
    let mut stdout = frames.join("\n");
    stdout.push('\n');

    let relayed = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Capture(relayed.clone()));
    let (outcome, _) = tracing::subscriber::with_default(subscriber, || {
        dispatch_with_streams(
            "claude",
            Provider::Claude,
            &stdout,
            content_delta.as_str(),
            &[],
        )
    });
    assert!(outcome.success, "{:?}", outcome.message);

    let relayed_kinds: Vec<(String, Option<String>)> = relayed
        .lock()
        .unwrap()
        .iter()
        .filter(|(stream, line)| stream == "stdout" && !line.is_empty())
        .map(|(_, line)| {
            let frame: Value = serde_json::from_str(line).unwrap();
            (
                frame["type"].as_str().unwrap().to_string(),
                frame["event"]["type"].as_str().map(str::to_string),
            )
        })
        .collect();
    assert_eq!(
        relayed_kinds,
        [
            (
                "stream_event".to_string(),
                Some("message_start".to_string())
            ),
            ("assistant".to_string(), None),
            ("user".to_string(), None),
            (
                "stream_event".to_string(),
                Some("message_delta".to_string())
            ),
            ("stream_event".to_string(), Some("message_stop".to_string())),
            ("rate_limit_event".to_string(), None),
            ("result".to_string(), None),
        ],
        "content_block_* stream events must not reach the agent_output relay"
    );
    assert!(
        relayed
            .lock()
            .unwrap()
            .contains(&("stderr".to_string(), content_delta.clone())),
        "Claude stderr content-shaped output remains relayed"
    );
    // Stall/progress accounting counts every raw byte, dropped ones included
    // (the fake provider's heredoc adds one trailing newline to `stdout`).
    assert_eq!(
        outcome.output["stdout_text_original_bytes"],
        json!(stdout.len() + 1)
    );
    // The bounded capture keeps the same frames it kept before the relay fix.
    let captured = outcome.output["stdout_text"].as_str().unwrap();
    assert!(!captured.contains("content_block_"), "{captured}");
    assert!(captured.contains("\"type\":\"assistant\""), "{captured}");
    assert!(captured.contains("\"type\":\"result\""), "{captured}");

    // The process pump reads at most 8192 bytes at a time. This fixed 64 KiB
    // prefix therefore crosses the relay's line limit before the valid JSON
    // suffix arrives, without relying on timing or stress.
    let oversized_delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"fragment"}}}"#;
    let split_prefix_len = 8 * 8192;
    for prefix_byte in *b" x" {
        let prefix = String::from_utf8(vec![prefix_byte; split_prefix_len]).unwrap();
        let physical_line = format!("{prefix}{oversized_delta}");
        relayed.lock().unwrap().clear();
        let subscriber = tracing_subscriber::registry().with(Capture(relayed.clone()));
        let (outcome, _) = tracing::subscriber::with_default(subscriber, || {
            with_capture_limit(1024 * 1024, || {
                dispatch("claude", Provider::Claude, &physical_line, &[])
            })
        });

        let relayed_fragments: Vec<String> = relayed
            .lock()
            .unwrap()
            .iter()
            .filter(|(stream, _)| stream == "stdout")
            .map(|(_, line)| line.clone())
            .collect();
        assert_eq!(
            relayed_fragments.len(),
            2,
            "the fixed prefix and JSON suffix reach dispatch as separate chunks"
        );
        assert_eq!(
            relayed_fragments[1], oversized_delta,
            "the final fragment is independently valid content-block JSON"
        );
        let suffix: Value = serde_json::from_str(&relayed_fragments[1]).unwrap();
        assert_eq!(
            suffix["event"]["type"], "content_block_delta",
            "the suffix independently matches the Claude event filter"
        );
        assert_eq!(
            relayed_fragments.concat(),
            physical_line,
            "oversized and malformed lines retain every relay fragment"
        );
        assert_eq!(
            outcome.output["stdout_text_original_bytes"],
            json!(physical_line.len() + 1),
            "observed-byte accounting includes the entire physical line and fixture newline"
        );
        assert_eq!(
            outcome.output["stdout_text_captured_bytes"],
            json!(physical_line.len() + 1),
            "bounded capture retains every byte before the separate text preview"
        );
        assert_eq!(outcome.output["stdout_capture_truncated"], json!(false));
    }

    relayed.lock().unwrap().clear();
    let subscriber = tracing_subscriber::registry().with(Capture(relayed.clone()));
    let _ = tracing::subscriber::with_default(subscriber, || {
        dispatch("codex", Provider::Codex, &content_delta, &[])
    });
    assert!(
        relayed
            .lock()
            .unwrap()
            .contains(&("stdout".to_string(), content_delta)),
        "other providers keep relaying content-shaped output"
    );
}

/// One Claude terminal result that carries `envelope` as its `result` text,
/// the shape a finished turn prints.
fn claude_result_frame(envelope: &str) -> String {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "stop_reason": "end_turn",
        "terminal_reason": "completed",
        "total_cost_usd": 0.25,
        "usage": {
            "input_tokens": 3,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 100,
            "output_tokens": 42
        },
        "result": envelope
    })
    .to_string()
}

// [ORB-24216] A well-formed `status: failed` envelope that exits 0 fails exit
// alignment, yet the invocation spent its tokens. The step stays a protocol
// violation, and the dispatch outcome still carries the reported usage.
fn a_failed_envelope_that_exits_zero_keeps_its_invocation_usage() {
    let envelope = r#"{"schemaVersion":1,"status":"failed","result":null,"error":{"code":"TASK_BLOCKED","message":"cannot proceed"}}"#;
    let (outcome, _) = dispatch(
        "claude",
        Provider::Claude,
        &claude_result_frame(envelope),
        &[],
    );
    assert!(
        !outcome.success,
        "exit 0 with a failed envelope stays a protocol violation: {outcome:?}"
    );
    let trace = invocation_trace(&outcome);
    assert_eq!(trace.usage.input, 3);
    assert_eq!(trace.usage.output, 42);
}

// [ORB-24216] The telemetry fallback is not a verdict: a success envelope under
// a non-zero exit stays rejected, and the usage it spent is still recorded.
fn a_success_envelope_under_a_nonzero_exit_stays_rejected_with_its_usage() {
    let envelope = r#"{"schemaVersion":1,"status":"success","result":{},"error":null}"#;
    let (outcome, _) = dispatch_with_options(
        "claude",
        Provider::Claude,
        &claude_result_frame(envelope),
        &[],
        DispatchOptions {
            stderr: "",
            exit_code: 1,
            prelude: "",
            before: "",
            launcher: None,
            conversation_ref: None,
        },
    );
    assert!(
        !outcome.success,
        "a non-zero exit cannot report status=success: {outcome:?}"
    );
    assert_eq!(invocation_trace(&outcome).usage.output, 42);
}

// [ORB-41744] When Claude's `modelUsage` totals exceed the per-request usage
// captured on stdout:
// 1. With complete per-request capture (`long_prompt_requests = Some(...)`),
//    `derive_cost_usd` prices all `modelUsage` tokens at base rates and adds
//    the tier premium for each captured long request (returning `Some`, not
//    `None`, while uncaptured requests carry no tier premium of their own).
// 2. Without per-request capture (`long_prompt_requests = None`, e.g. JSON-only
//    or truncated output), crossing the 100,001-token prompt threshold in
//    `modelUsage` leaves Haiku 5.5 without a derived cost (`None`), whereas the
//    smaller partial `usage` total below the threshold previously priced at
//    base rates.
fn claude_long_prompt_pricing_when_model_usage_exceeds_captured_requests() {
    let at: DateTime<Utc> = "2026-11-10T00:00:00Z".parse().unwrap();
    let recorded = include_str!(
        "../../../orbit-agent/tests/provider_invocation/fixtures/claude_final_usage.jsonl"
    );
    let mut frames: Vec<Value> = recorded
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    // Expand `modelUsage` beyond both `usage` and the single captured request
    // (simulating subagent tokens present in `modelUsage` but absent from the
    // main-turn stream events).
    let expected_total = TokenUsage {
        input: 1_002,
        cache_read: 502_438,
        cache_create: 10_000,
        cache_create_1h: 450_090,
        output: 24_159,
    };
    let captured_request = TokenUsage {
        input: 2,
        cache_read: 2_438,
        cache_create: 0,
        cache_create_1h: 360_090,
        output: 14_159,
    };
    let expanded_model = json!({
        "inputTokens": expected_total.input,
        "outputTokens": expected_total.output,
        "thinkingTokens": 3_000,
        "cacheReadInputTokens": expected_total.cache_read,
        "cacheCreationInputTokens": expected_total.cache_create + expected_total.cache_create_1h,
        "cacheCreationEphemeral5mInputTokens": expected_total.cache_create,
        "cacheCreationEphemeral1hInputTokens": expected_total.cache_create_1h,
        "costUSD": 0.50,
    });
    frames.last_mut().unwrap()["modelUsage"]["claude-haiku-5-5"] = expanded_model.clone();
    frames.last_mut().unwrap()["model_usage_since_last_result"]["claude-haiku-5-5"] =
        expanded_model;
    let stream_stdout = frames
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let (stream_outcome, _) = dispatch("claude", Provider::Claude, &stream_stdout, &[]);
    assert!(stream_outcome.success, "{:?}", stream_outcome.message);
    let stream_trace = invocation_trace(&stream_outcome);
    assert_eq!(stream_trace.usage, expected_total);
    assert_eq!(
        stream_trace.long_prompt_requests,
        Some(vec![captured_request.clone()])
    );

    let derived = derive_cost_usd(
        "claude-haiku-5-5",
        at,
        &stream_trace.usage,
        stream_trace.long_prompt_requests.as_deref(),
    )
    .expect("complete per-request capture still derives a cost when modelUsage exceeds it");
    let base_of_total = derive_cost_usd("claude-haiku-5-5", at, &expected_total, Some(&[]))
        .expect("base cost of full modelUsage total");
    let captured_with_tier = derive_cost_usd(
        "claude-haiku-5-5",
        at,
        &captured_request,
        Some(std::slice::from_ref(&captured_request)),
    )
    .expect("captured request tier cost");
    let captured_base = derive_cost_usd("claude-haiku-5-5", at, &captured_request, Some(&[]))
        .expect("captured request base cost");
    let expected_cost = base_of_total + (captured_with_tier - captured_base);
    assert!(
        (derived - expected_cost).abs() < 1e-10,
        "expected base(modelUsage) + tier_premium(captured) = {expected_cost}, got {derived}"
    );
    assert!(
        derived > captured_with_tier,
        "uncaptured excess tokens in modelUsage are priced at base rates, not dropped"
    );

    // Without per-request stream events (`long_prompt_requests = None`), a
    // Haiku 5.5 run whose partial `usage` stayed under 100,001 prompt tokens
    // while `modelUsage` crossed 100,001 now yields `None` instead of guessing.
    let partial_usage = TokenUsage {
        input: 10,
        cache_read: 50_000,
        cache_create: 0,
        cache_create_1h: 1_000,
        output: 500,
    };
    let larger_model_usage = TokenUsage {
        input: 100,
        cache_read: 150_000,
        cache_create: 1_000,
        cache_create_1h: 4_000,
        output: 2_000,
    };
    let larger_cache_create = larger_model_usage.cache_create + larger_model_usage.cache_create_1h;
    let json_only = json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "total_cost_usd": 0.01,
        "result": super::provider_capacity::SUCCESS_ENVELOPE,
        "usage": {
            "input_tokens": partial_usage.input,
            "cache_read_input_tokens": partial_usage.cache_read,
            "cache_creation_input_tokens": partial_usage.cache_create_1h,
            "cache_creation": {
                "ephemeral_5m_input_tokens": partial_usage.cache_create,
                "ephemeral_1h_input_tokens": partial_usage.cache_create_1h,
            },
            "output_tokens": partial_usage.output,
        },
        "modelUsage": {
            "claude-haiku-5-5": {
                "inputTokens": larger_model_usage.input,
                "cacheReadInputTokens": larger_model_usage.cache_read,
                "cacheCreationInputTokens": larger_cache_create,
                "cacheCreationEphemeral5mInputTokens": larger_model_usage.cache_create,
                "cacheCreationEphemeral1hInputTokens": larger_model_usage.cache_create_1h,
                "outputTokens": larger_model_usage.output,
                "costUSD": 0.01,
            }
        }
    })
    .to_string();
    let (json_outcome, _) = dispatch("claude", Provider::Claude, &json_only, &[]);
    assert!(json_outcome.success, "{:?}", json_outcome.message);
    let json_trace = invocation_trace(&json_outcome);
    assert_eq!(json_trace.usage, larger_model_usage);
    assert_eq!(json_trace.long_prompt_requests, None);
    assert!(
        derive_cost_usd("claude-haiku-5-5", at, &partial_usage, None).is_some(),
        "the smaller partial usage stayed under the 100,001-token prompt tier"
    );
    assert_eq!(
        derive_cost_usd(
            "claude-haiku-5-5",
            at,
            &json_trace.usage,
            json_trace.long_prompt_requests.as_deref(),
        ),
        None,
        "larger modelUsage totals crossing 100,001 without per-request evidence leave derived cost unknown"
    );
}

// [ORB-41760] When a second Claude invocation resumes an earlier session via
// `--resume`, `modelUsage` and `total_cost_usd` restore the first call's spend
// while `model_usage_since_last_result` carries only the resumed call's own
// tokens and cost (including any subagents it ran). Persisting both invocations
// stores the exact session total across the two rows without double-counting.
fn resumed_claude_stored_invocations_sum_to_session_total_with_subagents() {
    let session_id = "claude-session-resumed-1";
    let first_stdout = [
        json!({"type": "system", "subtype": "init", "session_id": session_id}),
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": session_id,
            "total_cost_usd": 2.00,
            "result": super::provider_capacity::SUCCESS_ENVELOPE,
            "usage": {
                "input_tokens": 1_000,
                "output_tokens": 4_000,
                "cache_read_input_tokens": 40_000,
                "cache_creation_input_tokens": 5_000,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 1_000,
                    "ephemeral_1h_input_tokens": 4_000,
                }
            },
            "modelUsage": {
                "claude-opus-5-5": {
                    "inputTokens": 1_000,
                    "outputTokens": 4_000,
                    "thinkingTokens": 800,
                    "cacheReadInputTokens": 40_000,
                    "cacheCreationInputTokens": 5_000,
                    "cacheCreationEphemeral5mInputTokens": 1_000,
                    "cacheCreationEphemeral1hInputTokens": 4_000,
                    "costUSD": 2.00,
                }
            },
            "model_usage_since_last_result": {
                "claude-opus-5-5": {
                    "inputTokens": 1_000,
                    "outputTokens": 4_000,
                    "thinkingTokens": 800,
                    "cacheReadInputTokens": 40_000,
                    "cacheCreationInputTokens": 5_000,
                    "cacheCreationEphemeral5mInputTokens": 1_000,
                    "cacheCreationEphemeral1hInputTokens": 4_000,
                    "costUSD": 2.00,
                }
            }
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");

    let resumed_stdout = [
        json!({"type": "system", "subtype": "init", "session_id": session_id}),
        json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": session_id,
            "total_cost_usd": 3.45,
            "result": super::provider_capacity::SUCCESS_ENVELOPE,
            "usage": {
                "input_tokens": 50,
                "output_tokens": 100,
                "cache_read_input_tokens": 2_000,
                "cache_creation_input_tokens": 300,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 100,
                    "ephemeral_1h_input_tokens": 200,
                }
            },
            "modelUsage": {
                "claude-opus-5-5": {
                    "inputTokens": 1_400,
                    "outputTokens": 5_500,
                    "thinkingTokens": 1_100,
                    "cacheReadInputTokens": 90_000,
                    "cacheCreationInputTokens": 9_000,
                    "cacheCreationEphemeral5mInputTokens": 2_000,
                    "cacheCreationEphemeral1hInputTokens": 7_000,
                    "costUSD": 3.10,
                },
                "claude-haiku-5-5": {
                    "inputTokens": 300,
                    "outputTokens": 900,
                    "thinkingTokens": 150,
                    "cacheReadInputTokens": 15_000,
                    "cacheCreationInputTokens": 2_000,
                    "cacheCreationEphemeral5mInputTokens": 400,
                    "cacheCreationEphemeral1hInputTokens": 1_600,
                    "costUSD": 0.35,
                }
            },
            "model_usage_since_last_result": {
                "claude-opus-5-5": {
                    "inputTokens": 400,
                    "outputTokens": 1_500,
                    "thinkingTokens": 300,
                    "cacheReadInputTokens": 50_000,
                    "cacheCreationInputTokens": 4_000,
                    "cacheCreationEphemeral5mInputTokens": 1_000,
                    "cacheCreationEphemeral1hInputTokens": 3_000,
                    "costUSD": 1.10,
                },
                "claude-haiku-5-5": {
                    "inputTokens": 300,
                    "outputTokens": 900,
                    "thinkingTokens": 150,
                    "cacheReadInputTokens": 15_000,
                    "cacheCreationInputTokens": 2_000,
                    "cacheCreationEphemeral5mInputTokens": 400,
                    "cacheCreationEphemeral1hInputTokens": 1_600,
                    "costUSD": 0.35,
                }
            }
        }),
    ]
    .iter()
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join("\n");

    let store = orbit_store::Store::open_in_memory().unwrap();
    let (first, _) = dispatch_into_store(
        store.clone(),
        "claude",
        Provider::Claude,
        &first_stdout,
        &[],
        DispatchOptions {
            stderr: "",
            exit_code: 0,
            prelude: "",
            before: "",
            launcher: None,
            conversation_ref: None,
        },
    );
    assert!(first.success, "first call: {:?}", first.message);

    // Exit 9 unless dispatch actually passed `--resume <session_id>`.
    let require_resume =
        r#"case " $* " in *" --resume claude-session-resumed-1 "*) ;; *) exit 9 ;; esac"#;
    let (resumed, _) = dispatch_into_store(
        store.clone(),
        "claude",
        Provider::Claude,
        &resumed_stdout,
        &[],
        DispatchOptions {
            stderr: "",
            exit_code: 0,
            prelude: "",
            before: require_resume,
            launcher: None,
            conversation_ref: Some(session_id),
        },
    );
    assert!(resumed.success, "resumed call: {:?}", resumed.message);

    for (activity_id, outcome) in [("call-1", &first), ("call-2-resumed", &resumed)] {
        let invocation = outcome
            .invocation
            .as_ref()
            .expect("dispatch records invocation telemetry");
        let params = orbit_store::InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: "resumed-session-run".to_string(),
            activity_id: activity_id.to_string(),
            agent: invocation.provider.clone(),
            provider: Some(invocation.provider.clone()),
            account: invocation.account.clone(),
            model: invocation
                .trace
                .provider_model
                .clone()
                .or_else(|| invocation.model.clone()),
            task_ids: vec!["ORB-41760".to_string()],
            trace: invocation.trace.clone(),
        };
        store
            .write(|tx| tx.invocation().insert("ws_test", &params))
            .unwrap();
    }

    let stored = store
        .read()
        .unwrap()
        .invocation()
        .list(&orbit_store::InvocationQuery {
            workspace_id: Some("ws_test".to_string()),
            job_run_id: Some("resumed-session-run".to_string()),
            limit: 10,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(stored.len(), 2);

    let resumed_row = stored
        .iter()
        .find(|row| row.activity_id == "call-2-resumed")
        .expect("resumed row stored");
    assert_eq!(resumed_row.input_tokens, 700);
    assert_eq!(resumed_row.cache_read_tokens, 65_000);
    assert_eq!(resumed_row.cache_create_tokens, 1_400);
    assert_eq!(resumed_row.cache_create_1h_tokens, 4_600);
    assert_eq!(resumed_row.output_tokens, 2_400);
    assert!((resumed_row.provider_cost_usd.unwrap() - 1.45).abs() < 1e-12);

    let total_input: u64 = stored.iter().map(|row| row.input_tokens).sum();
    let total_cache_read: u64 = stored.iter().map(|row| row.cache_read_tokens).sum();
    let total_cache_create: u64 = stored.iter().map(|row| row.cache_create_tokens).sum();
    let total_cache_create_1h: u64 = stored.iter().map(|row| row.cache_create_1h_tokens).sum();
    let total_output: u64 = stored.iter().map(|row| row.output_tokens).sum();
    let total_cost: f64 = stored
        .iter()
        .map(|row| row.provider_cost_usd.expect("stored provider cost"))
        .sum();
    assert_eq!(total_input, 1_700);
    assert_eq!(total_cache_read, 105_000);
    assert_eq!(total_cache_create, 2_400);
    assert_eq!(total_cache_create_1h, 8_600);
    assert_eq!(total_output, 6_400);
    assert!((total_cost - 3.45).abs() < 1e-12);
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn usage_window_contracts_1() {
    crate::git_fixture::isolated(module_path!(), "usage_window_contracts_1", || {
        crate::git_fixture::run_scenarios(&[
            (
                "claude_partial_content_events_are_not_relayed_as_agent_output",
                claude_partial_content_events_are_not_relayed_as_agent_output,
            ),
            (
                "antigravity_records_native_quota_and_unavailable_readings_are_advisory",
                antigravity_records_native_quota_and_unavailable_readings_are_advisory,
            ),
            (
                "antigravity_later_usage_reading_retires_windows_it_no_longer_reports",
                antigravity_later_usage_reading_retires_windows_it_no_longer_reports,
            ),
            (
                "antigravity_preserves_launcher_prefix_arguments_in_quota_reads",
                antigravity_preserves_launcher_prefix_arguments_in_quota_reads,
            ),
            (
                "grok_completes_without_querying_billing",
                grok_completes_without_querying_billing,
            ),
            (
                "a_codex_run_records_the_window_its_own_rollout_reports",
                a_codex_run_records_the_window_its_own_rollout_reports,
            ),
            (
                "resumed_codex_prices_only_current_turn_requests",
                resumed_codex_prices_only_current_turn_requests,
            ),
            (
                "codex_long_prompt_telemetry_survives_truncated_stdout",
                codex_long_prompt_telemetry_survives_truncated_stdout,
            ),
            (
                "claude_final_usage_survives_partial_content_over_capture_limit",
                claude_final_usage_survives_partial_content_over_capture_limit,
            ),
            (
                "a_claude_stream_records_both_windows_and_projects_as_its_result_alone",
                a_claude_stream_records_both_windows_and_projects_as_its_result_alone,
            ),
            (
                "a_claude_rate_limit_event_marks_rejected_and_overage_windows",
                a_claude_rate_limit_event_marks_rejected_and_overage_windows,
            ),
            (
                "a_claude_unified_windows_event_replaces_earlier_event_readings_only_when_complete",
                a_claude_unified_windows_event_replaces_earlier_event_readings_only_when_complete,
            ),
            (
                "a_failed_envelope_that_exits_zero_keeps_its_invocation_usage",
                a_failed_envelope_that_exits_zero_keeps_its_invocation_usage,
            ),
            (
                "a_success_envelope_under_a_nonzero_exit_stays_rejected_with_its_usage",
                a_success_envelope_under_a_nonzero_exit_stays_rejected_with_its_usage,
            ),
            (
                "claude_long_prompt_pricing_when_model_usage_exceeds_captured_requests",
                claude_long_prompt_pricing_when_model_usage_exceeds_captured_requests,
            ),
            (
                "resumed_claude_stored_invocations_sum_to_session_total_with_subagents",
                resumed_claude_stored_invocations_sum_to_session_total_with_subagents,
            ),
        ]);
    });
}
