//! Provider completion evidence through exported byte-input helpers.

mod antigravity {
    use orbit_agent::normalize_cli_stdout;
    use orbit_agent::{antigravity_terminal_error_diagnostic, antigravity_terminal_rejects_model};

    const ORBIT_SUCCESS: &str =
        r#"{"schemaVersion":1,"status":"success","result":{"edited":true},"error":null}"#;

    #[test]
    fn error_terminal_status_never_normalizes_to_success() {
        let stdout = serde_json::json!({
            "event": "result",
            "result": {
                "status": "ERROR",
                "response": ORBIT_SUCCESS,
                "error": "authentication required"
            }
        })
        .to_string();
        let normalized = normalize_cli_stdout(
            orbit_types::workflow::activity_job::Provider::Antigravity,
            stdout.as_bytes(),
        );
        assert!(normalized.is_empty());
    }

    #[test]
    fn timeout_terminal_error_is_bounded_and_omits_response_transcript() {
        let response = format!(
            r#"{{"schemaVersion":1,"status":"success","result":{{"prompt":"do not leak"}},"error":null}} credential {secret}"#,
            secret = "agy-tenant-42-authorization-bearer-zzz"
        );
        let stdout = serde_json::json!({
            "event": "result",
            "result": {
                "status": "ERROR",
                "response": response,
                "error": "timeout waiting for response"
            }
        })
        .to_string();

        let diagnostic = antigravity_terminal_error_diagnostic(
            orbit_types::workflow::activity_job::Provider::Antigravity,
            stdout.as_bytes(),
        )
        .expect("terminal error");
        assert_eq!(
            diagnostic,
            "Antigravity terminal error: timeout waiting for response"
        );
        assert!(!diagnostic.contains("do not leak"));
        assert!(!diagnostic.contains("agy-tenant-42"));

        assert!(diagnostic.contains("timeout waiting for response"));
        assert!(!diagnostic.contains(&response));
        assert!(
            antigravity_terminal_error_diagnostic(
                orbit_types::workflow::activity_job::Provider::Claude,
                stdout.as_bytes()
            )
            .is_none()
        );
    }

    /// The forms agy 1.6.1 prints for `--model`/`--effort` pairs it rejects.
    #[test]
    fn only_a_terminal_error_about_the_model_itself_rejects_it() {
        const MODEL: &str = "gemini-3.8-flash-high";
        let selection = |effort: &str, reason: &str| {
            format!("invalid model selection (--model \"{MODEL}\" --effort \"{effort}\"): {reason}")
        };
        let unsupported = selection(
            "high",
            &format!("--effort is not supported for model \"{MODEL}\""),
        );
        let unknown = selection(
            "",
            &format!(
                "model {MODEL} is not recognized as a known model or custom model in settings\n\
                 Available models:\n  Gemini Neon (High)"
            ),
        );
        let conflict = selection(
            "max",
            &format!("--model {MODEL} conflicts with --effort=max"),
        );
        let invalid_effort = selection("bogus", "invalid --effort \"bogus\" (valid: none, low)");
        for (status, error, model, rejected) in [
            ("ERROR", &unsupported, MODEL, true),
            ("ERROR", &unknown, MODEL, true),
            ("ERROR", &unsupported, "gemini-3.8-flash", false),
            ("ERROR", &conflict, MODEL, false),
            ("ERROR", &invalid_effort, MODEL, false),
            ("SUCCESS", &unsupported, MODEL, false),
        ] {
            let result = serde_json::json!({"status": status, "response": "", "error": error});
            for stdout in [
                result.to_string(),
                serde_json::json!({"event": "result", "result": result}).to_string(),
            ] {
                assert_eq!(
                    antigravity_terminal_rejects_model(stdout.as_bytes(), model),
                    rejected,
                    "{status} {model}: {error}"
                );
            }
        }
    }
}

mod claude {
    use orbit_agent::project_cli_response;

    const ENVELOPE: &str = r#"{"schemaVersion":1,"status":"success","result":{},"error":null}"#;

    fn projected(stdout: &str) -> String {
        String::from_utf8(
            project_cli_response(
                orbit_types::workflow::activity_job::Provider::Claude,
                stdout.as_bytes(),
            )
            .into_owned(),
        )
        .expect("utf8 projected response")
    }

