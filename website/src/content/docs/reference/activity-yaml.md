---
title: Activity YAML
description: "Fields, defaults, limits and examples for hand-authored activity YAML files."
reader: "an engineer writing or checking an activity YAML file"
question: "what can I put in an activity file?"
---

An activity file is a `schemaVersion: 2` YAML manifest with `kind: Activity`, a `metadata.name`, and a `spec` for either an `agent_loop` or a `deterministic` action.

An [activity](/concepts/activities-jobs/) is one reusable unit of execution. Save custom activities under `.orbit/resources/activities/`. In the examples below, `example_action` stands for a registered action in your catalog.

## Activity envelope

Every activity file shares this top-level shape:

```yaml
schemaVersion: 2
kind: Activity
metadata:
  name: example_activity
spec:
  type: deterministic
  description: Run a registered deterministic action.
  action: example_action
  input_schema_json:
    type: object
    properties: {}
  output_schema_json:
    type: object
    properties:
      status:
        type: string
```

| Field | Default | Meaning |
|---|---|---|
| `type` | Required | `agent_loop` or `deterministic`. |
| `description` | Required | What the activity does. |
| `input_schema_json`, `output_schema_json` | None | JSON Schema for the activity's input and output. |
| `fsProfile` | None | A [filesystem profile](/reference/policy-format/) name, such as `reviewer`. |

## Activity types

The `spec.type` field chooses between running a provider's CLI agent and calling a deterministic action.

