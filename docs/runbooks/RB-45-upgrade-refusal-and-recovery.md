---
id: RB-45-upgrade-refusal-and-recovery
type: runbook
summary: Resolve an `orbit update` that upgrade admission refused or that stopped part-way, finish it by re-running, or install an older release.
reader: "an operator whose `orbit update` or `orbit migrate` was refused or stopped part-way"
question: "why was my update refused or interrupted, and how do I finish or undo it?"
tags: [operations, upgrades, migrations]
paths: ["crates/orbit-cmd/src/update/**", "crates/orbit-core/src/app/update/**", "crates/orbit-common/src/fs/generation/**"]
related_features: [orbit-core]
related_artifacts: [ORB-10014, ORB-11280, ORB-11344, ORB-11695, ORB-11753, ORB-12013, ORB-12434, ORB-13631, ORB-14320, ORB-20262, ORB-20272, ORB-20980, ORB-24410, ORB-24411]
last_validated: 2026-11-14
created_date: 2026-12-10
---

# Resolve an Upgrade Refusal or an Interrupted Update

Resolve a refused or interrupted update or migration by addressing its refusal and re-running it, or install an older release. Check the installed binary's compatibility identity to start:

```sh
orbit update --contract
```

Contents:

- [Understand upgrade admission](#upgrade-admission-compatibility-generations)
- [Resume an interrupted update](#recovery-and-resumption)
- [Install an older release](#downgrades)

Choose the route that matches the problem:

| What happened | Where to go |
| --- | --- |
| Admission named an authority or the workspace has none | [Find the protecting authority](#the-authority-that-protects-a-workspace) or [adopt one](#adopt-a-workspace-that-recorded-no-authority). |
| A development or candidate build was refused | [Check the installed Orbit guard](#a-build-that-is-not-the-installed-orbit). |
| Live processes did not yield | [Resolve the quiesce wait](#a-migration-older-processes-cannot-keep-the-quiesce-wait). |
| An update stopped after replacing the binary | [Resume convergence](#recovery-and-resumption). |
| You need an older release | [Check downgrade admission](#downgrades). |

For the ordinary upgrade procedure, including backup and verification, see [Upgrade Orbit Safely](./RB-20-upgrades.md).

## Upgrade admission: compatibility generations

Every participating Orbit process — a one-shot command, `orbit mcp serve` (stdio,
the TCP listener, the local part of a federated mux, destination-side SSH servers),
the dashboard, a clock tick, and every pipeline worker — joins its **generation
authority** before runtime bootstrap and holds that membership until it exits.
Admission follows `compatibility-generation-v2`: it asks whether the binaries'
*state versions* are compatible, not whether their executables are identical.

Each binary is compiled with a **compatibility identity**, reported by the command above. It contains:

- the store schema, task registry and workspace layout ledgers, each as the newest
  version the binary migrates to plus two floors — the newest migration an older binary cannot
  keep **writing** through, and the newest one it cannot **read** (see
  [Run an older binary against a newer workspace](RB-49-older-binary-newer-workspace.md#run-an-older-binary-against-a-newer-workspace)
  for how migrations are classified);
- every feature schema (automation, review, local pull) at its frozen final version,
  plus its newest **breaking** migration. A feature migration is declared additive,
  data-only (a one-time rewrite of existing rows into a shape older binaries already
  read and write, with no table or column change) or breaking; see
  [Feature schemas](RB-49-older-binary-newer-workspace.md#feature-schemas).

The authority records the envelope of every identity admitted since it last had no
participant in `.generation-compat.json`, and each live process registers a
record — pid, role, access, digest, identity and start time — under
`.generation-participants/`, once however many stores and checkouts it opens. The next joiner replaces that envelope when it can
take `.generation.lock` exclusively, which happens only after every previous
holder has exited.

An exited process does not stay in the envelope, and it does
not make a process that is still running yield. A newcomer is admitted beside
the live processes when:

- every live reader can read what the newcomer migrates to, and it can read theirs;
- the oldest live writer keeps writing correctly through the newcomer's migrations;
- when the newcomer writes, it keeps writing correctly through theirs;
- for each feature schema, no breaking migration lies between the live versions and
  the newcomer's.

So a new build with the **same schema, layout and feature schemas** runs task, clock,
`migrate` and `workspace sync` commands while older `mcp serve`, dashboard and drain
processes stay up. A build that adds only **additive** migrations migrates the store
while they are live, and the older processes keep reading *and writing* it.

The same holds for a build whose newer feature migrations are all additive or data-only: it
applies them beside an older drain instead of waiting for it. Builds from before
feature migrations declared compatibility compare feature versions exactly, so such a
build stays refused beside a newer feature schema. Distinct executables share the
authority; identical copies trivially do.

### The authority that protects a workspace

The generation authority is chosen from `--root`, `ORBIT_ROOT` or the home directory
(`~/.orbit`), while the workspace `.orbit` is discovered from the working directory.
An explicit root resolves the way the runtime opens it: a directory whose `.orbit/` is
an initialized workspace (`--root <checkout>`, or `--root ..` from inside `.orbit/`)
joins that `.orbit/` authority, not the directory itself.

An explicit root that is a git working tree but neither an Orbit root nor the parent of one is refused before
anything is written there, naming the `<checkout>/.orbit` to pass instead; any other
uninitialized directory stays its own authority so `orbit init --root <new>` can create
it.

The authority and discovered workspace can still disagree. A process with a fresh home, run from an uninitialized directory
inside a live checkout, joins an empty authority but discovers that checkout. So can a
process whose `--root` names the workspace data directory itself, or one whose home
merely registered the same checkout.

The workspace layout is the one part of a compatibility identity that belongs to the workspace, so a pending layout migration is
admitted only under the authority whose participants use the workspace:

#### How the workspace records its authority

A workspace records that authority's canonical path in
  `.orbit/state/generation-authority.json`. Only two things write it: the first open of
  a workspace that no layout-versioned Orbit has stamped records its creator, and
  `orbit migrate --adopt-authority` records the authority it runs under. An open never
  records anything otherwise.

Neither does a registered open, the data directory used as
  its own explicit root, or an open of a current layout. Each of those is just as true
  of an unrelated authority. A record is never replaced.

#### A different authority

A pending layout migration under any other authority is refused before bootstrap
  writes anything to the workspace. The refusal reads `upgrade admission refused:
  workspace '<path>' has a pending layout upgrade (vN to vM) but its clients are
  protected by generation authority '<A>', not this process's '<B>'`.

#### No recorded authority

A previously stamped workspace that recorded nothing refuses every pending layout
  migration, from every authority including its own, with `it has recorded no generation
  authority`. This applies, for example, to a workspace last opened by an older binary,
  or to a data directory used as its own `--root`. Adopt it as described below. An
  unreadable or malformed record also refuses, and Orbit never rewrites it.

#### Other authorities that used the workspace

Writing opens also list their authorities in `.orbit/state/generation-authorities.json`.
  A pending migration under the recorded authority, and the first write-capable open of
  a never-stamped workspace, hold admission on other served authorities in the ledger.
  The workspace data directory itself is also fenced if it has served as an authority,
  even without a ledger entry, such as when a live client uses `--root <workspace>/.orbit`.
  Admission is refused, naming that authority, while one of that
  authority's long-lived clients is live (`which has also used this workspace, still has
  clients this process's authority cannot protect`). Short-lived commands are waited
  for. Stop the named authority's clients that use the workspace and re-run; this
  authority cannot wait for them. On a never-stamped first open, the refusal occurs
  before the authority record or layout marker is written. Once those clients quiesce,
  retrying can record the opening authority and upgrade the layout; adoption is not
  needed for that first open.

#### When the guard applies

The guard applies only when a layout migration is pending. Opening a current
  workspace, or joining read-only beside a foreign generation, never consults the record.
  Registered followers, managed children (which use the dispatching host's registry
  authority) and a fresh explicit-root data directory record or match their own authority
  and keep working.

A host read that selects no registered checkout, such as `orbit workspace list` or
  `orbit workspace show` outside any workspace, neither checks nor upgrades a workspace
  layout. An old layout stamp in `~/.orbit` does not refuse it, and needs no adoption.

To recover from a refusal that names a recorded authority, run the command under that
authority: the same home directory, `--root` or `ORBIT_ROOT`. Admission there waits for
incompatible clients to quiesce, as described below.

Do not delete the record, the ledger, the layout marker or admission files, and do not point a scratch home at a live
checkout. For a workspace with a recorded authority, retrying from a fresh home does not
help: releasing the other authority's clients does not authorize a process that does not
protect the workspace.

#### Adopt a workspace that recorded no authority

When the refusal says the workspace `has recorded no generation authority`, Orbit
cannot tell which authority's clients use it. Adopt it explicitly:

1. Stop every Orbit process that uses the workspace, under every home directory,
   `--root` and `ORBIT_ROOT`: `mcp serve` sessions, the dashboard, drains and clock
   ticks. Adoption refuses rather than restarting any of them.
2. `PATH` must name the authority the command runs under, and that authority must have
   registered the checkout or be the workspace data directory itself. Under the authority
   those clients use, run:

   ```sh
   orbit migrate --adopt-authority ~/.orbit        # home authority, from the checkout
   orbit --root /srv/orbit migrate --adopt-authority /srv/orbit   # explicit-root data directory
   ```

3. Re-run the refused command, or `orbit migrate --confirm`. The migration is then
   admitted under the recorded authority, and still waits for its incompatible clients.

Adoption holds admission exclusively on its own authority, on every authority in the
workspace's ledger, and on the data directory when it has served as an authority. It
writes the record only while none of their long-lived clients is live, and it refuses
by naming the participant otherwise. It is refused, and changes nothing, when:

- `PATH` names a different authority from the one the command runs under;
- that authority neither registered the checkout nor is its data directory;
- any authority it fences has a live long-lived client;
- the workspace already records another authority, or its record or ledger is unreadable
  or malformed; or
- another authority opens the workspace while the adoption is fencing.

Re-running an adoption that already landed, for example after a lost reply, reports
`recorded: false` and changes nothing. The record carries `recorded_by`: the method
(`created` or `adopted`), the evidence, time, PID, executable and layout version. It is
the audit trail of who claimed the workspace.

Binaries from before the ledger leave no entry in it, so adoption cannot fence an
authority that only such binaries have used. Step 1 covers them: stop them yourself
before adopting. Adoption never makes an unverifiable claim true. It only records a
claim that the authority's registration and a fenced, quiescent moment support.

### A build that is not the installed orbit

Admission protects only processes that are live, and a short-lived CLI command rarely
is. A development, candidate or QA build run under the operator's home opens the same
global store, and from a run worktree the same primary workspace `.orbit`, as the
installed binary. With nobody live it could apply a breaking migration, and every later
installed command on the host would be refused as "behind" although no deploy was missed.

So before a process that is not the installed executable applies a workspace layout or
store schema migration that older writers cannot keep, it first inspects the store with a
read-only schema probe, and only then asks the installed `orbit` in the
managed install directory (`$ORBIT_INSTALL_DIR`, default `~/.orbit/bin`) for its
compatibility through `orbit update --contract --json`. When the installed binary would lose
the state, the build refuses before writing anything:

```text
error: execution failed: upgrade admission refused: '<checkout>/target/debug/orbit' is not
the installed orbit '~/.orbit/bin/orbit' and would migrate the workspace layout at
'<primary>/.orbit' from v4 past v5, which the installed orbit cannot keep using: it supports
workspace layout v4. Nothing was changed. Run development and QA builds under a disposable
home with their own workspace, or install this build first with
`orbit update --local-candidate` so the installed orbit applies the migration
```

That migration verdict comes only after the store inspection, and the inspection can
refuse first: when `orbit.db` exists under the authority root but the read-only schema probe
fails, the open is refused before the installed binary is asked to report its compatibility,
and independently of whether any breaking migration is pending. Nothing is changed either way.
A lock another process still holds refuses with a `cannot read store schema` error naming the
database and the installed binary — wait for that process to finish (or stop it) and re-run.
An unreadable or damaged store refuses the same way — keep the main file and any `-wal` and
`-shm` sidecars together and run `orbit doctor --deep` to recover it (see
[Recover a Corrupted Database](./RB-06-database-recovery.md)) before re-running. Either
refusal stops before any migration, so clearing it never migrates the store past the
installed binary.

- Additive migrations and a fresh workspace or store (version 0) are never refused, and
  neither is the installed executable itself, however it is reached.
- When an `orbit` exists in the managed install directory but does not report its compatibility in time,
  no migration is refused and the open logs a warning instead. A store the probe cannot read
  still refuses before that check, as above.
- With no `orbit` there (as on a Homebrew, npm or `cargo install` host, or in a disposable QA home),
  nothing is refused and this guard logs no compatibility warning because there is no executable to query.
- Run QA builds against their own home and workspace
  ([Manual QA from a managed lane](../development/qa.md#manual-qa-from-a-managed-lane)), or
  deploy the build ([Deploy a locally built candidate](RB-47-mirror-and-candidate-deploys.md#deploy-a-locally-built-candidate-pinned-to-a-source-commit)),
  after which the installed binary applies the migration.

Each layout advance also records the executable that applied it in
`.orbit/state/layout.writer`, so an older binary refused by that layout names it (see
[Breaking-newer, or unclassified](RB-49-older-binary-newer-workspace.md#breaking-newer-or-unclassified-still-refused)).

### A migration older processes cannot keep: the quiesce wait

A newer **writing** command whose migrations the live processes cannot keep (a
read-compatible or breaking migration beyond them) does not fail at once:

1. It records a **pending generation switch** in `.generation-pending.json` naming
   itself, its target identity and a deadline, and waits — `ORBIT_UPGRADE_QUIESCE_SECS`
   seconds, default 120.
2. While the switch is pending, no new regular join of the old generation is admitted;
   each is refused with `a generation switch is pending: pid N (role) is waiting until
   <deadline> to migrate to <identity>`. A regular join of the switch's own target
   identity waits behind it instead and joins the generation it pinned once the switch
   resolves. Destructive global init (`orbit init --force` and
   `orbit init --wipe-all --confirm`) skips the regular join and acquires exclusive
   maintenance locks even on the matching executable: while a pending switch is
   published, both forms refuse immediately with `a generation switch is pending
   (pid N is waiting to migrate to <identity>)`, leaving the installation and stores
   unchanged. Wait for the switch to finish or quiesce the existing Orbit processes
   through their owning clients, then retry; do not delete admission files.
3. Live processes yield at their next safe point:
   - `orbit mcp serve` finishes its in-flight requests and exits (stdio closes; the
     client reconnects against the new generation);
   - the dashboard drains its connections and exits;
   - a pipeline worker completes its current top-level step, checkpoints it, records
     its run **`interrupted`** with error code `upgrade_quiesce` — not failed — and
     exits. Once the generation settles, the clock tick sweep resumes it
     automatically at most once from that checkpoint (`orbit job resume <run_id>`
     remains available for manual continuation).

The clock looks back 30 minutes for runs the current upgrade interrupted. If the configured
quiesce wait (`ORBIT_UPGRADE_QUIESCE_SECS`) plus one minute is longer, it uses that window instead. It skips a run
     interrupted by an earlier upgrade, a drain whose window has elapsed or whose
     admissions were stopped, and a run
     superseded by a newer run of the same drain or routine. Each resume and skip
     is recorded once as a `pipeline.run.upgrade_resume` audit event with its
     reason, and a run with a recorded decision is not reconsidered.

A claimed leaf on a follower is the exception: generic resume refuses it, so recover its claim on the owner and let a
     drain re-admit it. A drain coordinator yields between admission passes and admits
     no new leaves meanwhile; its already running leaves yield at their own step boundaries.

Once every participant is gone the switch takes the authority, records its own
identity, and runs.

If the bound expires first, the command is refused and names every blocker:

```text
upgrade admission refused: a breaking migration is waiting (store schema: a live writer at
version 32 predates migration v33, which older writers do not keep), and these Orbit
processes did not yield within 120s: pid 41822 (drain, started 2026-09-27T21:33:02Z),
pid 40211 (mcp serve, started 2026-09-27T20:01:15Z), and any processes that did not
register (executable-generation-v1 binaries, or sandboxed children that cannot write the
Orbit root); leave the installation and stores unchanged. …
```

Quiesce those through their owners (or let long steps finish) and retry. An **older**
binary never displaces newer processes: it is refused as incompatible, and a
read-only command whose readers would break is refused the same way.

## Recovery and resumption

Re-running the update is the resume. At the installed version it skips the replacement and
re-runs the same idempotent convergence steps, so a run that failed at `migrate --confirm`,
`workspace sync`, or `clock repair` is finished by running it again — or by running that one
command directly and reading its diagnostics.

A bare `orbit update` resolves the newest published
release, so it resumes only when that release is the installed one. The recovery output for a
published release names the exact command instead: `orbit update --version <installed>`, plus
`--allow-downgrade` when the run replaced a newer binary with an older one.

`clock repair` fails when the unit manager
refuses to reload the rewritten unit; it names the `launchctl`/`systemctl` command to run. When `--root` or `ORBIT_ROOT` selected the workspace, recovery output
includes that root explicitly, so retrying from a different checkout does not silently switch the
workspace being repaired.

A re-run at the installed version hands a live process that already runs the installed
executable digest and compatibility identity over in place, so finishing convergence after a
standalone `orbit migrate --confirm` needs no session shutdown when every live client is that
build and understands the in-place refresh (sessions started by a build that predates it keep
holding, and the re-run refuses after `ORBIT_UPGRADE_QUIESCE_SECS`).

A re-run still refuses, naming them, while other long-lived processes or unregistered holders are live: stop those
and retry. When `migrate --confirm` fails because the update could not fence another
authority that has used the workspace, its detail names that authority and its live
clients; stop them and re-run the update. Do not delete admission files, records or
markers to get past a refusal.

The outgoing executable stays at `<orbit>.previous`. Restoring it is safe when the state it
must open is newer only by additive migrations — it keeps reading and writing — or by
read-compatible ones — it serves reads and refuses writes — and refused when a breaking
migration separates the two. See
[Run an older binary against a newer workspace](RB-49-older-binary-newer-workspace.md#run-an-older-binary-against-a-newer-workspace).
`orbit gc deployments` never removes it; see
[Reclaim old deployments and backups](RB-47-mirror-and-candidate-deploys.md#reclaim-old-deployments-and-backups).

Without a root override, `orbit update` converges **the workspace you run it from**. `ORBIT_ROOT`
selects an environment-only override, while an explicit `--root` takes precedence over it. Run
the update (or `orbit migrate --confirm` and `orbit workspace sync`) for each other registered
workspace after upgrading, and restart long-lived Orbit services and pipeline workers so newly
dispatched agents inherit the replacement build.

## Downgrades

A release older than the **currently installed** binary — re-read under the update lock, not
the version the running process started with — is refused unless `--allow-downgrade` is passed.

Even then, the staged older binary must be able to open this workspace's state — `orbit update`
runs its `migrate --dry-run --json` *before* replacing anything and requires an
explicit up-to-date report with matching current/supported layout and schema versions.
Missing reports and forward-compatible success (newer state the older binary could still
open) both refuse replacement.

`orbit update` installs only releases after 0.62.0, because the signed checksum list of an older
release does not name its version. To install 0.62.0 or older, run the installer from an Orbit
checkout:

```sh
ORBIT_VERSION=0.62.0 sh install.sh
```

`install.sh` does not check whether that release can open your workspace state. Restore a
compatible backup first.
