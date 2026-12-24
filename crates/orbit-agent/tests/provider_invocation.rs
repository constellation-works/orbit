//! Public provider boundaries: CLI invocation and retained audit contracts.
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

#[path = "provider_invocation/audit.rs"]
mod audit;
#[path = "provider_invocation/response.rs"]
mod response;
mod support;

use orbit_agent::{Agent, AgentConfig, AgentRequest};
use orbit_common::security::child_env::{allowlisted_child_env, allowlisted_child_env_from};
use orbit_types::identity::ReasoningEffort;
use orbit_types::workflow::Provider;
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use support::{ChildGuard, HOSTILE_ENV, STATE_ROOT_OVERRIDES, WAIT, isolated, scratch};

const CLI_CASES: &[CliCase] = &[
    CliCase {
        provider: "claude",
        binary: "claude",
        model: "opus-4.8",
        emitted_model: "claude-opus-4-8",
        model_flag: "--model",
        effort_flag: Some("--effort"),
    },
    CliCase {
        provider: "codex",
        binary: "codex",
        model: "fixture-model",
        emitted_model: "fixture-model",
        model_flag: "--model",
        effort_flag: Some("--config"),
    },
    CliCase {
        provider: "gemini",
        binary: "gemini",
        model: "fixture-model",
        emitted_model: "fixture-model",
        model_flag: "-m",
        effort_flag: None,
    },
    CliCase {
        provider: "grok",
        binary: "grok",
        model: "grok-4.7",
        emitted_model: "grok-4.7",
        model_flag: "--model",
        effort_flag: Some("--reasoning-effort"),
    },
    CliCase {
        provider: "copilot",
        binary: "copilot",
        model: "fixture-model",
        emitted_model: "fixture-model",
        model_flag: "--model",
        effort_flag: None,
    },
    CliCase {
        provider: "ollama",
        binary: "ollama",
        model: "fixture-model",
        emitted_model: "fixture-model",
        model_flag: "run",
        effort_flag: None,
    },
    CliCase {
        provider: "antigravity",
        binary: "agy",
        model: "gemini-4-neon-high",
        emitted_model: "gemini-4-neon-high",
        model_flag: "--model",
        effort_flag: Some("--effort"),
    },
    CliCase {
        provider: "muse",
        binary: "muse",
        model: "fixture-model",
        emitted_model: "fixture-model",
        model_flag: "--model",
        effort_flag: Some("--reasoning-effort"),
    },
];

struct CliCase {
    provider: &'static str,
    binary: &'static str,
    model: &'static str,
    emitted_model: &'static str,
    model_flag: &'static str,
    effort_flag: Option<&'static str>,
}

/// State/cache root overrides each provider owns. Shared XDG names belong
/// only to providers whose sandbox roots resolve through them; every other
/// provider must receive none of these names.
fn expected_state_overrides(provider: &str) -> &'static [&'static str] {
    match provider {
        "codex" => &["CODEX_HOME"],
        "claude" => &["CLAUDE_CONFIG_DIR"],
        "grok" => &["GROK_HOME"],
        "copilot" => &["COPILOT_HOME", "XDG_CACHE_HOME"],
        "muse" => &["XDG_CONFIG_HOME", "XDG_DATA_HOME"],
        _ => &[],
    }
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == flag && pair[1] == value)
}

