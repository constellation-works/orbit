---
id: RB-23-windows-wsl2
type: runbook
summary: Run Orbit on Windows inside a WSL2 Linux distribution, with sandbox, MCP, clock and filesystem limits and an explicit not-verified-on-Windows matrix.
reader: "an operator setting up or verifying Orbit on a Windows machine through WSL2"
question: "how do I run Orbit on Windows through WSL2, and what is not yet verified?"
tags: [operations, windows, wsl2, onboarding, sandbox, mcp, scheduler]
paths:
  - "install.sh"
  - "npm/**"
  - "crates/orbit-cli/src/command/init/**"
  - "crates/orbit-cli/src/command/mcp/**"
  - "crates/orbit-cli/src/command/clock/**"
  - "crates/orbit-clock/**"
  - "crates/orbit-exec/src/**"
related_features: [policy-sandbox, executors, routines]
related_artifacts: []
last_validated: 2026-11-08
created_date: 2026-10-05
---

# Run Orbit on Windows through WSL2

Run Orbit's Linux build inside a WSL2 Linux distribution, because native Windows is unsupported and no required CI check builds it. Nothing in this runbook has been verified on a Windows host yet; start in an administrator PowerShell by listing available WSL distributions.

```powershell
wsl --list --online          # distributions available to install
```

**On this page**

