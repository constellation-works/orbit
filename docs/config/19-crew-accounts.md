---
type: context
summary: "How to give one crew its own provider account with the crew's env list, and how limits, holds and exclusions then treat that account."
created_date: 2026-12-10
reader: "an operator who runs a crew on a separate provider account, such as a prepaid API key"
question: "how do I give a crew its own account?"
---

# Crew accounts

To give a crew its own account, list in the crew's `env` the credential variables that only its agents receive. A crew is a named provider and model; see [Define a crew](06-crews.md#define-a-crew).

**On this page**

- [Give one crew its own account](#give-one-crew-its-own-account)

<a id="per-crew-credentials-env"></a>

## Give one crew its own account

By default, every crew of a provider reads its credential from the same agent
environment, so they share one account. A crew's `env` list points that crew alone at
another account. An example is an API key with prepaid credits next to a Claude
subscription.

```toml
# ~/.orbit/config.toml (global only)
[crews.opus-credits]
provider = "claude"
model = "claude-opus-5-5"
effort = "high"
env = ["ANTHROPIC_API_KEY=ANTHROPIC_CREDITS_API_KEY_1"]

# or read the key from a file instead of a variable
[crews.opus-credits-file]
provider = "claude"
model = "claude-opus-5-5"
effort = "high"
env = ["ANTHROPIC_API_KEY=file:~/.config/anthropic/credits-key"]   # chmod 600
```

| Entry | What this crew's agents receive |
|---|---|
| `NAME` | `NAME` from the launching process, whether or not [`pass`](10-execution.md#executionenv--the-agent-subprocess-environment) lists it |
| `NAME=SOURCE` | `NAME`, set to the value of `SOURCE` from the launching process. For [owner jobs](10-execution.md#executionenv--the-agent-subprocess-environment), the value can come from `~/.orbit/clock.env`. The agent never receives `SOURCE` itself |
| `NAME=file:PATH` | `NAME`, set to the contents of the file at `PATH`, with the trailing newline trimmed |

Keep a `SOURCE` under a name no CLI reads, such as `ANTHROPIC_CREDITS_API_KEY_1`.
Interactive shells and other crews are then unaffected, and different crews can use
different keys.

A `file:` source is read by the host itself each time it starts an agent, outside the
agent sandbox. The host sets only `NAME` in the agent's environment. No login shell,
service unit or `~/.orbit/clock.env` has to export anything. So one config line works for
CLI, dashboard and clock-started drains alike.

`PATH` must be absolute or start with `~/`, because the launchers have different working
directories. The `file:` prefix cannot be mistaken for a variable name, which never
contains `:`.

### Rules for `env` entries

- **Names and paths only, never values.** `NAME` and a variable `SOURCE` must be variable
  names: letters, digits and `_`, not starting with a digit. Neither may be an `ORBIT_*`
  name.
- **Malformed entries fail load.** So does a `file:` path that is empty, relative or ends
  in `/`, and so do two entries for one `NAME`. The error names the crew and the entry.
- **Global config only.** A workspace `config.toml` that sets `crews.<name>.env` fails
  load, naming the crew. `orbit config set` refuses it without `--global`. So a checkout
  cannot choose which host secrets its agents read.
- **The crew's entry wins.** It replaces the same name from `pass`, except for the
  task-identity names; see [Task identity is Orbit's](21-crew-details.md#task-identity-is-orbits). Other
  crews keep the shared `pass` environment.
- **One Claude credential.** When the entry sets `ANTHROPIC_API_KEY` or
  `CLAUDE_CODE_OAUTH_TOKEN`, the other one is removed from that crew's agents. Exactly
  the credential the crew chose is present.

Set an entry from the command line like this:

```bash
orbit config set --global crews.opus-credits.env '["ANTHROPIC_API_KEY=ANTHROPIC_CREDITS_API_KEY_1"]'
```

### A file source must be private

A `file:` source is held to the `clock.env` rules. The file must be a regular file owned
by the user running Orbit, with mode `600` or stricter. It must not be a symlink, though a
symlinked parent directory is fine.

Orbit does not read a missing, empty, symlinked, foreign-owned, or group- or
world-readable file. The crew is then unavailable, exactly like a crew whose source
variable is unset: the drain's window leaves it out, and its activities are refused.

The warning names the crew, the variable, the path and the file's state, never the
value. Examples of the state are `does not exist` and `refusing mode 644 … run chmod 600`.

### A crew with `env` is an account of its own

A crew that sets `env` is a provider account of its own. Every other crew of the
provider shares the provider's default login. The following key on the provider and that
crew for such a crew, and on the provider alone for the rest:

- [usage-limit readings](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit);
- [provider failure holds](07-crew-recovery.md#provider-failure-holds), and host holds
  of the task-pilot routine;
- pull-drain [authentication exclusions and probes](08-providers.md#re-admit-a-provider-after-an-authentication-failure);
- `--allow-crew`;
- `provider_limit_budgets` and `provider_limit_overrides`.

Crews without `env` behave as before. The subscription reaching its 5-hour limit does not
stop `opus-credits`. An expired or invalid key on `opus-credits` neither holds nor
excludes the subscription's crews.

Surfaces name such an account `provider/crew`, as in `claude/opus-credits`. Records
written before accounts were named carry no account, and read as the provider's default
login's.

### When a source is unset

A drain, ship or direct job start reports each crew whose source is unset or empty in its
`warning`. That covers `orbit run auto` (`--pull` included), `orbit run ship`, MCP and
the dashboard, including direct job starts through the dashboard,
`POST /api/jobs/{id}/run`, `orbit.pipeline.invoke` (explicit `input` and
`default_input: true`) and the MCP Control Center. `orbit run job` / `orbit job run`
prints those warnings on stderr instead.

- Each warning names the crew, the source and the variable.
- The run records them: `Unset crew env:` in `orbit run show`, `run.crew_env_unset` in
  JSON, and the dashboard run detail.
- The drain's crew window leaves the crew out. A pull drain's preflight lists it as
  excluded.
- An activity dispatched as that crew anyway, such as with an explicit `--input crew=`,
  is refused before its provider starts. It is not run on the provider's default login.
- `orbit doctor`'s `env-pass` row reports it.

Readiness shows tasks excluded this way as `crew_env_unset`, with the crew and source
names. With a live drain, readiness uses that drain's recorded missing sources.
Otherwise it checks the current launching environment.

When a crew stays out of a pool for a while, Orbit warns; see
[A pool crew that stays excluded](21-crew-details.md#a-pool-crew-that-stays-excluded).

### Make the source reach a service

A `file:` source needs none of this section: the host reads it directly in every
launcher. A variable source must reach the drain through one of the paths below.

| Drain started from | Inherits |
|---|---|
| The dashboard | `orbit-web.service`, or the web LaunchAgent on macOS, then admitted names from `~/.orbit/clock.env` that the service process lacks |
| MCP on the owner | the MCP server process, then the same `clock.env` fill |
| The clock | `orbit-sweep.service` or `com.orbit.sweep`, plus `~/.orbit/clock.env` |
| A shell | the shell, then admitted names from `~/.orbit/clock.env` for missing or empty values |

A variable exported by a login shell does not reach a service that is already running.
CLI, dashboard and MCP owner jobs can take an admitted name from `~/.orbit/clock.env`
when that process lacks it. A non-empty value already in the process wins.

A CLI job does not borrow the live web-service environment; it uses the launching process plus admitted defaults from `clock.env`. If the intended credential is absent or empty in the launching process and `clock.env` is missing or refused, no default is supplied. Fix the launch source before considering credential rotation. Older Orbit binaries without CLI fallback need a login shell when the credential is exported only by the login profile, for example `bash -lc 'orbit run auto'` from the workspace. Never copy service credentials into an arbitrary caller environment.

- **Linux.** Put the sources in an owner-only environment file. Reference it with
  `EnvironmentFile=/absolute/path/to/crew.env` in a `[Service]` drop-in, created with
  `systemctl --user edit orbit-web.service`. Run `systemctl --user daemon-reload`,
  restart the service, and start a new drain.
- **Linux, the sweep unit.** Configure it the same way if needed. Clock runs can instead
  read the sources from an owner-only `~/.orbit/clock.env`.
- **macOS.** Provide the source in the LaunchAgent's `EnvironmentVariables` and reload
  it. Or use `~/.orbit/clock.env` for owner jobs.

Keep values out of config and command arguments.

`orbit config set crews.<crew>.env`, dashboard crew/config writes
(`PUT /api/config/keys/crews.<crew>.env` and `PUT /api/config/crews/<crew>`), and
`orbit doctor` warn separately about missing shell sources and about installed managed
services. A `file:` source is reported by its file's state instead. A stopped or
unreadable service is reported as unverified, never assumed to inherit the shell.

On Linux, the check reads the running unit's process environment. On macOS, it reads
launchd's service environment and marks a truncated reply unverified. Clock sources in `~/.orbit/clock.env` are checked
separately. The web-service process check does not treat the file as part of that
process: it can warn that the service process lacks a crew source even when a
CLI, dashboard or MCP owner job will read that source from the file. A non-empty value
already in the process wins over the file.

### Where the overlay applies

The overlay applies to implementer, reviewer and recovery agents. It also applies to a
pull drain's [authentication probe](08-providers.md#re-admit-a-provider-after-an-authentication-failure)
for that crew.

A detached worker receives each source variable by name, through a name-only
`systemd-run --setenv` under [containment](02-machine.md#how-contained-workers-receive-environment-variables). It composes
the crew's environment itself, and reads a `file:` source from disk as the same user.

`orbit config show` and `config get crews.<name>.env` print the entries as written. The
dashboard shows them under the crew's name. None of these, `orbit doctor`, run records or
logs ever print a value.