#[test]
fn cli_registry_adapters_deliver_stdin_flags_and_safe_environment() {
    isolated(
        "cli_registry_adapters_deliver_stdin_flags_and_safe_environment",
        || {
            // Provider::ALL is the public registry. A newly shipped provider must
            // acquire a CLI fixture, or fail structurally as an unsupported provider.
            for provider in Provider::ALL {
                if provider == Provider::OpenaiCompat {
                    assert!(matches!(
                        AgentConfig::cli(provider.as_str()),
                        Err(orbit_common::OrbitError::UnsupportedAgentProvider(key))
                            if key == provider.as_str()
                    ));
                    continue;
                }
                assert!(
                    CLI_CASES
                        .iter()
                        .any(|case| case.provider == provider.as_str()),
                    "provider {} has no recording mock fixture",
                    provider.as_str()
                );
            }

            let fixture = scratch();
            for case in CLI_CASES {
                let dir = fixture.path().join(case.binary);
                fs::create_dir(&dir).expect("provider fixture directory");
                let program = dir.join(case.binary);
                // Byte-separated argv preserves spaces and empty arguments. All
                // output paths are relative to the disposable provider cwd.
                fs::write(&program, b"#!/bin/sh\nprintf '%s\\0' \"$@\" > argv\n/usr/bin/env > environment\n/bin/cat > stdin\nprintf '%s' '{\"schemaVersion\":1,\"status\":\"success\",\"result\":{},\"error\":null}'\n")
                .expect("recording mock executable");
                fs::set_permissions(&program, fs::Permissions::from_mode(0o700))
                    .expect("executable mode");

                for configured in [false, true] {
                    let model = (configured || case.provider == "ollama")
                        .then_some(case.model)
                        .filter(|value| !value.is_empty());
                    let cfg = AgentConfig::cli(program.to_string_lossy())
                        .expect("resolve provider")
                        .with_model(model);
                    if case.effort_flag.is_none() {
                        assert!(
                            cfg.clone()
                                .with_reasoning_effort(Some(ReasoningEffort::High))
                                .is_err(),
                            "{} must reject unsupported effort",
                            case.provider
                        );
                    }
                    let effort =
                        (configured && case.effort_flag.is_some()).then_some(ReasoningEffort::High);
                    let cfg = cfg.with_reasoning_effort(effort).expect("supported effort");
                    let envelope = json!({"prompt": "private-prompt-sentinel with spaces\nand a second line", "input": {"provider": case.provider}});
                    let spec = Agent::new(&cfg)
                        .expect("public provider adapter")
                        .invoke(AgentRequest::activity(
                            serde_json::to_vec(&envelope).unwrap(),
                        ))
                        .expect("invocation");
                    let pass = vec![
                        "EXPLICIT_PROVIDER_SETTING".to_string(),
                        "ORBIT_OPERATOR".to_string(),
                    ];
                    let mut extras = spec.required_env_vars.to_vec();
                    extras.push("ORBIT_WORKSPACE_CLAIM_TOKEN");
                    let env = allowlisted_child_env(
                        &orbit_common::EnvSnapshot::capture(),
                        &pass,
                        &extras,
                    );
                    // A provider that cannot read stdin names a prompt-file
                    // flag; deliver the prompt the way the runner does.
                    let mut args = spec.args.clone();
                    let piped: &[u8] = match spec.prompt_file_flag {
                        Some(flag) => {
                            let prompt_file = dir.join("prompt-file");
                            fs::write(&prompt_file, &spec.stdin).expect("prompt file");
                            args.push(flag.to_string());
                            args.push(prompt_file.display().to_string());
                            &[]
                        }
                        None => &spec.stdin,
                    };
                    let mut child = ChildGuard(
                        Command::new(&spec.program)
                            .args(&args)
                            .current_dir(&dir)
                            .env_clear()
                            .envs(env)
                            .envs(spec.fixed_env.iter().copied())
                            .stdin(Stdio::piped())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                            .expect("spawn recording provider"),
                    );
                    child
                        .0
                        .stdin
                        .take()
                        .expect("provider stdin")
                        .write_all(piped)
                        .expect("send prompt then close pipe");
                    assert!(
                        child.wait(WAIT).success(),
                        "{} mock exited unsuccessfully",
                        case.provider
                    );

                    let args: Vec<String> = fs::read(dir.join("argv"))
                        .unwrap()
                        .split(|b| *b == 0)
                        .filter(|arg| !arg.is_empty())
                        .map(|arg| String::from_utf8(arg.to_vec()).unwrap())
                        .collect();
                    assert!(
                        args.iter()
                            .all(|arg| !arg.contains("private-prompt-sentinel")),
                        "{} exposed prompt in argv: {args:?}",
                        case.provider
                    );
                    let stdin = fs::read_to_string(dir.join("stdin")).unwrap();
                    let prompt = if let Some(flag) = spec.prompt_file_flag {
                        assert!(stdin.is_empty(), "{} also piped its prompt", case.provider);
                        let path = args
                            .windows(2)
                            .find(|pair| pair[0] == flag)
                            .map(|pair| pair[1].clone())
                            .expect("prompt file argument");
                        fs::read_to_string(path).expect("prompt file bytes")
                    } else if case.provider == "antigravity" {
                        let event: Value =
                            serde_json::from_str(&stdin).expect("Antigravity user event");
                        assert_eq!(event["event"], "user");
                        event["message"]["content"].as_str().unwrap().to_string()
                    } else {
                        stdin
                    };
                    assert!(
                        prompt.contains("Never generate synthetic load"),
                        "{} prompt dropped the no-synthetic-load rule; a worker's CPU burners \
                         took a shared host to load 89.7 on 32 cores (ORB-15196)",
                        case.provider
                    );
                    let received: Value =
                        serde_json::from_str(prompt.lines().last().expect("stdin envelope"))
                            .expect("prompt contains intact JSON envelope");
                    assert_eq!(
                        received, envelope,
                        "{} lost or changed stdin prompt",
                        case.provider
                    );

                    let environment = fs::read_to_string(dir.join("environment")).unwrap();
                    let vars: Vec<_> = environment
                        .lines()
                        .filter_map(|line| line.split_once('='))
                        .collect();
                    for name in HOSTILE_ENV {
                        assert!(
                            !vars.iter().any(|(key, _)| key == name),
                            "{} leaked ambient {name} to provider",
                            case.provider
                        );
                    }
                    for (key, value) in [
                        ("ORBIT_RUN_ID", "fixture-run"),
                        ("EXPLICIT_PROVIDER_SETTING", "opted-in"),
                    ] {
                        assert!(
                            vars.contains(&(key, value)),
                            "{} dropped admitted {key}",
                            case.provider
                        );
                    }
                    // Each synthetic state/cache override reaches only its
                    // owning adapter; unrelated providers receive none, so
                    // the child resolves the same root the sandbox grants.
                    let expected = expected_state_overrides(case.provider);
                    for (name, value) in STATE_ROOT_OVERRIDES {
                        if expected.contains(name) {
                            assert!(
                                vars.contains(&(*name, *value)),
                                "{} dropped its state-root override {name}",
                                case.provider
                            );
                        } else {
                            assert!(
                                !vars.iter().any(|(key, _)| key == name),
                                "{} leaked unrelated state-root override {name}",
                                case.provider
                            );
                        }
                    }
                    // Absent overrides are not invented: with no override in
                    // the parent, the composed env carries none and the CLI
                    // retains its HOME default (matching the sandbox).
                    let absent_parent: Vec<(String, String)> = vec![
                        ("HOME".to_string(), "/synthetic-home".to_string()),
                        ("PATH".to_string(), "/usr/bin".to_string()),
                    ];
                    let absent_env = allowlisted_child_env_from(
                        &orbit_common::EnvSnapshot::capture(),
                        &absent_parent,
                        &[],
                        spec.required_env_vars,
                    );
                    for (name, _) in STATE_ROOT_OVERRIDES {
                        assert!(
                            !absent_env.iter().any(|(key, _)| key == name),
                            "{} invented absent state-root override {name}",
                            case.provider
                        );
                    }
                    if case.provider == "muse" {
                        for pinned in [("MUSE_NO_AUTO_UPDATE", "1"), ("MUSE_LOGIN", "0")] {
                            assert!(
                                vars.contains(&pinned),
                                "Muse launcher must never self-update or start a login: {pinned:?}"
                            );
                        }
                    }
                    if case.provider == "claude" {
                        assert!(
                            vars.contains(&("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")),
                            "Claude background task disable must reach subprocess (ORB-13664)"
                        );
                        assert!(
                            vars.contains(&("CLAUDE_CODE_DISABLE_CRON", "1")),
                            "Claude cron disable must reach subprocess; without it a scheduled \
                             wake-up turn emits a second result over the envelope (ORB-14815)"
                        );
                        assert!(
                            vars.contains(&("BASH_MAX_TIMEOUT_MS", "3600000")),
                            "Claude must be able to wait on a long gate in the foreground; at \
                             the 10-minute default it detaches the gate and ends (ORB-15130)"
                        );
                    }
                    if let Some(model) = model {
                        assert!(
                            has_pair(&args, case.model_flag, case.emitted_model),
                            "{} model {model} mapped incorrectly: {args:?}",
                            case.provider
                        );
                    } else if !case.model_flag.is_empty() {
                        assert!(
                            !args.iter().any(|arg| arg == case.model_flag),
                            "{} emitted unconfigured model",
                            case.provider
                        );
                    }
                    if let Some(flag) = case.effort_flag {
                        let value = if case.provider == "codex" {
                            "model_reasoning_effort=\"high\""
                        } else {
                            "high"
                        };
                        if configured {
                            assert!(
                                has_pair(&args, flag, value),
                                "{} effort mapped incorrectly: {args:?}",
                                case.provider
                            );
                        } else if case.provider == "codex" {
                            // `--config` also carries non-effort settings, so the
                            // unset-effort guarantee is the effort value, not the flag.
                            assert!(
                                !args.iter().any(|arg| arg == value),
                                "{} emitted unconfigured effort",
                                case.provider
                            );
                        } else {
                            assert!(
                                !args.iter().any(|arg| arg == flag),
                                "{} emitted an effort flag when effort was unset",
                                case.provider
                            );
                        }
                    }
                }
            }
        },
    );
}

