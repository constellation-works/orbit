---
title: Install Orbit
description: "Install the Orbit CLI, set up a repository with the orbit-setup skill or by hand, and keep the install current."
reader: "an engineer installing Orbit on a machine or a repository"
question: "how do I install Orbit, set up a repository and keep it current?"
---

Install the CLI, then let your agent's `orbit-setup` skill set up the
repository, or run each step yourself.

## Prerequisites

- macOS or Linux, on x64 or arm64. On Windows, use [WSL2](#windows).
- Node 18 or newer, for the npm install.
- At least one signed-in agent CLI, such as Claude Code or Codex. Orbit runs
  every agent step through one. The
  [setup explorer](/concepts/agents/#set-up-an-executor) lists the supported
  CLIs.
- The GitHub CLI (`gh`), signed in, if you want pull requests.

## Install

```bash
npm install -g @orbit-tools/cli
orbit init
```

`orbit init` asks for a machine name and a task-ID prefix, detects your agent
CLIs, links Orbit's skills into your agents, and on Linux prepares the
sandbox.

The npm install downloads the Orbit program for your platform. It checks that
the download is signed by Orbit and belongs to the same version as the npm
package, and otherwise stops without changing an installed Orbit.

## Shell completions

To install Orbit's zsh completions, save the generated script in a completion
directory:

```zsh
mkdir -p ~/.zsh/completions
orbit completions zsh > ~/.zsh/completions/_orbit
```

Add these lines to `~/.zshrc` so zsh can load it:

```zsh
fpath=(~/.zsh/completions $fpath)
autoload -Uz compinit
compinit
```

Run `source ~/.zshrc` or start a new zsh session to enable completions.
Regenerate `_orbit` after upgrading Orbit.

[GitHub releases](https://github.com/constellation-works/orbit/releases) may
also attach a desktop app, a native window for the dashboard, as `.deb` and
`.AppImage` bundles for Linux. macOS bundles require signing and notarization
credentials. The app needs this CLI install. See [Use the desktop app](/how-to/desktop/).

## Windows

Native Windows is not supported: the npm install fails there with
`EBADPLATFORM`. Open a WSL2 Linux shell and install inside it:

```bash
npm install -g @orbit-tools/cli
```

WSL2 has not yet been verified on a Windows host. The
[Windows WSL2 guide](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-23-windows-wsl2.md)
covers setup.

## Install as an agent plugin

The plugin gives one agent Orbit's MCP tools and skills without `orbit` on
your `PATH`. It launches the pinned npm CLI. The dashboard and setup across
several agents still need the CLI install above.

```text
# Claude Code
/plugin marketplace add constellation-works/orbit
/plugin install orbit

# Codex CLI
codex plugin marketplace add constellation-works/orbit --ref agent-main
codex plugin add orbit@orbit

# Cursor, from a checkout of the Orbit repository
mkdir -p ~/.cursor/plugins/local && ln -sfn "$(pwd)/plugin" ~/.cursor/plugins/local/orbit
```

In Claude Code, the plugin links task and run IDs in assistant replies to the
dashboard. See [Use the Claude Code mod](/how-to/claude-code/).

## Let your agent set it up

Open your agent in the repository and ask it to **set up Orbit for this
repo**.

The `orbit-setup` skill registers the repository, connects your agent over
MCP, checks your agent CLIs and the sandbox, and runs `orbit doctor`. It asks
only for what it cannot infer, such as the branch pull requests should target.
When it finishes, start a fresh agent session so the Orbit tools load.

Use the same skill later to add a provider, schedule work, upgrade, or fix a
failing `orbit doctor`.

## Set up by hand

The steps the skill runs:

```bash
orbit init
cd <repo>
orbit workspace init --mcp
orbit task list
orbit doctor
```

`orbit init` creates the machine database and `orbit workspace init` registers
the repository. Successful workspace initialization does not require a
separate search-index file.

Immediately after workspace initialization, `orbit doctor` can report
`search-index` as `ok` with zero chunks and zero indexed tasks when the
workspace has no tasks, even if the index file does not exist yet. If a
required runtime database is missing altogether, doctor reports a separate
`runtime` error row naming this setup step.

The first command that uses the index, such as `orbit search` or
`orbit task add`, creates it.

### Initialize the machine

`orbit init` sets up this machine under `~/.orbit/`. It asks for:

- a **machine name**, which you can change later;
- a **task-ID prefix** of 2–5 uppercase letters, such as `ABC`, which can
  never change. `ORB` and `ADR` are reserved.

For an unattended setup, pass both:

```bash
orbit init --non-interactive --machine-name build-01 --task-prefix ABC
```

`orbit init` also adds a [human crew](/reference/config/#human-crews) for
tasks Orbit tracks for you but never hands to an agent. Its name defaults to
your OS user name; pass `--human-name <name>` to choose another.

### Register the repository

`orbit workspace init` registers the repository and keeps its state under
`.orbit/`. Its options:

| Option | Effect |
|---|---|
| `--mcp` | Connects your agent clients with **operator** authority, so they can ship tasks and run governed operations. For an agent-only connection, see [Connect your agent](/how-to/mcp-integration/). |
| `--base-branch <branch>` | Sets the branch pull requests target. The default is the branch checked out when you run the command, or `main`. |
| `--ship-mode local` | Merges in place instead of opening pull requests. |
| `--install-browser-kit` | Installs the [headless browser kit](#prepare-a-browser-kit-for-ui-tasks) without asking when the repository has a web UI (a root `package.json` declaring a frontend framework/UI dependency in `dependencies` or `devDependencies`, or an HTML file). Without it, the command asks at an interactive terminal (unless `--non-interactive`) and otherwise only says how. |
| `--non-interactive` | Skips interactive prompts and never waits on stdin. |
| `--preset <file>` | Applies a [workspace preset](/reference/config/#workspace-presets) that a distribution supplies. |

### Prepare the sandbox

Orbit runs each agent in an OS-level sandbox. macOS needs no setup. On Linux
the sandbox is Bubblewrap, and runs stay blocked until
`orbit doctor providers` reports it ready.

`orbit init` prepares it: if Bubblewrap is missing or does not work for your
account, it installs one and asks for your password. Run `orbit init` as the
account that will run Orbit, not through `sudo`.

If Bubblewrap already passes Orbit's check for your account, `orbit init` needs
no `sudo`. Only a host change needs administrator authority:

- installing Bubblewrap or the bundled binary;
- replacing a bundled binary older than this release, even one that passes; or
- loading the Ubuntu AppArmor rule.

An unattended `orbit init` never waits for a password. Before such a change it
runs `sudo -n -v`, which accepts existing sudo credentials or passwordless
`sudo` and never prompts.

Root needs no `sudo` only when `SUDO_UID` and `SUDO_GID` identify an
unprivileged account, as `sudo` sets them. A direct root run without them
fails preparation before any host change, unless host prerequisites are
skipped.

If preparation fails, `orbit init` prints a warning with the cause and sets up
the rest. Fix the cause the warning names, then run
`orbit init --host-prerequisites-only`.

A run that fails with `bwrap: setting up uid map: Permission denied` points to
this step, not your task. The
[Linux sandbox runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-11-linux-sandbox.md)
has the fix for each failure.

### Configure and check

`orbit init` writes `~/.orbit/config.toml` with the built-in crews, enables
those whose agent CLI it finds, and picks a default from them. If it finds
none, enable a crew before you dispatch.
[What `orbit init` seeds](/reference/config/#what-orbit-init-seeds) lists the
other values it sets.

To use a different default crew in this workspace:

```bash
orbit config set --seed-from-global workflow.default_crew opus
```

`--seed-from-global` starts a workspace config that does not exist yet from
the global one.

`orbit doctor` checks the workspace, and `orbit doctor providers` shows
whether each agent CLI and the sandbox are ready.
[Configuration](/reference/config/) lists every setting.

## Prepare a browser kit for UI tasks

When your tasks involve user interfaces, agents can capture screenshots and
verify visual changes using a headless browser kit. The kit is host-owned and
belongs to the user account that runs workers, rather than to a repository.

Run browser-kit setup on the host as the user who runs workers. Do not run it
as root, and do not run it from inside an agent worker: the worker sandbox gives
each run an isolated scratch space and forbids elevation. On a multi-host
setup, install the kit on each worker machine that handles UI tasks.

### Requirements and location

- **Location**: The kit installs under `~/.local/chromium-deps/`.
- **Node**: Requires Node 18 or newer with `node` and `npm` on `PATH`. Orbit
  checks for Node but does not install it.
- **Pinned downloads**: Orbit downloads Playwright and the `pngjs` pixel
  helper at the versions pinned by your Orbit release, plus its matching
  Chromium headless shell (`chromium-headless-shell`) from Playwright's CDN.

### Install and verify

To install and verify the browser kit in one step:

```bash
orbit config browser-kit install
```

`install` downloads the pinned Playwright package and Chromium headless shell,
configures the environment script (`env.sh`), and automatically runs the
verification smoke test. If an existing kit is already present at the pinned
version, Orbit adopts it, skips completed steps, and preserves an operator-managed
`env.sh`.

#### Linux shared libraries

Chromium requires system shared libraries on Linux (such as GTK, ATK, X11, and
font libraries). You have two options:

- **Rootless unpack (default)**: On Debian and Ubuntu, `orbit config browser-kit install`
  downloads and unpacks the needed packages directly into
  `~/.local/chromium-deps/root/` without requiring `sudo`, setting up
  `LD_LIBRARY_PATH` inside `env.sh`.
- **System-wide packages**: To install dependencies system-wide using `sudo`, pass
  `--with-deps`:

  ```bash
  orbit config browser-kit install --with-deps
  ```

On other Linux distributions, `install` and `status` report any unresolved
libraries and the packages needed to satisfy them.

### Check status and worker availability

To inspect the kit:

```bash
orbit config browser-kit status
```

`status` reports the kit location, installed Playwright version, Chromium
revision, Node path, library status, verification timestamp, and what workers
receive.

A successful verification records a pass in `orbit-kit.json`. Only then does
Orbit's CLI runner inject three environment variables into workers:

- `PLAYWRIGHT_BROWSERS_PATH`: Path to the downloaded browsers directory.
- `PLAYWRIGHT_MODULE`: Path to the kit's Playwright ES module (`index.mjs`).
- `ORBIT_BROWSER_KIT_ENV`: Path to `env.sh`, which worker checks source to load
  the kit's library and font configuration.

Tasks tagged `ui` require a verified browser kit. If verification has not passed,
workers receive none of these variables, and UI tasks wait for a host with a
verified kit.

### Repair a failed or stale verification

`verify` records the Playwright version and Chromium revision that passed. The
pass remains current while those versions still match, the Playwright module
and `env.sh` are present, and the Chromium executable is present and, on
Linux and macOS, still has its execute permission; `status` reports Linux library
problems separately.

If a newer Orbit release pins different package versions, `status` reports the
mismatch, but it does not by itself revoke the previous pass, so workers
continue receiving its variables until `install` updates the kit. Each
`verify` run clears the previous pass first, so a failed or timed-out run
leaves workers without the kit variables.

To repair the kit:

1. Run `orbit config browser-kit status` to inspect unresolved libraries or
   configuration problems.
2. If the installed versions match this release's pins, the required files are
   present, and `status` reports no unresolved libraries, re-run the loopback
   smoke test:

   ```bash
   orbit config browser-kit verify
   ```

   `verify` starts a local loopback server, launches headless Chromium, captures
   a screenshot, checks pixel decoding, and records a fresh pass upon success.
   Any failure immediately revokes the pass.
3. If `status` reports a package version mismatch or a required file is missing,
   run `orbit config browser-kit install` to update the kit; it verifies
   automatically when its dependencies are resolved. If `status` or `install`
   reports unresolved Linux libraries, follow the reported fix, then run
   `orbit config browser-kit verify`.

### Remove the kit

To delete the kit and stop providing browser variables to workers:

```bash
orbit config browser-kit remove --confirm
```

`--confirm` is required to delete `~/.local/chromium-deps`.

## Stay current

Ask your agent to upgrade Orbit; the `orbit-setup` skill checks for running
Orbit processes first. To upgrade by hand, stop running Orbit sessions and
`orbit web serve` (run `orbit ps --all` to list registered processes), then run:

```bash
npm install -g @orbit-tools/cli@latest
orbit workspace sync --all
```

- `orbit update --check` tells you whether a newer release is out. With an npm
  install, `orbit update` prints the npm command instead of replacing the
  binary.
- `orbit workspace sync --all` brings every registered workspace's managed
  defaults up to date. Run it once on each host. See
  [Synchronize shipped defaults](/how-to/workspace-maintenance/#synchronize-shipped-defaults).
- Run `orbit migrate --confirm` in each workspace after an upgrade. Commands
  that write apply required state migrations on their own, but reports such as
  `orbit config show` leave them pending. `orbit migrate` lists what is pending.

:::caution
Upgrade every host before any of them opens a shared workspace: a workspace
that a newer build has upgraded refuses older clients. Restart long-lived MCP
servers too.
:::
