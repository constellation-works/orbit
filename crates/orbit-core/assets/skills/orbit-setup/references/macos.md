# macOS: the Claude worker token and the clock env file

For a Mac running unattended Claude activities (implementers, final recovery,
the task pilot, reviewers) or with the sweep clock installed.

## Why a worker token

Without `CLAUDE_CODE_OAUTH_TOKEN` (or `ANTHROPIC_API_KEY`) the `claude` CLI falls
back to the Claude Desktop app's shared OAuth login, which the Desktop revokes on
every refresh: a run on it fails part-way with
`claude provider authentication failure (HTTP 401): OAuth token revoked` and the
task goes `blocked`. Unattended runs use a dedicated worker token.

Orbit enforces this: on macOS a Claude activity whose provider environment holds
neither variable is refused at invocation, before `claude` starts, with an error
naming the variable. A drain started without the token claims no Claude work:
its crew window excludes the Claude crews and the submission says so. An
explicit `--allow-crew` naming only Claude crews is refused. Such a drain usually
means a shell that skipped `~/.zprofile`; start it from a login shell.

A Claude crew whose global `[crews.<name>] env` maps its own credential
(`env = ["ANTHROPIC_API_KEY=ANTHROPIC_CREDITS_API_KEY_1"]`) is checked on that
composed environment instead: it runs without the shared token, and only a
variable source needs exporting (plus, for the clock, a `clock.env` line). A
`file:` source needs neither.

## Set it up

1. Create the token once: `claude setup-token`.
2. Export it for login shells in `~/.zprofile`:
   `export CLAUDE_CODE_OAUTH_TOKEN=<token>`. Start drains from a login shell
   (`zsh -l -c 'orbit run auto …'`); an agent tool's non-login shell doesn't
   read `~/.zprofile`.
3. Admit it to agents. A workspace with no `config.toml` of its own uses the
   global `[execution.env] pass`. A workspace whose `config.toml` sets policy (a
   file holding only `[plugin_enablement]` doesn't count) doesn't inherit it: if
   the file omits `pass` it gets the built-in default, and a `pass` it sets
   *replaces* the global list. Add `CLAUDE_CODE_OAUTH_TOKEN` to the list each
   workspace resolves (`orbit config show` lists it and its layer).

   Without its own policy file, add it to the global `config.toml`; otherwise
   to that workspace's `config.toml`, restating the full list it resolves now
   plus the token. A name missing from the resolved list is stripped even when
   the process holds it.
4. Give the clock the same token, below.

## The clock env file

launchd starts `orbit clock tick` with no login environment, so clock-started
runs (routines, auto-tasks) never see `~/.zprofile`. The unit file holds no
secret; the tick reads `~/.orbit/clock.env`:

```bash
orbit routine init --install-clock   # also creates ~/.orbit/clock.env (0600, comments only) if absent
$EDITOR ~/.orbit/clock.env           # CLAUDE_CODE_OAUTH_TOKEN=<token>
```

- One `NAME=value` per line; `#` comments, a leading `export ` and one pair of
  quotes around the value are accepted. Nothing is expanded.
- Only names in the effective `execution.env.pass` of the workspaces the tick
  evaluates, and the sources their crews' `env` entries read, are loaded; the
  rest is ignored. `ORBIT_*` names are never loaded.
- A non-empty value already in the tick's environment wins over the file; an
  empty one can be filled from it. Credentials pass as per-workspace
  child-environment data without changing the tick's process environment.
- The tick refuses a file that is a symlink, not owned by the user, or readable
  by group or others (`chmod 600 ~/.orbit/clock.env`). It reports a `clock.env`
  load error and still runs; Claude activities then fail with the missing-token
  error above.
- `orbit clock tick --json` lists loaded names as `clock_env_loaded` (never
  values). A `--dry-run` loads nothing.

Linux uses the same file and loader, so the systemd unit is unchanged. A systemd
user service has no login environment either, so put any pass-listed credential
the timer-started runs need there.

## Verify

`orbit doctor` has a `claude-worker-token` row. On macOS, it warns if a routed
Claude crew needs the shared token but the effective `pass` omits it, or the
installed clock's `clock.env` lacks an admitted token (a name `pass` omits is
reported as a mismatch). Crews mapping their own credential through `env` skip
the shared-token check. For these crews, the row warns about missing `clock.env`
entries only for variable `env` sources; it does not check `file:` sources.

`env-pass` is a doctor-process diagnostic: for pass-listed names it checks the
environment running `orbit doctor` and counts non-empty `clock.env` values as
held; it checks crew `env` sources against the doctor process and can warn even
when a CLI-launched owner job will receive that source from `clock.env`. It
does not change the doctor process or inspect one particular job's resolved
environment.

CLI-launched drains and jobs, dashboard jobs, and MCP-triggered owner jobs
fill admitted names and crew sources missing or empty in their launching
process from `clock.env`. A non-empty process value wins.