    /// [ORB-14696] Claude's response projection answers with the stream's
    /// terminal `result` and nothing else through the public byte boundary:
    /// - a stream cut off before its terminal `result` has no answer; the
    ///   `StructuredOutput` call quotes the envelope, and a tool result can quote
    ///   anything, but neither stands in for the result;
    /// - the last `result` stands when a later turn follows an earlier one, as
    ///   the single document of `--output-format json` does;
    /// - output with no stream messages, such as `--output-format json`'s single
    ///   result document, is read as it stands.
    #[test]
    fn claude_stream_projection_answers_with_the_terminal_result_only() {
        let cut_off = format!(
            concat!(
                r#"{{"type":"system","subtype":"init","session_id":"s"}}"#,
                "\n",
                r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"StructuredOutput","input":{envelope}}}],"usage":{{"input_tokens":2,"output_tokens":9}}}}}}"#,
                "\n",
                r#"{{"type":"user","message":{{"content":[{{"type":"tool_result","content":{quoted}}}]}}}}"#,
                "\n",
            ),
            envelope = ENVELOPE,
            quoted = serde_json::to_string(ENVELOPE).unwrap(),
        );
        let first = r#"{"type":"result","subtype":"success","is_error":false,"result":"first"}"#;
        let last = r#"{"type":"result","subtype":"success","is_error":false,"result":"last","result_index":1}"#;
        let two_turns = format!(
            "{first}\n{}\n{last}\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"more"}]}}"#
        );
        let single = r#"{"type":"result","subtype":"success","is_error":false,"result":"done"}"#;

        let cases: [(&str, &str, &str); 3] = [
            ("stream without a result", &cut_off, ""),
            ("later turn follows an earlier one", &two_turns, last),
            ("single result document", single, single),
        ];
        for (case, stdout, expected) in cases {
            assert_eq!(projected(stdout), expected, "{case}");
        }
    }
}

mod codex {
    use orbit_agent::project_cli_response;

    fn projected(stdout: &str) -> String {
        String::from_utf8(
            project_cli_response(
                orbit_types::workflow::activity_job::Provider::Codex,
                stdout.as_bytes(),
            )
            .into_owned(),
        )
        .expect("utf8 projected response")
    }

    #[test]
    fn command_execution_output_cannot_supply_the_assistant_answer() {
        let stdout = concat!(
            r#"{"type":"thread.started","thread_id":"thread-1"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"id":"item-0","type":"command_execution","command":"cat fixture.json","aggregated_output":"{\"schemaVersion\":1,\"status\":\"success\",\"result\":{\"claimed\":\"tool-output\"},\"error\":null}","exit_code":0,"status":"completed"}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":17,"output_tokens":3}}"#,
            "\n",
        );

        assert!(projected(stdout).is_empty());
    }
}

mod copilot {
    // Fixture shapes here are taken from a real `copilot --output-format json`
    // run (CLI 1.0.80, npm `@github/copilot`). [ORB-10946]

    use orbit_agent::normalize_cli_stdout;
    use orbit_agent::{Agent, AgentConfig, AgentRequest, ParsedStdout};
    use orbit_types::tool::ExecutionResult;

    fn normalized(stdout: &str) -> String {
        String::from_utf8(
            normalize_cli_stdout(
                orbit_types::workflow::activity_job::Provider::Copilot,
                stdout.as_bytes(),
            )
            .into_owned(),
        )
        .expect("utf8 normalized stdout")
    }

    fn exec_result(stdout: &str, stderr: &str, exit_code: i32) -> ExecutionResult {
        ExecutionResult {
            success: exit_code == 0,
            timed_out: false,
            stdout: normalized(stdout),
            stderr: stderr.to_string(),
            exit_code: Some(exit_code),
            duration_ms: 1_200,
            output: None,
        }
    }

