---
type: context
summary: "The agent subprocess: the `[execution]` keys, what environment and credentials it receives, and how to give it a provider credential."
reader: "an operator deciding what environment and credentials agents get"
question: "which `[execution]` keys exist, and what does an agent subprocess receive?"
created_date: 2026-11-27
---

# Execution configuration

Orbit includes sensitive runtime defaults and crew credentials in output redaction. Previously registered values remain covered until the process exits so delayed output is still scrubbed after rotation. Avoid printing credentials even when redaction is enabled.

This page lists the `[execution]` keys and says what environment and credentials an agent subprocess receives, for an operator.

An agent subprocess is the provider CLI that does a crew's work. A crew is a named provider and model; see [Crews and crew selection](06-crews.md).

**On this page**

- [Set the execution keys](#set-the-execution-keys)
- [Know the limits on one process](#know-the-limits-on-one-process)
- [See what an agent subprocess receives](#see-what-an-agent-subprocess-receives)
- [Change which names reach agents](#change-which-names-reach-agents)
- [Keep task identity out of agents](#keep-task-identity-out-of-agents)
- [Mute the warning for a login-based provider](#mute-the-warning-for-a-login-based-provider)
- [Find out why a name is reported unset](#find-out-why-a-name-is-reported-unset)
- [Give agents a provider credential](#give-agents-a-provider-credential)
- [Give one crew its own credential](#give-one-crew-its-own-credential)
- [Check that a credential reached the worker](#check-that-a-credential-reached-the-worker)
- [Worker scope](#worker-scope)
- [Clock-started runs](#clock-started-runs)
- [Claude on macOS](#claude-on-macos)

<a id="execution"></a>

## Set the execution keys

| Key | Default | What it does |
|---|---|---|
| `execution.codex.sandbox` | `workspace-write` | Codex sandbox mode: `read-only`, `workspace-write` or `danger-full-access`. A [security key](README.md#where-config-lives) |
| `execution.codex.approval_policy` | unset | **Advanced.** `untrusted`, `on-request` or `never`. A security key |
| `execution.env.pass` | `HOME`, `PATH`, `CODEX_HOME`, `TMPDIR`, `USER` (plus `__CF_USER_TEXT_ENCODING` on macOS) | Environment names passed into every crew's agent subprocesses. A security key. See [what an agent subprocess receives](#see-what-an-agent-subprocess-receives) |
| `execution.env.login_auth` | `[]` | **Advanced.** Providers (`claude`, `codex`) whose agents sign in through the CLI's own login. See [Mute the warning](#mute-the-warning-for-a-login-based-provider) |

A crew's [`env`](19-crew-accounts.md#per-crew-credentials-env) adds names for that crew alone, on top of `pass`.

Two details of `execution.codex.sandbox`:

- Under `workspace-write`, Codex's extra writable roots are Orbit's runtime stores. They are never the whole workspace `.orbit` or `~/.orbit`.
- `orbit init` seeds `danger-full-access` globally.

## Know the limits on one process

**Timeout of `proc.spawn`.** One `proc.spawn` call inside a managed activity may use a timeout of at most 45 minutes. The activity's remaining wall-clock budget also caps it, and Orbit passes that budget to the agent as `ORBIT_ACTIVITY_DEADLINE_UNIX_MS`. Outside an activity the ceiling is 60 seconds. The result reports `timeout_ceiling_ms` and its source.

**Stalled provider process.** A provider process that produces no stdout or stderr and uses no CPU for 30 minutes is ended. Its step fails as stalled, so the usual retry and recovery path runs. The wall-clock timeout still applies.

Both limits are fixed. `execution.proc_spawn_max_timeout_minutes` and `execution.agent_stall_minutes` are now ordinary unknown settings. See [validation and errors](15-validation.md#validation-and-errors).

<a id="executionenv--the-agent-subprocess-environment"></a>

## See what an agent subprocess receives

Every agent subprocess starts from a **cleared** environment. It runs bare, under Bubblewrap or under `sandbox-exec`, and the rule is the same. It receives the groups below, plus Orbit's managed Python bytecode default.

| Group | Contents |
|---|---|
| Baseline | `HOME`, `LANG`, `LC_ALL`, `LOGNAME`, `PATH`, `SHELL`, `TERM`, `TMPDIR`, `TZ`, `USER`. `PATH` starts with any [`workflow.validation_env.path`](05-workflow-validation.md#agent-sessions-share-the-configured-path) entries |
| `pass` | Names listed in `execution.env.pass`, except the reserved task-identity names. The default list is in the table above |
| Provider extras | Variables the selected provider runtime declares it needs |
| Orbit envelope | Named `ORBIT_*` variables, listed below |
| Crew `env` | The crew's own `[crews.<name>] env` entries, applied after `pass`. See [Crew `env`](#crew-env-entries) |
| Orbit-managed defaults | `PYTHONDONTWRITEBYTECODE=1` and, for provider sessions, `PYTHONPYCACHEPREFIX` pointing to private invocation scratch. Nonempty values already present are preserved |

This is an allowlist, not a secret filter. A benignly named credential such as `DATABASE_URL` never reaches an agent unless you name it in `pass` or in a crew's `env`. Agents keep network access, so the allowlist is the boundary against accidental exfiltration.

### The Orbit envelope

- Run, task and session identity: `ORBIT_RUN_ID`, `ORBIT_TASK_ID`, `ORBIT_SESSION_ID` and others.
- Locators: `ORBIT_WORKSPACE`, `ORBIT_WORKTREE_ROOT`, `ORBIT_BIN`, `ORBIT_REGISTRY_ROOT` and others.
- Activity bindings: `ORBIT_ACTIVITY_*`, `ORBIT_STEP_INDEX` and others.
- Privilege-bearing names (`ORBIT_OPERATOR`, `ORBIT_WORKSPACE_CLAIM_TOKEN`) are not admitted. An inherited `ORBIT_ROOT` is removed.

### Crew `env` entries

The global `[crews.<name>] env` entries for the crew the agent runs as are applied after `pass`, except the reserved task-identity names.

- Each entry's name takes its source's value from the launching process. It replaces the same name from `pass`.
- Other crews never receive it.
- An unset source leaves the name out for that crew.

See [per-crew credentials](19-crew-accounts.md#per-crew-credentials-env).

## Change which names reach agents

```toml
[execution.env]
pass = ["HOME", "PATH", "CODEX_HOME", "TMPDIR", "USER", "GITHUB_TOKEN"]
```

- `pass` replaces the default rather than extending it. Restate the baseline names you want.
- `pass` is shared by every crew. A crew's [`env`](19-crew-accounts.md#per-crew-credentials-env) entry adds a name for that crew alone, and replaces the same name from `pass` for it.
- A listed name that is unset is absent, not empty. Names must be valid identifiers.
- `pass` is a [security key](README.md#where-config-lives). A workspace file that omits it gets the built-in default, not the global value.

### When a workspace file drops a provider credential

Any [workspace config file](README.md#security-keys-do-not-inherit) takes the place of the global `pass` list, even one that only sets `[workflow]`. A provider credential the global list passes then reaches no agent of that workspace unless its own `pass` lists it too.

Orbit says so where you look first. It names the variable, the workspace's config file and the key to set, never a value:

- `orbit doctor`'s [`env-pass-dropped`](../runbooks/RB-10-health-checks.md#env-pass-dropped) row warns, on Linux and macOS, when a routed crew uses that provider.
- A provider authentication failure, the re-login hint of a failure on this host and the macOS refusal of a Claude activity name the same cause.

To fix it, add the name to the workspace file's `[execution.env] pass`, restating every other name the workspace needs. If the CLI's own login authenticates the provider instead, list it in [`login_auth`](#mute-the-warning-for-a-login-based-provider).

A crew whose [`env`](19-crew-accounts.md#per-crew-credentials-env) supplies its own credential does not depend on `pass` and gets no warning. The names checked are `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_API_KEY` (`claude`), `CODEX_API_KEY` (`codex`), `COPILOT_GITHUB_TOKEN`, `GH_TOKEN` and `GITHUB_TOKEN` (`copilot`), `GEMINI_API_KEY` (`gemini`, `antigravity`) and `META_API_KEY` (`muse`).

### Inheriting the full environment

This is not configurable. A stale `execution.env.inherit` is ignored.

The internal inherit seam still removes privilege-bearing `ORBIT_*` names before a child starts. That means `ORBIT_OPERATOR`, `ORBIT_WORKSPACE_CLAIM_TOKEN`, and any other `ORBIT_*` name outside the execution envelope.

## Keep task identity out of agents

`ORBIT_TASK_ID`, `ORBIT_ACTIVE_TASK_ID` and `AGENT_TASK` are reserved. You cannot pass them in.

- CLI dispatch clears all three from every provider environment. That includes values inherited from the launching process, listed in `pass` or mapped by a crew's `env`.
- An activity bound to one task then sets all three to that task's ID.
- An unbound or multi-task activity receives none.

## Mute the warning for a login-based provider

`login_auth` lists providers whose CLI keeps its own login (`claude login`, `codex login`), such as `login_auth = ["claude"]`.

For a listed provider, these skip its credential variables in `pass` when they are unset:

- `orbit doctor`'s `env-pass` row.
- The drain, ship and job start warnings.
- `orbit attention`.

The variables are `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_API_KEY` for `claude`, and `CODEX_API_KEY` for `codex`.

- It is a declaration, not a check. Orbit reads no credential, so a logged-out provider is not detected.
- The operator sets it on each host that authenticates this way.
- With it unset, or not naming the provider, those names warn as usual.
- It mutes the unset-name warning and the [dropped-credential](#when-a-workspace-file-drops-a-provider-credential) cause. It does not change what agents receive.

## Find out why a name is reported unset

CLI jobs, including repilots from non-login shells, use the same owner defaults as clock, dashboard and MCP jobs. A non-empty value in the launching process wins. For a missing or empty value, Orbit checks the owner's private `~/.orbit/clock.env` for admitted `pass` names and crew variable sources.

Older Orbit binaries without this CLI fallback need a login shell when the intended credential is exported only by the login profile, for example `bash -lc 'orbit run auto'` from the workspace. Current CLI jobs use the owner's `clock.env` fallback and do not borrow the live environment of a running web service.

If neither source supplies a `pass` name, the provider may use another login. The warning alone does not refuse the start or force API-key authentication.

If Claude authentication fails on one run, check the run’s missing names, the selected crew and account, and the file permissions on the launching host before considering token rotation. An `Unset env:` name means the effective launch environment lacked that name; a missing or refused `clock.env` means no defaults came from that file. Treat either as a launch-source omission only when the intended credential was not already present in the launching process. Treat the failure as provider-side only when the intended credential for the selected account reached the provider and the provider explicitly refused it. Do not infer credential contents or expiry from these diagnostics. A later run succeeding with the same account confirms that later launch only; compare its path and credential source with the failed run. A successful login in another shell alone does not verify the worker’s credentials. Never print or log credential values.

### Where the warning shows

A drain, ship or direct job start reports each unset or empty name you added in its `warning`, a `Warning:` line in CLI text. That covers:

- `orbit run auto`, `--pull` included, and `orbit run ship`.
- MCP `orbit.workflow` action `auto` start, and action `ship`.
- The dashboard.
- Direct job starts through the dashboard, `POST /api/jobs/{id}/run`, `orbit.pipeline.invoke` (explicit `input` and `default_input: true`) and the MCP Control Center.

`orbit run job` / `orbit job run` prints those warnings on stderr instead. Names supplied by the process or the file neither warn nor appear as unset on the run. Orbit never prints or records credential values in the warning.

All of them record the names on the run: `Unset env:` in `orbit run show`, `run.env_pass_unset` in JSON, and the dashboard run detail. Built-in defaults are not reported, because `CODEX_HOME` and macOS's `__CF_USER_TEXT_ENCODING` can legitimately be absent.

### What `orbit doctor` checks

`orbit doctor`'s `env-pass` row counts a `pass` name as held when its own environment or a non-empty `~/.orbit/clock.env` value supplies it.

Inside an agent sandbox, which hides the service environment and `clock.env`, the row reports those names as `env-pass-unverified` rather than unset; see [`env-pass`](../runbooks/RB-10-health-checks.md#env-pass-and-claude-worker-token).

It checks [crew sources](19-crew-accounts.md#per-crew-credentials-env) against the shell it runs in, which `clock.env` does not clear. It also checks them against installed managed services, where the sweep service also counts `clock.env`.

### When a missing name refuses work

A missing per-crew source instead excludes that crew and refuses its activities; see [per-crew credentials](19-crew-accounts.md#per-crew-credentials-env). The [Claude-on-macOS check](#claude-on-macos) can also refuse an activity without a credential.

<a id="provider-credentials"></a>

## Give agents a provider credential

Provider credentials are opt-in. Neither the shipped config nor the built-in `pass` default includes `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY` or `CODEX_API_KEY`. Add only the names needed for the authentication route you intend to use.

| Authentication route | Agent variable |
|---|---|
| Claude dedicated worker token (`claude setup-token`) | `CLAUDE_CODE_OAUTH_TOKEN` |
| Claude API key | `ANTHROPIC_API_KEY` |
| Codex noninteractive API-key override (`codex exec`) | `CODEX_API_KEY` |

For Codex, `CODEX_API_KEY` is the documented per-run API-key override. `OPENAI_API_KEY` alone is not that override. See [OpenAI's noninteractive authentication guidance](https://developers.openai.com/codex/noninteractive#use-api-key-auth).

To share the key through `pass`, add `CODEX_API_KEY` to the effective list, and keep the existing entries. That list replaces the default and applies to every crew. A workspace file that omits it gets the built-in default rather than the global list.

## Give one crew its own credential

Add this to the existing crew in global config:

```toml
# ~/.orbit/config.toml
[crews.sol]
env = ["CODEX_API_KEY=CODEX_CREDITS_API_KEY_1"]
```

- The right-hand side is a variable name whose value comes from the launching process, not a literal key.
- Neither name needs adding to `pass`.
- Other crews do not receive this mapping.
- To read the credential directly from a file at agent start, use an owner-only [`file:` source](19-crew-accounts.md#per-crew-credentials-env).

## Check that a credential reached the worker

Run these on the execution host:

```sh
orbit config get execution.env.pass
orbit config get crews.sol.env
orbit doctor --check env-pass --json
```

Then keep these limits in mind.

- A successful SSH login-shell check does not prove the web service holds the source.
- Even when the service starts through `bash -lc`, later profile edits require a service restart before new runs inherit them.
- Inspect the effective unit and start time. Then verify names only in the live service or worker. Never print key values.
- Codex's stored `login status` alone does not prove which credential a worker uses with a per-run override.

## Worker scope

The same admitted names are given to a detached pipeline worker. On Linux, containment forwards them with name-only `systemd-run --setenv=NAME`. The values stay in the child environment and never appear in `systemd-run` or worker argv.

An explicit worker edit, such as a toolchain `PATH` or removing `ORBIT_ROOT`, wins over the admitted snapshot. See [how contained workers receive environment variables](02-machine.md#how-contained-workers-receive-environment-variables).

## Clock-started runs

launchd (macOS) or a systemd user timer (Linux) starts `orbit clock tick` with no login environment. The tick reads `~/.orbit/clock.env`, which `orbit routine init --install-clock` creates when it is absent, comment-only, with mode `0600`. There is no workspace `clock.env`.

```ini
# ~/.orbit/clock.env — placeholders; put real values only in the file
CLAUDE_CODE_OAUTH_TOKEN=<token-from-claude-setup-token>
ANTHROPIC_CREDITS_API_KEY_1=<api-key-for-the-credits-crew>
GITHUB_TOKEN=<github-token>
```

The file holds one `NAME=value` per line.

- Blank lines, `#` comments, a leading `export ` and one pair of surrounding quotes are accepted.
- Nothing is expanded.
- Empty values and names starting with `ORBIT_` are dropped.

For each discovered workspace, the tick gives its runs these as child-environment defaults:

- The names that workspace's effective `pass` admits.
- The sources its crews' [`env`](19-crew-accounts.md#per-crew-credentials-env) entries read.

The tick's own process environment is never changed.

- A non-empty value already in the tick's environment wins. An empty one can be filled from the file.
- A dry run loads nothing.
- Unit files never contain a secret.
- `clock.env` must be a regular file owned by the user running the tick, with mode `600`. A symlink, another owner, or group or world read access is refused as a load error that names the fix, such as `chmod 600 ~/.orbit/clock.env`. The tick still runs, but loads nothing from the file.
- The CLI, web service and `orbit mcp serve` read the file when opening a writable owner runtime. Only admitted child defaults are filled. The shell stays unchanged. Edits apply on the next CLI invocation or when the service or MCP server reopens the runtime. Observation and inspection opens skip the file. Detached workers inherit the launcher's selection.
- `orbit clock tick --json` reports loaded names as `clock_env_loaded`, never values.
- Sandboxed agents can't read `clock.env` itself. See [SECURITY.md](../../SECURITY.md#sandbox-model-and-known-limits).

## Claude on macOS

A Claude activity with neither `CLAUDE_CODE_OAUTH_TOKEN` nor `ANTHROPIC_API_KEY` in its environment is refused before `claude` starts. Orbit does not fall back to the Claude Desktop login, which the Desktop revokes mid-run.

The check reads the crew's composed environment. A crew whose [`env`](19-crew-accounts.md#per-crew-credentials-env) maps its own `ANTHROPIC_API_KEY` runs without the shared token.

To fix it, create a token with `claude setup-token` and admit `CLAUDE_CODE_OAUTH_TOKEN` through `pass` or a crew's `env`.

### What a drain does on such a host

A drain submitted on such a host, local or `--pull`, excludes the Claude crews that would be refused from its crew window. It claims only work it can run, and its submission names the remediation once. An explicit `--allow-crew` that names only such crews is refused.

### What doctor warns about

`orbit doctor`'s `claude-worker-token` row warns ahead of time. It names one of these:

- The `pass` list or `clock.env` that lacks the token.
- A crew credential source `clock.env` lacks.

A `clock.env` token under a name `pass` omits counts as lacking.
