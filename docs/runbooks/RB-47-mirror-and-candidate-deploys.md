---
id: RB-47-mirror-and-candidate-deploys
type: runbook
summary: Install Orbit from a release mirror or a locally built candidate pinned to a source commit, then reclaim old deployments and backups with `orbit gc deployments`.
reader: "an operator who installs outside the published GitHub release, or whose Orbit home holds old deployments"
question: "how do I install a mirrored or locally built release safely, and clear what a deploy leaves behind?"
tags: [operations, upgrades, migrations]
paths: ["crates/orbit-cmd/src/update/**", "crates/orbit-core/src/app/update/**"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
---

# Deploy a Release Mirror or Local Candidate and Reclaim Old Deployments

This part covers installing from a release mirror or a locally built candidate, and removing the deployments, executables and store copies a deploy leaves behind. It is part of [Upgrade Orbit Safely](./RB-20-upgrades.md); the ordinary procedure, with the backup and verification steps, stays there.

## Release mirrors

`ORBIT_UPDATE_RELEASE_DIR` points `orbit update` at a local mirror instead of GitHub Releases,
for air-gapped or staged rollouts. The layout is `latest-version.txt` plus
`v<version>/{orbit-<target>.tar.gz,orbit-checksums.txt,orbit-checksums.txt.sig}`. Signature and
checksum verification are unchanged — a mirror does not lower the bar. `ORBIT_INSTALL_REPO`
selects a different GitHub repository, as it does for `install.sh`.

`orbit update` verifies the manifest with the compiled release trust set unless
`ORBIT_RELEASE_TRUSTED_KEYS_FILE` is set and
`ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1`. Records are the same
`id|not_after|revoked_at|public_key_path` lines `install.sh` reads: blank lines and
`#` comments are ignored, and a relative public-key path is resolved next to the
record file. A key whose signature matches is rejected when `revoked_at` is set,
even if `not_after` is still in the future. `orbit update` does not honor
`ORBIT_RELEASE_PUBLIC_KEY_FILE` by itself; setting it together with the trust file
is an error. Without the acknowledged file, only the compiled keys verify.

Both HTTP releases and local mirrors limit each input before buffering it: latest-release
metadata to 256 KiB, mirror `latest-version.txt` to 64 KiB, the checksum manifest to 1 MiB,
its detached signature to 16 KiB, and the compressed archive to 256 MiB. An input over its
limit fails before the installed executable is replaced, including when an HTTP server omits
`Content-Length`. The extracted executable has a separate 256 MiB limit.

## Deploy a locally built candidate pinned to a source commit

When a fix must reach a host before it is released, install a build of an exact
source commit through the same guarded replacement instead of copying a binary over
the installed one. `--preflight` followed by a raw copy is not an install: it gives up
admission between the probe and the copy, keeps no backup and converges nothing.

```sh
set -eu
SHA='replace-with-the-full-40-or-64-hex-commit'
WORKSPACE='/absolute/path/to/the-intended-workspace'
test -z "$(git status --porcelain)" # start in a clean Orbit source checkout
git fetch --all
git cat-file -e "$SHA^{commit}"
git checkout --detach "$SHA"
test "$(git rev-parse HEAD)" = "$SHA"
test -z "$(git status --porcelain)"
cargo build --release --locked -p orbit-cli
C="$(pwd -P)/target/release/orbit"
"$C" update --local-candidate "$C" --source-commit "$SHA" \
  --write-candidate-manifest ~/orbit-candidate-"$SHA".json
# Stop clients that cannot hand over (see below), then run from the intended workspace so
# discovery and convergence use that workspace rather than the source checkout.
cd "$WORKSPACE"
"$C" update --local-candidate "$C" --candidate-manifest ~/orbit-candidate-"$SHA".json \
  --source-commit "$SHA" --install-target ~/.orbit/bin/orbit --json
```

**Trust is `operator_attested`.** The manifest records what the operator asserts — the
source commit — beside what Orbit can compute: the candidate's SHA-256 and its target
triple read from the executable header. Orbit cannot prove the bytes were built from
that commit, so the report says `trust: operator_attested`, `signed_release: false`, and
gives each field's evidence (`operator_attested`, `computed_from_accepted_bytes`,
`executable_header`). Build from a clean checkout of the pinned commit and keep your own
build evidence. Each platform builds its own candidate: two hosts on the same commit
share source, not bytes. The release path, its signature verification and trusted keys
are unchanged; a local candidate never satisfies them.

The manifest (`kind: orbit-local-candidate`, `schema_version: 1`) is written once —
an existing path is never overwritten — and abbreviated commits are refused.

**Bootstrap.** Run the *candidate's* `orbit update`, not the installed one: an installed
build that predates `--local-candidate` cannot install it, and the candidate never
assumes it is the install target. `--install-target` is required and names the managed
executable (`~/.orbit/bin/orbit`, or `$ORBIT_INSTALL_DIR/orbit`). It is refused when
it is not named `orbit`, is a symbolic link or not a regular file, is not owned by the
invoking user, or is owned by a package manager (npm, Homebrew, `cargo install`, a
checkout build) or an unknown install. Its identity (device and inode) is re-checked
under the update lock and again immediately before the swap.

Then the ordinary update order applies, with the candidate in place of a download:

1. Inspect the install target, then acquire the install-directory lock.
2. Stream the candidate into the staging file beside the target (1 GiB limit) and hash
   the staged copy. Those are the accepted bytes: replacing or rewriting the candidate
   path afterwards does not change what is installed.
