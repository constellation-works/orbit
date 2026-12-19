# Select a crew and record orchestration attribution

## Select an allowed crew

Inspect configured crews and the user's current cost/provider constraints.
Persist the selected task crew using the workspace's complexity mapping; record a
reason for a deliberate exception. Do not silently remap tasks or undo an
operator's crew change. Reuse existing authorization instead of asking again.

To compare the implementer models behind candidate crews, use
`orbit agents scorecard --role implementers` for model-and-effort scorecards, or
the dashboard Rank view (`GET /api/agents/rank`; see
[model ranking](model-ranking.md)), which pools each model's crews and effort
levels, awards tie bands only on a qualified board, and leaves sparse or
unmeasured evidence unranked. Its observations grant no authority to change crew
policy or a task's crew.

If you take over implementation yourself, assign your own configured crew first
and record the takeover; do not keep the delegated crew as though it did the work.
`orchestrator` stays supervision attribution and does not correct a stale
execution crew.

Task crew and system-activity crew differ: inspect the effective job and resolved
provider/model, not just the crew label. The shipped
`task_pilot_pipeline` draws its pilot crew from `workflow.purpose_crews.task_pilot`,
else `workflow.low_complexity_crews` (`crew_config_key` on the pilot step), with no
per-run crew input: `--input crew=...` does not override that step.

Step-failure and PR conflict
recovery draw from `workflow.purpose_crews.failure_recovery`, else
`workflow.medium_complexity_crews`. Each run draws once per pool and records it in
its state; an empty pool falls back to `workflow.default_crew`. A host
`provider_unavailable` or `provider_capacity` hold withholds the task-pilot routine
while it covers every crew that draw would use; the draw skips a held crew while
another remains.

A success
that started after the failure, or the end of the backoff, resumes the routine; a
recovered auth probe clears unavailability. Inspect those pools in the active
config; change persistent configuration only within the user's authorization.

## Record who orchestrated the work

Orchestrator attribution is separate from the execution crew. It names the crew
that prepared and supervised the task; it selects nothing, grants no authority, and
never changes which crew or model executes. Set it at creation, while the task is
`proposed` or `backlog`; after that it is fixed.

A session can carry the value so every task it creates is attributed without each
call passing it. Start the server with the crew you orchestrate as:

```bash
orbit mcp serve --workspace <selector> --orchestrator <your-crew>
```

Precedence is explicit-then-session: a call passing `orchestrator` uses it, a call
omitting it inherits the session's, and a session started without the flag
attributes nothing. The name resolves against the crews of the workspace the call
lands in, so an unconfigured crew fails that call instead of being replaced. The
default applies only to tasks the session creates; existing tasks are never
rewritten.

Creation also
records the crew's configured model as the task's `orchestrator_model`; pass
`orchestrator_model` only when your session runs a different model.

```bash
orbit tool run orbit.task.add --input '{"workspace":"<selector>","title":"<title>","description":"<description>","complexity":"medium","orchestrator":"<crew>"}'
```

The flag is configuration, not evidence of who is calling. An MCP connection
outlives a client model switch, so it keeps stamping the original crew. When the
orchestrating crew changes, pass `orchestrator` per call or restart the connection
with the new value. `--operator` is unrelated: it decides what a session may do;
this decides only what is recorded.
