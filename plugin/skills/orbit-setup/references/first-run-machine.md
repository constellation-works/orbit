# Setting Orbit up: detect, install and initialize the machine

## Contents

- [Step 1 — Detect current state](#step-1--detect-current-state)
- [Step 2 — Install](#step-2--install)
- [Step 3 — Initialize the machine](#step-3--initialize-the-machine)
  - [Migrate a legacy host identity](#migrate-a-legacy-host-identity)

Reach a workspace for the requested workflow; task tracking and search stand
alone, so configure execution only when wanted. Use when `.orbit/` is absent, the
user is weighing Orbit, or a second machine or repository needs onboarding.

No source checkout needed. For release-specific installation see the
[published README](https://github.com/constellation-works/orbit#quick-start)
and compare with `orbit --version`; a newer website or locally modified resource
catalog may not match the binary.

## Step 1 — Detect current state

Inspect the requested machine/repository; reuse existing setup rather than reinstalling:

```bash
command -v orbit          # is the binary on PATH?
test -d .orbit            # is this workspace initialized?
test -d ~/.orbit          # is this machine initialized?
```

Skip installation if the existing executable suits the goal; skip MCP
registration if no agent client is wanted.

## Step 2 — Install

A prebuilt CLI provides setup, dashboard and administration:

```bash
npm install -g @orbit-tools/cli     # macOS or Linux (x64/arm64); needs Node 18+
# macOS-only alternative when Homebrew is the chosen package manager:
brew install constellation-works/tap/orbit
```

Choose one method (the canonical Homebrew formula supports macOS only and refuses
Linux). The retired Homebrew formula conflicts with the canonical
one: `orbit update` detects it and reports the exact migration (uninstall the
legacy formula, then install the canonical one) instead of an ambiguous
`brew upgrade orbit`. Don't improvise another.

Agent plugins ship the MCP integration and bundled skill in their own packages,
no source checkout. Source builds are optional (customization); follow the
README's toolchain and build steps if requested. Respect the install destination
and existing installation; ask only for missing choices or required host permissions.

For agent execution only, verify an authenticated supported agent CLI on the
execution host. PR mode also needs an authenticated `gh`. On Linux,
`/usr/bin/bwrap` (or Orbit's bundled Bubblewrap, where the host's lacks
`--bind-fd`) must pass its namespace/mount probe; Ubuntu's AppArmor restrictions
may require the packaged narrow Bubblewrap profile. Complete the
[Linux sandbox setup](linux-sandbox.md) before dispatch.

Never disable host protection or enable sandbox fallback to hide a failed probe.
On Windows, install and run everything inside WSL2 per [windows-wsl2.md](windows-wsl2.md).

To add a provider or deterministic executor to Orbit itself, work in a source
checkout and follow the [executor onboarding runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-08-executor-onboarding.md).
Don't change a production login or workspace configuration just to test a new executor.

## Step 3 — Initialize the machine

### Migrate a legacy host identity

If `~/.orbit/host.toml` is the only place holding this machine's identity,
Orbit refuses it by name during initialization. Use this mapping to move the
identity into the `[machine]` table in `~/.orbit/config.toml`:

| Legacy `host.toml` key | Global `config.toml` key |
|---|---|
| `machine_id` | `machine.id` |
| `host_id` | `machine.name` |
| `task_prefix` | `machine.task_prefix` |

If `config.toml` already has a `[machine]` table, Orbit uses that identity and
ignores a leftover `host.toml`; do not overwrite it blindly. For a legacy-only
identity, add the mapped values under `[machine]`. Preserve any other global
settings, then delete `~/.orbit/host.toml`. Verify what Orbit will load with
the read-only global lookups:

```bash
orbit config get machine.id --scope global
orbit config get machine.name --scope global
orbit config get machine.task_prefix --scope global
```

Confirm the ID, name and prefix match the identity you intend to keep. The
machine ID and task prefix are immutable: `orbit config set` refuses changes
to them, and an incomplete or conflicting identity fails closed. A plain
`orbit init` keeps an existing identity.

Do not use `orbit init --force` or `--wipe-all` to migrate an identity.

`orbit init --force` resets shipped defaults (`config.toml` outside `[machine]`,
and the shipped files in `skills/` and `resources/`) atomically after preflight
checks. It replaces customized shipped files and keeps operator-added skills,
activities, jobs, executors and policies. It also preserves
`bin/`, `tasks/`, `hosts.toml`, `workspaces.json`, `orbit.db`, plugins, and
`[machine]`, so a failure leaves existing state intact.

`orbit init --wipe-all` deletes all state in the global Orbit root (including
`bin/`, `tasks/`, `hosts.toml`, `workspaces.json`, `orbit.db`, plugins, and
`[machine]`) via a staged sibling swap, then seeds defaults with a new ID.

It reads no stdin and always requires `--confirm`, `--machine-name`, and
`--task-prefix` (optional `--human-name`, defaulting to the OS user). Invalid
values are rejected before replacement, and backups stay live until post-init
steps succeed; see `orbit init --help`.

```bash
orbit init
```

Creates `~/.orbit/` and, on a fresh machine, writes the `[machine]` identity
into the global `config.toml`, asking for:

**Machine name** — used in run ownership, task claims and output. Defaults to
the OS hostname. Rename with
`orbit config set --global machine.name <new-name>`.

**Task prefix** — 2–5 uppercase ASCII letters namespacing every task ID this
machine allocates. **Chosen once and never changed.** It stops machines sharing a
repository from colliding, so a second machine needs a *different* prefix; read
[multi-host.md](multi-host.md) first.

Non-interactive runs must pass both:

```bash
orbit init --non-interactive --machine-name <name> --task-prefix <PREFIX>
```

Init also seeds the operator's human crew (`[crews.<name>] kind = "human"`) for work Orbit tracks but never dispatches, named after the OS user (offered at a prompt, taken as-is non-interactively); `--human-name <name>` chooses another. A re-run keeps an existing one.

Continue with [Step 4 — Initialize the workspace](first-run-workspace.md#step-4--initialize-the-workspace).
