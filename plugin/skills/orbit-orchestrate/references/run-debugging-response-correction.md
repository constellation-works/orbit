# Inspect an agent response-correction round

## Bounded response-correction rounds

A read-only activity (such as the task pilot) declaring a `response_correction`
policy gets a bounded second chance when its reply is rejected for formatting
alone; only read-only activities declare it, so a correction never repeats a
mutation. The parser stays the authority: the rejected reply never becomes a
result.

A fresh invocation with the same crew, tools and sandbox runs within the unspent
wall-clock budget, and succeeds only if its own reply parses. This is not step
recovery and never extends the budget.

The fresh invocation receives one `rejection`:

- `contradictory_reply`: the reply said success and also carried an error object.
- `missing_envelope`: a clean turn ended in prose or a malformed reply with no valid completion envelope (and the stdout capture was not truncated), so none of it counts yet; the correction needs a complete valid envelope.
- `structured_output_retry_exhausted`: the provider spent its formatting retries; the request carries only the terminal diagnostic, no answer.

A requested correction that cannot start records one `refusal`:

- `rounds_exhausted`: the step already spent its `max_rounds`.
- `wall_clock_exhausted`: less than the policy's minimum budget remained.

### Read a correction without re-running

Don't re-run the activity to see whether a correction happened; inspect the finished step:

```bash
orbit run show <run_id> --json
orbit run show <run_id> -s <step_id> --json
```

The step output carries `response_correction` with `rounds`, `max_rounds`, `refusal` (null when the last request ran), `original_error` and `original_stdout_blob_ref`. `rounds: 0` with a `refusal` means the first rejection was never corrected; `rounds >= 1` means at least one fresh invocation ran.

A still-failing step appends `after N response correction(s)` to its message, `(correction refused: <code>)` when a refusal stopped the loop, and the original error after `original error before correction:`. The rejected reply's trace and stdout blob stay in the captured output; compare `original_stdout_blob_ref` with the latest invocation before concluding what the agent said.