    #[test]
    fn prompt_echo_is_never_read_as_completion_evidence() {
        // The regression this normalization exists for. Orbit's own prompt embeds
        // the response contract, example envelope included, and Copilot echoes the
        // prompt back as a `user.message` frame. A run that produced no model
        // output must not be able to satisfy the completion contract with Orbit's
        // own instructions.
        let prompt_echo = serde_json::json!({
            "type": "user.message",
            "data": {"content": String::from_utf8(
                Agent::new(&AgentConfig::cli("copilot").expect("Copilot config"))
                    .expect("Copilot adapter")
                    .invoke(AgentRequest::activity(br#"{"schemaVersion":1,"input":{}}"#.to_vec()))
                    .expect("Copilot invocation").stdin,
            ).expect("utf8 prompt")},
        });
        let stdout = format!("{prompt_echo}\n");

        let kept = normalized(&stdout);
        assert!(kept.is_empty(), "prompt echo must not survive: {kept}");

        let exec = exec_result(&stdout, "", 0);
        let parsed = ParsedStdout::parse(&exec.stdout).parse_and_validate(&exec);
        assert!(
            parsed.is_err(),
            "a prompt echo alone must not parse as a completed envelope"
        );
    }
}

mod grok {
    use orbit_agent::project_cli_response;
    use orbit_agent::{AgentResponseStatus, ParsedStdout};
    use orbit_types::tool::ExecutionResult;

    const SUCCESS: &str =
        r#"{"schemaVersion":1,"status":"success","result":{"source":"final-text"},"error":null}"#;

    const FAILURE: &str = r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"final_failure","message":"the final answer failed","details":null}}"#;

    fn projected(stdout: &str) -> String {
        String::from_utf8(
            project_cli_response(
                orbit_types::workflow::activity_job::Provider::Grok,
                stdout.as_bytes(),
            )
            .into_owned(),
        )
        .expect("utf8 projected response")
    }

    fn exec_result(stdout: String, exit_code: i32) -> ExecutionResult {
        ExecutionResult {
            success: exit_code == 0,
            timed_out: false,
            stdout,
            stderr: String::new(),
            exit_code: Some(exit_code),
            duration_ms: 1,
            output: None,
        }
    }

    #[test]
    fn grok_multiline_direct_envelope_preserves_nested_event_result() {
        let multiline = r#"{
"schemaVersion":1,
"status":"success",
"result":{
"items":[
{"type":"text","data":"ordinary task result"}
]
},
"error":null
}"#;
        let expected: serde_json::Value = serde_json::from_str(multiline).unwrap();
        let compact = expected.to_string();

        for stdout in [compact.as_str(), multiline] {
            let response = projected(stdout);
            assert_eq!(response, stdout, "direct envelope stays intact");
            let exec = exec_result(response, 0);
            let parsed = ParsedStdout::parse(&exec.stdout);
            parsed.response_envelope_protocol_check().unwrap();
            let (envelope, status, _) = parsed.parse_and_validate(&exec).unwrap();
            assert_eq!(status, AgentResponseStatus::Success);
            assert_eq!(envelope.result.as_ref(), Some(&expected["result"]));
        }
    }

    #[test]
    fn grok_final_text_is_the_only_completion_authority() {
        let stdout = serde_json::json!({
            "text": SUCCESS,
            "stopReason": "EndTurn",
            "thought": format!("ignored reasoning: {FAILURE}"),
            "toolCalls": [{"result": FAILURE}],
            "usage": {"metadata": SUCCESS},
            "sessionId": "session-fixture",
            "requestId": "request-fixture",
        })
        .to_string();

        let response = projected(&stdout);
        let exec = exec_result(response, 0);
        let (envelope, status, _) = ParsedStdout::parse(&exec.stdout)
            .parse_and_validate(&exec)
            .expect("final text parses");

        assert_eq!(status, AgentResponseStatus::Success);
        assert_eq!(envelope.result.expect("result")["source"], "final-text");
    }

    #[test]
    fn grok_malformed_stream_cannot_promote_tool_or_reasoning_envelope() {
        const TOOL_ENVELOPE: &str = r#"{"schemaVersion":1,"status":"success","result":{"claimed":"tool-output"},"error":null}"#;
        // Tool-only stream (no assistant text) quoting a success envelope,
        // plus reasoning quoting it, each with one non-JSON line appended.
        let tool_stream = [
            serde_json::json!({"type": "tool_call", "toolCallId": "1", "toolName": "read"}).to_string(),
            serde_json::json!({"type": "tool_call_update", "toolCallId": "1", "rawOutput": TOOL_ENVELOPE}).to_string(),
            "warning".to_string(),
        ]
        .join("\n");
        let thought_stream = [
            serde_json::json!({"type": "tool_call", "toolCallId": "1", "toolName": "read"})
                .to_string(),
            serde_json::json!({"type": "thought", "data": TOOL_ENVELOPE}).to_string(),
            "warning".to_string(),
        ]
        .join("\n");
        // Even a genuine text chunk is discarded once the stream is malformed.
        let text_stream = [
            serde_json::json!({"type": "text", "data": TOOL_ENVELOPE}).to_string(),
            serde_json::json!({"type": "tool_call", "toolCallId": "1", "toolName": "read"})
                .to_string(),
            "warning".to_string(),
        ]
        .join("\n");
        for (case, stdout) in [
            ("tool rawOutput", tool_stream.as_str()),
            ("thought", thought_stream.as_str()),
            ("text with malformed line", text_stream.as_str()),
        ] {
            let response = projected(stdout);
            assert!(
                response.is_empty(),
                "{case}: projected must be empty, got {response}"
            );
            let exec = exec_result(response.clone(), 0);
            let parsed = ParsedStdout::parse(&exec.stdout);
            assert!(
                parsed.response_envelope_protocol_check().is_err(),
                "{case}: tool/reasoning envelope must not satisfy completion"
            );
            assert!(
                parsed.parse_and_validate(&exec).is_err(),
                "{case}: tool/reasoning envelope must not provide the result"
            );
        }
        // Control: the same tool-only stream without the malformed line also
        // yields no completion (empty answer, no text events).
        let clean_tool_stream = [
            serde_json::json!({"type": "tool_call", "toolCallId": "1", "toolName": "read"}).to_string(),
            serde_json::json!({"type": "tool_call_update", "toolCallId": "1", "rawOutput": TOOL_ENVELOPE}).to_string(),
        ]
        .join("\n");
        assert!(projected(&clean_tool_stream).is_empty());
    }

    #[test]
    fn grok_final_failure_overrides_success_shaped_metadata() {
        let stdout = serde_json::json!({
            "text": FAILURE,
            "stopReason": "EndTurn",
            "thought": SUCCESS,
            "usage": {"result": SUCCESS},
        })
        .to_string();

        let exec = exec_result(projected(&stdout), 1);
        let (envelope, status, _) = ParsedStdout::parse(&exec.stdout)
            .parse_and_validate(&exec)
            .expect("final failure parses");

        assert_eq!(status, AgentResponseStatus::Failed);
        assert_eq!(
            envelope.error.expect("failure detail").code,
            "final_failure"
        );
    }
}