3. Require the manifest's commit to equal `--source-commit`, its digest and target to
   equal the accepted bytes, and the target to match the installation. A candidate
   rebuilt after its manifest was written is refused.
4. Require the staged candidate's admission contract and version, and apply the
   [downgrade](RB-45-upgrade-refusal-and-recovery.md#downgrades) rules with `--allow-downgrade`. An **equal** version with a
   different digest is a replacement, not `already_current`.
5. Acquire generation admission for the invocation, host-global, and selected workspace
   roots (each distinct authority is locked). A live process that hands over to the
   staged candidate is admitted beside and listed in `handover`; any other live
   long-lived client on any of them refuses the update. Workspace discovery follows the
   current directory independently of `HOME`: run from the intended workspace, and for
   isolated smoke checks use an isolated checkout as well as isolated `HOME` and install
   target. The JSON report's `workspace_root` and `admission_roots` show the selected
   workspace and every authority held through convergence.
6. Back up to `<orbit>.previous`, swap atomically, confirm the installed digest and
   version, wait for the admitted processes to hand over, pin the candidate's
   generation, then run the convergence steps as the installed candidate. Before a
   pending layout migration the pins on the authorities it fences become its fence, lent
   to `migrate --confirm` and pinned again after it (`migration_fenced`), as for a release
   update.

Every refusal before step 6 leaves the executable, its backup, the generation record
and every store untouched.

**Clients.** A clock tick or one-shot command in flight is waited for (see
[`--contract` and `--preflight`](RB-46-binary-swap-handover.md#--contract-and---preflight)). An idle stdio `orbit mcp
serve` whose stdin can be polled hands over to the installed candidate and keeps its
session (see [Which update paths hand over](RB-46-binary-swap-handover.md#which-update-paths-hand-over)). Other live
processes — the dashboard, drain coordinators, `mcp listen`, a stdio server that cannot
hand over — make the update refuse with `upgrade admission refused`; they keep running
on the installed build and a claimed run is not interrupted or reset. Stop them (stop
the dashboard, let or cancel drains finish, close the MCP client of a server that cannot
hand over and confirm the backend exited), run the update, and reconnect: they start
from the installed candidate.

**Replay and recovery.** Re-running the same command once the target already holds the
accepted digest skips replacement, re-pins and re-runs convergence (`outcome:
already_current`); that is how an interrupted run finishes. A live session already
running the accepted bytes and identity, such as one that handed over in the first run or
started from the installed candidate since, hands over in place to the same bytes, stays
connected and is listed in `same_generation`; a session of other bytes, one that reports another identity, or a
holder that never registered still refuses the re-run. A failure after the swap
exits `4` with `outcome: needs_recovery`; the recovery text and
`local_candidate.retry_command` carry the exact command, including `--root` when one
selected the workspace. The report also lists `admission_roots`, the before and after
installed digests, and `release_source: local candidate (operator_attested, not a
signed release)`.

## Reclaim old deployments and backups

Deploys leave copies behind in the Orbit home that no other GC class removes: build
directories under `~/.orbit/deployments/` (sources, `target/`, candidates, logs), copies
of replaced executables in `~/.orbit/bin/`, and store copies such as
`~/.orbit/orbit.db.bak-<date>`. After an upgrade is verified, apply the retention with
`orbit gc deployments`. It only reports until you pass `--confirm`:

```sh
orbit gc deployments                    # every entry, its bytes, and whether it is kept or would be removed
orbit gc deployments --keep 1           # report with a tighter retention
orbit gc deployments --confirm          # remove what the report lists as would_remove
orbit gc deployments --confirm --json   # the same, with removed paths and bytes as JSON
```

The retention is:

- **Three classes, each counted separately.** A deployment is any top-level entry of
  `~/.orbit/deployments/`. An executable backup is a regular file in `~/.orbit/bin/`
  whose name carries a `.bak`, `.before-`, `.pre-`, `.stale` or `-stale-` marker, such as
  `orbit.bak-<date>` or `orbit-graph.stale-<date>`. A store backup is any
  `~/.orbit/orbit.db.bak*` entry together with its appended `-wal` and `-shm`
  sidecars. These files count as one backup and share a retention decision,
  including when only the sidecars remain. Each path and its bytes are still
  reported separately. The installed executables, other tools in `bin/`,
  and the live `orbit.db` with its `-wal` and `-shm` files are never candidates.
- **Keep the newest N of each class**, `--keep` (default 2, at least 1), ordered by the
  newest modification time of anything inside the entry or store-backup set.
- **Always keep the rollback target.** Every `<executable>.previous`, which `orbit update`
  writes as the outgoing executable (see [Recovery and resumption](RB-45-upgrade-refusal-and-recovery.md#recovery-and-resumption)),
  is reported as `rollback_target`. A deployment directory whose `orbit-local-candidate`
  manifest (see [Deploy a locally built candidate](#deploy-a-locally-built-candidate-pinned-to-a-source-commit))
  names the SHA-256 of the installed `orbit` is kept as `installed_candidate`, and one
  naming `orbit.previous` as `rollback_candidate`. Pinned entries do not count toward
  `--keep`.

Each entry reports its class, path, action (`kept`, `would_remove` or `removed`), reason
and bytes; the summary totals reclaimable, reclaimed and kept bytes. Measurement finishes
before anything is removed. Removal goes through descriptors pinned to each directory and
never follows a link: a symbolic link is unlinked, never its target, and a symlinked
`deployments/` or `bin/` is refused. `--confirm` needs operator authority, like the other
GC classes.

Leave a store backup you still need for recovery outside `~/.orbit`, for example under the
`/backups` path above, or raise `--keep` until that recovery is over.
