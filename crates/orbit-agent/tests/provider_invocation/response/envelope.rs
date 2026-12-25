//! Response discovery, failure synthesis and billing through ParsedStdout.

mod limits {
    use orbit_agent::ParsedStdout;
    use orbit_types::tool::ExecutionResult;
    use serde_json::{Value, json};

    fn exec(stdout: &str, exit_code: Option<i32>) -> ExecutionResult {
        ExecutionResult {
            success: exit_code == Some(0),
            timed_out: false,
            stdout: stdout.to_string(),
            stderr: String::new(),
            exit_code,
            duration_ms: 12,
            output: None,
        }
    }

    fn assert_limit_error(error: &orbit_common::OrbitError) {
        let message = error.to_string();
        assert!(
            message.contains("response envelope discovery exceeded a work limit"),
            "expected an explicit discovery-limit failure, got {message}"
        );
    }

    fn dummy_object(width: usize) -> Value {
        let mut map = serde_json::Map::new();
        for index in 0..width {
            map.insert(format!("k{index}"), json!(index));
        }
        Value::Object(map)
    }

    #[test]
    fn exhausted_limits_do_not_synthesize_success() {
        let stdout = json!({
            "is_error": true,
            "subtype": "error_max_turns",
            "terminal_reason": "max_turns",
            "structured_output": dummy_object(70_000)
        })
        .to_string();
        let error = ParsedStdout::parse(&stdout)
            .parse_and_validate(&exec(&stdout, Some(0)))
            .expect_err("limit exhaustion is a parse failure");
        // The public entry point performs synthesis internally; returning this
        // discovery error proves it did not synthesize an outcome.
        assert_limit_error(&error);
    }
}

mod structured_output {
    use orbit_agent::{AgentResponseStatus, ParsedStdout};

    use orbit_types::tool::ExecutionResult;

    fn exec(stdout: &str, stderr: &str, exit_code: Option<i32>, success: bool) -> ExecutionResult {
        ExecutionResult {
            success,
            timed_out: false,
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            exit_code,
            duration_ms: 96_110,
            output: None,
        }
    }

    /// The safety invariant, stated as a test: the wrapper fields this task
    /// introduced are diagnostic only. No combination of them — and no exit
    /// code — may manufacture a success.
    #[test]
    fn no_wrapper_signal_combination_can_synthesize_a_success() {
        for is_error in [true, false] {
            for subtype in ["success", "error_max_turns", "error_during_execution"] {
                for terminal_reason in ["completed", "max_turns", "cancelled"] {
                    let stdout = serde_json::json!({
                        "is_error": is_error,
                        "subtype": subtype,
                        "terminal_reason": terminal_reason,
                        "result": "durable work was persisted and the task looks done"
                    })
                    .to_string();

                    for exit_code in [Some(0), Some(1)] {
                        let synthesized = ParsedStdout::parse(&stdout).parse_and_validate(&exec(
                            &stdout,
                            "",
                            exit_code,
                            exit_code == Some(0),
                        ));
                        if let Ok((envelope, status, _)) = synthesized {
                            assert_eq!(
                                status,
                                AgentResponseStatus::Failed,
                                "is_error={is_error} subtype={subtype} \
                                 terminal_reason={terminal_reason} exit={exit_code:?}"
                            );
                            assert_eq!(envelope.status, "failed");
                        }
                        // The completion guard never passes without an
                        // envelope, whatever the wrapper claims.
                        assert!(
                            ParsedStdout::parse(&stdout)
                                .response_envelope_protocol_check()
                                .is_err()
                        );
                    }
                }
            }
        }
    }

    /// Live `jrun-20260813-0451-3` shape: Claude's constrained decoder emitted
    /// the JSON *string* `"null"` for `error` in both `structured_output` and
    /// the embedded `result` string. Wrapper signals are a normal completion
    /// (`is_error=false`, `subtype=success`, `terminal_reason=completed`,
    /// `stop_reason=tool_use`). On agent-main this missed the envelope; after
    /// [ORB-10770] it must parse as success and keep the inner `result`.
    fn claude_json_schema_wrapper_error_string_null() -> String {
        let inner = serde_json::json!({
            "schemaVersion": 1,
            "status": "success",
            "result": {
                "task_id": "ORB-10761",
                "summary": "narrowed the checkoutless-client guard"
            },
            "error": "null"
        });
        serde_json::json!({
            "is_error": false,
            "stop_reason": "tool_use",
            "terminal_reason": "completed",
            "subtype": "success",
            "result": inner.to_string(),
            "structured_output": {
                "schemaVersion": 1,
                "status": "success",
                "result": {
                    "task_id": "ORB-10761",
                    "summary": "narrowed the checkoutless-client guard"
                },
                "error": "null"
            }
        })
        .to_string()
    }

