---
type: context
summary: "Which providers a crew can name, how Orbit picks a provider and crew, how it runs and sets up each provider's CLI, and the executor settings for host OS, authentication probes, source inspection and image input."
created_date: 2026-11-27
reader: "an operator or contributor setting up, choosing or debugging a provider"
question: "which providers can a crew use, and how does Orbit run and check each one?"
---

# Providers and executors

This page lists the providers a crew can use, how Orbit picks one, and how it runs and checks each provider's CLI, for an operator setting up or debugging a provider.

A **provider** is the agent CLI that does the work, such as `claude` or `codex`. A **crew** is a named provider and model; see [Define a crew](06-crews.md#define-a-crew). An **executor** is Orbit's definition of how to launch one provider's CLI: its arguments, sandbox and model flag. A **lane** is one provider's route from crew to CLI.

**On this page**

- [Which providers can I name?](#which-providers-can-i-name)
- [Which provider and crew does Orbit use?](#which-provider-and-crew-does-orbit-use)
- [What happens when a provider cannot run?](#what-happens-when-a-provider-cannot-run)
- [How Orbit runs a provider's CLI](#how-orbit-runs-a-providers-cli)
- [Retired providers](#retired-providers)
- [Register Orbit's MCP server with a client](#register-orbits-mcp-server-with-a-client)
- [Which operating systems can an executor run on?](#which-operating-systems-can-an-executor-run-on)
- [Re-admit a provider after an authentication failure](#re-admit-a-provider-after-an-authentication-failure)
- [Let a pilot inspect source](#let-a-pilot-inspect-source)
- [Send images to a model](#send-images-to-a-model)
- [How audit names the agent](#how-audit-names-the-agent)

<a id="provider-identity-and-resolution"></a>

## Which providers can I name?

Every `provider` string goes through one parser: a crew's, an activity's inline `provider`, and setup detection.

<a id="canonical-providers"></a>

### The providers Orbit accepts

| ID | CLI binary | Notes |
|---|---|---|
| `claude` | `claude` | |
| `codex` | `codex` | |
| `gemini` | `gemini` | Legacy Gemini CLI (enterprise / API-key deployments). |
| `grok` | `grok` | |
| `copilot` | `copilot` | [GitHub Copilot CLI](#github-copilot-cli) |
| `antigravity` | `agy` | [Antigravity CLI](#antigravity-cli) |
| `muse` | `muse` | [Muse Code CLI](#muse-code-cli) |
| `ollama` | — | Recognized but unsupported at the Orbit CLI entry point. |
| `openai_compat` (`openai-compat`) | — | HTTP-only, no CLI runtime; selecting it fails. |

- Parsing ignores case and surrounding whitespace.
- `copilot`, `antigravity` and `muse` have no aliases.
- A crew naming `ollama` or `openai_compat` loads, because both are recognized provider IDs with no shipped executor. It then fails at dispatch.
- The model vendor a lane runs, such as a Claude model through Copilot, never changes the provider.
- The cross-repo Worker executor runs only `claude`, `codex`, `gemini` and `grok`. A Worker-routed step naming another lane is refused, not re-pointed.

### Deprecated provider names

These names still resolve, with an `orbit.config.crew` warning.

| Old name | Resolves to |
|---|---|
| `anthropic` | `claude` |
| `openai`, `chatgpt` | `codex` |
| `google` | `gemini` |
| `xai` | `grok` |

<a id="resolution-precedence"></a>

## Which provider and crew does Orbit use?

Orbit picks a crew for a task, then for each activity. An **activity** is one step of a run, such as implementing or reviewing a task. The crew supplies the provider.

### Which crew a task dispatches

The first tier that is set wins.

| # | Tier | What sets it |
|---|---|---|
| 1 | `explicit` | `--crew`, or run-input `crew` |
| 2 | `task_config` | An explicit `task.crew`, or a pool or [purpose](16-crew-purposes.md#give-each-purpose-its-own-pool) assignment still valid for its pool |
| 3 | `workspace_default` | `workflow.default_crew` |
| 4 | `environment_default` | `CONSTELLATION_DEFAULT_PROVIDER`, a provider ID or alias. See [the environment default](#the-environment-default) |
| 5 | `system_default` | The `opus` crew |

A `task_config` crew is normally set when the task is created. Admission redraws stale pool assignments and default fallbacks; see [pools](06-crews.md#set-up-the-pools). Admission is the moment a drain or ship takes a task and starts a run for it.

### The environment default

`CONSTELLATION_DEFAULT_PROVIDER` selects a crew by provider, when that crew is defined.

| Value | Crew selected |
|---|---|
| `claude` | `opus` |
| `codex` | `sol` |
| `antigravity` | `gemini-flash` |
| `muse` | `muse-spark` |
| Any other provider ID | The crew of the same name |

- It never overrides a configured `default_crew`.
- The tier applies even when neither config file exists.
- An unset or blank variable leaves the built-in default in effect.
- An invalid provider is refused during config admission, unless a file configures `workflow.default_crew`. That key takes precedence over the variable.

### Which crew an activity uses

An activity uses the first of these that applies:

1. A non-empty `crew` in its rendered input.
2. The pool its `crew_config_key` names: a [purpose](16-crew-purposes.md#give-each-purpose-its-own-pool), complexity or final-recovery pool.
3. The run's crew.

Activity and job assets that declare `role` are rejected.

### Crew values over the activity's inline values

For each of `provider`, `model` and `effort`, the selected crew's value wins when present. Otherwise the activity's inline `agent_loop` value applies.

- An unrecognized crew `provider` is logged and falls back to the inline provider. A typo never moves dispatch to another runtime.
- A provider already recorded on a run is reused verbatim on reconciliation.

<a id="no-silent-fallback"></a>

## What happens when a provider cannot run?

An explicit selection that cannot run fails with a stable diagnostic. It never falls back to another runtime.

| Diagnostic | Cause |
|---|---|
| `provider openai_compat is unsupported by the Orbit CLI entry point (HTTP-only)` | `openai_compat` was selected |
| `provider ollama is unsupported by the Orbit CLI entry point` | `ollama` was selected |
| `unknown provider '<x>'; expected one of claude, codex, gemini, grok, copilot, ollama, openai_compat, antigravity, muse` | The name is neither a provider nor an alias |
| `provider 'cursor' is retired and no longer supported; pick a supported provider (…)` | `cursor`, and likewise `pi` and `opencode`. See [Retired providers](#retired-providers) |
| A permanent failure naming the binary | The selected lane's binary is missing |

<a id="provider-cli-notes"></a>

## How Orbit runs a provider's CLI

The shared rules come first, then one section for each provider with notes.

### What every lane shares

- Orbit passes `--model` from the crew.
- Orbit sends the prompt on **stdin**, never argv, because process listings and audit see argv. Muse Code cannot read stdin, so it gets the prompt in a private file; see [Muse Code CLI](#muse-code-cli).
- The Orbit OS sandbox is the filesystem boundary. Provider-specific write grants apply only while that provider runs.
- Orbit never puts a key on argv.
- A lane without native or Orbit-managed MCP reaches Orbit tools through its shell tool, with `orbit tool run <tool> --input '<json>'`, under the same grants.

Credentials reach the agent by one of three routes:

- [`[execution.env].pass`](10-execution.md#executionenv--the-agent-subprocess-environment), which every crew shares.
- A crew's global [`env`](19-crew-accounts.md#give-one-crew-its-own-account) entry, which reaches only that crew's agents.
- The provider's own credential store.

### Pick a workspace for `orbit tool run`

`orbit tool run` selects a workspace from any directory. Pass `workspace` in the JSON input, or the global `--workspace` flag. The value is one of:

- a name or a `ws_*` ID;
- an absolute local checkout path;
- a local `hm_*/ws_*` selector from the federated listing.

What happens to a selector that names a host:

- A registered remote host (`orbit host list`): Orbit delivers the call over the federated route. It fails with `unreachable_destination` when the route is down.
- A host this machine does not list: it fails locally with `invalid_input`, naming the host.

Unparseable JSON, or an unreadable `--input-file`, is reported before workspace selection, runtime open or migration. An input typo never migrates the checkout.

<a id="github-copilot-cli"></a>

### GitHub Copilot CLI

| | |
|---|---|
| Install | `npm install -g @github/copilot`, then `copilot --version`. The retired `gh copilot` extension is not supported. |
| Auth | `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN`, else the `copilot /login` session (macOS keychain item `github-copilot-app`). On a Mac, run `/login` once. |
| Token variables | Orbit forwards none of them unless one is in `pass`. |
| Model | `--model` is always passed, so `COPILOT_MODEL` and the saved `/model` are ignored. List IDs with `/model` inside `copilot`; recheck pins after CLI upgrades. |
| Flags | `--allow-all-tools --no-ask-user --output-format json --silent --no-auto-update --no-remote --no-remote-export`. Never `--allow-all` or `--yolo`, which widen paths and URLs. |
| Sandbox | Write: `COPILOT_HOME` (default `~/.copilot`) and `$XDG_CACHE_HOME/copilot`. macOS: read `~/Library/Keychains`. No access to `~/.config/gh`. |

#### Copilot failures

- An account without Copilot entitlement fails with `Error: Authentication failed`.
- Org-policy-disabled third-party MCP servers produce a `session.warning` (`warningType: "policy"`).
- The GitHub org admin fixes both.
- A run with no assistant message fails the step.

<a id="antigravity-cli"></a>

### Antigravity CLI

`antigravity` launches `agy`, Google's current terminal agent. It is a separate lane from `gemini`, the legacy Gemini CLI, with different flags, MCP config and model slugs. `gemini-*` models still attribute to the Gemini model family.

| | |
|---|---|
| Install | See the [Antigravity CLI docs](https://www.antigravity.google/docs/cli/headless/), then `agy --version` and `agy models`. |
| Auth | One interactive `agy` login, cached under `~/.gemini/antigravity-cli/`. An unauthenticated headless run exits with `authentication required`. |
| Model | A slug from `agy models`. `effort` accepts `low`, `medium` or `high` only. |
| Fixed flags | `--input-format stream-json --output-format stream-json --dangerously-skip-permissions`, plus `--print-timeout` (below). |
| Sandbox | Write: `~/.gemini` (shared with the Gemini CLI). macOS: read `~/Library/Keychains`. |
| MCP | `~/.gemini/config/mcp_config.json` or `.agents/mcp_config.json`, not `.gemini/settings.json`. |

To migrate a `provider = "gemini"` crew, change the provider and use an `agy models` slug.

#### How the print timeout is set

Orbit sets `--print-timeout` to the activity's wall-clock runtime minus 30 s. `agy` then stops itself before Orbit's deadline kills it.

- The argv is fixed at launch, before any build-admission credit is earned. Credit extends Orbit's deadline, but not `agy`'s budget.
- A shorter custom value is kept.
- For runtimes of 30 s or less, the full runtime is used, with a minimum of 1 s, because the shutdown margin does not fit.
- The invocation-start audit event records `print_timeout_ms` and the launch `effective_deadline_ms`.
- The step output records the same print budget and the final `effective_deadline_ms`, which is runtime plus earned credit.
- Deadlines are durations from spawn.
- Don't add `agy --sandbox` or Gemini CLI flags.

#### How Orbit reads the result

Orbit looks for a terminal `result` with `status: "SUCCESS"` that carries its completion envelope. A non-zero exit with a terminal `ERROR` surfaces the bounded, redacted `error` string.

Running for the whole `--print-timeout` spends the provider budget and is never completion. A run that then exits 0 with `SUCCESS` but no Orbit completion envelope fails as a timeout:

- `timed_out: true`, retryable, transient.
- A diagnostic names the print-timeout and the elapsed time.
- The bounded `final_message` is kept.

An early exit without an envelope gets the ordinary completion-envelope message.

#### Background commands

Background commands cannot be turned off for a headless run. `agy` 1.3.3 has no flag or setting for it, and `agy --help` lists none. Orbit passes nothing. Instead, the shared prompt contract tells every provider to run commands in the foreground.

`agy` waits for a background task it started only until `--print-timeout`, capped at 30 minutes. Then it ends the turn and exits 0, with the task still running and no envelope.

When the last `manage_task`-style status report in stdout shows a `task-<id>` still running, the step fails. The message names that task, the elapsed time and the bounded last `response`, instead of the generic message.

The exit code, a `SUCCESS` wrapper and a persisted summary never count as completion. Whatever the run left in the checkout is unverified.

<a id="muse-code-cli"></a>

### Muse Code CLI

`muse` runs Muse Code, Meta's terminal coding agent. The contract below was observed on Muse Code 1.4.10 (`1.4.10-R6427.1`, macOS), from `muse exec --help` and offline `--provider echo` runs only. No authenticated run was made.

The account-window allowance was also observed on Muse Code 1.4.12, in an authenticated macOS run (2026-10-23).

| | |
|---|---|
| Install | `~/.local/bin/muse`, a launcher that execs `~/.local/bin/muse-bin-<version>`. Check with `muse --version`. Init detects `muse` on `PATH` and enables the `muse-spark`, `muse-wonder` and `muse-wonder-full` crews. |
| Auth | `muse login` (Meta account, browser device code) once, outside Orbit. Or `pass = ["META_API_KEY"]`, which Muse prefers. `muse auth set --api-key-stdin` also works. |
| Model | A catalog id (`muse-spark-1.3`). `muse model-profile show <model> [--effort <tier>]` resolves one. |
| Effort | Rendered as `--reasoning-effort`. Muse accepts `none` … `ultra`, which covers every Orbit effort. Any other value is refused at config load. |
| Prompt | A mode-0600 file, passed as `--prompt-file <path>` (below). |
| MCP | Orbit tools go through `orbit tool run` on `PATH`. `orbit mcp init` has no Muse target. |

#### Updates and login

Orbit sets `MUSE_NO_AUTO_UPDATE=1` and `MUSE_LOGIN=0` for every run, and an outer value cannot override them. A run never swaps the binary under running work, and never starts a device login. Upgrade with the launcher yourself.

Orbit never logs in or forwards `META_API_KEY` unless `pass` names it.

#### Which hosts run Muse

The shipped asset sets no `host_os`. Muse runs on macOS and Linux, so a muse crew is admitted on either host. The seeded sandbox is translated per host: `macos-sandbox-exec` on macOS, `linux-bwrap` on Linux.

Native Windows is not an Orbit runtime (ORB-13857). A Windows host still has no runnable Muse lane through the normal executor and sandbox availability path.

#### Where Muse keeps its login

- `muse login` writes the file `auth.json` under the config root: `$XDG_CONFIG_HOME/muse`, else `~/.config/muse`.
- On macOS, `muse exec` also reads the login keychain. Muse gets the read-only `~/Library/Keychains` carve-out for that.
- Without the carve-out, a valid login fails with `missing meta credentials`.

#### How the prompt reaches Muse

`muse exec` does not read stdin. Piped stdin alone exits 2 with `missing prompt`, and `--prompt-file /dev/stdin` is refused (`not a regular file`).

Orbit writes the prompt to a mode-0600 file with an unpredictable name in the run's scratch directory (`<worktree>/.orbit/tmp/`). It passes `--prompt-file <path>`, and deletes the file when the invocation ends, whatever its outcome.

- The envelope never reaches argv.
- The audit keeps the prompt in the invocation's stdin blob.
- An activity profile that cannot read the worktree cannot read the file either, and the run fails.

#### Muse flags

The fixed flags are `exec --json --approval-mode never --disable-request-user-input --no-foreign-personal-context --disable-reminders --no-session-log`. Each one:

- `--approval-mode never` and `--disable-request-user-input`: nobody can answer mid-turn. Neither is a security boundary.
- `--no-foreign-personal-context`: Muse otherwise loads your Claude Code and Codex personal rules and skills.
- `--disable-reminders`: otherwise every turn spawns skill, goal and verify reminder child agents.
- `--no-session-log`: no session log per run. This also disables Muse's local session messaging.

Orbit passes none of these:

- `--trust-workspace`: a worktree is content Orbit does not vouch for. Its Muse skills and rules stay unloaded and agent delegation stays off. The envelope directs the agent to read `AGENTS.md`.
- `--max-model-steps` and `--disable-web-tools`: the activity deadline bounds the run.

#### Muse sandbox

- Write: the config root and `$XDG_DATA_HOME/muse` (else `~/.local/share/muse`), which hold tracing, plugins and skills.
- On macOS, also write `~/Library/Application Support/Muse` (session-name authority), and read `~/Library/Keychains`.
- Muse's own sandbox is on by default, with network `proxy-only`.
- Under Orbit's sandbox, or with `sandbox: off`, Orbit appends `--disable-sandbox`. A second Seatbelt profile cannot be applied inside Orbit's, and Orbit's profile is the filesystem boundary.
- `--yolo` is never passed.

#### Muse and MCP

Muse has a native MCP client: `mcpServers` in `settings.json`, or `-c KEY=VALUE` per run. Per-run injection of Orbit's server was not verified. So Orbit passes no `-c` and never writes `settings.json`.

#### Muse images

`muse exec --image <PATH>` (repeatable) attaches a local image. On Muse Code 1.4.14 (Linux), an authenticated canary probe passed for all three shipped crews. The shipped executor therefore declares [`image_input`](#send-images-to-a-model) `attach_args` for PNG.

#### How Orbit reads Muse output

Orbit reads only string `payload.text` of the last `run.terminal.*` record, and only when its `payload.terminal` is `completed`.

- On completed terminals, a missing or non-string `payload.text` cannot be replaced by `payload.message`, `payload.error`, `payload.error.message` or `payload.reason`.
- For non-completed terminal diagnostics, Orbit keeps non-empty `payload.text` first. If it is empty or whitespace-only, it tries `payload.message`, then `payload.error` (or `payload.error.message`), then `payload.reason`. Empty or whitespace-only values fall through.
- These fail the step: `failed`, `cancelled` and unknown terminal values (the field is wire-open), a missing terminal record, a stdout line that is not a JSON record with a `payload_type`, and a non-zero exit even with a completed record.
- These never count as completion: the prompt echoes (`run.lifecycle.started`, `turn.input.user`), partial `run.output.delta` text and child-task records.
- `muse serve` (MSP over stdio) is not used.

#### Muse usage

The terminal record carries no usage, so no provider token usage is reported.

Account usage windows come from top-level usage records with `payload.kind = "run_usage"`:

- A `status` record (Muse Code 1.4.12).
- From Muse Code 1.4.13, a `run.usage` record: `payload_type` `run.usage`, `record_type` `status`, the same allowance shape.
- Orbit reads both and takes the last one.

`payload.allowance.window` and `.weekly` report `used_percent` and `resets_at_ms` (epoch milliseconds). Orbit preserves the `window` and `weekly` labels and records them at run completion. It gates them through the shared provider-limit policy. It does not infer a window duration or read per-model token usage from this record.

<a id="retired-providers"></a>

## Retired providers

The `cursor`, `pi` and `opencode` lanes were retired (ORB-18096).

- A crew naming one fails to load. The error names the crew, the retired provider and the remedy: pick a supported provider (`claude`, `codex`, `gemini`, `grok`, `copilot`, `antigravity`, `muse`).
- `orbit doctor` reports the same refusal.
- Persisted records naming them still read and display.
- The Cursor editor MCP client (`orbit mcp init --cursor`) is a separate surface and is unaffected.

<a id="mcp-client-registration"></a>

## Register Orbit's MCP server with a client

`orbit workspace init --mcp` registers Grok through the project `.mcp.json` shared with Claude Code. `orbit mcp init --scope home --grok` uses `~/.claude.json`. Both are listed in Grok's [MCP compatibility documentation](https://docs.x.ai/build/features/mcp-servers).

- Re-running init migrates an older Orbit-generated Grok entry out of `.grok/config.toml`, keeping other Grok settings and servers.
- Init keeps the native `.grok/config.toml` target when `[claude_compat] imported = true` in `~/.grok/config.toml`. Grok then ignores project `.mcp.json`.
- Init keeps the native home target when `[compat.claude] mcps` is disabled or `GROK_CLAUDE_MCPS_ENABLED=0`.
- `grok inspect` shows the loaded source.
- Removing the shared `orbit` registration through Claude or Grok removes it for both.
- Gemini CLI still uses `.gemini/settings.json` (`~/.gemini/settings.json` for home scope). Its [configuration reference](https://github.com/google-gemini/gemini-cli/blob/main/docs/reference/configuration.md) does not document the shared locations.

<a id="executor-host_os"></a>

## Which operating systems can an executor run on?

An executor asset may declare the host operating systems it can run on, beside `sandbox` and `model_flag`.

```yaml
spec:
  host_os:
    - macos
```

- The value is a non-empty subset of `linux`, `macos` and `windows`.
- An empty list or any other name is refused when the asset loads. The error names that asset.
- Omit `host_os`, or set it null, and the executor runs on every host. Assets that omit it load as they did before the field existed.

### How a task's OS requirement is worked out

A task's effective OS requirement is its `os:` tags intersected with its assigned crew's executor `host_os`. Four paths read that one intersection, so they cannot disagree:

- local admission;
- `orbit run ship` discovery;
- the drain-start warning;
- owner pull admission.

An empty intersection is refused when the task is created or updated. An example is an `os:linux` task assigned a crew whose executor declares `host_os: [macos]`. The reason names the crew, the executor constraint and the task's tags. Nothing is written, so the task never becomes one that no host can run.

### Read a task's OS requirement

Task show (`Runs on:` and JSON `os_requirement`), task list and dashboard task details derive the same tags and stored-crew intersection. They write no task fields and add no OS tags.

- JSON includes `any_of`, `describe`, `source` and `state`. `source` lists the OS `tags`, the assigned `crew`, and the constrained `executor` when present.
- Unknown or disabled crews are `unresolved`. Disjoint constraints are `conflict` and admit no host.
- With neither tags nor a constrained stored crew, the JSON key is omitted.
- For an unset crew this is a tags-only readout. Automatic pool and default routing remains undecided and can impose further OS constraints.
- The stored crew is used even when a past run records a different crew.

`orbit task list --runs-on linux|macos|windows` (MCP `runs_on`) filters before pagination. It includes unrestricted tasks, and excludes unresolved and conflicting requirements.

### A crew this host cannot run

An explicit crew this host cannot run stays assigned and waits, for example `waits for a macos host (crew <macos-only-crew>)`. It is not redrawn onto another crew.

Admission draws and `workflow.default_crew` resolution skip a crew whose executor excludes this host. The other members keep their weights. An excluded default is left unset rather than pinned.

If no supported purpose or complexity pool remains, local admission and the automatic draw withhold that task. The wait names the default and the OS it needs. Leaving the crew unset never permits the unsupported default to launch.

Discovery for a named task uses that run's admitted crew selection, including an explicit choice retained by replay. It does not retry the unsupported automatic default. This does not override the task's stored crew constraints or its `os:` tags.

Activity default fallbacks apply the same host check, including native-inspection activities. Provider preflight stays a backstop for a missing binary or a failed login on a host the executor does allow.

### Draws that count other hosts

Creation-time complexity draws are task creation, `task update --crew ""` and complexity re-rates. They count a crew as runnable when any host serving this workspace can run it. A host counts when it is:

- the owner itself; or
- a registered host (`~/.orbit/hosts.toml`, what `orbit host list` reports, including each host's `host_os`) whose recorded operating system the executor allows, and which the owner's own claim records for this workspace show pulling here within the last seven days.

Being registered is not enough. A host that serves only other workspaces, or none, never counts. A follower that stops pulling ages out after the window and stops counting. Tasks already drawn keep their crew and wait.

**Example.** A Linux owner's Mac pull follower recently claimed work in this workspace. The owner can then draw a macOS-only crew from a complexity pool. The task is stored with that crew and pool provenance. It waits on the Linux owner under the same effective-OS intersection, and only a macOS follower claims it, through owner pull admission.

- A crew no serving host can run is still skipped at creation.
- A workspace with no serving followers draws exactly as a single host always has.
- Activity and purpose pools (recovery, review, pilot) run on the executing host and filter by that host alone. So does every admission-time draw.
- A host's OS is read from it when `orbit host add` registers it (discovery reports `host_os`). An entry registered before that field existed records no OS, and counts for no limited crew until you remove it and add it again.

### Seeding and doctor

- Seeding copies a shipped `host_os` onto an installed default only when that install still omits the field.
- A value an operator set is kept. Clearing the field restores the shipped declaration on the next seed.
- Custom executors outside the shipped set are not rewritten.
- `orbit doctor providers` reports `unsupported on this OS` when `host_os` excludes this host, including when the binary is absent. An operator is not told to install it here.
- `not installed` is only for an executor this host may run whose command is missing.
- The full `orbit doctor` and the dashboard's Doctor panel agree. A routed crew whose executor excludes this host is `skipped`, with the same `unsupported on this OS` message and no remediation.

### Check whether tool calls are recorded

`orbit doctor providers` also reports tool telemetry per executor: the `TOOLS` column, and `tool_telemetry` in `--json` with `status`, `output_format`, `cause` and `remediation`. It is classified from the effective `args`, and is independent of whether the binary or sandbox is available.

| Executor and flag | Status |
|---|---|
| `grok` with `--output-format streaming-json` | `supported` |
| `grok` with `--output-format json` | `unavailable` |
| Any other, absent or non-grok configuration | `unknown`. It is never claimed to supply traces. |
| An executor with no `command` | `not_applicable` |

With `--output-format json`, grok prints one result document with no tool-call frames. Runs still succeed, and their answer and usage are read. But no tool calls or first-edit (turns-to-edit) samples are recorded. The report gives the cause and the one-flag change to the installed `resources/executors/grok.yaml`.

The diagnostic is read-only and never rewrites an executor. Only runs started after the operator edits it record tool calls.

<a id="executor-authentication-recovery-probes"></a>

## Re-admit a provider after an authentication failure

An executor may declare `spec.auth_probe`: a small model call that checks whether a login works again. A **pull drain** is a drain on a follower host that pulls tasks from the host that owns the workspace.

### When a probe runs

Only a pull drain's **auth-excluded** providers run a probe. It never runs:

- at drain start;
- for healthy crews;
- after the window closes;
- for capacity or refusal exclusions.

The first attempt is due ten minutes after the failed leaf. Failures wait twenty minutes, then thirty, which is the cap.

Without a probe, the exclusion lasts the whole window. Re-login and start a new drain. Owner-local drains use timed, task-specific [provider holds](07-crew-recovery.md#provider-failure-holds) instead. For the drain-side view, see the [distributed drain runbook](../runbooks/RB-37-follower-drain.md).

### What a probe changes

Exclusions and probes are per provider account. A crew that sets [`env`](19-crew-accounts.md#give-one-crew-its-own-account) is excluded, probed and re-admitted alone. The provider's default login covers its crews without `env`.

A pass durably acknowledges those auth failures and re-admits that account's crews within the window. It never clears a preflight, capacity, crew or host exclusion.

### The shipped claude probe

Only the shipped **claude** executor declares a probe. It is a minimal `claude -p --model haiku` call with built-in and MCP tools disabled ([CLI contract](https://code.claude.com/docs/en/cli-reference)). The prompt is one line on stdin. Success is exit zero plus `ORBIT_AUTH_OK` on stdout.

- Each attempt costs one model request.
- `claude auth status` is not used. Cached status can lag a real 401 and may refresh shared OAuth credentials.
- Codex, Gemini, Antigravity, Grok, Copilot and Muse declare none, because their minimal model-call and success contracts are not established.
- `local-shell` has no provider authentication.

### Add a probe to an installed executor

Seeding preserves existing operator executor definitions. To opt in, add the declaration to the installed definition and start a drain.

```yaml
auth_probe:
  args: ["-p", "--model", "haiku", "--output-format", "text", "--tools", "", "--disallowedTools", "mcp__*", "--strict-mcp-config", "--mcp-config", '{"mcpServers":{}}', "--max-turns", "1", "--no-session-persistence"]
  stdin: "Reply with exactly ORBIT_AUTH_OK."
  timeout_seconds: 60
  success: { kind: stdout_contains, text: ORBIT_AUTH_OK }
  relogin_hint: "Run `claude auth login`, or renew `claude setup-token` and pass CLAUDE_CODE_OAUTH_TOKEN in [execution.env].pass."
```

- `args` replaces the activity argv. It uses the same resolved executor command and launcher.
- `success.kind` is `exit_zero`, or `stdout_contains` with non-empty `text`. Both require exit zero.
- `timeout_seconds` is 1–120.

### What a probe runs with

- The leaf runner's cleared environment, plus `[execution.env].pass`. A crew account's own [`env`](19-crew-accounts.md#give-one-crew-its-own-account) is added, so the probe checks the credential that crew's leaves used.
- Provider-required and fixed entries.
- Sandbox resolution and provider carve-outs, including the macOS login keychain.
- Bounded process-tree supervision.
- No Orbit activity tool grants.

Without explicit `allow_fallback`, a sandbox refusal keeps the exclusion and backoff.

### See probe state

These show the provider account, host, exclusion time, auth class, re-login hint, credential origin and next probe time:

- `orbit doctor`: `provider-auth:<provider>`, or `provider-auth:<provider>/<crew>` for a crew account;
- `orbit run show <drain>`;
- the dashboard drain panel.

Doctor reads the record and calls no provider.

Credential origin names a passed `CLAUDE_CODE_OAUTH_TOKEN` (or `ANTHROPIC_API_KEY`) by name only. Otherwise it names the macOS keychain or provider cache. It shows the configured route, not a keychain read, and not proof of which credential the CLI used.

To avoid sharing a rotating Desktop login, pass a dedicated `claude setup-token` credential as `CLAUDE_CODE_OAUTH_TOKEN`.

<a id="executor-inspection-tools-inspection_args"></a>

## Let a pilot inspect source

An executor may declare `spec.inspection_args`. These are arguments appended to its argv for a pinned-source inspection run, such as a task pilot or escalation triage. They let the CLI's own file-read and shell tools work unattended in the inspection checkout.

```yaml
spec:
  inspection_args: [--config, features.shell_tool=true, --config, features.unified_exec=true]
```

| Value | Meaning |
|---|---|
| An empty list | The executor's static `args` already enable those tools |
| Omitted | The executor has no known inspection surface |

- The shipped **claude** executor declares `[]`, because `--tools default` enables Read and Bash.
- The shipped **codex** executor declares the shell and unified-exec features shown above.
- No other shipped executor declares the field.

### An executor with no inspection surface

- Inspection draws skip its crews. See [Pilots and triage need a crew that can inspect source](21-crew-details.md#pilots-and-triage-need-a-crew-that-can-inspect-source).
- An explicit or run crew that names it fails before launch with the non-retryable `InspectionToolsUnavailable` error. The error names the executor and this field.
- Declare the arguments once the CLI's native tools are known to work non-interactively under the `reviewer` profile.

### Installed definitions and read-only

- An installed definition that omits the field takes the shipped default executor's declaration of the same name. Existing `codex` and `claude` installs inspect without reseeding. A value set on the installed definition wins.
- Read-only is enforced by the `reviewer` filesystem profile, not by these arguments.

<a id="executor-image-input-image_input"></a>

## Send images to a model

An executor may declare `spec.image_input`: how image files reach its model. Images never travel in prompt text. They are staged as files in the run's scratch directory.

```yaml
spec:
  image_input:
    mode: attach_args          # or native_read
    formats: [png, jpeg, webp] # png is required: it is the canary's format
    max_images: 40             # canary included; at least 2
    attach_args: ["--image", "{path}"]   # attach_args only: argv per image
```

| Mode | How the model gets the image |
|---|---|
| `native_read` | The CLI's own file-read tool presents image files to the model. The prompt lists the staged paths and tells the agent to read each one. |
| `attach_args` | The images are attached at launch. `attach_args` is appended once per image, with `{path}` replaced by the staged file. Only scratch paths reach argv, never content. |

### Which executors take images

| Executor | Mode | Formats |
|---|---|---|
| **claude** | `native_read` | PNG, JPEG, WebP, GIF |
| **codex** | `attach_args` with `--image {path}` | PNG, JPEG, WebP |
| **muse** | `attach_args` with `--image {path}` | PNG |

Each is declared only because its lane passed the canary probe below. The gemini, antigravity, grok and copilot executors declare none.

### Declare it on an executor

- An installed definition that omits the field takes the shipped default executor's declaration of the same name, as `inspection_args` does. A value set on the installed definition wins.
- Omitting the field means the executor cannot take images.
- A definition with an invalid declaration fails to load with `invalid spec.image_input: …`.

These make a declaration invalid:

- an unknown key;
- no `png` in `formats`;
- a repeated format;
- `max_images` below 2;
- `attach_args` with `native_read`;
- `attach_args` mode without `attach_args`;
- a template without `{path}`.

### Ask for images in an activity

The activity input `image_input` is an object. Its optional `images` lists the image paths as strings: `{"images": ["diagram.png"]}`.

- A null or absent `image_input` asks for no images.
- An object without `images`, or with an empty list, asks for the canary alone.
- Any other shape fails before staging or launch with `image_input_unavailable`, naming the invalid `image_input`. That covers a non-object request, an unknown field, `images` that is not a list, and a non-string or empty entry. No requested image is dropped.

An activity whose input asks for images on a crew that cannot take them fails before launch with the non-retryable `image_input_unavailable` error. The error names the executor and `spec.image_input`. A crew cannot take them when its executor omits the field, or when it sets [`vision = false`](06-crews.md#define-a-crew).

### Which files are staged

Only regular files are staged. A requested image is refused before launch with a `stage image …` error that names the path when it is any of these:

- a FIFO, socket, directory, device or another non-regular file;
- a symlink that resolves to one of those.

When the source opens, the refusal reports `not a regular file (found <kind>)`. When opening the source itself fails, the staging error keeps that open error instead. A Unix-domain socket on Linux does this, with an OS error such as `No such device or address (os error 6)`.

The source is opened without blocking. A named pipe with no writer cannot stall preparation before provider supervision starts.

### The canary

Every image-input invocation is first given a canary: a generated PNG of a random six-character code. It is created per invocation in scratch and never written to a task. The agent must return the code as `result.canary`. The canary proves delivery, not judgement.

- A delivery result without the code, or with another code, is refused as `[image_not_seen]`. This is a retryable step failure that also records the step failure code `image_not_seen`.
- Only Orbit's own canary check records that code. An agent that declares `image_not_seen` itself does not.
- The image-input probe records the same miss for that crew, and the probe run still completes. One crew does not fail the probe batch.
- Each check emits an `activity.image_canary_checked` audit event with the crew, mode and `seen`.

### Visual hold

A crew whose newest two or more canary checks all missed is reported as held. The hold lasts until 30 minutes after its last miss. It doubles with each further consecutive miss, up to 24 hours, like a [provider failure hold](07-crew-recovery.md#provider-failure-holds). Its next passing check clears it.

The hold is read from the audit events, so it covers probes and deliveries alike.

### Probe every crew

`orbit agents vision-probe` runs the canary for every enabled crew outside any delivery, one `image_input_probe_pipeline` run each. It prints one row per crew: executor, model, mode, result and any visual hold.

| Result | Meaning |
|---|---|
| `seen` | The agent returned the code |
| `image_not_seen` | The crew finished without the code. Its probe run still completes |
| `no_image_input` | The executor declares no `image_input` |
| `vision_off` | The crew sets `vision = false` |
| `no_cli_runtime` | The crew has no CLI runtime |
| `failed` | The run failed, or its canary check cannot be found |
| `timeout` | The run did not settle in time |

Each row uses only that run's canary check. If a settled run's check cannot be found, its row is `failed` with an explanatory detail, even if the run succeeded. Another run's check cannot supply the result.

- `--crew <name>` (repeatable) probes only those crews. It fails before launching anything when a named crew cannot take images.
- `--timeout-seconds` bounds the wait (default 900).
- Declare `image_input` on an executor only after its probe passes.
- Set `vision = false` on a crew whose model keeps returning `image_not_seen` on a lane that passes for others.

## How audit names the agent

Process audit maps `ORBIT_AGENT_NAME` and `ORBIT_AGENT_MODEL` to an agent family. This affects recorded identity only, not command authorization.

- An invalid pair, such as `copilot` with a `claude-*` model, records `unknown` with a warning.
- An agent envelope with no identity records `unknown` with a warning.
- An **agent envelope** is a non-empty name and model, a truthy `ORBIT_MANAGED_RUN_CONTEXT` and `ORBIT_TASK_ACTOR_KIND=agent`.
- An agent envelope takes precedence over `ORBIT_ACTOR`, the operator override and the OS username.