mod muse {
    use orbit_agent::{muse_terminal_failure_diagnostic, project_cli_response};
    use orbit_types::workflow::activity_job::Provider;

    fn diagnostic(stdout: &str) -> Option<String> {
        muse_terminal_failure_diagnostic(Provider::Muse, stdout.as_bytes())
    }

    fn projected(stdout: &str) -> String {
        String::from_utf8(project_cli_response(Provider::Muse, stdout.as_bytes()).into_owned())
            .expect("utf8 projected response")
    }

    /// [ORB-24935] A `run.terminal.failed` record with empty `text` but a
    /// populated `reason` (F2026-11-293) must surface the reason instead of
    /// the no-failure-text fallback.
    #[test]
    fn failed_terminal_with_empty_text_reports_payload_reason() {
        let reason =
            "workflow launch failed: workflow resume needs the active parent session log path";
        let stdout = serde_json::json!({
            "payload_type": "run.terminal.failed",
            "payload": {
                "kind": "run_terminal",
                "terminal": "failed",
                "text": "",
                "reason": reason,
            },
        })
        .to_string();

        assert_eq!(
            diagnostic(&stdout).as_deref(),
            Some(format!("Muse terminal failed: {reason}").as_str()),
            "empty text must fall through to reason"
        );

        let whitespace = serde_json::json!({
            "payload_type": "run.terminal.failed",
            "payload": {"terminal": "failed", "text": "   ", "reason": reason},
        })
        .to_string();
        assert_eq!(
            diagnostic(&whitespace).as_deref(),
            Some(format!("Muse terminal failed: {reason}").as_str()),
            "whitespace-only text must fall through to reason"
        );

        // The existing bound still applies to the reason prose.
        let long_reason = "r".repeat(500);
        let long_stdout = serde_json::json!({
            "payload_type": "run.terminal.failed",
            "payload": {"terminal": "failed", "text": "", "reason": long_reason},
        })
        .to_string();
        let long_diagnostic = diagnostic(&long_stdout).expect("long reason diagnostic");
        assert!(
            long_diagnostic.ends_with('…'),
            "long reason must be truncated: {long_diagnostic}"
        );
        assert!(
            long_diagnostic.chars().count() <= 401,
            "diagnostic stays bounded: {} chars",
            long_diagnostic.chars().count()
        );
    }

