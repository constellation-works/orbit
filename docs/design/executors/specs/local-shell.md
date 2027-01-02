---
type: design
summary: "Spec: the local-shell executor and the local_shell deterministic action"
tags: ["executors", "activity-job"]
last_validated: 2026-11-28
created_date: 2026-09-05
---

# Spec: `local-shell`

Deterministic local command execution for v2 jobs. A `local_shell` activity runs
one child process and reports its stdout, stderr, and exact exit status. It is
the supported replacement for the v1 `cli_command` executor that
[ORB-10395] deleted along with the rest of the v1 executor stack.

A shell step is **not** an agent. It receives no prompt, no model, no tool
allowlist, and none of the Orbit registry/workspace identity variables a CLI
agent is launched with. Model and provider selection stay entirely on the
`agent_loop` path.

## Two moving parts

| Artifact | What it decides |
| --- | --- |
| The `local-shell` **executor definition** (`kind: Executor`) | The environment additions, the fallback program, a static argument prefix, the default timeout, and — if declared — the OS sandbox every shell step runs under. |
| The **activity** (`kind: Activity`, `type: deterministic`, `action: local_shell`) | The step's declared program and arguments — or neither, to use the definition's `command`/`args` defaults — plus its working directory, its explicit environment, and its timeout. |

The shipped definition declares no `command` and no `sandbox`, so out of the box
each activity names its own program and the child runs bare under Orbit's
process supervisor.

## Activity configuration

Everything below lives in the activity's `config:` block.

| Key | Type | Meaning |
| --- | --- | --- |
| `command` | string | `argv[0]`. Executed directly — no shell is involved, so nothing is word-split, globbed, or expanded. |
| `args` | string[] | Literal arguments, appended after the executor definition's static prefix. |
| `shell` | string | Interpreter for script execution, e.g. `/bin/sh`. Mutually exclusive with `command`. |
| `script` | string | Script text, handed to the interpreter as `<shell> -c <script>`. Required with `shell`; `args` is rejected alongside it. |
| `executor` | string | Executor definition to resolve. Defaults to `local-shell`. |
| `cwd` | string | Working directory, relative to the resolved workspace root unless absolute. Must stay inside that root. Defaults to the root itself. |
| `env` | map | Explicit entries layered onto the resolved `[execution.env]` baseline. A name already in the baseline is replaced, not duplicated. |
| `timeout_ms` | integer | Wall-clock budget, 1 ms to 3,600,000 ms. Falls back to the definition's `timeout_seconds`, then to 600,000 ms. |
| `allow_nonzero_exit` | boolean | When true a nonzero exit returns structured output instead of failing the step. Default false. |

### Argv execution and shell execution are separate declarations

`command` + `args` is an `execve`. `shell` + `script` is an explicit request for
an interpreter. Orbit never joins `args` into a command line and never wraps a
`command` in a shell, so a value that happens to contain `;`, `$(…)`, or a glob
is an ordinary argument byte string.

### Step input never reaches argv

The program and its arguments come from static declarations only: the
activity's `config` may declare `command` + `args` or `shell` + `script`, or
neither. When the activity names no program, the selected executor
definition's `command` is the fallback program and its `args` are the argv;
for an explicit `command`, the definition's static `args` prefix the
activity's `args`, while `shell` + `script` runs exactly
`<shell> -c <script>`. A job step's `with:`
block is rendered from templates and can carry text an agent produced; letting
it reach `argv` would make every shell step an injection surface. Runtime input
contributes exactly one thing: `workspace_path`, the checkout to run in. This is
the same selector the deterministic VCS actions use, so a `local_shell` step and
a `git_commit` step in one job always agree on which checkout they are looking
at. Absent that key, the step runs in the registered repository root.

A job that needs a different command declares a different activity.

## Output

```json
{
  "success": true,
  "exit_code": 0,
  "stdout": "…",
  "stderr": "…",
  "log_tail": "…",
  "log_tail_truncated": false,
  "duration_ms": 42,
  "timed_out": false,
  "timeout_ms": 60000,
  "argv": ["git", "status", "--porcelain"],
  "cwd": "/abs/path/to/checkout",
  "sandbox": "none"
}
```

`sandbox` names the backend the child actually ran under (`linux-bwrap`,
`macos-sandbox-exec`, `bare-fallback`, `off`, or `none`) on every succeeding
step. A failed step persists only the bounded diagnostic below, which has no
`sandbox` field, so that run record does not name the backend.

A nonzero exit, a timeout, or a child terminated by a signal fails the step
unless `allow_nonzero_exit` is set; the failure message names the program, the
directory, and the status. A missing or non-executable program fails before
anything runs.

Command results include a `log_tail` of at most 4096 UTF-8 bytes. It is the end
of captured stdout followed by captured stderr (the streams have no shared
ordering), redacted before truncation. `log_tail_truncated` says whether that
display cap removed text. The supervisor's capture limit still applies.

Failed commands persist only their bounded diagnostic summary, independently
of successful checkpoints. A resume reruns the failed step; its diagnostic
does not advance the resume cursor. Successful commands retain their normal
stdout and stderr for templates alongside the bounded summary.

