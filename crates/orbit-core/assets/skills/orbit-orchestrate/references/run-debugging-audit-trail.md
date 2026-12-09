# Trace a failure through audit files and logs

## Read The V2 Audit Trail

Audit events live in SQLite; inspect them with `orbit run events` and `orbit run trace`:

```bash
orbit run events <run_id> --json
orbit run trace <run_id>
orbit run events <run_id> -s <step_id> --json
orbit run events <run_id> --type cli.invocation.finished --json
orbit run events <run_id> --json | rg 'failed|error|recovery|cli.invocation|step.started|step.finished|activity.started|activity.finished|run.finished'
```

| Event interpretation |
|---|
| `run.started`/`run.finished` bound the run; `step.started`/`step.finished` bound job steps; `activity.started`/`activity.finished` mark activity execution and its deterministic vs agent-loop type; `cli.invocation.started`/`.finished` give provider command, model, cwd, timeout, exit code and stdout/stderr blob refs; `step.recovery_attempted` shows whether recovery ran and completed; `decision` is the decision-file verdict and `retry_admitted` the final host admission (the host can still refuse a verified `retry`); `step.post_recovery_attempt` records the retry outcome separately, absent when no attempt ran. A failed recovery can be secondary; diagnose the original failed step first. |

## Read Logs And Blobs

Prefer `orbit run logs` for captured stdout/stderr. For other blob references, map the hash to `.orbit/state/audit/blobs/<first-two-hex>/<full-hash>` and read it through `gzip -cdf`, which also passes through legacy plain-text files.

```bash
blob=<blob_ref>
blob_path=".orbit/state/audit/blobs/${blob:0:2}/$blob"
gzip -cdf < "$blob_path" | sed -n '1,220p'
gzip -cdf < "$blob_path" | rg -n 'error|failed|panic|conflict|Validation|Outcome|execution_summary|git push|pr_open|rebase|ModelNotFound'
```

Never paste huge transcripts to the human; summarize the decisive lines and name the blob/command source.

In CI-failure sweeps, checkout identity is separate runner-log evidence, not the
API event or pull-request head SHA. The collector streams the full log, keeps a
bounded human excerpt, and scans at most 8 MiB for checkout evidence. Treat
`checkout_identity.state: incomplete`, `missing`, or `ambiguous` as a
diagnostic; never fill it from another SHA field.

## Distinguish Failure Classes

- **Implementation failure:** the agent loop exited nonzero or reported a failed envelope during `implement_one`.
- **Validation failure:** implementation completed but the repo's build, format, test or a task-specific validation command failed.
- **Git/branch failure:** `git_push`, `pr_open`, `git_merge`, freshness checks, rebase or conflicts failed after implementation.
- **Provider/tooling failure:** provider command failed before useful work, model unavailable, timeout, sandbox denial, tool surface mismatch.
- **Recovery failure:** the original step and `step_failure_recovery` both failed; report both, keeping the original step primary unless recovery caused more damage.
- **Parent orchestration failure:** a child run failed while a gate/auto parent is still running or waiting; identify both run ids.