    /// [ORB-24935] `reason` never supplies a completed answer, and the
    /// ORB-16597 `message`/`error` fallbacks keep precedence over it.
    #[test]
    fn completed_terminal_never_answers_from_reason_and_message_error_win() {
        for stdout in [
            serde_json::json!({
                "payload_type": "run.terminal.completed",
                "payload": {"terminal": "completed", "reason": "some reason"},
            })
            .to_string(),
            serde_json::json!({
                "payload_type": "run.terminal.completed",
                "payload": {"terminal": "completed", "text": 42, "reason": "some reason"},
            })
            .to_string(),
        ] {
            assert!(
                projected(&stdout).is_empty(),
                "completed terminal without string text has no answer: {stdout}"
            );
            assert_eq!(
                diagnostic(&stdout),
                None,
                "completed terminals yield no failure diagnostic: {stdout}"
            );
        }

        let reason = "fallback reason";
        let cases: [(&str, serde_json::Value, &str); 4] = [
            (
                "text wins over reason",
                serde_json::json!({
                    "payload_type": "run.terminal.failed",
                    "payload": {"terminal": "failed", "text": "boom", "reason": reason},
                }),
                "Muse terminal failed: boom",
            ),
            (
                "message wins over reason",
                serde_json::json!({
                    "payload_type": "run.terminal.failed",
                    "payload": {"terminal": "failed", "text": "", "message": "m", "reason": reason},
                }),
                "Muse terminal failed: m",
            ),
            (
                "string error wins over reason",
                serde_json::json!({
                    "payload_type": "run.terminal.failed",
                    "payload": {"terminal": "failed", "text": "", "error": "e", "reason": reason},
                }),
                "Muse terminal failed: e",
            ),
            (
                "error.message wins over reason",
                serde_json::json!({
                    "payload_type": "run.terminal.failed",
                    "payload": {
                        "terminal": "failed",
                        "text": "",
                        "error": {"message": "em"},
                        "reason": reason,
                    },
                }),
                "Muse terminal failed: em",
            ),
        ];
        for (case, stdout, expected) in cases {
            assert_eq!(
                diagnostic(&stdout.to_string()).as_deref(),
                Some(expected),
                "{case}"
            );
        }
    }
}

use orbit_agent::latest_assistant_message;

#[test]
fn the_newest_assistant_message_is_read_from_each_output_shape() {
    let envelope =
        r#"{"schemaVersion":1,"status":"success","result":{"summary":"ok"},"error":null}"#;
    let codex_stream = [
        r#"{"type":"thread.started","thread_id":"t"}"#,
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"Reading the config."}}"#,
        r#"{"type":"item.completed","item":{"type":"reasoning","text":"thinking"}}"#,
        r#"{"type":"item.started","item":{"type":"command_execution","command":"ls"}}"#,
    ]
    .join("\n");
    let codex_without_message = r#"{"type":"thread.started","thread_id":"t"}"#;
    let claude_result =
        r#"{"type":"result","subtype":"success","is_error":false,"result":"Done."}"#;
    let claude_structured = format!(
        r#"{{"type":"result","subtype":"success","is_error":false,"result":"","structured_output":{envelope}}}"#
    );
    let assistant_stream = [
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"First."}]}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Second"},{"type":"tool_use","name":"Bash"},{"type":"text","text":"part."}]}}"#,
        r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"quoted"}]}}"#,
    ]
    .join("\n");
    let envelope_after_chatter = format!("{{\"type\":\"system\"}}\n{envelope}\n");

    let cases: [(&str, &str, Option<&str>); 9] = [
        ("codex", &codex_stream, Some("Reading the config.")),
        ("codex", codex_without_message, None),
        ("claude", claude_result, Some("Done.")),
        ("claude", &claude_structured, Some(envelope)),
        ("claude", &assistant_stream, Some("Second\npart.")),
        ("claude", &envelope_after_chatter, Some(envelope)),
        ("claude", envelope, Some(envelope)),
        ("claude", "  the host is fine\n", Some("the host is fine")),
        ("claude", "\n", None),
    ];
    for (provider, stdout, expected) in cases {
        assert_eq!(
            latest_assistant_message(
                orbit_types::workflow::activity_job::Provider::parse(provider).unwrap(),
                stdout.as_bytes()
            )
            .as_deref(),
            expected,
            "{provider} output: {stdout}"
        );
    }
}