    #[test]
    fn claude_json_schema_wrapper_with_error_string_null_parses_as_success() {
        let stdout = claude_json_schema_wrapper_error_string_null();
        let (envelope, status, _) = ParsedStdout::parse(&stdout)
            .parse_and_validate(&exec(&stdout, "", Some(0), true))
            .expect("live jrun-20260813-0451-3 wrapper with error string \"null\" is an envelope");

        assert_eq!(status, AgentResponseStatus::Success);
        assert_eq!(envelope.status, "success");
        assert!(envelope.error.is_none(), "string \"null\" is absent error");
        let result = envelope.result.expect("inner result object is kept");
        assert_eq!(result["task_id"], "ORB-10761");
        assert_eq!(result["summary"], "narrowed the checkoutless-client guard");
        ParsedStdout::parse(&stdout)
            .response_envelope_protocol_check()
            .expect("string-null error still satisfies the frame");
    }
}

mod usage {
    use serde_json::json;

    use orbit_types::telemetry::TokenUsage;
    use orbit_types::workflow::activity_job::Provider;

    use crate::response::execution;
    use orbit_agent::{ParsedStdout, normalize_cli_stdout, project_cli_response};

    #[test]
    fn claude_model_usage_is_not_added_on_top_of_sibling_usage() {
        // Live shape from jrun-20260720-0150-3 (Claude `--output-format json`).
        // `usage` and `modelUsage` describe the same billed session; summing
        // both used to persist 2x cache_read (ORB-10906). The usage rollup
        // also carries the cache-creation TTL split that modelUsage lacks.
        let mut wrapper = json!({
            "type": "result",
            "num_turns": 107,
            "usage": {
                "input_tokens": 212,
                "output_tokens": 46_418,
                "cache_read_input_tokens": 11_470_771,
                "cache_creation_input_tokens": 148_874,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 51,
                    "ephemeral_1h_input_tokens": 148_823,
                }
            },
            "modelUsage": {
                "claude-haiku-4-5-20251001": {
                    "inputTokens": 3856,
                    "outputTokens": 17,
                    "cacheReadInputTokens": 0,
                    "cacheCreationInputTokens": 0,
                    "costUSD": 0.003941,
                },
                "claude-sonnet-5": {
                    "inputTokens": 212,
                    "outputTokens": 46_418,
                    "cacheReadInputTokens": 11_470_771,
                    "cacheCreationInputTokens": 148_874,
                    "costUSD": 5.031381,
                }
            }
        });

