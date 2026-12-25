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

    use crate::response::execution;
    use orbit_agent::ParsedStdout;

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
}
