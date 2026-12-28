# Linux sandbox onboarding

## Contents

- [Launch-time refusals](#launch-time-refusals)

Run the shell installer or `orbit init` as the unprivileged account that will
execute Orbit; both prepare and verify the Linux host. npm postinstall only
installs the binary; `orbit init` prepares npm and direct-binary installs without
a separate setup command. No privileged operation runs during dispatch.

Orbit checks the trusted `/usr/bin/bwrap` for `--bind-fd` and runs its
namespace-and-mount probe as the intended user. A ready host is left alone.
Otherwise onboarding installs Bubblewrap with the distribution package manager.
If the host still lacks a Bubblewrap with `--bind-fd`, it installs the signed,
static Bubblewrap from the Orbit release, root-owned at
`/usr/local/libexec/orbit/bwrap`; never setuid, and never replacing a qualifying
host `bwrap`.

On Ubuntu, a UID-map denial loads only the packaged `bwrap-userns-restrict`
AppArmor profile and refuses to overwrite a custom profile. Interactive
onboarding uses the normal administrator authentication prompt, and only when a
host change needs it.

`orbit init --non-interactive` never waits for a password: before a host change
it runs `sudo -n -v`, which needs existing sudo credentials or passwordless
`sudo`. Root needs neither only when `SUDO_UID` and `SUDO_GID` identify an
unprivileged account, as `sudo` sets them; a direct root run without them fails
preparation before any host change, unless host prerequisites are skipped.

A host whose Bubblewrap passes the probe needs none of this, unless a bundled
binary older than this release must be replaced. A failed preparation warns with
the cause and `orbit init` continues; `linux-bwrap` dispatch stays blocked until
`orbit doctor providers` reports the sandbox ready.

Fix the cause, then retry with `orbit init --host-prerequisites-only` (exits
non-zero on failure, seeds no root). On Linux, `orbit init --format json`
includes `linux_sandbox.status` (`ready`, `skipped` or `not_ready`) and its
reason. `skipped` means preparation was omitted, including for a custom root or
`--skip-host-prerequisites`; it doesn't certify readiness.

When an administrator or image build owns the host's packages, `orbit init
--skip-host-prerequisites` (or `ORBIT_SKIP_HOST_PREREQUISITES=1`) seeds Orbit
without touching the host; `linux-bwrap` dispatch stays fail-closed until
`orbit doctor providers` reports the sandbox ready.

The package manager is chosen from the distro id and `ID_LIKE`; versions never
gate support. Ubuntu and Debian use apt; Fedora, RHEL, Rocky, AlmaLinux and
CentOS dnf; Arch pacman; openSUSE (`opensuse`, `opensuse-leap`,
`opensuse-tumbleweed`) and SUSE (`suse`, `sles`) zypper. Missing Bubblewrap or
one lacking `--bind-fd` gets the bundled binary; any other preparation failure
is an explicit unsupported result.

Package availability is checked; native package/security-policy and sandboxed
subprocess integration is **not yet validated** for these families. The
user-scoped capability probe is always the readiness gate.

`orbit doctor providers --json` compares configured `sandbox` with
`sandbox_ready` and `sandbox_readiness_detail`; `sandbox_wrapper` and
`sandbox_wrapper_version` show whether host or bundled Bubblewrap is in use.
`orbit update` refreshes an installed bundled Bubblewrap. False readiness can
mean missing privileges, package failure, incompatible Bubblewrap, a custom
profile conflict, AppArmor denial, or an enclosing container/kernel blocking
user namespaces.

Correct the reported cause and rerun `orbit init`. Never weaken global namespace
policy, enable `allow_fallback`, install a setuid workaround or switch the
executor off as automatic recovery.

`linux-bwrap` confines writes per the resolved policy; host reads and network
stay available. Non-Linux hosts are unaffected.

## Launch-time refusals

A ready sandbox can still refuse a run at launch. Four refusals are the
hardening working, not a readiness failure `orbit doctor providers --json`
would report: the probe checks Bubblewrap and user namespaces, while these
checks run when the run's sandbox is compiled.

Sandboxed runs and plugins cannot write Orbit's own records — task and run
state, settings, approvals, grants, plugin registrations and the audit log.

A change through a sanctioned call is recorded before it is made and refused
when it cannot be recorded. A mutating `orbit` command inside a sandboxed
run is refused, naming the replacement tool call when one exists or
instructing the operator to run it outside the run otherwise; treat that
refusal as the boundary holding, never widen a profile to write records
directly.

A sandboxed run is refused when the canonical (symlink-resolved) path of the
global Orbit root (normally `~/.orbit`) exceeds 54 bytes on macOS or 58 bytes
on Linux. Each run's plugin broker socket lives under that root and must fit
`sun_path` (104 bytes on macOS, 108 on Linux, including the NUL); a socket
that does not fit is refused, never relocated to a temporary directory.

With the default `~/.orbit`, 47 bytes (macOS) or 51 bytes (Linux) remain for
the canonical `$HOME` path. Measure an existing root with
`(cd -P -- "$HOME/.orbit" && printf '%s' "$(pwd -P)" | wc -c)` (substitute
`<short-path>` for `"$HOME/.orbit"` when checking a `--root` layout).

Remedy: shorten the canonical `$HOME` path for the default split-root
`~/.orbit` layout, or use a single-root pinned layout with
`--root <short-path>` and restart the Orbit processes. Do not set `ORBIT_ROOT`
as a remedy: `--workspace`, `orbit web serve` and `orbit init` ignore it,
detached split-root workers strip it, and without `--workspace` it replaces
workspace discovery.

On Linux, compiling the sandbox reads `/proc/self/mountinfo` and refuses a
run when a masked file or directory — or a mount inside it — is also
reachable through another mount. The refusal names the masked target and
the alias path, including a bind the sandbox plan itself would create.

Remedy: remove or rework the other mount; never weaken the mask. This check
depends on the run's masks, so `orbit doctor providers --json` can report
ready while a launch still refuses. Verify readiness there (`sandbox_ready`,
`sandbox_readiness_detail`), then act on the cause the refusal names.

On Linux, Bubblewrap gives a run a private `/tmp`, so a linked checkout
under the host `/tmp` would lose its Git metadata. Before launch, the
sandbox resolves that metadata directly from disk — the `.git` file's
`gitdir:` pointer and any `commondir` pointer it names — without invoking
Git and ignoring ambient Git overrides. Each resolved target must be a
directory narrower than host `/tmp`; a qualifying target under `/tmp` is
mounted read-only into the private `/tmp` at the same path.

An invalid or empty pointer, a target that is not a directory, or a target
that is `/tmp` itself refuses the run at launch.

Remedy: keep linked-checkout Git metadata in a dedicated subdirectory
narrower than `/tmp` with valid pointer files, so each pointer names a real
Git directory below `/tmp` rather than `/tmp` itself.
