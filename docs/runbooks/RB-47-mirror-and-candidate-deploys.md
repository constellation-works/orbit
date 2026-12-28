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
created_date: 2026-12-10
---

# Deploy a Release Mirror or Local Candidate and Reclaim Old Deployments

Install from a release mirror or a candidate pinned to a source commit, then reclaim old deployments and backups. For a local candidate, start in a clean Orbit source checkout, stop clients that cannot hand over, and use the candidate's update command: `--preflight` followed by a raw copy is not an install, has no admission between probe and copy, keeps no backup and converges nothing.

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

- [Use a release mirror](#release-mirrors)
- [Deploy a locally built candidate](#deploy-a-locally-built-candidate-pinned-to-a-source-commit)
- [Reclaim old deployments and backups](#reclaim-old-deployments-and-backups)

This is part of [Upgrade Orbit Safely](./RB-20-upgrades.md), which holds the ordinary procedure, backup and verification steps.

<a id="release-mirrors"></a>

## Use a release mirror

For air-gapped or staged rollouts, `ORBIT_UPDATE_RELEASE_DIR` points `orbit update` at a local mirror instead of GitHub Releases. The mirror contains `latest-version.txt` and `v<version>/{orbit-<target>.tar.gz,orbit-checksums.txt,orbit-checksums.txt.sig}`. Signature, release version and checksum verification are unchanged, so the manifest in `v<version>/` must be the one that release published. `ORBIT_INSTALL_REPO` selects a different GitHub repository, as for `install.sh`.

`orbit update` verifies the manifest with the compiled release trust set unless both `ORBIT_RELEASE_TRUSTED_KEYS_FILE` and `ORBIT_RELEASE_TRUSTED_KEYS_FILE_ACKNOWLEDGE_TRUST_CHANGE=1` are set. Without the acknowledged file, only compiled keys verify.

The trust file uses the same `id|not_after|revoked_at|public_key_path` lines as `install.sh`. Blank lines and `#` comments are ignored; a relative public-key path resolves next to the record file. A matching signature is rejected if its key has `revoked_at` set, even when `not_after` is in the future.

`orbit update` does not honor `ORBIT_RELEASE_PUBLIC_KEY_FILE` by itself. Setting it together with the trust file is an error.

HTTP releases and local mirrors limit each input before buffering it:

| Input | Limit |
| --- | --- |
| Latest-release metadata | 256 KiB |
| Mirror `latest-version.txt` | 64 KiB |
| Checksum manifest | 1 MiB |
| Detached signature | 16 KiB |
| Compressed archive | 256 MiB |
| Extracted executable | 256 MiB, separately from the archive |

An oversized input fails before replacing the installed executable, even if an HTTP server omits `Content-Length`.

## Deploy a locally built candidate pinned to a source commit

Use the opening commands when a fix must reach a host before release. They build an exact source commit and install it through guarded replacement. Run from the intended workspace for discovery and convergence, as the commands show.

### Understand the candidate's trust

The manifest records the operator's asserted source commit alongside the candidate's computed SHA-256 and target triple from its executable header. Orbit cannot prove the bytes were built from that commit. Build from a clean checkout of the pinned commit and keep your own build evidence.

The report says `trust: operator_attested` and `signed_release: false`. Each field identifies its evidence as `operator_attested`, `computed_from_accepted_bytes`, or `executable_header`. Each platform builds its own candidate: two hosts on the same commit share source, not bytes. A local candidate never satisfies the release path's unchanged signature verification and trusted keys.

The manifest has `kind: orbit-local-candidate` and `schema_version: 1`. It is written once: an existing path is never overwritten. Abbreviated commits are refused.

### Choose the install target

Run the candidate's `orbit update`, as in the opening commands. An installed build predating `--local-candidate` cannot install it, and the candidate never assumes it is the install target.

`--install-target` is required and names the managed executable, `~/.orbit/bin/orbit` or `$ORBIT_INSTALL_DIR/orbit`. The target is refused if it is not named `orbit`, is a symbolic link or not a regular file, or is not owned by the invoking user. Package-manager installs (npm, Homebrew, `cargo install`, a checkout build) and unknown installs are also refused.

Orbit re-checks the target's device and inode under the update lock and immediately before the swap.

### Know what the update does

The ordinary update order applies, with the candidate in place of a download:

1. Inspect the install target, then acquire the install-directory lock.
2. Stream the candidate into a staging file beside the target, with a 1 GiB limit, and hash it. This staged copy is the accepted bytes: replacing or rewriting the candidate path afterward does not change what is installed.
3. Require the manifest's commit to equal `--source-commit`, its digest and target to equal the accepted bytes, and the target to match the installation. A candidate rebuilt after its manifest was written is refused.
4. Require the staged candidate's admission contract and version. Apply the [downgrade rules](RB-45-upgrade-refusal-and-recovery.md#downgrades) with `--allow-downgrade`. An equal version with a different digest is a replacement, not `already_current`.
5. Acquire generation admission for the invocation, host-global and selected workspace roots, locking each distinct authority. A live process that hands over to the staged candidate is admitted alongside it and listed in `handover`; any other live long-lived client on any root refuses the update.
6. Back up to `<orbit>.previous` and swap atomically. Confirm the installed digest and version, wait for admitted processes to hand over, pin the candidate's generation, then run convergence as the installed candidate.

Workspace discovery follows the current directory independently of `HOME`. For isolated smoke checks, use an isolated checkout as well as isolated `HOME` and install target. The JSON report's `workspace_root` and `admission_roots` show the selected workspace and every authority held through convergence.

Before a pending layout migration, the pins on the authorities it fences become its fence. They are lent to `migrate --confirm` and pinned again afterward (`migration_fenced`), as for a release update.

Every refusal before step 6 leaves the executable, its backup, the generation record and every store untouched.

### Stop clients that cannot hand over

A clock tick or one-shot command in flight is waited for; see [`--contract` and `--preflight`](RB-46-binary-swap-handover.md#--contract-and---preflight). An idle stdio `orbit mcp serve` whose stdin can be polled hands over to the installed candidate and keeps its session. See [which update paths hand over](RB-46-binary-swap-handover.md#which-update-paths-hand-over).

Other live processes refuse the update with `upgrade admission refused`: the dashboard, drain coordinators, `mcp listen`, and a stdio server that cannot hand over. They keep running on the installed build; a claimed run is not interrupted or reset.

Before the install command, stop the dashboard, let drains finish or cancel them, and close the MCP client of a server that cannot hand over. Confirm its backend exited. After the update, reconnect; the clients start from the installed candidate.

### Resume or recover an update

Re-run the same command if a run was interrupted. When the target already holds the accepted digest, Orbit skips replacement, re-pins and re-runs convergence (`outcome: already_current`).

A live session already running the accepted bytes and identity hands over in place, stays connected and appears in `same_generation`. This includes a session that handed over in the first run or started from the installed candidate since. A session with other bytes, a different reported identity, or a holder that never registered still refuses the re-run.

A failure after the swap exits `4` with `outcome: needs_recovery`. The recovery text and `local_candidate.retry_command` carry the exact command, including `--root` when one selected the workspace. The report also lists `admission_roots`, the before and after installed digests, and `release_source: local candidate (operator_attested, not a signed release)`.

## Reclaim old deployments and backups

Deploys leave copies no other garbage collection (GC) class removes: build directories under `~/.orbit/deployments/` with sources, `target/`, candidates and logs; replaced executables in `~/.orbit/bin/`; and store copies such as `~/.orbit/orbit.db.bak-<date>`.

After verifying the upgrade, apply retention with `orbit gc deployments`. It only reports until you pass `--confirm`. `--confirm` needs operator authority, as for other GC classes.

Before removal, leave a store backup still needed for recovery outside `~/.orbit`, for example under `/backups`, or raise `--keep` until recovery is over:

```sh
orbit gc deployments                    # every entry, its bytes, and whether it is kept or would be removed
orbit gc deployments --keep 1           # report with a tighter retention
orbit gc deployments --confirm          # remove what the report lists as would remove
orbit gc deployments --confirm --json   # the same, with removed paths and bytes as JSON
```

### See what retention keeps

The three classes are counted separately:

| Class | Entries |
| --- | --- |
| Deployment | Any top-level entry of `~/.orbit/deployments/`. |
| Executable backup | A regular file in `~/.orbit/bin/` with a `.bak`, `.before-`, `.pre-`, `.stale` or `-stale-` marker, such as `orbit.bak-<date>` or `orbit-graph.stale-<date>`. |
| Store backup | Any `~/.orbit/orbit.db.bak*` entry with its appended `-wal` and `-shm` sidecars. |

A store backup and its sidecars count as one backup and share a retention decision, even if only sidecars remain. Each path and its bytes are still reported separately. Installed executables, other tools in `bin/`, and the live `orbit.db` with its `-wal` and `-shm` files are never candidates.

Orbit keeps the newest N of each class: `--keep` defaults to 2 and must be at least 1. Order uses the newest modification time of anything inside the entry or store-backup set.

Orbit always keeps each `<executable>.previous` rollback target, which `orbit update` writes as the outgoing executable. It reports these as `rollback_target`; see [Recovery and resumption](RB-45-upgrade-refusal-and-recovery.md#recovery-and-resumption).

A deployment directory whose `orbit-local-candidate` manifest names the installed `orbit` SHA-256 is kept as `installed_candidate`; one naming `orbit.previous` is kept as `rollback_candidate`. See [Deploy a locally built candidate](#deploy-a-locally-built-candidate-pinned-to-a-source-commit). Pinned entries do not count toward `--keep`.

Each entry reports its class, path, action (`kept`, `would remove`, or `removed`; `kept`, `would_remove`, or `removed` in `--json`), reason, size, and last modification time. The summary totals reclaimable, reclaimed, and kept space. Measurement finishes before removal.

Removal uses descriptors pinned to each directory and never follows a link. A symbolic link is unlinked, never its target; a symlinked `deployments/` or `bin/` is refused.