#[test]
fn continuity_resume_is_emitted_only_by_supporting_provider_adapters() {
    let envelope = serde_json::json!({
        "schemaVersion": 1,
        "input": {"brief": {"cycle": "rcy-1", "mandate": {"goal": "ship"}}},
    });
    let envelope_bytes = serde_json::to_vec(&envelope).unwrap();

    for (provider, command, expected_pair) in [
        ("claude", "claude", Some(("--resume", "conv-live-42"))),
        ("codex", "codex", Some(("resume", "conv-live-42"))),
        ("gemini", "gemini", None),
        ("copilot", "copilot", None),
    ] {
        assert_eq!(
            orbit_agent::provider_supports_continuity(Provider::parse(provider).unwrap()),
            expected_pair.is_some(),
            "unexpected continuity support for {provider}"
        );
        let cfg = AgentConfig::from_provider_and_cli_config(
            provider,
            command,
            Some("test-model"),
            &std::collections::HashMap::new(),
        )
        .unwrap();
        let agent = Agent::new(&cfg).unwrap();
        assert_eq!(agent.supports_continuity(), expected_pair.is_some());
        let spec = agent
            .invoke(
                AgentRequest::activity(envelope_bytes.clone())
                    .with_conversation_ref(Some("conv-live-42".to_string())),
            )
            .unwrap();
        if let Some((flag, value)) = expected_pair {
            assert!(
                has_pair(&spec.args, flag, value),
                "{provider} did not emit resume pair ({flag}, {value}) in {:?}",
                spec.args
            );
        } else {
            assert!(
                !spec.args.iter().any(|arg| arg.contains("conv-live-42")),
                "{provider} unexpectedly emitted conversation_ref in {:?}",
                spec.args
            );
        }
        let prompt = String::from_utf8(spec.stdin).unwrap();
        let received: Value =
            serde_json::from_str(prompt.lines().last().expect("stdin envelope")).unwrap();
        assert_eq!(
            received, envelope,
            "{provider} did not preserve the brief envelope on stdin when resuming"
        );
    }
}

