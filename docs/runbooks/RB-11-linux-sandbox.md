---
id: RB-11-linux-sandbox
type: runbook
summary: Check Linux Bubblewrap sandbox readiness, prepare a host, fix probe failures, verify enforcement natively, or disable worker sandboxing safely.
reader: "an operator setting up, diagnosing, verifying, or opting out of the Linux Bubblewrap sandbox"
question: "how do I make the Linux sandbox ready, fix a probe failure, or verify or disable it?"
tags: [operations, sandbox, linux, bubblewrap, apparmor]
paths:
  - "install.sh"
  - "crates/orbit-cli/src/command/init/**"
  - "crates/orbit-exec/src/**"
  - "crates/orbit-core/src/adapter/engine_host/actions/tests/**"
  - "crates/orbit-cmd/src/update/bundled_bwrap.rs"
  - "scripts/build/build-bundled-bwrap.sh"
related_features: [policy-sandbox, executors]
related_artifacts: []
last_validated: 2026-12-06
created_date: 2026-09-03
---

# Set Up and Diagnose the Linux Sandbox

Run `orbit doctor providers --json` to check whether Linux Bubblewrap sandboxing is ready, then prepare the host or fix the reported probe failure. Use this runbook to prepare a Linux host, resolve a blocked sandbox probe, verify enforcement natively, or disable worker sandboxing safely.

```sh
orbit doctor providers --json
```

**On this page**

