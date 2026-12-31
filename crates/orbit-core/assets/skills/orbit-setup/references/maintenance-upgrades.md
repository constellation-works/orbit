# Maintenance: upgrades

## Contents

- [Managed resources and upgrades](#managed-resources-and-upgrades)
- [Check that a landed fix is live on a host](#check-that-a-landed-fix-is-live-on-a-host)
- [Persistent MCP clients during upgrades](#persistent-mcp-clients-during-upgrades)
- [Database and layout upgrades](#database-and-layout-upgrades)

## Managed resources and upgrades

```bash
orbit workspace sync --check --json   # no writes; exit 3 means pending changes
orbit workspace sync --json           # converge managed defaults
orbit workspace sync --all --json     # every workspace registered on this host
orbit workspace sync --check --all    # preview all; writes nothing, exit 3 = pending
orbit doctor                          # verify artifacts-skills health and dangling links
orbit skill link                      # repair supported user skill symlinks
```

After upgrading the binary, run `orbit workspace sync` from an initialized,
registered checkout, `orbit --workspace <name> workspace sync` from any directory
to sync that registered checkout, or `orbit workspace sync --all` once per host
from any directory. Bare `orbit workspace sync`, without `--workspace` or
`--all`, targets only the current checkout.

The `--all` sync reports `synced`, `already current`, `skipped` or `failed` per
workspace, keeps going past a failure (exit 1), and skips, never rewrites, a
workspace a live drain or run holds; rerun it when the drain ends.

Single-checkout sync, with or without `--workspace`, does not check for live
runs, so run it only on an idle workspace. `--all` never reaches across hosts and
cannot be combined with `--workspace`.

Sync reconciles host-global and workspace-local managed assets: skill
references, jobs, activities, routines and auto-task definitions. Provenance
separates untouched shipped content from local edits. Read `preserved` and
`binding_drift` outcomes; success does not mean a customized override was
overwritten. Never fabricate or edit the managed-asset manifest to force
replacement; review custom overrides against the installed catalog and update
them deliberately.

Sync updates managed files, not workspace ownership or task publication. The
plugin skill bundle updates through its plugin distribution, a path distinct
from global skill symlinks. The `orbit skill` commands for global skill links
are in [Skill management](maintenance-skills.md#skill-management).

## Check that a landed fix is live on a host

A merged fix runs on a host only once a binary built from a commit that holds it
is installed there. Read the commit the host's binary was built from, then test
that the fix commit is an ancestor of it:

```bash
orbit --version                  # line 2: `commit <sha>`; run it on the host (ssh <host> orbit --version)
orbit doctor --check build       # the same commit, plus a dirty or unknown flag
orbit host show <host>         # from another machine: `build:`; `source_commit` and `build_dirty` in --json
git merge-base --is-ancestor <fix-commit> <sha> && echo live
```

A `dirty build` (uncommitted changes) or `commit unknown` (not built from a Git
checkout) proves nothing about ancestry: treat the fix as not confirmed and
reinstall from a clean checkout. A host older than this report shows `unknown`
for the commit. An install time or a release tag is not evidence: a binary
installed after a fix merged may still predate it, and no tag may hold it yet.
A running drain also records its binary's commit in its run record.

## Persistent MCP clients during upgrades

`orbit update --contract --json` describes candidate protocol support without
opening state. The updater requires this protocol before replacing an
executable; a missing or incompatible candidate is refused, including pre-fix
downgrades.

Before a wrapper changes the installation, run `orbit update --preflight --json`
against the configured executable and same authorities. Exit 0 reports
`schema_version: 1`, `admitted: true`, `reservation: false`,
`contract: executable-generation-v1`, `admission_contract: compatibility-generation-v2`,
and the `admission_roots` it locked; exit 1 refuses on stderr, naming the
refusing authority.

The first authority, reported as `global_root`, is `--root`, then `ORBIT_ROOT`,
otherwise isolated `HOME=` / the host-global root (scratch init in a read-only
`~/.orbit` sandbox stays unblocked). When an override names another root, the
host-global root is locked *as well*: the replaced executable is the running
host binary, which no override moves, and clients without an override pin it.

The initialized workspace convergence would use is locked too when it is a
different directory: the initialized override, or, if that override is only an
uninitialized generation root, the workspace discovered from the working
directory. `--preflight` probes that uninitialized root without `orbit workspace
init`; `orbit update` itself still refuses it before convergence.

Spellings of one directory are one authority.

So a root override isolates state, not host-binary replacement. A live client on
any of those authorities refuses the upgrade, as does an authority whose
`.generation.lock` this process cannot write (e.g. a read-only `~/.orbit`): the
update could never record the candidate there, so it refuses before staging,
not after replacing the binary.

`orbit update` admits against that same set; a green preflight is not evidence
for an update resolving different roots. Preflight opens no runtime or stores,
may create coordination lock files, and is an observation, not a reservation.
`orbit update` reacquires and holds admission through replacement, then pins the
candidate in every locked authority through convergence.

External installers must quiesce clients; standalone preflight is not race-free,
so preflight plus a raw copy is never a way to deploy a local build; use
`--local-candidate`
([below](maintenance-local-deploys.md#deploying-a-local-build-pinned-to-a-source-commit)).
`orbit update --check` checks releases, not running-client compatibility.

Participating CLI/MCP processes hold a generation lock for their whole lifetime.
For a staged local candidate, only a live long-lived participant that registered
a resume capability the candidate resumes is admitted beside the updater, and
pinning waits for its handover; in this tree that is a non-remote stdio `mcp
serve` whose stdin can be polled and whose capability is `mcp-stdio-v1`.

Short-lived participants, including clock ticks and one-shot commands, are
waited for.

These still block and make it refuse before the installed executable is
replaced: a live dashboard (`orbit web serve`), a drain (`orbit job
run-pipeline-worker`), `orbit mcp listen`, an `mcp serve` without a capability
the candidate resumes, and a holder that never registered (a v1 binary or a
sandboxed child that cannot write the Orbit root).

Without a candidate, a live long-lived participant still blocks. Do not kill an
idle handover-capable client to make room. Ordinary v2 runtime admission instead
compares store, layout and feature compatibility: compatible builds may run and
apply additive migrations side by side despite different executable digests. A
breaking newer writer records a pending switch and waits up to 120 seconds by
default for participants to yield at safe points; an incompatible older build is
refused.

With a v1-owned generation record, a read-only command whose compiled store
schema equals the live schema may join that pin without rewriting
`.generation.lock` (`task show`/`list`, `run history`/`show`, `search`,
`workspace list`/`show`, `tool list`, `friction list`). That v1 joiner still
holds the shared flock, so `orbit update` stays refused until it exits.

Writers, MCP/web serve, `migrate --confirm`, and a differing schema are refused;
equality is exact, not additive-newer. Additive-newer read-only compatibility
still applies to a matching digest. This covers stdio/operator, TCP listener,
federated local, destination SSH and managed processes without changing their
authority. When replacement is refused, quiesce via the owning client or
operator.

After the installed executable changes, supported long-lived processes can
re-exec at idle boundaries; MCP stdio keeps its session and drain coordinators
reattach to their run. The clock resumes eligible runs interrupted by the
current upgrade at most once, leaving elapsed, stopped or superseded drains
alone.

It does not reclaim claims or replay uncertain mutations; for a lost reply,
inspect the durable operation/audit before any retry. Never delete the root's
`.generation.lock` or `.generation-admission.lock` to force admission.

Pre-fix processes hold none of these locks: the first installation needs
explicit quiescence and reconnection to the same configured authority. A desktop
restart alone does not prove an unmanaged backend exited. No shadow stores or
ad-hoc MCP servers are part of this contract. Additive-newer compatibility
permits some unaudited CLI reads; MCP tool calls, including workspace discovery,
require durable audit writes and cannot use that read-only fallback.

## Database and layout upgrades

```bash
orbit migrate               # inspect pending migrations without applying
orbit migrate --confirm     # apply
orbit migrate --backfill-diff-stats [--limit N]  # apply, then record diff stats for done tasks landed earlier
orbit migrate --backfill-task-crews  # apply, then set task.crew from each task's latest delivery (run or claimed-leaf settlement); keeps a newer explicit crew or a standing redraw of the next assignment
orbit migrate --backfill-dispatch-effort  # apply, then record the launch effort of agent invocations that predate dispatch identities
orbit migrate --backfill-claimed-effort  # on a pull follower: apply, then report to the owner the effort and model of claimed leaves it settled without them
orbit migrate --adopt-authority ~/.orbit  # record this home as the authority protecting a workspace that recorded none (stop its clients first)
```

Both ledgers (SQLite schema and workspace layout) auto-apply when a runtime
opens, so most upgrades need nothing. The bare command and `--dry-run` are the
only way to *see* what is pending without applying it; use them before
upgrading a machine that matters.

Layout version 9 fences older clients that cannot preserve skipped-step
checkpoint markers: older writers drop the marker, and older readers restore a
skipped step's null as an output on resume, changing downstream template
behavior. The fence protects the workspace; older binaries do not necessarily
reject the marker field. Layout version 8 also protects script output files and
parallel script-branch checkpoints.

For a multi-host workspace, update every host that can open it before any host
opens or migrates it to version 9, as one coordinated rollout with old clients
kept stopped; host order is in [Upgrading a workspace together](multi-host-operations.md#upgrading-a-workspace-together).
`orbit --version` confirms each host's binary; `orbit host list` reports live
versions for registered hosts. `orbit update --check` only reports releases, not
layout compatibility.

`orbit update` inside an initialized workspace immediately runs `migrate
--confirm` then `workspace sync` as post-replacement convergence. So during the
rollout, run per-host updates from a directory outside any initialized workspace
(no `--root` or `ORBIT_ROOT` override); a JSON report with `"workspace_root":
null` and both steps skipped confirms no migration ran.

Inspect with `orbit migrate`, apply with `orbit migrate --confirm` when needed,
and afterwards run `orbit doctor` on each host and `orbit migrate` to confirm
nothing is pending.

When Orbit reports safe SQLite permission repair unavailable, it refuses to
change database permissions in place. Stop every process using that database
(workers, MCP servers, timers, dashboards, other Orbit commands). Locate the
database and its existing `-wal` and `-shm` sidecars in the configured state
root.

With all users stopped, restrict the main file and each existing sidecar to
owner-only: `chmod 600` for writable state, or keep `chmod 400` for a read-only
publication. Do not create absent sidecars. Check the actual files and
permissions, restart Orbit, and retry. Then run `orbit doctor` and `orbit
migrate` to verify the state opens cleanly with no migration pending.
