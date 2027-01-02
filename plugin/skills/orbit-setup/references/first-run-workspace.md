# Setting Orbit up: initialize the workspace

## Contents

- [Step 4 — Initialize the workspace](#step-4--initialize-the-workspace)
  - [Grok MCP registration](#grok-mcp-registration)
  - [Workspace presets](#workspace-presets)

## Step 4 — Initialize the workspace

For agent-assisted PR delivery, from the repository root (omit `--mcp` for no client registration):

```bash
orbit workspace init --base-branch <integration-branch> --ship-mode pr --mcp
```

Fresh registration refuses an origin with URL credentials before writing
workspace state; remove them and use Git's credential helper or SSH instead.
Credential-free local origins are accepted; discovery redacts remote credentials
in older registrations.

This registers the checkout, creates `.orbit/` and seeds default skills, jobs,
activities, policies, routines and auto-task definitions. `--mcp` registers
Orbit's MCP server with detected agent clients as `orbit mcp serve --operator
--workspace <ws_id>` — **operator authority**, able to dispatch workflows
(`orbit.workflow` action `ship`), observe/resume runs and run
`orbit.command.exec`.

It is the deliberate bootstrap for a human-facing orchestrator; bare `orbit mcp
serve` and any worker/agent-launched MCP session stay agent-only. `--workspace`
binds the session so workspace-scoped tools route without a per-call selector
(most MCP clients cannot announce one at initialize).

The generated project `.mcp.json` entry is bound to this machine's workspace
ID and has operator authority. Keep that entry local; do not commit it into a
shared repository. Ordinary `orbit mcp init` without `--operator` creates
new agent-only entries. Existing operator entries persist until removed.
Review any generated client config before sharing it.

`orbit mcp serve --orchestrator <crew>` binds a purely descriptive default:
tasks the session creates are attributed to that crew unless the call passes its
own `orchestrator`. Independent of `--operator`, it grants nothing, doesn't
choose the crew or model a task executes under and never rewrites an existing
task.

It resolves against the call's workspace, so an unconfigured name fails that
call rather than selecting another crew. A connection outlives a client model
switch: pass `orchestrator` per call or restart the session when the
orchestrating crew changes.

Choose the real integration branch; don't assume the product default `main` is
the landing branch. `--ship-mode local` selects worktree-based local merge
delivery instead of PRs; change later with `orbit workspace ship-mode local|pr`.
For another host's workspace use `--role replica --owner <owner-machine-id>`
rather than creating another owner. See [multi-host.md](multi-host.md).

What it seeded and how to finalize:

- **Two shipped routines seed enabled when the seeding policy selects them:**
  `worktree-gc` and `task-pilot`. The `host-health` auto-task seeds disabled,
  like every other shipped auto-task, until someone opts in with
  `orbit auto-task enable host-health`. Unattended runs still need a host clock.

  Enabled, `host-health` files a weekly host-health review on the workspace
  owner once the host clock is installed; `orbit auto-task disable host-health` disables it, `orbit routine disable <routine-name>` a routine
  (operator only). → [automation-scheduler.md](automation-scheduler.md), [auto-tasks-authoring.md](auto-tasks-authoring.md)
- **`.orbit/` is per-user state.** `orbit workspace init` seeds a `.gitignore`
  ignoring all of `.orbit/` with no re-includes. Keep it. Seeded routines,
  auto-tasks and resources come from the binary, not git.
- **Generated definition files are ignored.** `orbit workspace init` updates
  `.gitignore` and writes `.orbit/auto_tasks/` and `.orbit/routines/`, which
  don't dirty the checkout. Orbit never auto-commits, stashes or discards
  operator modifications. Review the managed `.gitignore` entry; if git still
  tracks an older `.orbit/` tree, `orbit doctor` names `git rm -r --cached .orbit`.

Ordinary `orbit mcp init` installs agent-only authority. Re-registering a client
never implicitly grants operator authority; an existing operator registration
keeps its entry (below). `orbit mcp init --operator` explicitly creates an
operator registration. For federated setup use
`mcp init --federated` and [remote-access-mcp.md](remote-access-mcp.md).

Targeting specific clients, or a later second pass:

```bash
orbit mcp init --client claude --client codex        # repeatable
orbit mcp init --all --scope home                    # user-level rather than repo-local
```

Existing operator registrations keep their complete server entry, including
`--operator` and workspace binding, on explicit and automatic setup. To replace
one with agent authority, run `orbit mcp remove` for the same client and scope,
then `orbit mcp init`. New `mcp init` entries get agent authority, and `mcp
init --operator` registers operator authority; `workspace init --mcp` creates
operator registrations bound to its machine-local workspace ID.

Each client config write or removal logs an `mcp_config_write` event to
`~/.orbit/state/logs/orbit.jsonl` (config path and symlink target, source
caller, process ID, working directory, invocation and Orbit server arguments)
under the `orbit::mcp_config` tracing target (enabled in the
default file filter; an explicit `RUST_LOG` overrides it).

Supported clients: `claude`, `codex`, `gemini`, `antigravity`, `grok`, `cursor`,
`vscode`, `windsurf`. `--scope workspace` (default) writes repo-local config;
`--scope home` user-level. The current Google terminal CLI is `agy`
(Antigravity). Gemini CLI remains for enterprise / API-key deployments;
individual Gemini CLI accounts stopped on 2026-06-18.

### Grok MCP registration

Grok normally loads Orbit's MCP server from the project `.mcp.json` shared with
Claude Code, which `orbit workspace init --mcp` writes. To target Grok
explicitly run `orbit mcp init --scope workspace --grok`; for home,
`orbit mcp init --scope home --grok` (the shared Claude-compatible home file is
`~/.claude.json`).

Re-running MCP initialization migrates an older Orbit-generated Grok entry out
of `.grok/config.toml`, preserving other Grok settings and servers. When
`[claude_compat] imported = true` in `~/.grok/config.toml`, Grok ignores the
project `.mcp.json`, so initialization keeps the native `.grok/config.toml`
target. For home scope it also keeps that target when `[compat.claude]` has
`mcps = false` or `GROK_CLAUDE_MCPS_ENABLED=0`.

`grok inspect` shows which configuration source Grok loaded. The project
registration is shared: removing Orbit's entry through Claude Code or Grok
removes it for both. Gemini CLI uses `.gemini/settings.json`.

### Workspace presets

A preset is a TOML file a distribution ships to set up a workspace in one step.
Apply it with `--preset` at registration, or with `--force` on a registered workspace:

```bash
orbit workspace init --base-branch <integration-branch> --ship-mode pr --preset <distribution>.toml
orbit workspace init --force --preset <distribution>.toml   # already registered
```

One required key and three optional tables:

```toml
name = "<distribution>"                # required: 1-64 ASCII letters, digits, "-", "_" or "."

[seeding]                              # which shipped defaults this workspace seeds
routines = "none"                      # "all" (the default), "none", or a list of shipped names
auto_tasks = ["<shipped-auto-task>"]

[enable]                               # switch on definitions an enabled plugin already seeded
routines = ["<plugin-routine>"]
auto_tasks = []

[config]                               # workspace keys that `orbit config set` accepts
"<section>.<key>" = "<value>"          # dotted keys or nested tables
```

- **`[seeding]`** sets the `seeding.routines` and `seeding.auto_tasks` keys. A
  list seeds exactly the named shipped defaults, so later releases' additions aren't seeded.
- **`[config]`** sets workspace config keys; `seeding.*` keys belong in `[seeding]`.
- **`[enable]`** switches on routines and auto-tasks an enabled plugin already
  seeded here, after seeding. It never enables a shipped default: only
  `worktree-gc` and `task-pilot` are on without opt-in, and only when the
  seeding policy selects them; `host-health` and every other shipped default
  stay disabled until someone opts in.

**Validation and limits.** The whole file is validated against this workspace
first; nothing is written or registered if any check fails:

- an unknown field in any table;
- a `[config]` key or value that `orbit config set` refuses for this workspace;
- a blank `[enable]` name, or one that no plugin seeded here;
- an `[enable]` definition a plugin seeded whose file is missing or does not load;
- a file larger than 256 KiB.

**No plugin consent.** A preset never grants plugin permissions or enables a
plugin. Fields named `grant`, `grants`, `permissions`, `plugin`, `plugins`,
`enable_plugins` or `plugin_enablement` are refused at the top level or under
`[enable]`, as is any `plugin_enablement*` key under `[config]`. To use
`[enable]`, enable the plugin first, then apply the preset:

```bash
orbit plugin enable <plugin>
orbit workspace init --force --preset <distribution>.toml
```

**Verify.** `orbit workspace init` prints the preset's name, its `sha256:` digest
of the file bytes and any definitions it enabled. `orbit workspace show` then
reports the last applied preset (JSON: a `preset` key). Check enabled routines
and auto-tasks with `orbit routine list` and `orbit auto-task list`.

Continue with [Step 5 — Verify](first-run-verify.md#step-5--verify).