`orbit run show <RUN_ID> --json` and `orbit.run` action `show` expose that
summary in each displayed step's `output` ([ORB-18833]), including `success`, `exit_code`,
`duration_ms`, `timed_out`, `log_tail` and `log_tail_truncated`. The bounded run
view exposes the same summary under `run.steps`. Its step-level `exit_code`
also uses the command result when the step record has no status. Other step
outputs and historical failures without captured command results yield
`output: null`. Historical successful command checkpoints derive the same
bounded summary from their stored stdout and stderr.
These summaries omit raw streams, argv and provider responses.
The bounded view reconstructs missing step records from its existing audit
window. `steps_truncated` is true when that window or the 50-step display limit
is exceeded; `steps_total` is null when the audit window cannot establish an
exact total. The full run view remains available for complete history.

Apps can select a routine with `orbit.routine.control` action `list` (or
`orbit routine list --json`) and follow `last_fire.run_id` to these run views.
`last_fire` is null until a fire exists; its `run_id` can be null before dispatch.

## Supervision

Execution goes through the same `orbit-exec` machinery the CLI agent runner
uses, not a second implementation:

- The child is spawned as a process-group leader.
- stdout and stderr are drained on background threads and subject to Orbit's
  output-capture limit.
- stdin is closed immediately. A shell step is non-interactive, and a child
  reading an open-but-silent stdin would only ever end at the deadline.
- The wall-clock deadline sends `SIGTERM` to the whole process group, waits out
  a grace period, then `SIGKILL`s it — background grandchildren included.
- A signal delivered to Orbit itself cancels the child the same way and is
  reported as exit status `128 + signal`.

## Filesystem authority

The working directory is checked at launch. Filesystem access after launch is
limited only by an effective OS sandbox, if one applies, or by restrictions the
Orbit process inherited.

1. **`cwd` containment.** The resolved working directory is canonicalized and
   must stay under the resolved workspace root. This check validates only the
   child's initial working directory. It is enforced regardless of sandboxing,
   because the shipped definition declares none.
2. **The activity's `fsProfile`.** It is optional. When set, it names a policy
   profile that is resolved against the active policy and handed to sandbox
   compilation exactly as it is for a CLI agent. When omitted, the built-in
   `unrestricted` profile applies. On macOS, Seatbelt permits reads broadly by
   default; positive profile `read` entries do not restrict reads. It enforces
   `denyRead` and negated (`!`) exclusions in the profile's `read` list, along
   with default credential denies and any configured agent-sandbox masks.
   Providers may re-allow credential paths they need. On Linux, Bubblewrap
   enforces modify rules but does not enforce profile read rules, including
   `denyRead`. It replaces host `/tmp`, `/dev` and `/proc` with sandbox views:
   `/tmp` is a private tmpfs, and `/dev` and `/proc` are fresh namespace views.
   The plan may selectively mount host paths into the sandbox at their planned
   destinations, such as paths named by modify rules and Git metadata, and
   applies fixed credential and runtime-directory masks and any explicit
   caller-provided masks. Host paths
   outside `/tmp`, `/dev` and `/proc` stay readable unless masked, and host
   files under `/tmp` are hidden unless a mount restores them. Do not rely on
   `denyRead` to protect other secrets on Linux.

   A declared backend that does not match the host OS fails closed, even when
   the definition sets `allow_fallback: true`: the step fails before anything
   runs. When the backend matches the host OS but its native primitive is
   unavailable (`bwrap` absent or failing its probe on Linux, or
   `/usr/bin/sandbox-exec` missing on macOS), the step fails unless the
   definition sets `allow_fallback: true`. That permits bare execution without
   the backend's filesystem policy or masks; inherited restrictions still apply.
   Other sandbox setup or spawn errors do not trigger this fallback.

To wrap shell steps in the host's OS backend, add it to the definition. Use
`linux-bwrap` on Linux or `macos-sandbox-exec` on macOS. No activity edit is
needed to enable it: an activity without an `fsProfile` runs under
`unrestricted`, subject to the platform limits above. Installed settings are not
translated between platforms, so a backend for the other OS fails closed even
with `allow_fallback: true`. Declare the host's own backend, or `sandbox: off`:

```yaml
# kind: Executor, metadata.name: local-shell
spec:
  executor_type: local_shell
  sandbox: linux-bwrap         # use macos-sandbox-exec on macOS
  allow_fallback: false
```

## Working example

`crates/orbit-core/assets/activities/examples/local_shell_reference.yaml` ships
as the runnable reference:

```yaml
schemaVersion: 2
kind: Activity
metadata:
  name: local_shell_reference
spec:
  type: deterministic
  description: Deterministic local command execution reference.
  fsProfile: implementer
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

Script form:

```yaml
  config:
    shell: /bin/sh
    script: |
      set -eu
      make ci-fast
    timeout_ms: 900000
```

## Migrating `cli_command` definitions

`local_shell` is the current spelling of the executor family that older
definitions called `cli_command`. The `cli_command` value is no longer accepted
for `executor_type` ([ORB-25764]); change it to `local_shell` before loading an older
definition.

After that change, the definition's fields keep working as step defaults:

- `command` → the program for a step that names none.
- `args` → a static prefix in front of the step's own arguments.
- `env` → environment additions.
- `timeout_seconds` → the default wall-clock budget.

Ordinary seeding never overwrites an installed `local-shell` definition, so operator
customizations survive upgrades. `orbit init --force` is the explicit exception: it
replaces the installed copies of shipped executor definitions and keeps the ones an
operator added.

Agent-shaped fields on a shell definition (`model_pair_override`, `model_flag`,
`stdout_format`) are inert: nothing on this path reads them. The two resolution
boundaries do not cross — an agent executor cannot back a `local_shell` step,
and a `local_shell` definition cannot back an `agent_loop` activity.