- [Check sandbox readiness](#check-sandbox-readiness)
- [Prepare a Linux host](#prepare-a-linux-host)
- [Fix a failed sandbox probe](#fix-a-failed-sandbox-probe)
- [Supported distributions and package managers](#supported-distributions-and-package-managers)
- [How bundled Bubblewrap works](#how-bundled-bubblewrap-works)
- [Why the probe fails closed and what it enforces](#why-the-probe-fails-closed-and-what-it-enforces)
- [Verify the Bubblewrap boundary natively](#verify-the-bubblewrap-boundary-natively)
- [Disable worker sandboxing for an executor](#disable-worker-sandboxing-for-an-executor)
- [Verify the runtime grant race regression](#verify-the-runtime-grant-race-regression)

## Check sandbox readiness

An **executor** defines how Orbit runs a provider CLI such as `claude` or `codex` ([Providers and executors](../config/08-providers.md)). On Linux, executors use `linux-bwrap` ([Sandbox settings](../config/09-sandbox.md)), which wraps workers with Bubblewrap.

Readiness is a fresh **capability probe** for the invoking user, not an inference from config. Run `orbit doctor providers --json` and inspect each `linux-bwrap` executor's fields.

| Field | What it reports |
|---|---|
| `sandbox` | The executor's configured sandbox setting, separate from live readiness. |
| `sandbox_ready` | Whether the fresh Bubblewrap capability probe passed for the invoking user. |
| `sandbox_readiness_detail` | Exact failure detail when `sandbox_ready` is `false`. |
| `sandbox_wrapper` | Which trusted binary passed: `host` or `bundled`. |
| `sandbox_wrapper_path` | Path of the selected wrapper binary. |
| `sandbox_wrapper_version` | Version of the selected wrapper binary. |

The human table's `BWRAP` column shows the wrapper source and version, such as `host 0.11.1` or `bundled 0.12.0`.

## Prepare a Linux host

Run installation and `orbit init` as the unprivileged account that will execute Orbit. The shell installer prepares the host after installing the signed Orbit binary.

For npm and direct-binary installs, normal `orbit init` runs the same preparation. The npm postinstall script never runs `sudo` or prompts. **Dispatch** (starting a worker subprocess) never elevates, installs packages, reloads a profile, or falls back.

### What preparation checks and installs

Preparation first runs Orbit's exact namespace-and-mount probe as the intended account and checks `--bind-fd` and `--ro-bind-fd`. A ready host needs no package or profile writes, unless a bundled binary older than this release must be replaced.

When preparation is needed, Orbit tries these steps in order:

1. Install `bubblewrap` through an available supported package manager, then re-probe.
2. On Ubuntu with the exact `setting up uid map: Permission denied` failure, load only the packaged `bwrap-userns-restrict` AppArmor rule.
3. If Bubblewrap is still missing or lacks `--bind-fd` or `--ro-bind-fd`, install Orbit's signed [bundled Bubblewrap](#bundled-bubblewrap).

Administrator authority is needed only for such a host change, and Orbit requests it only then. Declining or failing `sudo` authentication stops preparation immediately without running further privileged commands.

### Account, privilege and skip modes

| Mode | How Orbit authenticates and behaves |
|---|---|
| Unprivileged user, interactive | Shows the normal administrator authentication prompt only when a host change is needed. |
| `orbit init --non-interactive` | Never waits for a password; runs `sudo -n -v`, accepting existing credentials or passwordless `sudo`. |
| Invoked through `sudo` (`SUDO_UID` and `SUDO_GID` set) | Probes that unprivileged account and applies host changes as root without calling `sudo`. |
| Direct root without `SUDO_UID`/`SUDO_GID` | Fails preparation before any host change, unless host prerequisites are skipped. |
| `--skip-host-prerequisites` or `ORBIT_SKIP_HOST_PREREQUISITES=1` | Seeds the **Orbit root** (`~/.orbit`) without touching host packages or policy. |

If the shell installer runs as direct root without an identifiable unprivileged account, it stops before changing the host. It exits non-zero with the binary already installed and names both ways forward:

- run `orbit init` from the intended unprivileged account; or
- reinstall with `ORBIT_SKIP_HOST_PREREQUISITES=1` in an image build or container that runs as root.

Use `--skip-host-prerequisites` or `ORBIT_SKIP_HOST_PREREQUISITES=1` when an administrator or image build owns packages and security policy. The repository's `.cargo/config.toml` sets `ORBIT_SKIP_HOST_PREREQUISITES=1` so test fixtures running `orbit init` under an isolated `HOME` never prompt for `sudo` or change the test host.

### Warnings, retries and JSON output

A failed preparation prints a warning with the reason and remedy. The warning lists any privileged package or profile commands attempted, because host changes may be partial.

Normal `orbit init` still seeds `~/.orbit` and exits zero if initialization succeeds. This holds in interactive and non-interactive modes, including missing package managers, denied `sudo`, and kernel or container namespace denial.

Successful `orbit init` alone does not establish readiness. `linux-bwrap` dispatch stays blocked until `orbit doctor providers` reports the sandbox ready.

After fixing a reported package or profile cause, retry preparation without touching `~/.orbit` or machine identity:

```sh
orbit init --host-prerequisites-only
```

Unlike normal `orbit init`, `--host-prerequisites-only` exits non-zero on failure and does not seed an Orbit root or machine identity.

On Linux, `orbit init --format json` (or `--json`) adds a `linux_sandbox` object with `status` and `reason`. Warnings go to stderr so stdout stays valid JSON.

| `linux_sandbox.status` | Meaning |
|---|---|
| `ready` | The capability probe passed for the invoking account. |
| `skipped` | Preparation was deliberately omitted, including for a custom `--root`; does not certify readiness. |
| `not_ready` | Preparation failed or the host is not ready; `linux-bwrap` dispatch stays blocked. |

<a id="if-the-probe-still-fails"></a>

## Fix a failed sandbox probe

Do not disable `kernel.apparmor_restrict_unprivileged_userns` globally or enable `allow_fallback`. Both weaken or bypass the boundary that [refuse, not degrade](../principles/07-refuse-not-degrade.md) keeps.

Read `sandbox_readiness_detail` from `orbit doctor providers --json`, fix the reported cause, then rerun `orbit init --host-prerequisites-only` and recheck doctor.

| Failure cause | What to do |
|---|---|
| Missing privileges | Grant interactive `sudo`, passwordless `sudo`, or let an administrator install `bubblewrap`. |
| Incompatible `--bind-fd` or `--ro-bind-fd` | Upgrade `/usr/bin/bwrap` to 0.8.0 or newer, or allow Orbit's bundled Bubblewrap. |
| Custom AppArmor profile conflict | Inspect and fix the existing profile; Orbit preserves custom or loaded profiles. |
| Kernel or container namespace denial | Enable unprivileged user namespaces in the host kernel or enclosing container. |

Other distributions need the same two conditions. They need a Bubblewrap (`/usr/bin/bwrap` or bundled) with both `--bind-fd` and `--ro-bind-fd`. They also need permission for an unprivileged user to create user namespaces and mounts.

Non-Linux hosts are unaffected. macOS uses `sandbox-exec`, and platforms without a shipped OS-level backend rely on in-process filesystem guards only.

<a id="capability-based-support-matrix"></a>

## Supported distributions and package managers

Linux support depends on the capability probe, not a distribution or version allow-list. Bubblewrap must advertise `--bind-fd` and `--ro-bind-fd` and create the user namespaces and mounts Orbit needs as the intended unprivileged account.

A host that already passes needs no preparation. An initial kernel or container namespace denial stops before package changes and never triggers a bundled install.

### How Orbit picks a package manager

When `/usr/bin/bwrap` is missing or lacks either descriptor-backed bind option, Orbit selects an installed package manager at its fixed `/usr/bin/` path:

1. Read `ID` and the ordered `ID_LIKE` families from `/etc/os-release` to pick the preferred manager when several are installed.
2. If none of those is available, try `apt-get`, `dnf5` or `dnf`, `pacman`, then `zypper`, in that order. `dnf5` takes precedence over `dnf`.
3. Install `bubblewrap`, then repeat the capability probe.
4. If the package is still missing or lacks either option, or no supported manager is installed, try the signed bundled Bubblewrap.

Distribution versions never affect selection. Failure reports keep the missing capability and name any missing manager or unavailable bundled release.

### Distribution support matrix

Host-boundary decision and fault-injection tests cover these automatic paths. **No row has native package, profile, onboarding and sandboxed-subprocess validation recorded here.** The native integration column makes that limit explicit. Package listings alone do not establish namespace policy or an unprivileged probe pass.

| Distribution/family (any version) | Preferred package path, when installed | Security-policy handling | Native integration |
|---|---|---|---|
| Ubuntu | `apt-get`: `bubblewrap` | Exact uid-map denial only: install `apparmor-profiles` and load `bwrap-userns-restrict`; keep custom or loaded profiles. | Not run |
| Debian, Mint, Pop!_OS and `ID_LIKE=ubuntu/debian` derivatives | `apt-get`: `bubblewrap` | Preserve existing host policy; Ubuntu's profile remedy applies only to `ID=ubuntu`. | Not run |
| Fedora, RHEL, Rocky, AlmaLinux, CentOS and derivatives | `dnf5` or `dnf`: `bubblewrap` | Preserve existing host policy; require probe. | Not run |
| Arch and derivatives | `pacman`: `bubblewrap` | Preserve existing host policy; require probe. | Not run |
| openSUSE, SUSE and derivatives | `zypper`: `bubblewrap` | Preserve existing host policy; require probe. | Not run |
| Other or unidentified distributions | Any installed supported manager, in the fallback order above | Preserve existing host policy; require probe. | Not run |
| No supported package manager installed | Bundled Bubblewrap when host binary is missing or lacks `--bind-fd`/`--ro-bind-fd` | Preserve existing host policy; report manager and capability gaps if bundle fails. | Not run |

Package availability references: [Ubuntu Noble bubblewrap](https://packages.ubuntu.com/noble/bubblewrap), [Debian Trixie bubblewrap](https://packages.debian.org/trixie/bubblewrap), [Fedora bubblewrap](https://packages.fedoraproject.org/pkgs/bubblewrap/bubblewrap/), [Rocky 10 repository](https://download.rockylinux.org/pub/rocky/10.2/BaseOS/x86_64/os/Packages/b/), and [Arch bubblewrap](https://archlinux.org/packages/extra/x86_64/bubblewrap/).

<a id="bundled-bubblewrap"></a>

## How bundled Bubblewrap works

Some hosts package a Bubblewrap older than 0.8.0, which lacks `--bind-fd` (Ubuntu 22.04 ships 0.6.1), or none at all. Each Orbit release publishes a static Bubblewrap built from a pinned upstream release for `x86_64` and `aarch64`.

It is a fallback only. The host's `/usr/bin/bwrap` is used whenever it advertises both `--bind-fd` and `--ro-bind-fd`, and nothing is bundled onto such a host.

### When bundled Bubblewrap is installed

`orbit init` (and the shell installer) installs the bundled binary only after trying any distribution package path. It runs only when the probe reports `/usr/bin/bwrap` is missing or lacks either descriptor-backed bind option.

Kernel or enclosing-container namespace denial never triggers a bundled install. Ubuntu's AppArmor remedy requires the exact uid-map denial on any version with the packaged profile; derivatives and other distributions do not receive it. The bundled binary is never setuid and needs the same unprivileged user namespaces as a packaged one.

### Trust model

The bundled binary lives at `/usr/local/libexec/orbit/bwrap`, mode `0755`, owned by `root:root`, under root-owned directories that neither group nor others can write. Executors run only that path or `/usr/bin/bwrap`, never a `PATH` lookup or another location.

Before every spawn, Orbit re-checks `/usr/local/libexec/orbit/bwrap` with `lstat`:

- a regular file (not a symlink), owned by root, executable, not setuid or setgid, and not group- or other-writable; and
- every ancestor directory is a real directory owned by root and not group- or other-writable.

A sandboxed agent runs as the unprivileged invoking user. It can neither rewrite the binary nor rename anything over it, whatever paths its write policy binds. A user-owned copy verified by digest before spawn was rejected because the check and `exec` would race against the owning user.

### Verification before install

1. `orbit init` fetches `orbit-checksums.txt` and its signature from the release matching the running Orbit version.
2. It verifies the signature against the same release-signing trust set as `install.sh` and `orbit update`, requires the manifest to name the running Orbit's version, and checks `orbit-bwrap-<arch>-linux` against the signed digest. An unsigned manifest, another release's manifest, a missing entry, or a digest mismatch stops before `sudo`.
3. Only then does it run two privileged commands: `install -d -o root -g root -m 0755 /usr/local/libexec/orbit` and `install -o root -g root -m 0755 <staged> /usr/local/libexec/orbit/bwrap`.
4. It re-hashes the installed file and removes it if the digest differs from the signed one.

With a custom `ORBIT_INSTALL_BASE_URL`, the shell installer mirrors that release for this step. `ORBIT_UPDATE_RELEASE_DIR` and `ORBIT_INSTALL_REPO` select the release source just as for `orbit update`.

### Updates and removal

When the bundled binary is installed, `orbit update` finishes by running the new version's `orbit init --host-prerequisites-only --non-interactive`. Scheduling this step is not a replacement promise: the step probes first, and when the host's `/usr/bin/bwrap` passes it reports ready with no host changes and leaves the installed bundle in place, even when that bundle's version differs from the new release's pin. It replaces the installed bundle only when the passing probe selected the bundled source and its version differs from the new release's pin. If the replacement still reports another version, the step fails.

The step needs administrator authority only when a host change is required, and a host that is already ready needs no elevation. When elevation is required, the non-interactive step authorizes with `sudo -n -v`, which accepts passwordless `sudo` or an already-authorized timestamp; otherwise it reports a failure and its recovery command. Any bundle that was not replaced stays in place: when the host wrapper passes, the bundle is dormant and dispatch uses the host, and when a bundled refresh fails, the previous bundle keeps working while it passes the probe.

To remove the bundled binary, delete `/usr/local/libexec/orbit/bwrap` as root. Orbit then uses the host's `/usr/bin/bwrap` if it qualifies, or reports the sandbox not ready.

### Licence and sources

Bubblewrap is LGPL-2.0-or-later, and the static build links `libcap` statically. Alongside the binaries and listed in the signed `orbit-checksums.txt`, each release publishes:

- the exact upstream source tarballs (`bubblewrap-<version>.tar.xz` and `libcap-<version>.tar.xz`);
- the build recipe `orbit-bwrap-build.sh` ([`scripts/build/build-bundled-bwrap.sh`](../../scripts/build/build-bundled-bwrap.sh));
- a `.buildinfo` per architecture recording the pinned inputs and toolchain; and
- `orbit-bwrap-NOTICE.txt` with the licence texts.

The release workflow builds them natively on each architecture inside a digest-pinned Alpine image. To bump Bubblewrap, update `BWRAP_VERSION` and its SHA-256 in `scripts/build/build-bundled-bwrap.sh` together with `BUNDLED_BWRAP_VERSION` in `crates/orbit-exec/src/linux_sandbox/wrapper.rs`.

<a id="why-the-probe-fails-closed"></a>

## Why the probe fails closed and what it enforces

Do not disable the global user-namespace restriction, use a setuid workaround, switch the executor off, or enable fallback to make a failed probe look ready.

Linux executors use `linux-bwrap`, which runs only `/usr/bin/bwrap` or the root-owned `/usr/local/libexec/orbit/bwrap` and fails closed when neither has the required capabilities.

Ubuntu can restrict unprivileged user namespaces through AppArmor. The narrow packaged rule grants Bubblewrap the namespace access it needs without changing the global restriction.

Existing custom profile files or loaded profiles that still fail the probe are preserved and reported as conflicts. Kernel or enclosing-container denial is reported separately and is not repaired by package installation.

### Filesystem and credential boundary

The Linux boundary enforces writes from the resolved policy. It leaves host filesystem reads and host network access available, so it does not provide worktree-only reads or policy-gated network egress.

Bubblewrap maps the worker account into a user namespace. A host file whose owner
is outside that mapping can appear as UID 65534. Keep foreign-owner checks in place.
Orbit keeps a private, read-only `/` owned by the worker and a private writable
`/tmp`. It binds other host entries read-only, retaining their ownership, and
replaces `/dev` and `/proc` with sandbox mounts. Host-backed ancestors such as
`/home` can still have unmapped owners. Use the private `/tmp` for isolated test
fixtures that require trusted ancestors. A retry inside the same worker inherits
its outer namespace. Compare `stat -c '%n %u %g' / /tmp` and `cat /proc/self/uid_map`
in a host shell and the worker before attributing a failure to host ownership.

Orbit masks known browser profile roots at launch. The shared list in
`crates/orbit-exec/src/credential_paths.rs` includes the following locations.

- Chrome, Chromium, Brave, Edge, Vivaldi and Opera directories under
  `~/.config` and the launcher's absolute `XDG_CONFIG_HOME`, including
  Chrome Beta and unstable. An empty or relative override is ignored.
- Firefox under `~/.mozilla/firefox` and known Snap and Flatpak application
  trees such as `~/snap/firefox` and `~/.var/app/org.mozilla.firefox`.

Unrelated settings and `~/.local/chromium-deps` remain readable. Bubblewrap
skips roots absent at launch. An unlisted browser or a custom profile outside
these locations can remain readable. Use a covered profile for dashboard enrolment.

See [SECURITY.md](../../SECURITY.md) for the full bound.

### Per-user runtime and IPC boundary

Existing per-user runtime directories (`/run/user/<uid>` and absolute `XDG_RUNTIME_DIR`) are hidden inside the sandbox. Session D-Bus, systemd user-manager, SSH-agent, and GPG-agent sockets there cannot be reached by the worker or its children.

Policy grants inside those directories refuse the launch, and providers cannot use the raw session bus for authentication. Abstract Unix sockets, network services, and pathname sockets elsewhere remain accessible. See [SECURITY.md](../../SECURITY.md) for IPC limits and [policy-sandbox](../design/policy-sandbox/) for the design.

<a id="verify-the-bubblewrap-boundary-natively"></a>

## Verify the Bubblewrap boundary natively

After changing managed-worktree policy or the Linux spawn path, run the live Bubblewrap suite from the candidate checkout on the owning Linux host:

```sh
cargo test -p orbit-exec --test sandbox linux_sandbox:: -- --include-ignored --nocapture
cargo test -p orbit-exec --test sandbox linux_runtime_ipc:: -- --nocapture
```

The `linux_sandbox::` module runs live children through `spawn_under_linux_bwrap`. It checks credential masking, worktree writes, protected `.env` paths, Orbit store exceptions, and Git metadata integrity.

Tests that cannot create the namespace print `DEFERRED: agent lane sandbox cannot nest Bubblewrap:` and return early. The ignored tests fail instead. The Linux sandbox gate runs these tests with `--run-ignored only`. To check root ownership alone on a Linux host with Bubblewrap, run

```sh
cargo test -p orbit-cli -p orbit-exec --test sandbox \
  linux_sandbox::bwrap_private_tmp_has_a_trusted_read_only_root -- --ignored --exact
```

The isolated child requires a working namespace. It verifies that the worker owns the read-only root and writable private `/tmp`, and that `/usr` stays read-only.

The `linux_runtime_ipc::` fixture creates host Unix sockets and checks that the runtime mask hides them while a control socket stays reachable. It also checks inherited children, explicit bus-address queries, and refusal of grants or caller-mask aliases that would reopen the runtime.

Confirm nonempty test selection without spawning children first:

```sh
cargo test -p orbit-exec --test sandbox linux_sandbox:: -- --list
```

The module is Linux-only, so an empty list on another platform proves no Linux boundary behavior. Record the command's actual exit status and mark native enforcement **not run** when capability is unavailable. Fix the namespace prerequisite and rerun on the owning host; a capability denial is never a passing skip.

Step-failure recovery dispatch through Bubblewrap with a provider process has no automated native check. Its persistent Git configuration guard runs in the ordinary `orbit-core` suite.

### Nested-sandbox refusal inside an agent worktree

Do not disable `linux-bwrap` or try to make Bubblewrap nest.

A `bwrap: No permissions to create new namespace` failure inside an agent-executor or job-run worktree is a nested-sandbox environment, not a missing AppArmor profile. Outer containment blocks nested `unshare(CLONE_NEWUSER)` even when `/proc/sys/kernel/unprivileged_userns_clone` is `1` and `unshare -U` succeeds.

That refusal is distinct from the host UID-map error this runbook remediates. Replay live `bwrap` spawn checks (`spawn_under_linux_bwrap` and the ignored live-spawn tests above) on the owning Linux host with `--run-ignored` or operator replay. Record a nested denial as **not run**.

### How hosted CI prepares Bubblewrap

The hosted `ci` workflow prepares Bubblewrap before `Run CI guardrails` on an ephemeral `ubuntu-latest` runner, which ships neither Bubblewrap nor the AppArmor rule. Probe-gated tests in the portable suite therefore exercise their live branch, and nextest uses `--success-output immediate` so passing assertions appear in the CI log.

1. Setup installs the distribution `bubblewrap` and `apparmor-profiles` packages.
2. It runs the same `/usr/bin/bwrap` namespace-and-mount probe as the unprivileged runner user.
3. Only the Ubuntu `setting up uid map: Permission denied` failure loads the packaged `bwrap-userns-restrict` profile. Any other probe failure, an existing bwrap profile, or an existing `/etc/apparmor.d/bwrap-userns-restrict` fails the step with diagnostics.
4. Because apt and AppArmor setup precedes guardrails, its failure preempts guardrail output.
5. The explicit Linux sandbox/policy enforcement gate runs afterwards. It asserts with `cargo nextest list` that its portable package selection matches at least one test (guardrails already ran those tests). Its ignored Linux sandbox run fails if selection is empty.

The workflow never changes global user-namespace controls.

<a id="explicitly-disable-worker-sandboxing"></a>

## Disable worker sandboxing for an executor

Before editing shared executor YAML, complete [Mixed-version rollout and rollback](#mixed-version-rollout-and-rollback) below. Replacing the CLI binary does not update an already-running **MCP server** (`orbit mcp serve`) or job runner.

An operator can persistently disable sandboxing for an executor by setting `spec.sandbox: off` in its host-global resource, normally `~/.orbit/resources/executors/codex.yaml` (or the matching provider filename). Preserve the rest of the resource when editing the `sandbox` field:

```yaml
spec:
  # Keep the executor's existing command, arguments, and other settings.
  sandbox: off
```

This setting applies to future worker launches using that executor across **workspaces** (registered repository checkouts) on the host. Existing processes keep their launch configuration.

### Persistence and `spec.sandbox` values

`spec.sandbox: off` survives fresh runtime opens, ordinary `orbit init` (without `--force`), repeated default seeding, and normal `orbit workspace sync`.

`orbit init --force` atomically resets shipped defaults, including executor sandbox settings, restoring the sandboxed default. It replaces customized shipped files and keeps definitions an operator added. It also preserves operator state (`bin/`, `tasks/`, `hosts.toml`, `workspaces.json`, `orbit.db` and plugins) and the `[machine]` identity.

Only `orbit init --wipe-all --confirm` with `--machine-name` and `--task-prefix` replaces the entire global root and creates a new machine ID. It reads no stdin; missing or invalid flags are refused before anything is replaced.

| `spec.sandbox` value | Behavior |
|---|---|
| `off` | Persistent operator opt-out; disables Bubblewrap and `sandbox-exec`. |
| Omitted or `null` | Legacy unspecified value on installed Linux defaults; migrates to `linux-bwrap`. Deleting the field is not an opt-out. |
| Concrete backend name | Keeps its platform validation (for example `linux-bwrap` or `macos-sandbox-exec`). |
| Invalid spelling (`disabled`, `false`) | Fails resource parsing. |

### Effect on inner sandboxes and audit

With `off`, Orbit does not probe or launch Bubblewrap or `sandbox-exec`, and neutralizes supported provider-inner sandbox flags (including Codex's `--sandbox danger-full-access`).

The workspace `execution.codex.sandbox` key alone controls Codex's inner mode, not Orbit's outer wrapper. Explicit executor `off` takes precedence over that inner mode. Tool authorization and policy checks still apply to Orbit tool calls, but provider subprocess filesystem access has no Orbit sandbox confinement.

Verify the setting with `orbit doctor providers --json` (the `codex` entry's `sandbox` field is `"off"`). The invocation audit reports `sandbox_backend: off`, no trusted wrapper or probe, and `write_unrestricted` / `read_unrestricted`.

This is an operator opt-out, not a fallback after a failed security check. Successful bare execution does not establish Bubblewrap or AppArmor enforcement.

<a id="mixed-version-rollout-and-rollback"></a>

### Mixed-version rollout and rollback

Older Orbit readers accept only concrete backend enum values and reject `off` with `spec.sandbox: unknown variant off`. Retaining `schemaVersion: 2` does not make `off` readable by old binaries.

New Orbit versions still read existing resources, but backward reading of `off` by an old version is unsupported. Executor loading during bootstrap, seeding, or dispatch can break ordinary operations before reaching the requested tool.

Follow this order across every process sharing `~/.orbit/resources/`:

1. Keep the existing executor YAML unchanged while installing the updated Orbit executable, and back up the pre-change executor files.
2. Pause new dispatch and let old workers and active **drain** (`orbit run auto`) or job supervisors finish, or stop them normally.
3. Restart persistent `orbit mcp serve` processes and reconnect their clients.
4. Restart long-lived drain and workflow runners, orchestration processes, and web or dashboard servers that open runtimes or dispatch work.
5. Let any active sweep process or worker that loads executors or spawns nested Orbit commands finish or restart on the new executable.
6. Check service or timer launch paths and worker `ORBIT_BIN` overrides for older executable copies.
7. Verify each restarted reader's executable provenance while YAML still uses the old values. Run one read-only task or tool call through each authoritative MCP connection. A new CLI `--version` run alone does not verify another process's loaded executable.
8. Only after all readers are replaced, set `spec.sandbox: off`. If an older reader must stay active, defer the YAML change; deleting `sandbox` is not a compatibility solution.
9. Verify `sandbox` in `orbit doctor providers --json`, repeat an ordinary authoritative MCP read, and check the next invocation's sandbox audit before resuming normal dispatch.

To roll back to an older binary, do not launch an old MCP server or drain against shared executor files that still contain `off`:

1. Pause dispatch and restore the backed-up concrete `sandbox` values **before** starting any old reader.
2. Restart the affected services and MCP connections, then verify ordinary reads again.

These rollout and rollback steps change Orbit processes and resources, not host AppArmor settings.

<a id="runtime-grant-race-regression"></a>

## Verify the runtime grant race regression

Runtime directory and SQLite sidecar grants pass to Bubblewrap as held file descriptors using `--bind-fd`. The capability probe rejects older builds that do not advertise `--bind-fd`.

Run the explicit kernel regression on an authorized Linux host after building the candidate revision:

```sh
cargo test -p orbit-exec --test sandbox \
  linux_sandbox::kernel_descriptor_mount_never_writes_the_replacement_object -- --ignored --exact
```

This test replaces a regular sidecar name after its descriptor is opened and proves the replacement is unchanged. Namespace denial is a test failure, not a skip.

Ordinary tests also cover descriptor closure and fail-closed external-symlink replacement without needing user namespaces. The contract assumes concurrent writers cannot perform privileged remounts of the already-open runtime root or its ancestors.

macOS uses its existing Seatbelt path rules. Other platforms reject `linux-bwrap` at dispatch.
