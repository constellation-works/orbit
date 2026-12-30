# Windows through WSL2

For a Windows machine. Orbit has no native Windows build; the Linux build runs
inside one WSL2 distribution as one Linux user, and every other reference here
applies inside it.

Native Windows is unsupported and no required CI check builds it; the manually
started `windows-check.yml` workflow compiles the workspace for
`x86_64-pc-windows-msvc` but is not a gate. Full procedure, Microsoft sources
and verification matrix:
[Windows WSL2 runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-23-windows-wsl2.md).

**NOT VERIFIED ON WINDOWS.** No one has run this path on a Windows host; Orbit
commands are checked against Linux CLI help and source, Windows steps come from
Microsoft's documentation. Say so when reporting, and prove each step on the
user's machine with the checks below.

## Establish the target

Ask, or detect from inside, which distribution and Linux user Orbit will use:

```bash
grep -qi microsoft /proc/sys/kernel/osrelease && echo WSL   # running under WSL?
cat /etc/os-release; whoami
systemctl --user status | head -n 3                          # user manager available?
```

From Windows, `wsl --list --verbose` names the distributions; VERSION must be
2. Installing WSL or a distribution, or changing `/etc/wsl.conf`, needs the
user's Windows administrator action and a distribution restart (`wsl --shutdown`
stops every distribution). These are separate choices; don't do them unasked.

## Inside the distribution

Follow [first-run-machine.md](first-run-machine.md) as on Linux, with these WSL rules:

1. **systemd.** The clock and worker containment need a systemd user manager.
   Current Ubuntu on WSL boots systemd; other distributions need
   `[boot]` `systemd=true` in `/etc/wsl.conf` and WSL 0.67.6 or newer.
2. **Linux tools only.** Install and sign in Orbit (npm or `install.sh`), Git,
   `gh` and each provider CLI inside the distribution. Windows `PATH` is
   appended by default: `command -v orbit gh git <provider>` must not
   resolve under `/mnt/`.
3. **Linux filesystem.** Keep repositories, `~/.orbit/` and `.orbit/` under the
   Linux home, never `/mnt/c/...`: DrvFs drops Linux permission bits unless
   mounted with `metadata`, and Orbit's SQLite stores, worktrees and ownership
   checks assume a Linux filesystem.
4. **Sandbox.** Run `orbit init` as the Linux user, then require `sandbox_ready`
   from `orbit doctor providers --json`. Preparation and fail-closed behaviour
   match Linux: [linux-sandbox.md](linux-sandbox.md). Whether the WSL kernel
   admits the probe is unverified; a failed probe is a blocker to report, never
   a reason to set `spec.sandbox: off`, enable fallback or
   loosen namespace policy.

## Windows-side MCP clients

`orbit workspace init --mcp` and `orbit mcp init` write only Linux-side client
configuration (Linux home or checkout). A Windows client needs its own entry in
its configuration, launching the absolute Linux binary through `wsl.exe` without
a shell:

```text
command: wsl.exe
args:    --distribution <Distro> --user <linux-user> --exec <absolute-linux-orbit>
         mcp serve --workspace <ws_id>
```

- `<absolute-linux-orbit>`: `~/.orbit/bin/orbit` expanded for `install.sh`, or
  `$(npm root -g)/@orbit-tools/cli/binaries/orbit` for npm (the `bin/orbit.js`
  shim needs `node` on a `PATH` that `--exec` does not set up).
- `<ws_id>`: `workspace.id` from `orbit workspace show --format json`.
- That entry is agent authority. Add `--operator` after `serve` only for a
  deliberately wanted human-facing orchestrator client with dispatch authority;
  never for a server an agent launches. See
  [remote-access-mcp.md](remote-access-mcp.md#authority-on-the-destination).
- Verify through the client: discover the workspace and make one read-only
  audited call. Run `orbit doctor providers --json` through the same
  `wsl.exe --exec` shape to see that server's environment.

## Scheduler limits

`orbit clock install` installs the systemd user timer, managed
with `orbit clock status|disable|enable|repair` ([automation-scheduler.md](automation-scheduler.md)).
It ticks only while the distribution runs: systemd services don't keep WSL
alive, and `wsl --shutdown`, Windows sleep, restart, sign-out and WSL idle
shutdown stop it; each routine's `missed_run` policy handles missed slots.
Present WSL as a workstation setup, not an always-on scheduler or unattended
drain host.

## Report

Separate what you executed on the user's machine from what is only documented. Mark the sandbox probe, systemd user timer, Windows MCP client and
background lifetime **NOT VERIFIED ON WINDOWS** until their checks pass there.
