---
id: RB-20-upgrades
type: runbook
summary: Install a new Orbit release with `orbit update`, then review, apply, and verify workspace-layout and store-schema migrations safely, including what an older binary may still do with a newer workspace.
reader: "an operator installing a new Orbit release"
question: "how do I upgrade Orbit safely, and which runbook covers my case?"
tags: [operations, upgrades, migrations, recovery]
paths: ["crates/orbit-cmd/src/update/**", "crates/orbit-core/src/app/update/**", "crates/orbit-common/src/fs/generation/**", "crates/orbit-store/src/migrate/layout/**", "crates/orbit-store/src/driver/sqlite/host/**", "crates/orbit-common/src/storage/compatibility.rs"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-12-11
created_date: 2026-07-16
updated_date: 2026-12-19
---

# Upgrade Orbit Safely

Install a new Orbit release with `orbit update`, which reviews, applies, and verifies workspace-layout and store-schema migrations in one defined order. Use this page for the ordinary upgrade; when your update was refused, stopped part-way, or needs a mirror, a candidate build, an older binary, or a migration note, pick the child runbook from the table below.

```sh
orbit update --check
```

Contents:

- [Find the part for your case](#find-the-part-for-your-case)
- [Upgrade with `orbit update`](#upgrade-with-orbit-update)
- [Back up before a major upgrade](#back-up-before-a-major-upgrade)
- [Verify the upgrade](#verify-the-upgrade)
- [Sections that moved](#sections-that-moved)

## Find the part for your case

Run the ordinary update below first. When you want something else, or see one of these, use the part named here.

| You want or see | Part | First command |
|---|---|---|
| `upgrade admission refused`, or `a generation switch is pending` | [Resolve an Upgrade Refusal or an Interrupted Update](./RB-45-upgrade-refusal-and-recovery.md) | `orbit update --contract --json` |
| An update stopped at `migrate --confirm`, `workspace sync` or `clock repair`, or exited `4` with `needs_recovery` | [Resolve an Upgrade Refusal or an Interrupted Update](./RB-45-upgrade-refusal-and-recovery.md#recovery-and-resumption) | `orbit update --version <installed>` |
| The bundled Bubblewrap step failed after an update (`orbit init --host-prerequisites-only --non-interactive`) | [Bundled Bubblewrap step](#bundled-bubblewrap-step) | `orbit init --host-prerequisites-only` |
| An older release you need to install | [Resolve an Upgrade Refusal or an Interrupted Update](./RB-45-upgrade-refusal-and-recovery.md#downgrades) | `orbit update --allow-downgrade --version <older>` |
| An agent step ending on `[upgrade_pending]`, or live MCP servers, dashboards or drains during a swap | [Hand Over Running Processes During a Binary Swap](./RB-46-binary-swap-handover.md) | `orbit update --preflight --json` |
| An air-gapped or staged rollout from a release mirror | [Deploy a Release Mirror or Local Candidate and Reclaim Old Deployments](./RB-47-mirror-and-candidate-deploys.md#release-mirrors) | `ORBIT_UPDATE_RELEASE_DIR=<mirror> orbit update --check` |
| A fix that must reach a host before it is released | [Deploy a Release Mirror or Local Candidate and Reclaim Old Deployments](./RB-47-mirror-and-candidate-deploys.md#deploy-a-locally-built-candidate-pinned-to-a-source-commit) | `cargo build --release --locked -p orbit-cli` |
| Old deployments, executables or store copies filling `~/.orbit` | [Deploy a Release Mirror or Local Candidate and Reclaim Old Deployments](./RB-47-mirror-and-candidate-deploys.md#reclaim-old-deployments-and-backups) | `orbit gc deployments` |
| Pending layout or store migrations, or the version ledgers | [Review Migrations and Recover Version Ledgers](./RB-48-version-ledgers-and-migrations.md) | `orbit migrate --dry-run` |
| A task registry marked version 6 | [Review Migrations and Recover Version Ledgers](./RB-48-version-ledgers-and-migrations.md#recover-a-task-registry-marked-version-6) | `type -a orbit` |
| An older binary meeting a workspace a newer one migrated | [Run an Older Binary Against a Newer Workspace](./RB-49-older-binary-newer-workspace.md) | `orbit migrate --json` |
| What one schema migration changed, or a rollback after it | [Look Up What a Schema Migration Changed](./RB-50-schema-migration-notes.md) | `orbit migrate --dry-run` |

## Upgrade with `orbit update`

```sh
orbit update --check              # is a newer release published? exits 3 when yes
orbit update                      # install the newest published release
orbit update --version <version>  # install one exact release, newer than 0.62.0
orbit update --allow-downgrade --version <older>
orbit update --json               # machine-readable report
```

`--check` exits `0` with `outcome: already_current` when the resolved release is equal to or older than the running version. This includes a prerelease newer than the latest stable release, or a mirror whose published version lags the installed one. Only a newer target reports `outcome: update_available` and exits `3`.

The check downloads no release archive and does not converge workspace state.

`orbit update` does the whole upgrade in one defined order:

1. Resolve the target version — the newest published release, or the one `--version` names.

2. Refuse an installation Orbit's own installer does not own, before anything is downloaded. An npm, Homebrew, or checkout build is reported with the command that *does* upgrade it. A `cargo install` copy has no verified upgrade command: the report says how to switch to an npm or Homebrew install, which starts by removing the Cargo copy.

   A Homebrew install names the fully qualified canonical formula, `constellation-works/tap/orbit`, rather than an ambiguous `brew upgrade orbit`.

   A machine that still has the retired `danieljhkim/tap/orbit` formula installed gets a tested migration sequence instead — uninstall the legacy formula, then install the canonical one — because the two conflict rather than coexisting; a canonical-only install gets the ordinary qualified upgrade.

3. Take the exclusive install-directory lock so two updates cannot interleave.

4. Re-read the installed binary's version under that lock, and on Linux resolve a replaced running inode (`/path/to/orbit (deleted)`) back to the live install path.

   Equal, newer, and older installed versions are decided from that evidence — a writer that started on an older snapshot cannot overwrite a newer install that finished while it was discovering a release.

   `--check` stays read-only and does not take the lock.

5. Download the release archive, authenticate the checksum manifest against the trusted release signing keys, require it to name the target version ([Signed release version](RB-15-release.md#signed-release-version)), compare the archive's SHA-256, and extract its single `orbit` member into a staging file beside the installed one.

   Run the staged executable's `--version` and require it to match the requested release, and its `update --contract`, before copying a backup or replacing anything.

   A mislabeled release, failed version probe, or unparsable version is refused with the installed executable untouched.

   Each `--version` and `update --contract` probe is killed after `ORBIT_UPDATE_PROBE_TIMEOUT_SECS` seconds (default 30).

   The probes run before admission, so a candidate that hangs fails the update without ever holding an authority: other Orbit commands keep running meanwhile.

6. Acquire generation admission against the same resolved authorities `--preflight` uses. Generation admission is the check that the binaries joining an authority can keep reading and writing together; `--preflight` reports what it would decide without changing anything.

   The update waits up to `ORBIT_UPGRADE_QUIESCE_SECS` for one-shot commands and clock ticks to finish, admits beside a live process that hands over to the staged release, and refuses while any other long-lived Orbit process is live (see [`--contract` and `--preflight`](RB-46-binary-swap-handover.md#--contract-and---preflight) and [Which update paths hand over](RB-46-binary-swap-handover.md#which-update-paths-hand-over)).

   An update whose target is already installed renames nothing, so it takes this admission before converging and nothing hands over to a new image.

   A long-lived process already running exactly the installed executable digest and compatibility identity, with a resume capability, is admitted instead and listed in the report's `same_generation`.

   The update records a pending refresh, the process hands over in place to the executable it already runs at its next idle boundary (its session continues), and the update re-pins only once it holds the generation exclusively.

   A shared lock cannot say who holds it, so that exclusive hold is what proves no unregistered client stands behind the registered ones: a hold that outlasts them refuses the re-run as an unregistered client.

7. Copy the current executable to `<orbit>.previous`, then swap the staged file in with one atomic same-directory rename, and confirm the installed binary reports the requested version.

   If it does not, the previous executable is copied into a complete sibling staging file and atomically renamed over the replacement, so concurrent launches see either the complete replacement or the complete previous executable; the retained backup is not consumed and no workspace state is touched.

   If the restore fails too, the error reports both the verification and restore failures, identifies the rejected candidate still installed, and names the retained backup.

   Restore that backup before retrying the update. This also applies to local-candidate updates.

   Then wait for the processes admitted to hand over to re-exec into the installed release, and pin its generation.

8. Run `orbit migrate --confirm`, then `orbit workspace sync` — **using the newly installed binary**, in the selected workspace.

   Orbit passes the resolved root to both subprocesses; an explicit `--root` remains authoritative even when `ORBIT_ROOT` names another workspace.

   Only the new binary carries the migrations and managed asset definitions for the version being installed.

   When a layout migration is pending, `migrate --confirm` holds admission exclusively on every other authority that has used the workspace (see [The authority that protects a workspace](RB-45-upgrade-refusal-and-recovery.md#the-authority-that-protects-a-workspace)).

   The update's own pin on such an authority registers no participant, so that fence could not tell it from an unknown client.

   Immediately before the step the update therefore takes that fence itself on exactly those authorities: it takes admission exclusively (nothing joins from then on), releases its pin and takes the generation lock exclusively, judging every other holder as the migration would.

   A live long-lived client or a holder that never registered refuses the step before it runs; the pin is restored.

   The fence is then lent to the `migrate --confirm` child: it inherits both lock descriptors (named in `ORBIT_LENT_GENERATION_FENCE`) and adopts them only once the kernel proves they are that authority's lock files and that they hold the locks exclusively; anything else falls back to an ordinary fence, which refuses against the held admission.

   Once the child exits, the update confirms it still holds both locks and pins the candidate again before releasing admission, so the authority stays protected through `workspace sync` and `clock repair` too.

   The report's `migration_fenced` lists those authorities.

   A pin that cannot be taken again fails the step, since convergence would continue unprotected there.

   The pin on the authority the migration runs under stays through every step.

   Descriptor lending is Unix-only; elsewhere the update keeps every pin and the migration refuses against it, so finish it as [Recovery and resumption](RB-45-upgrade-refusal-and-recovery.md#recovery-and-resumption) describes.

9. Run `orbit clock repair`, again as the newly installed binary.

   The launchd/systemd sweep unit embeds an absolute program path, so an install that lands somewhere else — Homebrew to `~/.orbit/bin`, say — leaves the unit invoking a binary that may no longer exist.

   The step rewrites the unit to the installed binary and re-registers it, and the update report carries the line it printed.

   A unit that already names this binary is left untouched; a paused clock is corrected on disk but not resumed.

10. On Linux, when the bundled Bubblewrap is installed at `/usr/local/libexec/orbit/bwrap`, run `orbit init --host-prerequisites-only --non-interactive`, again as the newly installed binary. Scheduling this step is not a replacement promise: the step probes first, and when the host's `/usr/bin/bwrap` passes it reports ready with no host changes and leaves the installed bundle untouched, even when that bundle's version differs from this release's pin. It replaces the installed bundle only when the passing probe selected the bundled source and its version differs from this release's pin. Its failure handling is in [Bundled Bubblewrap step](#bundled-bubblewrap-step).

Migration runs before managed-asset sync because a layout migration can move the directories those assets live in. `clock repair` waits for the workspace steps and runs only after they succeed, so the clock is not re-armed while the workspace this update runs in is half-migrated. A failed workspace step therefore skips `clock repair` and leaves the installed clock unit unchanged.

That ordering covers only the workspace `orbit update` runs in. Other registered workspaces are migrated by hand ([Verify the upgrade](#verify-the-upgrade)), and until they are, the clock still ticks at the configured cadence (60 seconds by default; `orbit clock status` shows it).

Once a tick renders a sweep outcome, it exits nonzero only for that outcome's two failure flags: `no_workspace_loaded` and `deadline_exceeded` (the time budget ran out). Discovery records a failed **owner** checkout — the checkout that owns the workspace and runs its full routines — as a load error. A failed **replica** checkout — a follower that cannot write the owner's coordination store and runs only host-local work — only logs a warning; it never becomes a load error.

| Discovery result | What the tick prints | Tick exit |
|---|---|---|
| At least one owner or replica checkout opens | One `load error` line per recorded load error on stderr; the healthy checkouts still run. A failed replica outcome records none — it only logs a warning. | `0`, unless `deadline_exceeded` |
| No checkout opens, and at least one owner checkout failed | One aggregate instead of per-workspace lines: `sweep.no_workspace_loaded: orbit <version> loaded 0/<n> workspaces; first error [<workspace>]: <message>`, where `<n>` counts failed owner checkouts only | Nonzero (`no_workspace_loaded`) |
| No checkout opens, and no owner checkout failed — nothing was discovered, or only replica checkouts failed to open | Nothing: no aggregate and no `load error` lines for the replica failures | `0`, unless `deadline_exceeded` |

An opened replica counts as loaded for the aggregate even though it runs only its host-local work, so one healthy replica suppresses `no_workspace_loaded` while an owner checkout is half-migrated. A host whose only workspace is a half-migrated owner checkout fails every tick; a host whose only workspace is a half-migrated replica does not — watch for the replica warning in the tick log instead.

A failure before a sweep outcome is available is separate: the command propagates the error and exits nonzero without rendering an outcome, so neither flag applies. For example, a malformed `clock.toml` fails while the tick reads its configured options, before workspace discovery, even when the workspaces are healthy and the deadline has not run out.

`clock repair` is host state, so it runs even outside an initialized workspace. The bundled Bubblewrap step is host state too. Unlike `clock repair`, it is not skipped when an earlier step failed: it runs after `clock repair` either way.

`install.sh` runs the same `orbit clock repair` after it installs the binary, so a host that moves between install locations (Homebrew or `cargo install` to `~/.orbit/bin`) does not need `orbit update` to notice.

A binary installed by a package manager that runs neither — `brew upgrade`, `cargo install` — leaves any pre-existing legacy `orbit sweep` unit targeting that same path runnable through the hidden `sweep` compatibility route. Run `orbit clock repair` by hand to rewrite it to `orbit clock tick`; for a same-path legacy invocation, `orbit doctor`'s `clock-unit` row, `orbit clock status`, and a hand-run `orbit clock tick` (on stderr) all report the legacy invocation and name `orbit clock repair` as the recovery route.

Everything before the swap fails with nothing changed. After the swap the command never reports success on an incomplete upgrade.

Installed verification failures return an error describing whether rollback succeeded.

Failures during generation pinning or convergence exit `4` with `outcome: needs_recovery` and name the step that failed.

### Bundled Bubblewrap step

The bundled Bubblewrap step can fail after the new binary is already installed. The update then exits `4` with `outcome: needs_recovery`, and its recovery text names `orbit init --host-prerequisites-only` as the direct retry. The step runs non-interactively and never prompts: it needs administrator authority only when a host change is required (a package, profile, or bundled-binary install or refresh), and a host that is already ready needs no elevation at all. When elevation is required, it authorizes with `sudo -n -v`, which accepts passwordless `sudo` or an already-authorized timestamp and otherwise reports the step as failed. Re-running `orbit update` at the installed version also reaches this step. Host setup for the bundled binary is in [Set Up and Diagnose the Linux Sandbox](./RB-11-linux-sandbox.md).

## Back up before a major upgrade

Stop or quiesce independently managed Orbit processes, then create consistent backups:

```sh
cp -a <workspace>/.orbit <workspace>/.orbit.bak
sqlite3 ~/.orbit/orbit.db "VACUUM INTO '/backups/orbit.db'"
```

See [Inventory and protect Orbit state](./RB-17-state-and-backup.md) for WAL-safe alternatives and the complete authoritative-state inventory.

## Verify the upgrade

`orbit update` performs steps 1–3 below for the workspace it runs in. Do the same by hand when a package manager owns the binary, and run steps 2–5 in every other registered workspace:

1. Replace or upgrade the binary. Running `orbit init` (the install step) also creates, in every registered workspace on the host, each shipped routine and auto-task that is absent there, and prints what it created per workspace.

   It is create-only: existing definitions are not refreshed, retired, or rewritten, so step 3 still converges those.

   `orbit update` converges only the workspace it runs in and does not run this pass for the others.

2. Run `orbit migrate` (or `orbit migrate --dry-run`) to review pending layout/store changes, then `orbit migrate --confirm` to apply them.

3. Run `orbit workspace sync` to apply the provenance-safe managed-artifact actions.

   Sync preserves operator-edited files, user-authored name collisions, and recorded routine bindings. It reports preserved files with their paths.

   Sync recognizes older Orbit-written routines even if the operator changed `enabled` or the retired top-level `hosts:` key. When refreshing a routine, sync keeps its `enabled` setting. Starting in 0.61.0, live loading rejects `hosts:`. Delete the key from any routine you keep that still carries it after sync.

   `orbit workspace sync --check` reviews the same actions read-only and exits nonzero when managed artifacts need convergence.

   Diagnostics that belong to no single action — a provenance manifest Orbit could not write because the catalog is read-only or permission-denied, or untracked legacy YAML left in place — are listed as warnings (the `warnings` array in `--json`), and the run reports that artifacts are not fully converged.

   A `migrated` action under a skipped manifest write says its provenance was not recorded; make the catalog writable and rerun the sync.

4. Run `orbit doctor` and require all relevant checks to pass.

5. Restart any independently managed dashboard process after swapping the binary.

These commands are intentionally independent. `workspace sync` converges local definitions embedded in the installed binary; it does not install a newer binary, pull a repository, sync another host, or run general layout/store migrations. `workspace init` remains the one-time registration/bootstrap operation, while `doctor` diagnoses health and performs only its named, narrow repairs.

Agent subprocesses inherit an `ORBIT_BIN` pinned to the Orbit executable that dispatched them, and that executable's directory is placed first on their `PATH`.

An operator-set `ORBIT_BIN` takes precedence.

After replacing `~/.orbit/bin/orbit`, restart long-lived Orbit services and pipeline workers so newly dispatched agents inherit the replacement build.

Verify both the explicit path and the ordinary command resolve the same tool-capable binary:

```sh
~/.orbit/bin/orbit tool run orbit.task.show --input '{"id":"<real-task-id>","model":"codex"}'
command -v orbit
orbit tool run orbit.task.show --input '{"id":"<real-task-id>","model":"codex"}'
```

`~/.orbit/config.toml` has no `schema_version` and no version check that refuses a newer file. An older binary ignores a key it does not recognise and warns once (`unknown config key or table is ignored`), so a setting that needs a newer release has no effect until you upgrade and restart that binary. Files that do carry a version, such as `~/.orbit/hosts.toml`, are described in [Machine configuration](../config/02-machine.md#host-registry).

See [Check Orbit health](./RB-10-health-checks.md) for `orbit doctor` and dashboard-readiness semantics. If verification fails, stop writers and restore the backups before further recovery.

## Sections that moved

Each section below moved to a part of this runbook. These headings keep their old anchors.

### In-flight agent steps during a binary swap

Moved to [In-flight agent steps during a binary swap](RB-46-binary-swap-handover.md#in-flight-agent-steps-during-a-binary-swap).

### Reclaim old deployments and backups

Moved to [Reclaim old deployments and backups](RB-47-mirror-and-candidate-deploys.md#reclaim-old-deployments-and-backups).

### Upgrade admission: compatibility generations

Moved to [Upgrade admission: compatibility generations](RB-45-upgrade-refusal-and-recovery.md#upgrade-admission-compatibility-generations).

### The authority that protects a workspace

Moved to [The authority that protects a workspace](RB-45-upgrade-refusal-and-recovery.md#the-authority-that-protects-a-workspace).

### A build that is not the installed orbit

Moved to [A build that is not the installed orbit](RB-45-upgrade-refusal-and-recovery.md#a-build-that-is-not-the-installed-orbit).

### Lexical search migration

Moved to [Lexical search migration](RB-50-schema-migration-notes.md#lexical-search-migration).