#[test]
fn conversation_ref_is_read_from_the_provider_stream() {
    let agent = |provider: &str| {
        let cfg = AgentConfig::from_provider_and_cli_config(
            provider,
            provider,
            Some("test-model"),
            &std::collections::HashMap::new(),
        )
        .unwrap();
        Agent::new(&cfg).unwrap()
    };
    let claude = agent("claude");
    let stream = concat!(
        "{\"type\":\"system\",\"session_id\":\"3f0c-aa\"}\n",
        "not json\n",
        "{\"type\":\"result\",\"session_id\":\"3f0c-aa\"}\n",
    )
    .as_bytes();
    assert_eq!(claude.conversation_ref(stream).as_deref(), Some("3f0c-aa"));
    let disagree = b"{\"session_id\":\"a\"}\n{\"session_id\":\"b\"}\n";
    assert_eq!(claude.conversation_ref(disagree), None);
    assert_eq!(claude.conversation_ref(b"{\"type\":\"result\"}\n"), None);
    assert_eq!(claude.conversation_ref(b"{\"session_id\":\"a b\"}\n"), None);

    let codex = agent("codex");
    let stream =
        b"{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}\n{\"type\":\"turn.completed\"}\n";
    assert_eq!(codex.conversation_ref(stream).as_deref(), Some("th-1"));
    assert_eq!(
        codex.conversation_ref(b"{\"type\":\"turn.completed\"}\n"),
        None
    );

    assert_eq!(agent("gemini").conversation_ref(stream), None);
}