        // Supply the completion frame required by the public response boundary;
        // the captured usage and modelUsage counters remain unchanged.
        wrapper["result"] = json!({"schemaVersion":1,"status":"success","result":{},"error":null})
            .to_string()
            .into();
        let stdout = wrapper.to_string();
        let (_, _, trace) = ParsedStdout::parse(&stdout)
            .parse_and_validate(&execution(stdout.clone()))
            .expect("usage capture parses");
        assert_eq!(
            trace.usage,
            TokenUsage {
                input: 212,
                cache_read: 11_470_771,
                cache_create: 51,
                cache_create_1h: 148_823,
                output: 46_418,
            }
        );
    }

    #[test]
    fn claude_model_usage_precedes_partial_usage_with_cache_ttl_split() {
        // Live shape from jrun-20261209-0850-c5: `usage` covers only part of
        // the run while `modelUsage` carries the full billed totals and the
        // five-minute / one-hour cache write split. `thinkingTokens` in
        // `modelUsage` is already included in `outputTokens` and must not be
        // added a second time.
        let answer = json!({"schemaVersion": 1, "status": "success", "result": {}, "error": null});
        let wrapper = json!({
            "type": "result",
            "total_cost_usd": 23.74,
            "result": answer.to_string(),
            "usage": {
                "input_tokens": 112,
                "output_tokens": 47_029,
                "output_tokens_details": {"thinking_tokens": 12_000},
                "cache_read_input_tokens": 5_702_606,
                "cache_creation_input_tokens": 156_338,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 6_338,
                    "ephemeral_1h_input_tokens": 150_000,
                }
            },
            "modelUsage": {
                "claude-opus-5-5": {
                    "inputTokens": 8_544,
                    "outputTokens": 211_381,
                    "thinkingTokens": 48_000,
                    "cacheReadInputTokens": 55_158_673,
                    "cacheCreationInputTokens": 1_595_946,
                    "cacheCreationEphemeral5mInputTokens": 45_946,
                    "cacheCreationEphemeral1hInputTokens": 1_550_000,
                    "costUSD": 23.74,
                }
            }
        });
        let stdout = wrapper.to_string();
        let (_, _, trace) = ParsedStdout::parse(&stdout)
            .parse_and_validate(&execution(stdout.clone()))
            .expect("modelUsage capture parses");
        assert_eq!(
            trace.usage,
            TokenUsage {
                input: 8_544,
                cache_read: 55_158_673,
                cache_create: 45_946,
                cache_create_1h: 1_550_000,
                output: 211_381,
            }
        );
    }

    #[test]
    fn claude_equal_usage_and_model_usage_store_same_values_without_double_count() {
        let answer = json!({"schemaVersion": 1, "status": "success", "result": {}, "error": null});
        let wrapper = json!({
            "type": "result",
            "total_cost_usd": 0.3956104,
            "result": answer.to_string(),
            "usage": {
                "input_tokens": 2,
                "output_tokens": 14_159,
                "output_tokens_details": {"thinking_tokens": 500},
                "cache_read_input_tokens": 2_438,
                "cache_creation_input_tokens": 360_090,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 90,
                    "ephemeral_1h_input_tokens": 360_000,
                }
            },
            "modelUsage": {
                "claude-haiku-5-5": {
                    "inputTokens": 2,
                    "outputTokens": 14_159,
                    "thinkingTokens": 500,
                    "cacheReadInputTokens": 2_438,
                    "cacheCreationInputTokens": 360_090,
                    "cacheCreationEphemeral5mInputTokens": 90,
                    "cacheCreationEphemeral1hInputTokens": 360_000,
                    "costUSD": 0.3956104,
                }
            }
        });
        let stdout = wrapper.to_string();
        let (_, _, trace) = ParsedStdout::parse(&stdout)
            .parse_and_validate(&execution(stdout.clone()))
            .expect("equal usage capture parses");
        assert_eq!(
            trace.usage,
            TokenUsage {
                input: 2,
                cache_read: 2_438,
                cache_create: 90,
                cache_create_1h: 360_000,
                output: 14_159,
            }
        );
    }

    #[test]
    fn claude_missing_or_unsplit_model_usage_falls_back_to_usage_and_split() {
        let answer = json!({"schemaVersion": 1, "status": "success", "result": {}, "error": null});
        let usage_block = json!({
            "input_tokens": 112,
            "output_tokens": 47_029,
            "cache_read_input_tokens": 5_702_606,
            "cache_creation_input_tokens": 156_338,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 6_338,
                "ephemeral_1h_input_tokens": 150_000,
            }
        });
        let expected = TokenUsage {
            input: 112,
            cache_read: 5_702_606,
            cache_create: 6_338,
            cache_create_1h: 150_000,
            output: 47_029,
        };

        for (label, wrapper) in [
            (
                "no modelUsage",
                json!({
                    "type": "result",
                    "result": answer.to_string(),
                    "usage": usage_block,
                }),
            ),
            (
                "modelUsage without cache write split",
                json!({
                    "type": "result",
                    "result": answer.to_string(),
                    "usage": usage_block,
                    "modelUsage": {
                        "claude-opus-5-5": {
                            "inputTokens": 8_544,
                            "outputTokens": 211_381,
                            "cacheReadInputTokens": 55_158_673,
                            "cacheCreationInputTokens": 1_595_946,
                            "costUSD": 23.74,
                        }
                    }
                }),
            ),
        ] {
            let stdout = wrapper.to_string();
            let (_, _, trace) = ParsedStdout::parse(&stdout)
                .parse_and_validate(&execution(stdout.clone()))
                .expect("fallback capture parses");
            assert_eq!(trace.usage, expected, "{label}");
        }
    }

    #[test]
    fn claude_two_model_usage_sums_all_models_without_adding_sibling_usage() {
        let answer = json!({"schemaVersion": 1, "status": "success", "result": {}, "error": null});
        let wrapper = json!({
            "type": "result",
            "total_cost_usd": 23.74,
            "result": answer.to_string(),
            "usage": {
                "input_tokens": 112,
                "output_tokens": 47_029,
                "cache_read_input_tokens": 5_702_606,
                "cache_creation_input_tokens": 156_338,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 6_338,
                    "ephemeral_1h_input_tokens": 150_000,
                }
            },
            "modelUsage": {
                "claude-opus-5-5": {
                    "inputTokens": 8_000,
                    "outputTokens": 200_000,
                    "thinkingTokens": 30_000,
                    "cacheReadInputTokens": 50_000_000,
                    "cacheCreationInputTokens": 1_500_000,
                    "cacheCreationEphemeral5mInputTokens": 20_000,
                    "cacheCreationEphemeral1hInputTokens": 1_480_000,
                    "costUSD": 22.0,
                },
                "claude-haiku-5-5": {
                    "inputTokens": 544,
                    "outputTokens": 11_381,
                    "thinkingTokens": 1_000,
                    "cacheReadInputTokens": 5_158_673,
                    "cacheCreationInputTokens": 95_946,
                    "cacheCreationEphemeral5mInputTokens": 5_946,
                    "cacheCreationEphemeral1hInputTokens": 90_000,
                    "costUSD": 1.74,
                }
            }
        });
        let stdout = wrapper.to_string();
        let (_, _, trace) = ParsedStdout::parse(&stdout)
            .parse_and_validate(&execution(stdout.clone()))
            .expect("two-model capture parses");
        assert_eq!(trace.provider_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            trace.usage,
            TokenUsage {
                input: 8_544,
                cache_read: 55_158_673,
                cache_create: 25_946,
                cache_create_1h: 1_570_000,
                output: 211_381,
            }
        );

        // A second model with zero cache writes and no split keys still keeps
        // the summed `modelUsage` totals when the first model provides the split.
        let mut second_zero_cache = wrapper;
        second_zero_cache["modelUsage"]["claude-haiku-5-5"] = json!({
            "inputTokens": 544,
            "outputTokens": 11_381,
            "cacheReadInputTokens": 5_158_673,
            "cacheCreationInputTokens": 0,
            "costUSD": 1.74,
        });
        let stdout = second_zero_cache.to_string();
        let (_, _, trace) = ParsedStdout::parse(&stdout)
            .parse_and_validate(&execution(stdout.clone()))
            .expect("two-model zero-cache capture parses");
        assert_eq!(
            trace.usage,
            TokenUsage {
                input: 8_544,
                cache_read: 55_158_673,
                cache_create: 20_000,
                cache_create_1h: 1_480_000,
                output: 211_381,
            }
        );
    }

    #[test]
    fn resumed_claude_session_counts_only_each_calls_own_tokens_and_cost() {
        let answer = json!({"schemaVersion": 1, "status": "success", "result": {}, "error": null});
        let session_id = "sess-resumed-1";
        let first_model = json!({
            "inputTokens": 1_000,
            "outputTokens": 2_000,
            "thinkingTokens": 400,
            "cacheReadInputTokens": 50_000,
            "cacheCreationInputTokens": 10_000,
            "cacheCreationEphemeral5mInputTokens": 2_000,
            "cacheCreationEphemeral1hInputTokens": 8_000,
            "costUSD": 1.25,
        });
        let first_call = json!({
            "type": "result",
            "session_id": session_id,
            "total_cost_usd": 1.25,
            "result": answer.to_string(),
            "usage": {
                "input_tokens": 1_000,
                "output_tokens": 2_000,
                "cache_read_input_tokens": 50_000,
                "cache_creation_input_tokens": 10_000,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 2_000,
                    "ephemeral_1h_input_tokens": 8_000,
                }
            },
            "modelUsage": {
                "claude-opus-5-5": first_model.clone(),
            },
            "model_usage_since_last_result": {
                "claude-opus-5-5": first_model.clone(),
            }
        })
        .to_string();

        // Resumed call switches to Haiku: cumulative `modelUsage` and
        // `total_cost_usd` include call 1's restored spend, while
        // `model_usage_since_last_result` carries only call 2's spend.
        let second_model = json!({
            "inputTokens": 150,
            "outputTokens": 300,
            "thinkingTokens": 50,
            "cacheReadInputTokens": 12_000,
            "cacheCreationInputTokens": 1_500,
            "cacheCreationEphemeral5mInputTokens": 500,
            "cacheCreationEphemeral1hInputTokens": 1_000,
            "costUSD": 0.18,
        });
        let resumed_call = json!({
            "type": "result",
            "session_id": session_id,
            "total_cost_usd": 1.43,
            "result": answer.to_string(),
            "usage": {
                "input_tokens": 150,
                "output_tokens": 300,
                "cache_read_input_tokens": 12_000,
                "cache_creation_input_tokens": 1_500,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 500,
                    "ephemeral_1h_input_tokens": 1_000,
                }
            },
            "modelUsage": {
                "claude-opus-5-5": first_model.clone(),
                "claude-haiku-5-5": second_model.clone(),
            },
            "model_usage_since_last_result": {
                "claude-haiku-5-5": second_model,
            }
        })
        .to_string();

        let (_, _, first_trace) = ParsedStdout::parse(&first_call)
            .parse_and_validate(&execution(first_call.clone()))
            .expect("first call parses");
        let (_, _, resumed_trace) = ParsedStdout::parse(&resumed_call)
            .parse_and_validate(&execution(resumed_call.clone()))
            .expect("resumed call parses");

        assert_eq!(
            first_trace.provider_model.as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            resumed_trace.provider_model.as_deref(),
            Some("claude-haiku-5-5")
        );
        assert_eq!(
            first_trace.usage,
            TokenUsage {
                input: 1_000,
                cache_read: 50_000,
                cache_create: 2_000,
                cache_create_1h: 8_000,
                output: 2_000,
            }
        );
        assert_eq!(
            resumed_trace.usage,
            TokenUsage {
                input: 150,
                cache_read: 12_000,
                cache_create: 500,
                cache_create_1h: 1_000,
                output: 300,
            }
        );
        // First + resumed equal the cumulative session totals, never more.
        assert_eq!(first_trace.usage.input + resumed_trace.usage.input, 1_150);
        assert_eq!(
            first_trace.usage.cache_read + resumed_trace.usage.cache_read,
            62_000
        );
        assert_eq!(
            first_trace.usage.cache_create + resumed_trace.usage.cache_create,
            2_500
        );
        assert_eq!(
            first_trace.usage.cache_create_1h + resumed_trace.usage.cache_create_1h,
            9_000
        );
        assert_eq!(first_trace.usage.output + resumed_trace.usage.output, 2_300);

        let first_cost = first_trace.provider_cost_usd.expect("first cost");
        let resumed_cost = resumed_trace.provider_cost_usd.expect("resumed cost");
        assert!((first_cost - 1.25).abs() < 1e-12);
        assert!((resumed_cost - 0.18).abs() < 1e-12);
        assert!((first_cost + resumed_cost - 1.43).abs() < 1e-12);

        // An empty `model_usage_since_last_result` (`{}`) explicitly means zero
        // calls counted and must not fall back to restored `modelUsage` or
        // `total_cost_usd`.
        let zero_spend_resume = json!({
            "type": "result",
            "session_id": session_id,
            "total_cost_usd": 1.43,
            "result": answer.to_string(),
            "usage": {"input_tokens": 999, "output_tokens": 999},
            "modelUsage": {"claude-opus-5-5": first_model.clone()},
            "model_usage_since_last_result": {}
        })
        .to_string();
        let (_, _, zero_trace) = ParsedStdout::parse(&zero_spend_resume)
            .parse_and_validate(&execution(zero_spend_resume.clone()))
            .expect("zero-spend resume parses");
        assert_eq!(zero_trace.usage, TokenUsage::default());
        assert_eq!(zero_trace.provider_cost_usd, Some(0.0));
        assert_eq!(zero_trace.provider_model, None);

        // A model entry in `model_usage_since_last_result` missing `costUSD`
        // leaves provider cost unknown instead of falling back to cumulative
        // `total_cost_usd`.
        let missing_cost_resume = json!({
            "type": "result",
            "session_id": session_id,
            "total_cost_usd": 1.43,
            "result": answer.to_string(),
            "modelUsage": {"claude-opus-5-5": first_model},
            "model_usage_since_last_result": {
                "claude-haiku-5-5": {"inputTokens": 10, "outputTokens": 20}
            }
        })
        .to_string();
        let (_, _, missing_cost_trace) = ParsedStdout::parse(&missing_cost_resume)
            .parse_and_validate(&execution(missing_cost_resume.clone()))
            .expect("missing-cost resume parses");
        assert_eq!(missing_cost_trace.provider_cost_usd, None);
    }

    #[test]
    fn resumed_claude_call_with_subagents_records_its_own_subagent_tokens() {
        let answer = json!({"schemaVersion": 1, "status": "success", "result": {}, "error": null});
        let session_id = "sess-resumed-subagents";

        // Call 1 spent 1_000 input / 4_000 output on Opus ($2.00).
        let call1 = json!({
            "type": "result",
            "session_id": session_id,
            "total_cost_usd": 2.00,
            "result": answer.to_string(),
            "modelUsage": {
                "claude-opus-5-5": {
                    "inputTokens": 1_000,
                    "outputTokens": 4_000,
                    "thinkingTokens": 1_000,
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
                    "thinkingTokens": 1_000,
                    "cacheReadInputTokens": 40_000,
                    "cacheCreationInputTokens": 5_000,
                    "cacheCreationEphemeral5mInputTokens": 1_000,
                    "cacheCreationEphemeral1hInputTokens": 4_000,
                    "costUSD": 2.00,
                }
            }
        })
        .to_string();

        // Call 2 resumes the session. Main-loop `usage` is small (50 in / 200
        // out), while call 2 spawned both an Opus subagent and a Haiku
        // subagent. Cumulative `modelUsage` includes call 1 + call 2;
        // `model_usage_since_last_result` holds call 2 (main + subagents) only.
        let call2 = json!({
            "type": "result",
            "session_id": session_id,
            "total_cost_usd": 3.85,
            "result": answer.to_string(),
            "usage": {
                "input_tokens": 50,
                "output_tokens": 200,
                "cache_read_input_tokens": 3_000,
                "cache_creation_input_tokens": 500,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 100,
                    "ephemeral_1h_input_tokens": 400,
                }
            },
            "modelUsage": {
                "claude-opus-5-5": {
                    "inputTokens": 1_600,
                    "outputTokens": 6_500,
                    "thinkingTokens": 1_700,
                    "cacheReadInputTokens": 110_000,
                    "cacheCreationInputTokens": 11_000,
                    "cacheCreationEphemeral5mInputTokens": 2_500,
                    "cacheCreationEphemeral1hInputTokens": 8_500,
                    "costUSD": 3.50,
                },
                "claude-haiku-5-5": {
                    "inputTokens": 400,
                    "outputTokens": 1_200,
                    "thinkingTokens": 200,
                    "cacheReadInputTokens": 20_000,
                    "cacheCreationInputTokens": 3_000,
                    "cacheCreationEphemeral5mInputTokens": 600,
                    "cacheCreationEphemeral1hInputTokens": 2_400,
                    "costUSD": 0.35,
                }
            },
            "model_usage_since_last_result": {
                "claude-opus-5-5": {
                    "inputTokens": 600,
                    "outputTokens": 2_500,
                    "thinkingTokens": 700,
                    "cacheReadInputTokens": 70_000,
                    "cacheCreationInputTokens": 6_000,
                    "cacheCreationEphemeral5mInputTokens": 1_500,
                    "cacheCreationEphemeral1hInputTokens": 4_500,
                    "costUSD": 1.50,
                },
                "claude-haiku-5-5": {
                    "inputTokens": 400,
                    "outputTokens": 1_200,
                    "thinkingTokens": 200,
                    "cacheReadInputTokens": 20_000,
                    "cacheCreationInputTokens": 3_000,
                    "cacheCreationEphemeral5mInputTokens": 600,
                    "cacheCreationEphemeral1hInputTokens": 2_400,
                    "costUSD": 0.35,
                }
            }
        })
        .to_string();

        let (_, _, trace1) = ParsedStdout::parse(&call1)
            .parse_and_validate(&execution(call1.clone()))
            .expect("call 1 parses");
        let (_, _, trace2) = ParsedStdout::parse(&call2)
            .parse_and_validate(&execution(call2.clone()))
            .expect("call 2 parses");

        assert_eq!(trace2.provider_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            trace2.usage,
            TokenUsage {
                input: 1_000,
                cache_read: 90_000,
                cache_create: 2_100,
                cache_create_1h: 6_900,
                output: 3_700,
            }
        );
        // Combined session totals match call 2's cumulative `modelUsage`.
        assert_eq!(trace1.usage.input + trace2.usage.input, 2_000);
        assert_eq!(trace1.usage.cache_read + trace2.usage.cache_read, 130_000);
        assert_eq!(trace1.usage.cache_create + trace2.usage.cache_create, 3_100);
        assert_eq!(
            trace1.usage.cache_create_1h + trace2.usage.cache_create_1h,
            10_900
        );
        assert_eq!(trace1.usage.output + trace2.usage.output, 7_700);
        assert!(
            (trace1.provider_cost_usd.unwrap() + trace2.provider_cost_usd.unwrap() - 3.85).abs()
                < 1e-12
        );
    }

    #[test]
    fn claude_multi_result_stream_sums_deltas_or_reads_last_cumulative_model_usage() {
        let first_answer =
            json!({"schemaVersion": 1, "status": "success", "result": {"turn": 0}, "error": null});
        let final_answer =
            json!({"schemaVersion": 1, "status": "success", "result": {"turn": 1}, "error": null});

        // Modern resumed Claude stream with two `result` frames in one process
        // (prior restored session spend was 1_000 in / 2_000 out / $1.00 on Opus).
        let stream_with_deltas = [
            json!({"type": "system", "subtype": "init", "session_id": "sess-multi"}),
            json!({
                "type": "result",
                "result_index": 0,
                "total_cost_usd": 1.25,
                "result": first_answer.to_string(),
                "modelUsage": {
                    "claude-opus-5-5": {
                        "inputTokens": 1_200,
                        "outputTokens": 2_300,
                        "costUSD": 1.20,
                    },
                    "claude-haiku-5-5": {
                        "inputTokens": 50,
                        "outputTokens": 100,
                        "costUSD": 0.05,
                    },
                },
                "model_usage_since_last_result": {
                    "claude-opus-5-5": {
                        "inputTokens": 200,
                        "outputTokens": 300,
                        "costUSD": 0.20,
                    },
                    "claude-haiku-5-5": {
                        "inputTokens": 50,
                        "outputTokens": 100,
                        "costUSD": 0.05,
                    },
                }
            }),
            json!({
                "type": "assistant",
                "message": {"content": [{"type": "text", "text": "next"}]}
            }),
            json!({
                "type": "result",
                "result_index": 1,
                "total_cost_usd": 1.55,
                "result": final_answer.to_string(),
                "modelUsage": {
                    "claude-opus-5-5": {
                        "inputTokens": 1_200,
                        "outputTokens": 2_300,
                        "costUSD": 1.20,
                    },
                    "claude-haiku-5-5": {
                        "inputTokens": 350,
                        "outputTokens": 600,
                        "costUSD": 0.35,
                    },
                },
                "model_usage_since_last_result": {
                    "claude-haiku-5-5": {
                        "inputTokens": 300,
                        "outputTokens": 500,
                        "costUSD": 0.30,
                    },
                }
            }),
        ]
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");

        // Answer projection stays on the terminal `result` only.
        let projected = String::from_utf8(
            project_cli_response(Provider::Claude, stream_with_deltas.as_bytes()).into_owned(),
        )
        .expect("utf8 projected");
        let (projected_env, _, _) = ParsedStdout::parse(&projected)
            .parse_and_validate(&execution(projected.clone()))
            .expect("projected parses");
        assert_eq!(projected_env.result.unwrap()["turn"], 1);

        // Trace normalization retains both `result` lines and sums their deltas.
        let normalized = String::from_utf8(
            normalize_cli_stdout(Provider::Claude, stream_with_deltas.as_bytes()).into_owned(),
        )
        .expect("utf8 normalized");
        let (trace_env, _, trace) = ParsedStdout::parse(&normalized)
            .parse_and_validate(&execution(normalized.clone()))
            .expect("normalized parses");
        assert_eq!(trace_env.result.unwrap()["turn"], 1);
        assert_eq!(
            trace.usage,
            TokenUsage {
                input: 550,
                output: 900,
                ..Default::default()
            }
        );
        assert!((trace.provider_cost_usd.unwrap() - 0.55).abs() < 1e-12);
        // Haiku ($0.05 + $0.30 = $0.35) outspent Opus ($0.20) in this process.
        assert_eq!(trace.provider_model.as_deref(), Some("claude-haiku-5-5"));

        // A trailing hand-numbered error `result` lacking
        // `model_usage_since_last_result` must not re-add cumulative
        // `modelUsage` or `total_cost_usd` while answer projection still sees
        // only the failing terminal `result`.
        let stream_with_trailing_error = [
            json!({"type": "system", "subtype": "init", "session_id": "sess-multi"}),
            json!({
                "type": "result",
                "result_index": 0,
                "total_cost_usd": 1.20,
                "result": first_answer.to_string(),
                "modelUsage": {
                    "claude-opus-5-5": {
                        "inputTokens": 1_200,
                        "outputTokens": 2_300,
                        "costUSD": 1.20,
                    },
                },
                "model_usage_since_last_result": {
                    "claude-opus-5-5": {
                        "inputTokens": 200,
                        "outputTokens": 300,
                        "costUSD": 0.20,
                    },
                }
            }),
            json!({
                "type": "result",
                "is_error": true,
                "subtype": "error_during_execution",
                "total_cost_usd": 1.20,
                "modelUsage": {
                    "claude-opus-5-5": {
                        "inputTokens": 1_200,
                        "outputTokens": 2_300,
                        "costUSD": 1.20,
                    },
                }
            }),
        ]
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let projected_err = String::from_utf8(
            project_cli_response(Provider::Claude, stream_with_trailing_error.as_bytes())
                .into_owned(),
        )
        .expect("utf8 projected error");
        assert!(
            ParsedStdout::parse(&projected_err)
                .response_envelope_protocol_check()
                .is_err(),
            "terminal error result must not fall back to an earlier turn's envelope"
        );
        let normalized_err = String::from_utf8(
            normalize_cli_stdout(Provider::Claude, stream_with_trailing_error.as_bytes())
                .into_owned(),
        )
        .expect("utf8 normalized error");
        let err_trace = ParsedStdout::parse(&normalized_err).cli_invocation_trace(10);
        assert_eq!(
            err_trace.usage,
            TokenUsage {
                input: 200,
                output: 300,
                ..Default::default()
            }
        );
        assert_eq!(err_trace.provider_cost_usd, Some(0.20));

        // Older CLI stream without `model_usage_since_last_result`: cumulative
        // `modelUsage` across multiple `result` lines must read only the last
        // result, both through `normalize_cli_stdout` and directly via `ParsedStdout`.
        let legacy_result_0 = json!({
            "type": "result",
            "total_cost_usd": 0.20,
            "result": first_answer.to_string(),
            "modelUsage": {
                "claude-opus-5-5": {"inputTokens": 200, "outputTokens": 300, "costUSD": 0.20},
            }
        });
        let legacy_result_1 = json!({
            "type": "result",
            "total_cost_usd": 0.50,
            "result": final_answer.to_string(),
            "modelUsage": {
                "claude-opus-5-5": {"inputTokens": 500, "outputTokens": 800, "costUSD": 0.50},
            }
        });
        let legacy_stream = [
            json!({"type": "system", "subtype": "init"}),
            legacy_result_0.clone(),
            legacy_result_1.clone(),
        ]
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        let legacy_normalized = String::from_utf8(
            normalize_cli_stdout(Provider::Claude, legacy_stream.as_bytes()).into_owned(),
        )
        .expect("utf8 legacy normalized");
        let legacy_direct = format!("{legacy_result_0}\n{legacy_result_1}");
        for (label, raw) in [
            ("normalized stream", legacy_normalized),
            ("direct results", legacy_direct),
        ] {
            let (_, _, trace) = ParsedStdout::parse(&raw)
                .parse_and_validate(&execution(raw.clone()))
                .expect("legacy multi-result parses");
            assert_eq!(
                trace.usage,
                TokenUsage {
                    input: 500,
                    output: 800,
                    ..Default::default()
                },
                "{label}"
            );
            assert_eq!(trace.provider_cost_usd, Some(0.50), "{label}");
        }
    }

    #[test]
    fn claude_model_usage_short_cache_split_keeps_remainder_at_5m() {
        let answer = json!({"schemaVersion": 1, "status": "success", "result": {}, "error": null});
        let cases = [
            (
                "short split with zero 5m",
                json!({
                    "inputTokens": 100,
                    "outputTokens": 50,
                    "cacheReadInputTokens": 200,
                    "cacheCreationInputTokens": 1_000,
                    "cacheCreationEphemeral5mInputTokens": 0,
                    "cacheCreationEphemeral1hInputTokens": 400,
                }),
                (600, 400),
                false,
            ),
            (
                "short split with nonzero 5m",
                json!({
                    "inputTokens": 100,
                    "outputTokens": 50,
                    "cacheReadInputTokens": 200,
                    "cacheCreationInputTokens": 1_000,
                    "cacheCreationEphemeral5mInputTokens": 150,
                    "cacheCreationEphemeral1hInputTokens": 400,
                }),
                (600, 400),
                false,
            ),
            (
                "all-zero split",
                json!({
                    "inputTokens": 100,
                    "outputTokens": 50,
                    "cacheReadInputTokens": 200,
                    "cacheCreationInputTokens": 1_000,
                    "cacheCreationEphemeral5mInputTokens": 0,
                    "cacheCreationEphemeral1hInputTokens": 0,
                }),
                (1_000, 0),
                false,
            ),
            (
                "partial split omitting 5m key",
                json!({
                    "inputTokens": 100,
                    "outputTokens": 50,
                    "cacheReadInputTokens": 200,
                    "cacheCreationInputTokens": 1_000,
                    "cacheCreationEphemeral1hInputTokens": 400,
                }),
                (600, 400),
                false,
            ),
            (
                "exact split",
                json!({
                    "inputTokens": 100,
                    "outputTokens": 50,
                    "cacheReadInputTokens": 200,
                    "cacheCreationInputTokens": 1_000,
                    "cacheCreationEphemeral5mInputTokens": 250,
                    "cacheCreationEphemeral1hInputTokens": 750,
                }),
                (250, 750),
                false,
            ),
            (
                "short split in model_usage_since_last_result",
                json!({
                    "inputTokens": 100,
                    "outputTokens": 50,
                    "cacheReadInputTokens": 200,
                    "cacheCreationInputTokens": 1_000,
                    "cacheCreationEphemeral5mInputTokens": 0,
                    "cacheCreationEphemeral1hInputTokens": 400,
                }),
                (600, 400),
                true,
            ),
        ];

        for (label, model_entry, (expected_5m, expected_1h), use_since_last) in cases {
            let mut wrapper = json!({
                "type": "result",
                "result": answer.to_string(),
                "modelUsage": {
                    "claude-opus-5-5": model_entry.clone(),
                },
            });
            if use_since_last {
                wrapper["model_usage_since_last_result"] = json!({
                    "claude-opus-5-5": model_entry,
                });
            }
            let stdout = wrapper.to_string();
            let (_, _, trace) = ParsedStdout::parse(&stdout)
                .parse_and_validate(&execution(stdout.clone()))
                .expect("modelUsage capture parses");
            assert_eq!(
                trace.usage,
                TokenUsage {
                    input: 100,
                    cache_read: 200,
                    cache_create: expected_5m,
                    cache_create_1h: expected_1h,
                    output: 50,
                },
                "{label}"
            );
            assert_eq!(
                trace.usage.cache_create + trace.usage.cache_create_1h,
                1_000,
                "{label}: cache-write total matches cacheCreationInputTokens"
            );
        }
    }

    #[test]
    fn claude_unsplit_since_last_map_takes_1h_writes_from_sibling_usage() {
        let answer = json!({"schemaVersion": 1, "status": "success", "result": {}, "error": null});
        let model = |input: u64, cache_create: u64| {
            json!({
                "inputTokens": input,
                "outputTokens": 50,
                "cacheReadInputTokens": 200,
                "cacheCreationInputTokens": cache_create,
                "costUSD": 0.5,
            })
        };
        let cases = [
            (
                "map equals usage",
                json!({"claude-opus-5-5": model(100, 7_875)}),
                TokenUsage {
                    input: 100,
                    cache_read: 200,
                    cache_create: 875,
                    cache_create_1h: 7_000,
                    output: 50,
                },
            ),
            (
                "map exceeds usage",
                json!({
                    "claude-opus-5-5": model(100, 7_875),
                    "claude-haiku-5-5": model(400, 3_000),
                }),
                TokenUsage {
                    input: 500,
                    cache_read: 400,
                    cache_create: 3_875,
                    cache_create_1h: 7_000,
                    output: 100,
                },
            ),
        ];

        for (label, since_last, expected) in cases {
            let result = json!({
                "type": "result",
                "result": answer.to_string(),
                "usage": {
                    "input_tokens": 100,
                    "output_tokens": 50,
                    "cache_read_input_tokens": 200,
                    "cache_creation_input_tokens": 7_875,
                    "cache_creation": {
                        "ephemeral_5m_input_tokens": 875,
                        "ephemeral_1h_input_tokens": 7_000,
                    }
                },
                "model_usage_since_last_result": since_last,
            });
            // A top-level result and one inside a provider frame container are
            // read by different paths.
            for document in [result.clone(), json!({"data": result})] {
                let stdout = document.to_string();
                let (_, _, trace) = ParsedStdout::parse(&stdout)
                    .parse_and_validate(&execution(stdout.clone()))
                    .expect("unsplit capture parses");
                assert_eq!(trace.usage, expected, "{label}");
            }
        }
    }
}
