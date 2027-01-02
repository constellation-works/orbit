---
title: Maintain and remove workspaces
description: "Inspect a workspace, sync shipped defaults after an upgrade, apply migrations, inspect and compact owner admission receipt storage, rename a workspace, rebind a moved checkout or Git remote, and remove or tear down a workspace."
reader: "an operator who maintains registered Orbit workspaces"
question: "how do I keep a workspace current, move or rename it, and remove it?"
---

Keep a registered workspace current as Orbit and your repository change. Check
its binding, pick up new defaults after an upgrade, relocate a checkout or
follow a moved Git remote, and retire it when you are done.

## Inspect bindings and ship mode

```bash
orbit workspace show     # this checkout
orbit workspace list     # registered workspaces; --all adds replica checkouts
```

`show` prints the workspace name and `ws_*` ID, the checkout path, its role
(`owner` or `replica`), its ship mode (`pr` or `local`) and the base branch.

### Change the ship mode

A workspace delivers a finished task by opening a pull request (`pr`) or by
merging into the local base branch (`local`).

```bash
orbit workspace ship-mode          # print the current mode
orbit workspace ship-mode local    # change it
orbit --workspace my-project workspace ship-mode pr
```

Changing the mode reports the previous one and touches no configuration file.

### Reassert a checkout's role

In a [multi-machine setup](/how-to/distributed-drain/), one checkout is the
`owner` and the others are `replica` checkouts.

```bash
orbit workspace role my-project owner
orbit workspace role my-project replica --owner hm_abcdef0123456789
```

A replica requires `--owner` with the owner's machine ID. An owner rejects
it. Orbit validates the declaration before it saves.

## Synchronize shipped defaults