- [Before you start](#before-you-start)
- [Install WSL2 and a Linux distribution](#install-wsl2-and-a-linux-distribution)
- [Enable systemd in the distribution](#enable-systemd-in-the-distribution)
- [Install the toolchain, Orbit and provider CLIs](#install-the-toolchain-orbit-and-provider-clis)
- [Initialize the machine and prepare the sandbox](#initialize-the-machine-and-prepare-the-sandbox)
- [Keep repositories and state on the Linux filesystem](#keep-repositories-and-state-on-the-linux-filesystem)
- [Initialize the workspace](#initialize-the-workspace)
- [Connect a Windows-side MCP client](#connect-a-windows-side-mcp-client)
- [Set up the scheduler clock inside WSL](#set-up-the-scheduler-clock-inside-wsl)
- [Verify your WSL2 setup](#verify-your-wsl2-setup)
- [Run the WSL2 smoke check](#run-the-wsl2-smoke-check)
- [Verification matrix](#verification-matrix)
- [Related references](#related-references)

<a id="1-safety-and-scope"></a>

## Before you start

> **NOT VERIFIED ON WINDOWS.** Nobody has executed this procedure on a Windows host. Orbit commands below were checked against the Linux CLI help and source of the version in the [verification matrix](#verification-matrix). The Windows-side commands come from Microsoft's documentation.
>
> Treat every step that depends on WSL behaviour as unproven until its check passes on your machine. That includes the Bubblewrap probe, systemd user units, Windows MCP clients launching `wsl.exe`, and background lifetime. Linux test success does not prove it.

The manually started `windows-check.yml` workflow compiles the workspace for `x86_64-pc-windows-msvc`, but it is not a gate (see [Compile for Windows by hand](../development/hosted-ci.md#compile-for-windows-by-hand)).

A native Windows build also refuses to save three kinds of secret, because Orbit cannot yet restrict the file to its owner there. None of these limits applies inside WSL2:

- [Plugin secrets](../design/plugins/2_design.md): `orbit plugin secret set` and rotation by a plugin backend.
- Decision channels, because registering one or rotating its key saves the key as a plugin secret.
- [GitHub App sign-in](../config/32-github.md): use `github.auth = "gh"` instead.

Deleting a plugin's only secret, removing the plugin and deleting a secret file by hand all work there. Deleting one of several plugin secrets and revoking a decision channel are refused, because both save the remaining secrets again.

Inside WSL2, Orbit's [Linux sandbox](RB-11-linux-sandbox.md), scheduler clock, and setup paths apply unchanged. Review three rules before changing your host:

- Everything Orbit runs lives **inside one distribution, as one Linux user**. That covers the CLI, **provider** CLIs (agent CLIs such as `claude` or `codex`), `gh`, Git, worktrees, `~/.orbit/`, and `<repo>/.orbit/`. Windows only hosts that distribution and, optionally, launches Orbit's Model Context Protocol (**MCP**) server through `wsl.exe`.
- Orbit's sandbox refuses rather than degrades ([principle](../principles/07-refuse-not-degrade.md)). If the Bubblewrap probe fails inside WSL, dispatch stays blocked. Do not set `spec.sandbox: off` on an **executor**, enable `allow_fallback`, install a setuid `bwrap`, or loosen user-namespace policy to get past it. Report the probe detail instead (see [Initialize the machine and prepare the sandbox](#initialize-the-machine-and-prepare-the-sandbox)).
- Installing WSL needs Windows administrator rights and usually a reboot. Changing `/etc/wsl.conf` or `%UserProfile%\.wslconfig` needs a distribution restart, which stops every Orbit process inside it.

<a id="2-install-wsl2-and-a-distribution"></a>

## Install WSL2 and a Linux distribution

Microsoft's documentation, checked 2026-10-05, requires Windows 10 version 2004 (build 19041) or later, or Windows 11 ([Install WSL](https://learn.microsoft.com/en-us/windows/wsl/install)).

Installing WSL needs Windows administrator rights and usually a reboot.

1. From an **administrator** PowerShell, list available distributions and install one:

   ```powershell
   wsl --list --online          # distributions available to install
   wsl --install -d <Distro>    # e.g. Ubuntu-24.04; plain `wsl --install` installs Ubuntu
   ```

2. Restart Windows when asked, open the distribution once, and create its Linux user.

3. New installs default to WSL 2. Check the version and convert or update if needed:

   ```powershell
   wsl --list --verbose                 # VERSION column must read 2
   wsl --set-version <Distro> 2
   wsl --version                        # WSL 0.67.6 or newer is needed for systemd
   wsl --update                         # if --version is rejected or too old
   ```

`<Distro>` is the exact name `wsl --list --verbose` prints; reuse it in the MCP and clock steps. Prefer a distribution with an automatic preparation path in the [Linux sandbox support matrix](RB-11-linux-sandbox.md#capability-based-support-matrix) (Ubuntu, the WSL default, is one). That matrix records no native run for any distribution either.

Command reference: [Basic commands for WSL](https://learn.microsoft.com/en-us/windows/wsl/basic-commands).

<a id="3-enable-systemd-in-the-distribution"></a>

## Enable systemd in the distribution

Orbit's **clock** (the per-user scheduler timer) is a systemd **user** timer, and **worker containment** uses transient systemd user scopes, so the distribution should boot systemd.

Microsoft documents systemd as the default for the current Ubuntu installed by `wsl --install`. Other distributions need it enabled ([Use systemd with WSL](https://learn.microsoft.com/en-us/windows/wsl/systemd)).

1. Inside the distribution, ensure `/etc/wsl.conf` contains:

   ```ini
   [boot]
   systemd=true
   ```

2. The next command stops **all** running WSL distributions and every Orbit process inside them. Restart WSL from PowerShell:

   ```powershell
   wsl --shutdown               # stops ALL running distributions and their processes
   ```

3. Reopen the distribution and confirm systemd and its user manager are running:

   ```bash
   systemctl status | head -n 3          # "State: running" (or "degraded") means systemd is PID 1
   systemctl --user status | head -n 3   # your user manager must answer for the clock and scopes
   ```

Microsoft notes that Debian, Ubuntu, and Kali need the `systemd` and `systemd-sysv` packages installed.

Without a working user manager, workers run in the caller's cgroup with one warning (`machine.worker_containment`; refused when `strict` — see [worker containment](../config/02-machine.md#worker-containment)). `orbit clock install` also cannot install the timer.

<a id="4-install-the-toolchain-orbit-and-provider-clis-inside-the-distribution"></a>

## Install the toolchain, Orbit and provider CLIs

Run setup from here on **inside the distribution, as the Linux user that will run Orbit**. Use `sudo` only for system packages; install Orbit and provider CLIs and authenticate as that Linux user, not from PowerShell.

1. Install base tools (use your distribution's package manager if not Debian or Ubuntu):

   ```bash
   sudo apt-get update && sudo apt-get install -y git curl ca-certificates   # Debian/Ubuntu; use your distro's manager otherwise
   ```

2. Install Orbit inside the distribution via npm, just as on Linux (see the [README quick start](../../README.md#quick-start); the `constellation-works/tap/orbit` Homebrew formula supports macOS only and refuses Linux):

   ```bash
   npm install -g @orbit-tools/cli     # needs Node 18+ on Linux x64 or arm64 inside the distro
   ```

3. Install and sign in to at least one agent CLI **inside the distribution** using its Linux instructions. Run `gh auth login` too if you want pull requests. A provider signed in on Windows is a separate installation with different credentials; Orbit cannot use it.

4. WSL appends the Windows `PATH` to Linux `PATH` by default, so a Windows npm shim can shadow a missing Linux CLI. Confirm every tool resolves inside the Linux filesystem:

   ```bash
   command -v orbit gh git <provider-cli>    # none of these may start with /mnt/
   ```

If any path starts with `/mnt/`, install the Linux build. To stop the Windows `PATH` leaking in, set `appendWindowsPath=false` under `[interop]` in `/etc/wsl.conf` and restart the distribution ([WSL configuration](https://learn.microsoft.com/en-us/windows/wsl/wsl-config#interop-settings)).

<a id="5-initialize-the-machine-and-prepare-the-sandbox"></a>

## Initialize the machine and prepare the sandbox

1. Initialize the global Orbit root (`~/.orbit`) and machine identity with one of these commands:

   ```bash
   orbit init                           # interactive: machine name and task prefix
   orbit init --non-interactive --machine-name <name> --task-prefix <PREFIX>
   orbit init --format json             # includes linux_sandbox.status and reason
   ```

2. Check readiness — successful `orbit init` alone does not establish it:

   ```bash
   orbit doctor providers --json        # per executor: sandbox, sandbox_ready, sandbox_readiness_detail,
                                        # sandbox_wrapper (host|bundled), sandbox_wrapper_path, sandbox_wrapper_version
   ```

3. Confirm `sandbox_ready` is `true` for every executor you will dispatch. If it is `false`, read `sandbox_readiness_detail`, fix the named cause, retry with `orbit init --host-prerequisites-only`, and recheck.

**NOT VERIFIED ON WINDOWS:** whether the WSL2 kernel and your distribution let an unprivileged user create the namespaces and mounts the probe needs. If they do not, dispatch stays blocked; that is the designed outcome, not a reason to disable the sandbox.

### What `orbit init` does on Linux

`orbit init` behaves here just as on any Linux host ([Linux sandbox runbook](RB-11-linux-sandbox.md)). It runs Orbit's namespace-and-mount probe as the invoking user and checks `--bind-fd` and `--ro-bind-fd`.

A ready host changes nothing. Otherwise `orbit init` installs the distribution's `bubblewrap` package. On Ubuntu, it loads the packaged `bwrap-userns-restrict` AppArmor rule only for the exact `setting up uid map: Permission denied` failure.

If Bubblewrap is still missing or lacks either descriptor-backed bind option, `orbit init` installs Orbit's signed bundled Bubblewrap at `/usr/local/libexec/orbit/bwrap` (root-owned, never setuid). **Executors** (agent runtime definitions; see [Providers and executors](../config/08-providers.md)) run only `/usr/bin/bwrap` or that bundled path. A kernel or container namespace denial is reported, never "repaired".

<a id="6-keep-repositories-and-state-on-the-linux-filesystem"></a>

## Keep repositories and state on the Linux filesystem

Clone repositories under the distribution's home, such as `~/src/<repo>`, not under `/mnt/c/...`. Microsoft recommends storing files used from a Linux shell in the WSL filesystem for performance ([Working across file systems](https://learn.microsoft.com/en-us/windows/wsl/filesystems)).

For Orbit, this also matters for correctness:

- `~/.orbit/` and `<repo>/.orbit/` hold SQLite databases in WAL mode and per-run worktrees. Windows drives mount through DrvFs, where Linux permission bits are not stored unless `metadata` is enabled and names are case-insensitive by default. Orbit's root-owned checks, owner-only permission checks, and file locks assume a Linux filesystem.
- Do not point `orbit --root`, `ORBIT_INSTALL_DIR`, or a **workspace** (a registered repository checkout) at `/mnt/<drive>/...`. Do not edit `.orbit/` from Windows tools through `\\wsl$\...` while Orbit is running.
- Windows editors can open the checkout through `\\wsl.localhost\<Distro>\home\<user>\...` (or `\\wsl$\...`). Use Linux Git inside the distribution for commits; Windows Git sees different line-ending and permission settings.

<a id="7-initialize-the-workspace"></a>

## Initialize the workspace

From the repository root inside the distribution, register and check the workspace:

```bash
cd ~/src/<repo>
orbit workspace init --base-branch <integration-branch> --ship-mode pr --mcp
orbit workspace show --format json
orbit doctor
```

`--mcp` writes operator-authority MCP registrations for agent clients **installed inside the distribution**. It writes under the Linux home or checkout, such as `~/.claude.json`, `~/.codex/config.toml`, or repo-local files.

Neither `--mcp` nor `orbit mcp init` edits any Windows client's configuration under `%UserProfile%` or `%AppData%`. Omit `--mcp` if you will only use Windows-side clients.

<a id="8-connect-a-windows-side-mcp-client"></a>

## Connect a Windows-side MCP client

A Windows desktop client can launch Orbit's Linux MCP server through `wsl.exe`.

1. Find the real Linux executable path, workspace selector, and Linux username inside the distribution. A bare `orbit` relies on a login shell's `PATH`, which `wsl.exe --exec` does not run. For an npm install, use the native binary under `binaries/` rather than `bin/orbit.js`, because non-login `wsl.exe --exec` may lack `node` on `PATH`:

   ```bash
   command -v orbit                                   # ~/.orbit/bin/orbit for the shell installer
   echo "$(npm root -g)/@orbit-tools/cli/binaries/orbit"   # native binary behind the npm shim
   orbit workspace show --format json                 # workspace.id is the ws_* selector
   whoami
   ```

2. Never give `--operator` to a server an agent launches. Add `"--operator"` after `"serve"` only for a deliberate, human-facing orchestrator that may dispatch workflows, resume runs, and run governed commands. That is the authority `workspace init --mcp` installs on Linux.

3. Add a stdio server to the Windows client's MCP configuration (file location and schema belong to the client). For a JSON-configured client:

   ```json
   {
     "mcpServers": {
       "orbit": {
         "command": "wsl.exe",
         "args": [
           "--distribution", "<Distro>",
           "--user", "<linux-user>",
           "--exec", "/home/<linux-user>/.orbit/bin/orbit",
           "mcp", "serve", "--workspace", "<ws_id>"
         ]
       }
     }
   }
   ```

4. The server runs in a minimal non-login environment. Verify through the same launch shape from PowerShell that Orbit and its providers resolve:

   ```powershell
   wsl.exe --distribution <Distro> --user <linux-user> --exec /home/<linux-user>/.orbit/bin/orbit doctor providers --json
   ```

| Argument | What it controls |
|---|---|
| `--distribution <Distro>` and `--user <linux-user>` | Pin the intended distribution and Linux user instead of whichever is the WSL default. |
| `--exec /home/<linux-user>/...` | Runs the binary without a shell so arguments stay unchanged and shell profiles cannot corrupt JSON-RPC on stdout. Use an absolute Linux path, with Orbit options after it. |
| `mcp serve` (without `--operator`) | Starts with **agent** authority, the same as `orbit mcp init`. |
| `--workspace <ws_id>` | Binds the session to one registered Linux workspace, regardless of the Windows working directory. |

**NOT VERIFIED ON WINDOWS:** no Windows MCP client has been exercised with this entry. Prove the connection by discovering the workspace and running one read-only audited call (for example `orbit.task.list`) from that client; a version string is not proof.

For remote and federated modes, see the [remote access reference](../../crates/orbit-core/assets/skills/orbit-setup/references/remote-access-mcp.md).

<a id="9-scheduler-the-clock-inside-wsl"></a>

## Set up the scheduler clock inside WSL

The clock is optional; task tracking and on-demand runs do not need it. With systemd running (see [Enable systemd in the distribution](#enable-systemd-in-the-distribution)), manage the clock inside the distribution:

```bash
orbit clock install   # installs ~/.config/systemd/user/orbit-sweep.{service,timer}
orbit clock status                   # cadence and native manager state
orbit clock disable                    # stop scheduled ticks; manual `orbit clock tick` still works
orbit clock enable                   # re-arm at the configured cadence
orbit clock repair                   # rewrite a unit naming a missing, moved or stale orbit binary
orbit clock set --cadence-seconds 300
```

A **routine** is a scheduled maintenance or automation job, and an **auto-task** is a scheduled task template. The `host-health` auto-task ships disabled, like every other shipped auto-task: turn it on with `orbit auto-task enable host-health`. Once the clock is installed and `host-health` is enabled, it runs a weekly host-health pass (`10 7 * * 1`).

The `worktree-gc` and `task-pilot` routines seed enabled; every other shipped routine seeds disabled. To change routine enablement, follow the [automation reference](../../crates/orbit-core/assets/skills/orbit-setup/references/automation-scheduler.md).

The service's `ExecStart` names the Orbit binary that installed it, so rerun `orbit clock repair` after moving or reinstalling Orbit.

### Why the WSL clock does not stay always-on

The scheduler runs only while the distribution runs. Microsoft states that systemd services do **not** keep a WSL instance alive.

| When ticks stop | Details |
|---|---|
| Distribution or WSL VM stopped | `wsl --shutdown`, `wsl --terminate <Distro>`, Windows restart, or sign-out. |
| Windows power state | Windows is asleep or hibernating. |
| WSL idle timeout | `.wslconfig` documents `[general] instanceIdleTimeout` and, on Windows 11, `[wsl2] vmIdleTimeout` ([WSL configuration](https://learn.microsoft.com/en-us/windows/wsl/wsl-config)). |

Each routine's `missed_run` policy (`skip` or `catch_up_once`) decides what the next tick does with slots missed while the distribution was down. Do not rely on WSL for an always-on scheduler or long unattended **drains** (`orbit run auto`); use a Linux or macOS host for that.

**NOT VERIFIED ON WINDOWS:** the systemd user timer, `orbit clock status` against WSL's user manager, and how long detached Orbit workers survive once no terminal is open.

<a id="10-verify"></a>

## Verify your WSL2 setup

1. Inside the distribution, run these checks:

   ```bash
   orbit --version
   orbit workspace show --format json
   orbit doctor
   orbit doctor providers --json        # sandbox_ready must be true for executors you dispatch
   orbit clock status                   # only if you installed the clock
   ```

2. Exercise the workflow you set up: run one read-only MCP call from the client you configured.

3. Only when agent execution is wanted and authorized, run one disposable task through the normal pipeline. Record any WSL-specific failure with its exact command and output.

<a id="how-to-verify"></a>

## Run the WSL2 smoke check

On a Windows 11 host with a fresh WSL2 Ubuntu distribution, run from a Linux checkout of this repository. Install `git`, `curl`, `xz-utils`, and `python3` first.

```bash
bash scripts/qa/wsl2-smoke.sh > wsl2-smoke-result.json
```

### What the smoke script checks and leaves untouched

- It needs network access to install the published npm package into a disposable home, npm prefix, and Git repository.
- If Node 18 or newer is missing from Linux `PATH`, it downloads Node into that disposable temporary directory (under the original Linux home, or `TMPDIR` outside `/tmp`). Bubblewrap hides host `/tmp`, so fixture tools must live elsewhere. In a restricted agent lane, set `TMPDIR` to a writable directory such as `$PWD/.orbit/tmp`.
- It does not change host Bubblewrap configuration; prepare it in [Initialize the machine and prepare the sandbox](#initialize-the-machine-and-prepare-the-sandbox) if readiness fails.
- A provider-free stub makes one local delivery, and PowerShell fetches the dashboard via Windows `localhost`.
- It creates and removes a temporary Git repository under `/mnt/c` for the filesystem check. The result records DrvFs limits, and it never initializes Orbit state on that Windows drive.
- Host packages, npm prefix, provider credentials, and existing Orbit state stay untouched; temporary contents are removed after all children stop.

### Process cleanup and regression tests

The foreground Python dashboard checker owns its server group throughout termination. It observes an early leader exit without reaping, sends TERM, waits up to two seconds on group liveness, and sweeps with KILL before reaping the leader.

INT and TERM enter that same cleanup path. The shell waits for the checker and removes scratch on EXIT; it never signals a saved PGID. An uncatchable kill of the checker needs the enclosing job's descendant containment, rather than a stale numeric process reference in a later trap.

Run regression checks for classification and dashboard ownership with `python3 scripts/qa/test-wsl2-smoke.py`. They use disposable command fixtures and neither install packages nor contact a provider. Deterministic lifecycle cases cover success, early leader exit, readiness failure, and interruption. That includes a surviving descendant through the TERM grace period and a stale PGID file.

### Reading smoke results and recording Windows evidence

Attach `wsl2-smoke-result.json` to the follow-up task that records the Windows run, with the Windows, WSL, and Ubuntu versions. A nonzero exit and a `fail` result require investigation; a `skipped` step is not Windows evidence.

A Linux-only run skips WSL detection, Windows forwarding, and the `/mnt/c` check. When the readiness probe reports denied namespace creation (in a nested or unprivileged agent sandbox), `sandbox` and `ship` report `status: "skipped"`, `reason: "nested_sandbox"`, and a `skipped:nested_sandbox` detail.

That lets a Linux harness pass with explicit skips, but it does not verify sandboxing or shipment. Rerun outside the enclosing sandbox for that evidence. Missing or incompatible Bubblewrap, AppArmor uid-map failures, and other misconfigurations still fail with no sandbox fallback enabled.

A Windows verification needs all automated steps to pass without skips. The smoke test does not install WSL, test Windows MCP clients, or run the clock. Follow the manual checks in [Install WSL2](#install-wsl2-and-a-linux-distribution), [Enable systemd](#enable-systemd-in-the-distribution), [Windows MCP](#connect-a-windows-side-mcp-client), and [Scheduler clock](#set-up-the-scheduler-clock-inside-wsl) for those matrix rows.

Do not remove the not-verified wording until a passing Windows run is recorded.

<a id="verification-matrix"></a>

## Verification matrix

Recorded 2026-10-05 against Orbit 0.27.0 at source commit `fa0b727d9` (`agent-main`). "Help/source" means checked against the CLI help or source of that commit on Linux; it does not mean the command ran under WSL.

| Step | Help/source checked | Executed on Linux | Executed on Windows/WSL | Smoke coverage |
|---|---|---|---|---|
| `wsl --install`, `--list`, `--set-version`, `--version`, `--update`, `--shutdown`, `--terminate` | Microsoft docs, 2026-10-05 | n/a | **Not verified** | `wsl` detects the running kernel; install and version steps remain manual ([Install WSL2](#install-wsl2-and-a-linux-distribution)). |
| `wsl.exe --distribution/--user/--exec` argument handling | `wsl.exe` usage text (Microsoft WSL repo), 2026-10-05 | n/a | **Not verified** | Manual ([Windows MCP](#connect-a-windows-side-mcp-client)); dashboard uses PowerShell interop, not `wsl.exe` arguments. |
| `/etc/wsl.conf` `[boot] systemd=true`, `[interop] appendWindowsPath` | Microsoft docs, 2026-10-05 | n/a | **Not verified** | Manual ([systemd](#enable-systemd-in-the-distribution), [toolchain](#install-the-toolchain-orbit-and-provider-clis)); `wsl` and `distro` check only the running environment. |
| `orbit init` flags, `--format json` `linux_sandbox` | CLI help and init source | Not run for this guide; see [Linux sandbox](RB-11-linux-sandbox.md) | **Not verified** | `init` runs non-interactively; `--format json` remains manual ([Initialize](#initialize-the-machine-and-prepare-the-sandbox)). |
| Bubblewrap probe, bundled `bwrap`, AppArmor rule | `crates/orbit-exec`, init source, [Linux sandbox](RB-11-linux-sandbox.md) | No native onboarding run recorded for any distribution | **Not verified** | `sandbox` checks readiness; package install, bundled wrapper, and AppArmor repair remain manual ([Initialize](#initialize-the-machine-and-prepare-the-sandbox)). |
| `orbit doctor providers --json` readiness fields | CLI help and doctor source | Ran read-only on Linux: JSON array with those fields; inside an agent sandbox, probe reported nested-namespace denial | **Not verified** | `sandbox` |
| `orbit workspace init --mcp`, `orbit mcp init` write Linux-side files only | `orbit-cli` MCP setup source | Not run for this runbook | n/a (does not touch Windows) | `workspace` initializes without `--mcp`; MCP registration remains manual. |
| `orbit mcp serve --workspace/--operator` | CLI help and source | Not run for this runbook | **Not verified** through `wsl.exe` | Manual ([Windows MCP](#connect-a-windows-side-mcp-client)). |
| `orbit clock install`, `orbit clock status/disable/enable/repair/set` | CLI help and clock source | Not run for this runbook | **Not verified** | Manual ([Scheduler clock](#set-up-the-scheduler-clock-inside-wsl)). |
| `orbit workspace show --format json`, `orbit doctor` | CLI help | `workspace show --format json` ran read-only (`workspace.id` holds selector); `orbit doctor` not run | **Not verified** | `workspace` and `doctor`; `workspace show` remains manual. |

A Linux smoke run on 2026-11-08 with the published Orbit 0.47.0 passed `node`, `install`, `version`, `init`, `workspace`, `doctor`, and `dashboard`. The namespace-denial classification skipped `sandbox` and `ship`; WSL-only checks were also skipped. This is harness evidence, not Windows verification or an unsandboxed local shipment result.

The `node`, `install`, `version`, `ship`, `dashboard`, and `windows_fs` steps check extra coverage. They cover the published npm install, a provider-free local delivery, Windows localhost forwarding, and the documented filesystem limits. They do not establish the unexercised manual checks above.

<a id="related-references"></a>

## Related references

- [Set Up and Diagnose the Linux Sandbox](RB-11-linux-sandbox.md)
- [Configuration reference](../config/02-machine.md#worker-containment) — `machine.worker_containment`
- [Setup skill: Windows through WSL2](../../crates/orbit-core/assets/skills/orbit-setup/references/windows-wsl2.md)
- [Windows support](../development/toolchain.md#windows)
