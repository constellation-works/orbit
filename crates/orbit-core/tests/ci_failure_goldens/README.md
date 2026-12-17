# CI log fixture goldens

These are sanitized, captured-shape excerpts reconstructed from the historical
runner samples in the former regression unit tests, rather than new live GitHub
reads. Repository names are fixture placeholders such as `acme/orbit` and
`openai/orbit`; credentials are masks or visibly synthetic repeated-character
tokens. No real credential was copied.

JSON fixture names map to the retired unit tests below. A `/suffix` names a
variant of that regression. Log arrays and streamed `parts` concatenate strings and
`{"text": "...", "repeat": N}` segments, keeping large source/retention-limit
fixtures small on disk. The fixtures vary chunk boundaries, ANSI, Unicode,
checkout attribution, omitted source, command completeness, rerun metadata,
endpoint validation, and synthetic credential boundaries.

`make goldens` verifies these contracts; `make goldens UPDATE=1` regenerates
them. Review the parsed JSON diff before accepting an update. Outputs snapshot
parser results and retained evidence, not task descriptions or prompt prose.

The separate core integration binary drives `EngineHost::run_deterministic`
over a `Run` with `file_ci_failure_tasks`, then reads the filed task. A case
with `"collect": true` instead serves each log, built from string and
`{"text", "repeat"}` parts, through a substitute `gh` as one agent-main job's
`--log-failed` output, runs host collection (`collect_ci_evidence`) over a
local bare `origin`, then files that snapshot; its golden also records the
diagnostic collection bound. `sweep.rs` holds that harness, the multi-sweep
escalation test and the retired-ref investigation budget test. It also checks
that dynamic GitHub-managed Dependabot updates are audited as skipped
without blocking real repository failures or pull-request CI on Dependabot branches.
Every scenario has an isolated store; reruns within a scenario verify persisted deduplication.
`first_batch` submits distinct diagnostics together, as the original tests did,
so pre-existing owner similarity cannot suppress the second diagnostic. It
re-executes in a child with cleared authority, disposable HOME and a 120-second
deadline, with kill/reap on exit. There was no existing CI-filing integration
binary to extend. `parsed.json` records signatures, retained log bodies,
fallback/note flags, filed counts and dedupe keys, omitting allocated task IDs.

The same integration target also checks compiler-owner continuity across
checkout and source-coordinate changes, observation-comment idempotency,
closed owners, and equality of complete code/message/file-path diagnostic
sets. Open-owner identity is retained separately from the bounded description
excerpt; legacy excerpts are accepted only when they reproduce the stored
exact-cause digest. These behavioral cases do not require snapshot updates.

The log-signature unit tests were retired; these goldens are their only
guard. The mapping records which fixture replaced each one.

| Former test file | Regression / fixture prefix | Golden |
| --- | --- | --- |
| `log_signature.rs` | `excerpt_keeps_the_run_command_and_trailing_error_not_the_env_dump` | `parsed.json` |
| `log_signature.rs` | `excerpt_without_an_error_anchor_says_so_and_still_shows_the_command` | `parsed.json` |
| `log_signature.rs` | `error_signature_prefers_an_annotated_error_over_a_checkout_commit_message` | `parsed.json` |
| `log_signature.rs` | `generic_runner_trailer_does_not_collapse_distinct_unannotated_diagnostics` | `parsed.json` |
| `log_signature.rs` | `checkout_commit_message_containing_failure_is_not_the_signature` | `parsed.json` |
| `log_signature.rs` | `same_failure_under_a_different_commit_message_reuses_the_failure_key` | `parsed.json` |
| `log_signature.rs` | `passing_test_names_with_error_words_are_not_the_signature` | `parsed.json` |
| `log_signature.rs` | `distinct_rust_panics_with_the_same_passing_preamble_keep_distinct_keys` | `parsed.json` |
| `log_signature.rs` | `colored_and_uncolored_nextest_cancellation_share_the_fail_identity` | `parsed.json` |
| `log_signature.rs` | `a_truncated_escape_before_a_multibyte_character_still_files` | `parsed.json` |
| `log_signature.rs` | `nextest_fail_durations_do_not_fragment_one_regression` | `parsed.json` |
| `log_signature.rs` | `distinct_nextest_fail_lines_in_the_same_job_keep_distinct_keys` | `parsed.json` |
| `log_signature.rs` | `cargo_test_failed_trailer_does_not_outrank_the_panic` | `parsed.json` |
| `log_signature.rs` | `golden_assertion_help_text_does_not_outrank_the_failing_test_name` | `parsed.json` |
| `log_signature.rs` | `wrangler_error_outranks_generic_npx_process_failed` | `parsed.json` |
| `log_signature.rs` | `generic_only_truncated_excerpt_labels_step_name_fallback` | `parsed.json` |

Printed-command provenance cases reconstruct the observed missing-helper / exit
127 shape as fixture data. They distinguish printed command bodies in successful
setup and failing steps from emitted annotations, compiler diagnostics, panic,
libtest and nextest identities, including ANSI and runner columns. A cleanup
tail must not hide the selected emitted diagnostic. Unclosed displays and orphan
closing delimiters retain context and use the existing step fallback rather
than turning source into a cause. Older synthetic single-line command fixtures
now include the runner display closing delimiter before runtime output; that
repairs their log shape without changing their original behavioral guarantee.
The public engine PR completion regression independently checks the bounded
repair mandate and refuses incomplete/truncated attribution.

The supply-chain fixtures reconstruct a passing `check-error-translation.sh`
guard timing followed 830 lines later by cargo-deny's labelled diagnostic and a
nonzero supply-chain phase exit. The companion case puts guard identifiers and
environment names after a bare diagnostic. Both exercise filing, signature and
bounded excerpt selection, without a live GitHub or cargo-deny dependency.

| Surface | Fixture | Snapshot |
|---|---|---|
| CI filing | `supply_chain_diagnostic_outranks_passing_guard_timings` | `parsed.json` |
| CI filing | `guard_identifiers_after_diagnostic_do_not_replace_it` | `parsed.json` |

Signatures prefer compiler, test/panic and runner annotations before labelled
diagnostics and bare markers; ties select the last diagnostic before process
exit. Marker words inside identifiers or paths do not qualify. Existing red-run
sweep identities may re-key once as the selected signature changes. Persisted
compiler-owner and per-job test-owner lookups retain the shipped first-match
substring algorithm.