A new Orbit release can ship updated [routines](/concepts/scheduling/#routine),
executors, policies and prompt templates. After you [upgrade](/getting-started/install/#stay-current), run
sync once on each host:

```bash
orbit workspace sync --all
```

Sync brings every workspace registered on this host, replicas included, up to
the installed binary's defaults. It keeps managed files you have edited and
reports them as preserved. `--all` works from any directory and cannot be
combined with `--workspace`.

Without `--all`, `orbit workspace sync` syncs the current checkout only. To sync
another registered workspace from any directory, use
`orbit --workspace <name> workspace sync`; it refuses a checkout whose Orbit data
directory is missing or not initialized. Neither form checks for live runs. It
rewrites the workspace even while a drain or run is executing its managed
definitions, so run it only once the workspace is idle.

To see what would change without writing anything:

```bash
orbit workspace sync --check          # exit 3 when changes are pending
orbit workspace sync --check --all
```

With `--all`, the output has one line per workspace:

| Status | Meaning |
|---|---|
| `synced` | Changes were applied; the line lists them. |
| `pending` | With `--check` only: a sync would apply changes. |
| `already current` | Nothing to apply. |
| `skipped` | Left untouched, with the reason: a missing checkout or `.orbit/` directory, a path that is not a Git checkout, a data root shared with an earlier workspace that synced, or a live drain or run. |
| `failed` | Sync raised an error; the line carries it. |

One failure does not stop the rest. The command exits 1 if any workspace
failed, and 3 under `--check` when changes are pending and none failed.
`--json` prints the same records under `workspaces`, with a `summary` of
counts.

### If a workspace is skipped for a live run

`orbit workspace sync --all` does not rewrite a workspace while a drain or run
is using it, and no flag overrides that. When the drain or run ends, run
`orbit workspace sync --all` again. `--check` only reads, so it never skips
for a live run. Single-checkout `orbit workspace sync` does not skip: see the
warning under [Synchronize shipped defaults](#synchronize-shipped-defaults).

### If `.orbit/` files are tracked by Git

Sync maintains an `.orbit/` block in the repository's `.gitignore`, but it
never runs `git` for you. If `orbit doctor` reports tracked `.orbit/` files,
run `git rm -r --cached .orbit`.

`orbit doctor` also raises a `workspace-convergence` warning that names any
workspace behind the installed binary's defaults.

## Inspect and apply migrations

Orbit versions two things: the SQLite store schema and the workspace layout
in `.orbit/`. A command that writes to the workspace applies its pending
migrations when it opens the workspace, so you rarely run them yourself.

A report does not apply them. `orbit config show`, for example, opens the
workspace without changing it. When a migration is pending, the report leaves
it unapplied and prints this warning on stderr:

```text
warning: a host store migration is pending and this report left it unapplied; run `orbit migrate --confirm` to apply it
```

The subject names the pending migration: `workspace layout`, `task registry`
or `host store`. To see the full list and apply it:

```bash
orbit migrate              # list pending migrations; nonzero exit if any
orbit migrate --confirm    # apply them
```

```text
COMPONENT         CURRENT  SUPPORTED
workspace layout  13       13
store schema      120      120

workspace: /path/to/repo/.orbit (orbit 0.62.0)

Workspace is up to date.
```

### If a newer Orbit migrated the workspace

When every newer migration is additive, an older binary keeps reading and
writing the workspace as usual. When no newer migration is breaking but at
least one is read-compatible, an older binary gets a read-only open for the
store schema only: read commands work and writes are refused. When the newer
read-compatible migration is a workspace layout migration, the older binary
is refused because the layout cannot be held read-only. For a breaking or
unclassified migration, commands refuse to open the workspace. Upgrade Orbit
to write or open it.

### Adopt a workspace that recorded no authority

A workspace records the home directory or `--root` its clients run under,
and layout migrations run only under that authority. A previously stamped
workspace last opened by an older Orbit, or a data directory used as its own
`--root`, may have recorded none. Every pending layout migration in that case refuses with
`it has recorded no generation authority`.

On the first write-capable open of a never-stamped workspace, Orbit instead
tries to record the opening authority and upgrade the layout. It first fences
other served authorities, including the workspace data directory itself if it
has served as an authority, even when it has no ledger entry. For example, a
live client using `--root <workspace>/.orbit` can cause a refusal saying its
authority `has also used this workspace`. The refusal leaves the authority
record and layout marker unwritten. Stop the named authority's clients that
use the workspace and retry; the first open can then record its authority and
proceed without adoption.

Stop every Orbit process that uses the workspace: MCP sessions, the
dashboard, drains and the clock. Then name the authority those clients use:

```bash
orbit migrate --adopt-authority ~/.orbit
orbit --root /srv/orbit migrate --adopt-authority /srv/orbit   # a data directory used as its own root
```

Adoption refuses, and changes nothing, while a long-lived client of the
workspace is still running or when the workspace already records a different
authority. Afterwards, `orbit migrate --confirm` applies the pending
migration.

### Repair historical crew attribution

Analytics that group by [crew](/concepts/agents/#crews) read the crew stored on
each task. Tasks
admitted before Orbit recorded the crew their delivery selected carry a
stale or missing value. Repair them once, on the owner's checkout, after
upgrading:

```bash
orbit migrate --backfill-task-crews
orbit migrate --backfill-task-crews --workspace my-project
```

The command applies pending migrations first and has no preview. For each
task, it copies the crew from the task's latest delivery: the latest local
run, or a newer settlement from a pull drain. It leaves a task alone when:

- it has no delivery to copy from;
- its latest local run was cancelled before implementing, and no settlement
  is newer;
- its stored crew already matches;
- you assigned its crew explicitly after the delivery ran;
- its next assignment was redrawn after the delivery ran, and it still has the
  crew name and assignment source that redraw chose.

```text
task crew backfill in workspace ws_0123456789abcdef: 2 changed of 9 tasks with a delivery crew selection
  ABC-1: (none) -> night-shift
  ABC-2: day-crew -> night-shift
```

`--json` carries the same report under `task_crew_backfill`. Each change
appends a `crew_assigned` entry to the task's history; there is no other
undo. Running it again changes nothing. Deliveries recorded only on another
host are not repaired from here.

To see what a task records before you run it, use `orbit task show <id>`
(the `Execution Crew` row) and `orbit run history --task <id>`.

The backfill flags cannot be combined with each other or with `--dry-run`.

### Record landed line counts

`orbit migrate --backfill-diff-stats` is a separate repair: it records landed
line counts for done tasks, up to `--limit` per run.

### Repair historical dispatch effort

Agent scorecards group work by model and reasoning effort. Invocations that
finished before Orbit recorded the effort show as `@ effort unknown`.
Recover it from each invocation's audited launch command:

```bash
orbit migrate --backfill-dispatch-effort --workspace my-project
```

Run it on each host, against that host's own store, after upgrading. It
applies pending migrations first, and running it again changes nothing. The
report counts what it recorded, by effort, and what it left unknown.

An invocation stays `effort unknown` when no launch matches it or its
matching launches disagree. Effort is never guessed from crew
configuration; only a unit dispatched under an explicit `<crew>@<effort>`
label shows that effort. A launch with no effort flag is recorded as the
provider default.

### Send a follower's effort to the owner

Runs that another machine executed for a [pull drain](/how-to/distributed-drain/)
are not in the owner's store. On each follower, after
`--backfill-dispatch-effort` there, send them to the owner:

```bash
orbit migrate --backfill-claimed-effort --workspace my-project
```

The owner records an effort only for claims that follower ran and never
replaces one it already holds.

## Maintain owner admission receipt storage

In a [distributed drain](/how-to/distributed-drain/) setup, the owner keeps a
receipt for every admission request a follower makes, so a repeated request
replays its original outcome instead of admitting work twice. Full receipts
carry the whole request and outcome, so on a long-lived owner they are the
part of the store that keeps growing. Inspect them, and compact the ones
that no longer need to stay full, with one operator command:

```bash
orbit doctor admission-receipts            # inspect; change nothing
orbit doctor admission-receipts --compact  # replace eligible receipts with tombstones
orbit doctor admission-receipts --json
```

Run it on the owner's checkout. A replica checkout is refused: admission
receipts live only on the owner. Inspection is read-only and never recovers
an interrupted task commit, so it is refused while a pending commit still
waits to be recovered; run the command that recovers it, then inspect again.

The report leads with how many receipts the invocation compacted (0 without
`--compact`), then counts and logical payload bytes for three separately
accounted categories: full admission receipts, permanent tombstones, and
claim-mutation receipts. The byte counts are the receipts' payloads only.
They exclude row keys, indexes, free pages and the WAL, so they track how
much full receipt content the store holds, not the disk usage of the store
file. Inspect first; compact when the full-receipt count or bytes are the
growth you are chasing, not as part of routine upgrades.

### What compaction keeps protected

`--compact` replaces each eligible full receipt with a permanent tombstone
that keeps the receipt's machine, request ID and input digest. No identity
is deleted, and a tombstone never expires. A replay of a compacted request
still matches its original input: the same request answers as expired and
admits no new claim, changed input is refused as a mismatch, and a receipt
lookup reports the outcome as expired with no replacement permitted.
Running `--compact` again compacts nothing new.

Eligible receipts are idle ones, whose request admitted nothing, and
receipts whose claim has settled. Everything else stays full:

- a receipt for an unsettled claim — claimed, running, handed off, or
  waiting on a repair — replays its live outcome unchanged;
- a receipt for a failed or revoked claim whose preserved candidate kept a
  pull request, because its original ship contract is still the authority
  that lets that pull request settle externally after a later merge;
- a receipt whose claim state cannot be read: a missing claim row is not
  proof of settlement, so the receipt is left alone.

Malformed claim state fails the whole compaction before anything is
written. Compaction and admission share one boundary, so a receipt cannot
compact underneath an admission that is deciding on it.

### Claim-mutation receipts are accounted separately

The claim-mutation line in the report counts a different receipt family:
the stored outcomes of claim mutations, such as settling or failing a
claim. Admission receipt maintenance never prunes them, whatever
`--compact` does to admission receipts. They are pruned on their own
schedule instead: when a mutation settles a claim, the settled claims'
mutation receipts from more than seven days earlier are deleted, and a
pruning failure is logged and retried at the next settlement rather than
undoing the mutation. Once settled, a claim refuses every later mutation
but an operator recovery of a failed claim, and the retained claim row —
not its mutation receipts — is what keeps an old mutation ID from acting
again.

## Rebind a moved checkout

When you move an existing repository checkout to a new directory on this
machine, rebind the workspace to point Orbit's host-local registration to
the new location.

This command updates only the local checkout binding on the current host. It
never moves files on disk, modifies Git configuration or remote URLs on your
forge, or changes another host. To update the registered repository URL after a
forge rename or transfer, use [Rebind a moved source Git remote](#rebind-a-moved-source-git-remote).

### Prerequisites

Before rebinding, ensure the checkout and host meet these requirements:

- **Move files yourself.** Relocating the checkout directory on disk is an
  operator action. Move the directory only after completing the other
  prerequisites.
- **Stop activity.** Stop workspace runs and release any active task claims or
  path reservations.
- **Remove managed worktrees.** Finish work in any retained Orbit-managed
  worktrees under `.orbit/state/worktrees/` and remove them before moving the
  primary checkout.
- **Matching Git origin and identity.** The moved directory must be a primary
  Git checkout whose `origin` remote matches the registered source remote. It
  must retain its checkout-local `.orbit/` identity directory (not a symlink
  or an external data root) matching the registered workspace.
- **Existing host store.** The rebind operation requires an existing host store
  (`~/.orbit/orbit.db`) outside the moved directory. `orbit init` and
  `orbit workspace init` both create it; if the store was removed or the
  checkout was initialized by an older Orbit version, run a runtime command
  such as `orbit tool run orbit.task.list --input '{}'` first to initialize it.
- **Old directory removed.** The old checkout path must no longer exist.

### Rebind walkthrough

Always supply `--workspace` with the registered workspace name or ID, because
Orbit cannot resolve the workspace from the moved path before rebinding.

```bash
# 1. Stop active runs and move the repository directory.
mv /path/to/old-repo /path/to/new-repo

# 2. Validate without changing the registry.
orbit --workspace my-project workspace rebind --path /path/to/new-repo --dry-run

# 3. Apply the new checkout binding.
orbit --workspace my-project workspace rebind --path /path/to/new-repo

# 4. Verify the registered checkout path.
orbit --workspace my-project workspace show
```

Passing `--dry-run --json` outputs the `old` and `new` `repo_root` and
`orbit_dir` paths and reports whether the binding would succeed. Preview leaves
the checkout's binding in the workspace registry and task store, the pending
rebind record and the audit log unchanged; normal generation admission and
registry lock bookkeeping can still write when the store exists. A missing host
store is refused earlier, before generation admission, and writes nothing.

### Refusals and recovery

Orbit validates preconditions before writing changes and refuses the rebind if:

- `--workspace` is omitted;
- the host store (`orbit.db`) is missing (refused before generation admission,
  even under `--dry-run`, and writes nothing);
- the target is not a primary Git checkout root or its `origin` remote does not
  match the registered source remote;
- the target lacks a local `.orbit/` directory, uses a symlink for `.orbit/`,
  or its `.orbit/` identity does not match the registered workspace;
- the old checkout directory still exists;
- retained Orbit-managed worktrees remain registered in Git or on disk;
- live runs, active task claims, or path reservations remain unsettled; or
- the checkout uses an external Orbit data root instead of a checkout-local
  `.orbit/` directory.

If a rebind is interrupted before completing, Orbit refuses runtime operations
on the workspace until recovery finishes. Repeat the exact same command to
complete the rebind safely:

```bash
orbit --workspace my-project workspace rebind --path /path/to/new-repo
```

## Rebind a moved source Git remote

When you transfer or rename the repository on your forge, update the source
identity Orbit registered, so pull request delivery and task publication
keep working. Orbit accepts a portable Git URL: no credentials, local paths
or remote aliases. To update local paths after relocating a checkout on disk,
see [Rebind a moved checkout](#rebind-a-moved-checkout) above.

:::caution[Remove a publication binding first]
If the workspace uses [task publication](/how-to/task-publication/), a
publication binding refuses repository-identity changes, including under
`--dry-run`. Repeating the currently registered, equivalent source is allowed
and can reconcile a stale pairing. For a changed source, save the output of
`orbit workspace publication show --json`, then run
`orbit workspace publication remove --confirm`. After the source rebind and
Git-origin update, restore publication with the reviewed remote, a new
publication ID and a branch absent from that publication repository:

```bash
orbit workspace publication bind \
  --remote "<reviewed-publication-remote>" \
  --publication-id "<new-publication-id>" \
  --branch "<unused-publication-branch>"
orbit workspace publication show --json
```

`bind` creates the missing binding; `rebind` requires an existing binding and
replaces its lineage. Orbit never rewrites old snapshots.
:::

```bash
# 1. Save the current remote in case you need to roll back.
orbit workspace source-remote show --json

# 2. Validate without changing the registry.
orbit workspace source-remote rebind --remote git@github.com:example/new-repo.git --dry-run --json

# 3. Apply.
orbit workspace source-remote rebind --remote git@github.com:example/new-repo.git

# 4. Orbit does not touch your Git configuration. Update origin yourself, then verify.
git remote set-url origin git@github.com:example/new-repo.git
orbit workspace source-remote show
```

To roll back, run the same source-remote command with the URL you saved in
step 1, then restore the checkout's `origin`. If you already recreated
publication on the new source, remove that new binding first: rolling back is
a changed source identity and is refused, including under `--dry-run`, while
that binding exists. Only after the old source identity is back, recreate the
captured publication binding if publication was configured before. Source
rebinding never changes a publication binding automatically.

```bash
# Replace this placeholder with the source URL saved in step 1.
saved_old_url='<saved-old-url>'

# Only if publication was recreated on the new source.
orbit workspace publication remove --confirm
orbit workspace source-remote rebind --remote "$saved_old_url"
git remote set-url origin "$saved_old_url"
orbit workspace source-remote show
```

If publication was configured before, recreate it from the captured settings
only after the old source identity is back, with `publication bind` using the
reviewed remote, a new publication ID and an unused branch.

## Remove or tear down a workspace

| | `orbit workspace remove <workspace>` | `orbit workspace teardown <workspace> --confirm` |
|---|---|---|
| Registration | Removed | Removed |
| `.orbit/` in the checkout | Kept | Deleted |
| Tasks in `~/.orbit/tasks/` | Kept | Deleted |
| Orbit's skill links in `.agents/skills/` and `.claude/skills/` | Kept | Deleted |
| Confirmation | None; acts immediately | Requires `--confirm` |

`<workspace>` is a name, a `ws_*` ID or an absolute checkout path.

### Deregister with remove

Use `remove` to unregister a checkout and keep its task history and settings.
It acts immediately and asks for no confirmation.

```bash
orbit workspace remove my-project
```

If the task-store partition exists, the command prints its path, even when it
is empty. Any task IDs in the store stay reserved. The command also retains the
checkout binding as evidence. To delete that data, run `teardown` before
`remove`. After `remove`, teardown refuses the name, ID and path until you
register the checkout again under its original workspace name. `remove` prints
`orbit workspace init --name <name>` for owner checkouts and
`orbit workspace init --role replica --name <name> --owner <owner-machine-id>`
for replica checkouts.

### Delete artifacts with teardown

`teardown --confirm` permanently deletes the checkout's `.orbit/` directory,
the workspace's tasks and Orbit's skill links. To keep the tasks,
[export them](/how-to/state-and-backup/#export-tasks-to-an-archive) before you
tear down.

```bash
orbit workspace teardown my-project             # print the plan; change nothing
orbit workspace teardown my-project --confirm   # delete
```

Without `--confirm`, teardown prints the workspace, repository root, `.orbit`
directory and task stores it would delete, then exits.

Teardown refuses when your current directory belongs to a different
registered checkout. It also refuses the global `~/.orbit/` directory. If it
is interrupted, run the same command again.

If `remove` already deregistered the workspace, teardown refuses its name, ID
or checkout path. When a task partition is still kept, the refusal names the
checkout and the route back: run `orbit workspace init --name <name>` in that
checkout, with the original workspace name the refusal prints, then run
teardown again. Pass `--name` even when it matches the checkout directory.
Nothing is deleted by the refusal.

### Reclaim a task partition after the checkout is gone

`orbit doctor --fix-orphan-task-stores --confirm` can reclaim an unclaimed
empty partition, even if the checkout's parent is empty, missing or unreadable.

For a populated partition, doctor reclaims it and deletes its bundles only when
the checkout is absent beneath a populated, readable immediate parent that
has no checkout entry. Restore any offline volume first. If the parent is
empty, missing or unreadable, or absence cannot otherwise be confirmed, doctor
reports the partition as unreachable and keeps it and its binding. Restore
access and run doctor again. If the checkout is genuinely gone but its parent
remains empty or missing, reclaim the partition manually.

If doctor cannot read the bundle inventory completely, it keeps the partition
and binding even when the checkout is confirmed gone. `remove` reports
`task bundle count unknown` for this case. Restore read access to the partition,
then run doctor again.

## Rename a workspace

Rename a workspace in place with `orbit workspace rename`. There is no need
to export tasks, register a second workspace, or tear down the old one.

```bash
orbit workspace rename old-name new-name
```

`<old-name>` accepts the current name, a retired name, or the `ws_*` ID.
The command is operator-only: agent sessions are refused.

What rename does:

- Keeps the stable workspace ID. The `ws_*` ID in the registry and in
  `.orbit/config.yaml` never changes, and no task record, comment, event,
  artifact, or history row is rewritten.
- Retires the old name permanently. Selectors that use the old name
  (`--workspace <old>`, `ORBIT_WORKSPACE=<old>`, positional workspace
  arguments, and MCP workspace resolution) keep resolving to the renamed
  workspace and report a forwarding warning naming the old name, the new
  name, and the ID.
- Updates name-keyed metadata so routine discovery, status, toggles, and
  attention items keep working under the new name. Publication bindings stay
  valid because they key on the workspace ID, and replica checkouts pick up
  the new name with its retired names from owner discovery.

Renaming `boson` (`ws_boson`) to `limbus` leaves the ID as `ws_boson`:
user-facing names show `limbus` while surfaces that print raw IDs (task
output, `--json`, and dashboard `?workspace=` URLs) keep showing
`ws_boson`. Running the command when the workspace already has the new name
reports that it is already named and changes nothing.

After renaming, point any drain, watch, dashboard link, or script that used
the old name at the new name; the retired name keeps working as a fallback
while you update them.