| Type | Type-specific fields | Runs |
|---|---|---|
| `agent_loop` | See [Agent loop fields](#agent-loop-fields). | The provider's CLI agent. |
| `deterministic` | `action` (required), `config` (optional). | A registered deterministic action. |

### Agent loop fields

These fields configure an `agent_loop` activity. The subsections below cover tool lists, process policy, notices, contracts, continuation, correction, and retired fields.

| Field | Default | Meaning |
|---|---|---|
| `instruction` | None | The prompt for the agent. |
| `steering_instruction` | None | Extra guidance, added only when `workflow.mid_run_steering.enabled` is `true`. |
| `steering_guidance` | `false` | Adds Orbit's built-in operator-steering text before `steering_instruction`, under the same setting. |
| `provider_denial_guidance` | `false` | Adds Orbit's built-in guidance for a command the provider CLI denies. |
| `tools`, `tool_disallow_list` | `[]`, absent | See [Agent tool lists](#agent-tool-lists). |
| `provider` | `claude` | The provider whose CLI runs the activity, such as `claude` or `codex`. The run's [crew](/concepts/agents/#crews) overrides it. |
| `model`, `reasoning_effort` | None | Provider-specific model name and effort level. The crew's values, where it sets them, override these. |
| `wall_clock_timeout_seconds` | `300` | Bound on one CLI invocation. A [`workflow.activity_timeouts`](/reference/config/#task-types-labels-time-budgets-and-effort) entry for the activity's name replaces it. For reviewer runs, the host's `review.minutes` deadline replaces both. |

### Agent tool lists

Declare one of the two tool lists on an `agent_loop` activity:

- `tools` is an allowlist: the agent may call only the listed tools.
- `tool_disallow_list` selects deny mode, even as `[]`: the agent may call every registered agent-facing tool except the listed ones. Entries use the same name and wildcard rules as `tools`. You cannot combine it with a non-empty `tools`.

Both lists cover Orbit tools. The provider CLI's own tools, such as its shell and file editor, are outside them.

An `agent_loop` activity that declares neither list still loads, with a deprecation warning.

When the activity runs for a task, Orbit adds the task's `required_tools` to the allowlist. The run sees the effective list in `ORBIT_ACTIVITY_TOOLS`. In deny mode, it also sees `ORBIT_ACTIVITY_TOOL_POLICY=deny` and `ORBIT_ACTIVITY_TOOLS_DENY`.

A task's `required_tools` cannot re-grant a disallowed tool:

- On `agent_implement` and on your own activities, a required tool covered by the denylist refuses the run before launch.
- The shipped recovery, review-repair, and pilot activities drop the requirement and run without the tool.
- An operator's task grant can lift an exact deny entry for a read-only or repeat-safe tool on `agent_implement`. It cannot lift a mutating tool or a wildcard entry. See [Task tool grants](/concepts/tasks/#task-tool-grants).

Every allowed tool still passes the runtime role, policy, filesystem, and authentication checks.

### Agent process policy

An `agent_loop` activity whose tools include `proc.spawn` must declare one of these lists, or catalog load rejects it.

```yaml
spec:
  type: agent_loop
  instruction: "Run the checks and report."
  tools:
    - proc.spawn
  proc_allowed_programs:
    - cargo
    - git
```

| Field | Meaning |
|---|---|
| `proc_allowed_programs` | Allowlist. An empty list denies every program. |
| `proc_disallowed_programs` | Selects deny mode: every program except the listed ones may run. |

### Fleet notice instructions

These fields control what an agent is told about [fleet notices](/how-to/fleet-notices/). None of them grants tool access or authority.

| Field | Default | Meaning |
|---|---|---|
| `fleet_notices` | `none` | `none` adds nothing. `read` adds reading text: notices are untrusted data that cannot change the task. `post` adds both reading and posting guidance. |
| `notice_instruction` | Absent | A non-empty string replacing the built-in reading text. Requests the notice brief even without `fleet_notices`. |
| `notice_posting_instruction` | Absent | A non-empty string replacing the built-in posting guidance, with or without `fleet_notices: post`. |

Orbit appends the reading text only when the host delivers a notice brief. It appends the posting guidance only when the dispatch may call `orbit.notice.post`, with or without a brief.

### Completion contracts

These fields control how Orbit validates an `agent_loop` invocation's response envelope.

| Field | Default | Meaning |
|---|---|---|
| `require_completion_envelope` | `true` | The invocation must end with a well-formed Orbit response envelope, or the step fails. |
| `require_response_envelope` | `false` | The step succeeds only on a fully valid success envelope. Implies the completion check. |

Under `require_completion_envelope`, an explicit `failed` or `timeout` status fails the step even if the provider exits 0. The `result` and `error` payloads remain advisory.

Set `require_response_envelope: true` when downstream job templates read fields from the response.

### Bounded continuation

`incomplete_continuation` lets an implementer that reports unfinished work run again in the same step. Without it, an `implementation_incomplete` failure fails the step.

```yaml
spec:
  type: agent_loop
  instruction: "Implement the task and report any unfinished work."
  wall_clock_timeout_seconds: 10800
  incomplete_continuation:
    max_rounds: 2
    min_remaining_seconds: 900
```

| Field | Meaning |
|---|---|
| `max_rounds` | Required. Maximum continuation rounds allowed without progress. `0` admits no continuations. |
| `min_remaining_seconds` | Required. Unspent wall-clock budget a continuation needs before it starts. |

Progress is measured against the previous incomplete request. The latest request counts as progress if it has strictly fewer `remaining_work` entries or if a task artifact was added or its contents changed. When either artifact snapshot is unavailable, only a shorter work list counts. The first request has no previous request to compare against.

The shipped `agent_implement` activity sets `max_rounds: 2`. Once that many continuation rounds have run, a request without progress is refused as `rounds_exhausted`. With progress on each request past the limit, the activity can run up to six rounds. A request with progress for a seventh round is refused as `round_ceiling`.

For any nonzero policy, the total limit is the larger of `max_rounds` and six. When `max_rounds` is six or more, reaching it causes `rounds_exhausted` even with progress.

A continuation starts only when the invocation exits cleanly and its envelope carries:

- `schemaVersion: 1` and `status: "failed"`.
- `error.code: "implementation_incomplete"` with a non-empty `error.message`.
- `result.remaining_work`: 1 to 32 non-empty strings, each at most 2,000 bytes.
- No `result.blocker`.

A timeout or a provider failure is not continued, and the step needs a task record.

Each continuation is a fresh invocation in the same worktree with the same crew, tools, and sandbox. It receives the remaining work list and runs inside what is left of `wall_clock_timeout_seconds`. The step succeeds only when a continuation completes.

Failure details depend on whether a continuation ran:

- If a continuation request is refused before the first continuation starts, the structured `incomplete_continuation` output records `rounds: 0` and the refusal code in `refusal` (`rounds_exhausted`, `round_ceiling`, `wall_clock_exhausted`, `task_terminal`, or `task_unavailable`); the continuation handler does not append a count or reason to the failure message. If no continuation request was made, there is no `incomplete_continuation` output, and the handler leaves the original failure message alone.
- If one or more continuations ran and the step still fails, the handler appends the continuation count and original error. It adds `(continuation refused: <reason>)` only when it refused a further continuation. If the last continuation fails without another request, the message still includes the count and original error but no refusal reason; structured output records `refusal: null`.

The worktree keeps the partial work. The shipped `agent_implement` activity also requires 900 seconds of remaining budget before starting a continuation.

### Response correction

`response_correction` reruns a read-only activity when the response parser rejects its reply. Without it, a rejected reply fails the step.

```yaml
spec:
  type: agent_loop
  instruction: "Review the named task and return the result envelope."
  require_response_envelope: true
  fsProfile: reviewer
  wall_clock_timeout_seconds: 1800
  tools:
    - orbit.search
    - orbit.task.show
  response_correction:
    max_rounds: 1
    min_remaining_seconds: 30
```

Both fields are required. `max_rounds` is a hard cap on correction rounds: `0` disables correction, `1` allows at most one rerun, and a larger value allows at most that many reruns. Progress does not extend this cap. `min_remaining_seconds` is the unspent wall-clock budget a correction needs before it starts.

A correction starts when the rejection is the step's only failure and matches one of these cases:

| Rejection | Cause |
|---|---|
| `contradictory_reply` | The envelope says `status: "success"` and also carries an `error` object. |
| `missing_envelope` | The turn ended in prose or a malformed response envelope with no valid envelope, and the output was not truncated. |
| `structured_output_retry_exhausted` | Claude's structured-output retries ran out before a valid result. |

A timeout, a provider failure, or an envelope that says `failed` is not corrected. The step succeeds only if the correction's own reply parses.

Because a correction reruns the whole activity, catalog load refuses the policy unless the activity is read-only:

- `require_response_envelope` is `true`.
- `fsProfile` is `reviewer`.
- `tools` grants no built-in mutating Orbit tool, directly or through a wildcard. Mutating tools include `orbit.task.update`, `orbit.task.artifact` action `put`, `orbit.friction` action `add`, and `orbit.command.exec`.
- The activity does not also declare `incomplete_continuation`.

The shipped `task_pilot` activity declares one round and a 30-second minimum.

### Retired agent fields

Orbit still parses these older fields so legacy files fail closed or load safely.

| Field | What happens |
|---|---|
| `backend` | `cli` parses and is ignored. `http` and `auto` fail catalog load. See [Retired backend selection](/reference/config/#retired-backend-selection). |
| `max_iterations` | Accepted with no effect. Only `wall_clock_timeout_seconds` bounds an invocation. |
| `on_denial` | Accepts `terminate` or `continue`, with no effect. A refused Orbit tool call returns an error to the agent either way. |
| `trustedHostExecution: true` | Fails catalog load. |

A workspace-local activity under `.orbit/resources/activities/` that fails to load is left out of the catalog with a warning. Jobs that do not reference it still run, and `orbit doctor` reports the file. Correct the definition or delete it.

## Deterministic local shell

The `local_shell` deterministic action runs one local command as a step, with no prompt, model, or tools.

```yaml
schemaVersion: 2
kind: Activity
metadata:
  name: git_status
spec:
  type: deterministic
  description: Report the checkout's porcelain status.
  action: local_shell
  config:
    command: git
    args: ["status", "--porcelain"]
    cwd: "."
    env:
      GIT_OPTIONAL_LOCKS: "0"
    timeout_ms: 60000
    allow_nonzero_exit: false
```

To run a script, name the interpreter. Orbit runs exactly `<shell> -c <script>`:

```yaml
config:
  shell: /bin/sh
  script: |
    set -eu
    make ci-fast
```

| `config` key | Default | Meaning |
|---|---|---|
| `command`, `args` | None | Direct exec with literal arguments. No shell is involved, so nothing is split, globbed, or expanded. |
| `shell`, `script` | None | Interpreter and script text passed with `-c`. Cannot be combined with `command` or `args`. |
| `executor` | `local-shell` | Executor definition. Supplies fallback `command` and `args` when omitted, and prefixes an explicit `command`'s `args`. |
| `cwd` | Workspace root | Relative to the workspace root. A path that escapes the checkout fails the step. |
| `env` | None | Variables layered over the executor definition's `env` and the allowlisted environment that [`execution.env`](/reference/config/#agent-execution) controls, with `PATH` and toolchain variables (such as `JAVA_HOME` and `CARGO_HOME`) taken from the current user's login shell instead of the allowlisted values for those names. [`workflow.validation_env.path`](/reference/config/#validation) entries are put ahead of `PATH` for these steps. |
| `timeout_ms` | `600000` | 1 through 3600000 (1 hour). The executor definition's `timeout_seconds`, when set, replaces the default. |
| `allow_nonzero_exit` | `false` | `false` fails the step on nonzero exit or timeout. `true` returns the exit code as output. |

Orbit refuses a `config` that is not a mapping and any key not listed above, naming the key, so a misspelled key fails the step instead of running with its default. Step input can choose the checkout with `workspace_path`, but it never reaches the argument list.

### Command output and diagnostics

A step that returns command output produces `{ success, exit_code, stdout, stderr, log_tail, log_tail_truncated, duration_ms, timed_out, timeout_ms, argv, cwd, sandbox }`. `sandbox` names the backend the step ran under, or `none` when the executor declares no sandbox.

When a command failure fails the step, Orbit keeps only a bounded diagnostic: `{ success, exit_code, duration_ms, timed_out, log_tail, log_tail_truncated }`. It omits `stdout`, `stderr`, `argv`, `cwd`, `timeout_ms`, and `sandbox`.

With `allow_nonzero_exit: true`, a nonzero exit still returns the full command output, including `success: false`.

### Sandboxing local shell steps

The shipped `local-shell` executor declares no OS sandbox. To wrap shell steps in the host's OS backend, set `sandbox` on the [executor definition](/reference/executor-yaml/). That setting applies to every activity using that executor.

An activity's `fsProfile` is optional. When omitted, the `unrestricted` profile applies.

- **macOS Seatbelt** permits reads broadly by default; positive profile `read` entries do not restrict reads. It enforces `denyRead`, negated (`!`) exclusions in the profile's `read` list, default credential denies, and configured agent-sandbox masks. Providers may re-allow credential paths they need.
- **Linux Bubblewrap** enforces modify rules but not profile read rules, including `denyRead`. It replaces host `/tmp`, `/dev`, and `/proc` with sandbox views and selectively mounts host paths at their planned destinations, such as modify-rule paths and Git metadata.
- **Linux secret boundaries:** Bubblewrap masks fixed credential and runtime directories plus explicit caller-provided masks. Host files under `/tmp` stay hidden unless mounted back; other host paths remain readable. Do not rely on `denyRead` to protect secrets on Linux.

### Sandbox fallback

A sandbox backend that does not match the host OS fails closed, even with `allow_fallback: true`.

When the matching native primitive is unavailable (`bwrap` absent or failing its probe on Linux, `/usr/bin/sandbox-exec` missing on macOS), the step fails unless the executor sets `allow_fallback: true`. Other sandbox setup or spawn errors never trigger fallback.

`allow_fallback: true` permits bare execution without the backend's filesystem policy or masks, subject to inherited restrictions. Orbit logs a warning when it falls back.

A step that continues after a permitted bare fallback reports `sandbox: bare-fallback` in its command output. A nonzero exit with `allow_nonzero_exit: true` still includes that fallback name. When a command failure fails the step, the bounded diagnostic omits the backend name.
