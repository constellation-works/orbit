# orbit-agent

Provider CLI runtimes and audit contracts for Orbit. Provider adapters drive
`claude`, `codex`, `copilot`, `gemini`, `agy`, `grok`, `ollama` and
`muse` through subprocess command
descriptors. A descriptor sends the prompt on stdin, or, for a CLI that cannot
read stdin (`muse`), names a prompt-file flag the engine fills with a private
file path.
The engine runs those descriptors through `orbit-exec`; stdout helpers project
provider answers into Orbit response envelopes and diagnostics.

## Response selection

`ParsedStdout` uses the same bounded discovery for status, declared failure,
completion-protocol checks and result parsing. Complete JSON documents and
arrays are searched newest first. JSON-encoded answer strings and answers with
surrounding prose select the last complete envelope too; warning lines cannot
make an earlier success override a terminal failure or timeout. Within provider
wrapper objects, preferred answer fields (starting with `structured_output`)
retain priority over other fields.

Selection recognizes a complete object with `schemaVersion` and `status` keys
before validating their types or any payload fields. A malformed terminal
candidate cannot be skipped in favor of an earlier or nested response. The
completion-protocol check validates only the schema version and status token;
result parsing also deserializes the selected payload and rejects invalid error
or duration fields. Status and failure peeks retain the terminal declaration
when readable, even if its other fields are invalid. An explicit candidate also
prevents an abnormal provider wrapper from synthesizing a replacement failure.

Discovery caps JSON parse attempts and visited nodes. Exhausting either budget
returns a protocol error, with no peeked status or failure, rather than returning
an earlier envelope or synthesizing an outcome. Surrounding prose never supplies
response fields.

Invocation usage reads counter blocks and known provider metadata containers,
including Codex terminal usage, Copilot usage events and Gemini model stats.
Tool inputs and outputs, reasoning, conversation histories and quoted provider
streams cannot supply counters. A complete Orbit answer envelope can declare
usage directly or on its immediate result object; deeper result data is ignored.
Declared counters are a compatibility fallback only when the capture contains no
provider counters. Direct, named and model rollups take precedence, including
explicit zeroes and counters in separate provider frames.
When Claude's `result` frames carry `model_usage_since_last_result`, Orbit
counts tokens, `provider_cost_usd` (summing each model's `costUSD`), and
`provider_model` exclusively from `model_usage_since_last_result` rather than
the session-cumulative `modelUsage` and `total_cost_usd` fields. Because
`model_usage_since_last_result` covers only the calls executed by the current
process since its previous result (including that call's subagents) and omits
spend restored by `--resume`, a first invocation and any resumed invocations of
the same session sum to the session total without double-counting; an empty
`{}` records zero tokens and `0.0` cost rather than falling back to restored
session totals, and a multi-result stream sums every result's delta while
answer projection stays on the terminal `result`.

When a `model_usage_since_last_result` map has no 5m/1h split (Claude CLI
2.1.310), every token total still comes from the map. The 1-hour count of that
result's sibling `usage`, capped at the map's cache-write total, is counted in
the 1-hour bucket, and the remaining cache writes in the 5-minute bucket. This
is exact when both report the same cache writes. When the map reports more (for
example when subagents ran), 1-hour writes that `usage` does not cover are
counted at the 5-minute rate.

When `model_usage_since_last_result` is absent (older CLIs or `--output-format
json`), Orbit reads only the terminal `result` frame so cumulative within-process
`modelUsage` is not double-counted: `modelUsage` takes precedence over its
sibling `usage` rollup whenever it retains the separate five-minute and
one-hour cache creation counts (`cacheCreationEphemeral5mInputTokens` and
`cacheCreationEphemeral1hInputTokens`), or when `usage` carries no split to
lose, and `total_cost_usd` supplies `provider_cost_usd`. When `modelUsage` is
absent or omits the split on an older CLI while `usage` provides it, Orbit
falls back to `usage` and its split; the two sources are never summed. When
`model_usage_since_last_result` or `modelUsage` names multiple models, Orbit
sums every model's token buckets (including each model's five-minute and
one-hour cache creation counts) into the invocation's single `TokenUsage`
total, while `provider_model` records the unique highest-`costUSD` model. When
a `modelUsage` or `model_usage_since_last_result` entry's 5m and 1h counts sum
to less than its `cacheCreationInputTokens`, the unattributed remainder is
counted in the 5-minute bucket. Raw Codex tool events remain available to
invocation tracing.

Codex prompt-tier evidence reads every request after the session rollout's latest
`task_started`, retaining the running-total deduplication across resumes. Earlier
turns never contribute premiums to the current invocation. A missing turn boundary
or stdout `turn.started` leaves per-request usage unknown. A truncated stdout
capture can still identify the thread and turn from its retained prefix; the
rollout supplies all current-turn requests, including those lost from stdout.

## Provider boundary tests

`./scripts/build-budget.py -- cargo test -p orbit-agent --test provider_invocation`
runs one integration binary on Unix. Recording shell executables exercise every
CLI adapter's public `Agent` invocation.
`Provider::ALL` requires a CLI fixture or a structured unsupported-provider
error, including the persisted `openai_compat` provider value.

The CLI fixture launches descriptors with the shared
`orbit_common::security::child_env` allowlist, checking prompt delivery, model
and effort flags, admitted context, and exclusion of ambient credentials and
privilege variables. Each case runs in an isolated child with a disposable home
under `.orbit/tmp`, synthetic secrets, and bounded process waits. The fixtures
use `/bin/sh`, `/bin/cat` and `/usr/bin/env`; they need no installed provider,
external network or provider credentials. Engine-specific sandbox selection
and environment overrides remain engine responsibilities.

## Audit contracts

`loop_engine::audit` provides `AuditSink::write_blob`, `InMemorySink`,
`NullSink`, and the shared `BlobStore` re-export. The retired HTTP agent loop's
historical `loop_event` rows remain opaque persisted payloads; these sinks
only write blobs.

The runtime's SQLite-backed sink lives in `orbit-engine`. Payload bodies are
stored separately under `.orbit/state/audit/blobs/`, keyed by their redacted
content hash. Blob writes use the common crate's redaction at write time,
before hashing and persistence. The boundary tests also verify sink redaction.

The complete redaction contract lives in
[`artifact-redaction.md`](../../docs/design/auditability/specs/artifact-redaction.md).

## Dependency direction

`orbit-common`, `orbit-types` → `orbit-agent` → `orbit-engine`.
