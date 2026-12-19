---
type: context
summary: "Which providers a crew can name, how Orbit picks a provider and crew, how it runs and sets up each provider's CLI, which providers are retired, and how a provider is re-admitted after an authentication failure."
created_date: 2026-11-27
reader: "an operator or contributor setting up, choosing or debugging a provider"
question: "which providers can Orbit run, how does it invoke their CLIs, and how do I re-admit a provider after an authentication failure?"
---

# Providers and executors

Orbit runs the providers `claude`, `codex`, `gemini`, `grok`, `copilot`, `antigravity` and `muse`, each by launching its own CLI, and re-admits a provider after an authentication failure through a probe.

A **provider** is the agent CLI that does the work, such as `claude` or `codex`. A **crew** is a named provider and model; see [Define a crew](06-crews.md#define-a-crew). An **executor** is Orbit's definition of how to launch one provider's CLI: its arguments, sandbox and model flag. A **lane** is one provider's route from crew to CLI.

Executor settings for MCP registration, host operating systems, source inspection, image input and audit names are on [Provider capabilities and executor settings](31-provider-capabilities.md). [Where the other questions went](#where-the-other-questions-went) lists each old section and its new page.

**On this page**

- [Which providers can I name?](#which-providers-can-i-name)
- [Which provider and crew does Orbit use?](#which-provider-and-crew-does-orbit-use)
- [What happens when a provider cannot run?](#what-happens-when-a-provider-cannot-run)
- [How Orbit runs a provider's CLI](#how-orbit-runs-a-providers-cli)
- [Retired providers](#retired-providers)
- [Re-admit a provider after an authentication failure](#re-admit-a-provider-after-an-authentication-failure)
- [Where the other questions went](#where-the-other-questions-went)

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
| `antigravity` | `neon` |
| `muse` | `muse-ember` |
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

An activity input that sets `required_provider` (for example `claude`) checks the resolved crew's provider before launch. A crew on another provider is refused with an error naming both providers. An empty `crew` alongside `required_provider` is refused too, rather than falling back to the run's crew. Without the key, selection is unchanged.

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
| Install | `~/.local/bin/muse`, a launcher that execs `~/.local/bin/muse-bin-<version>`. Check with `muse --version`. Init detects `muse` on `PATH` and enables the `muse-ember`, `muse-spark`, `muse-wonder` and `muse-wonder-full` crews. |
| Auth | `muse login` (Meta account, browser device code) once, outside Orbit. Or `pass = ["META_API_KEY"]`, which Muse prefers. `muse auth set --api-key-stdin` also works. |
| Model | A catalog id (`muse-ember-1.1`). `muse model-profile show <model> [--effort <tier>]` resolves one. |
| Effort | Rendered as `--reasoning-effort`. Muse's CLI accepts `none` … `ultra`, which covers every Orbit effort. Orbit itself accepts only `low`, `medium`, `high`, `xhigh` and `max`. An invalid `[crews.<name>].effort` is warned about and ignored at config load (`orbit doctor` lists it); only `orbit config set` and `<crew>@<effort>` pool entries refuse it. |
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

`muse exec --image <PATH>` (repeatable) attaches a local image. On Muse Code 1.4.14 (Linux), an authenticated canary probe passed for all three shipped crews. The shipped executor therefore declares [`image_input`](31-provider-capabilities.md#send-images-to-a-model) `attach_args` for PNG.

#### How Orbit reads Muse output

Orbit reads only string `payload.text` of the last `run.terminal.*` record, and only when its `payload.terminal` is `completed`.

- On completed terminals, a missing or non-string `payload.text` cannot be replaced by `payload.message`, `payload.error`, `payload.error.message` or `payload.reason`.
- For non-completed terminal diagnostics, Orbit keeps non-empty `payload.text` first. If it is empty or whitespace-only, it tries `payload.message`, then `payload.error` (or `payload.error.message`), then `payload.reason`. Empty or whitespace-only values fall through.
- These fail the step: `failed`, `cancelled` and unknown terminal values (the field is wire-open), a missing terminal record, a stdout line that is not a JSON record with a `payload_type`, and a non-zero exit even with a completed record.
- These never count as completion: the prompt echoes (`run.lifecycle.started`, `turn.input.user`), partial `run.output.delta` text and child-task records.
- A failed terminal whose reason says the model call chain exceeded its wall-clock ceiling with `dominant failure [server]` marks the step failure as an unavailable Muse provider, on either exit code. The hold stays in effect until the backoff expires or a Muse invocation started after the failure succeeds on the same host and account. A reason that also names capacity, refusal, quota, a usage limit or authentication keeps that class.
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

## Where the other questions went

These questions have their own page. Each old section of this page links to its new home, and its old anchor still works.

| Old section | Page that answers it |
|---|---|
| <a id="mcp-client-registration"></a><a id="register-orbits-mcp-server-with-a-client"></a>[Register Orbit's MCP server with a client](31-provider-capabilities.md#register-orbits-mcp-server-with-a-client) | [How do I configure MCP registration, OS targets, source access, images and audit labels?](31-provider-capabilities.md) |
| <a id="executor-host_os"></a><a id="which-operating-systems-can-an-executor-run-on"></a>[Which operating systems can an executor run on?](31-provider-capabilities.md#which-operating-systems-can-an-executor-run-on) | [How do I configure MCP registration, OS targets, source access, images and audit labels?](31-provider-capabilities.md) |
| <a id="executor-inspection-tools-inspection_args"></a><a id="let-a-pilot-inspect-source"></a>[Let a pilot inspect source](31-provider-capabilities.md#let-a-pilot-inspect-source) | [How do I configure MCP registration, OS targets, source access, images and audit labels?](31-provider-capabilities.md) |
| <a id="executor-image-input-image_input"></a><a id="send-images-to-a-model"></a>[Send images to a model](31-provider-capabilities.md#send-images-to-a-model) | [How do I configure MCP registration, OS targets, source access, images and audit labels?](31-provider-capabilities.md) |
| <a id="how-audit-names-the-agent"></a>[How audit names the agent](31-provider-capabilities.md#how-audit-names-the-agent) | [How do I configure MCP registration, OS targets, source access, images and audit labels?](31-provider-capabilities.md) |
