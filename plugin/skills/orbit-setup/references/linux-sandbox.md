# Linux sandbox onboarding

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
