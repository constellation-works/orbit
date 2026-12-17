# CLI command help details

## Contents

- [Workspace rebind details](#workspace-rebind-details)
- [Command details](#command-details)
- [orbit host](#orbit-host)
- [orbit update](#orbit-update)
- [orbit gc runs](#orbit-gc-runs)
- [orbit gc journal](#orbit-gc-journal)
- [orbit ps](#orbit-ps)
- [orbit agents rank](#orbit-agents-rank)
- [orbit agents vision-probe](#orbit-agents-vision-probe)
- [orbit mcp init](#orbit-mcp-init)
- [orbit mcp listen](#orbit-mcp-listen)
- [orbit consensus](#orbit-consensus)
- [orbit run concurrency](#orbit-run-concurrency)
- [orbit task settle-merged](#orbit-task-settle-merged)
- [orbit workspace readiness](#orbit-workspace-readiness)
- [orbit workspace source-remote](#orbit-workspace-source-remote)

## Workspace rebind details

Stop workspace runs and release claims before moving the directory. Remove retained
Orbit-managed worktrees first. This command never moves files, changes the source remote, or
changes another host. It requires the registered Git origin and .orbit identity, and an existing
host store (orbit.db). Before moving a newly initialized checkout, run a runtime command such as
`orbit tool run orbit.task.list --input '{}'` to initialize the host store.

A missing store is refused before generation admission, with or without --dry-run, and writes
nothing. `--dry-run` leaves the checkout's binding in the workspace registry and task store, the
pending rebind record and the audit log unchanged; generation admission and registry lock
bookkeeping can still write. Keep the host store outside the moved directory. Repeat the same
command to finish an interrupted rebind.

## Command details

### `orbit host`

Federated MCP, pull drains and replica worktree GC route to the hosts registered here. Each
entry stores the host's name, SSH target, machine_id and task prefix, read from the host itself
when it is added. Reachability, version, pull protocol and workspaces are read live from each
host whenever a command asks. Use offline and online to acknowledge planned downtime while
keeping the host registered.

### `orbit update`

--local-candidate installs an executable built from source instead of a release. It is
identified by its SHA-256 and an operator-attested full source commit, never treated as a signed
release, and replaces an installation at an equal version when its bytes differ.

Describe the build once with --write-candidate-manifest, then run the update through the
candidate itself with an explicit --install-target, so an installed binary that predates this
option is still upgraded through generation admission. Re-running the same candidate converges a
run that did not finish.

### `orbit gc runs`

Without --confirm this only reports. Only success, failed, timeout, cancelled and interrupted
runs of this workspace, and of workspace ids that are no longer registered, are selected;
another registered workspace keeps its own window. A held run, which review evidence can still
resume, and every non-terminal run are never touched.

The run row, its steps and its summary stay, so `orbit run show` and run history keep working,
and `archived_at` records when the state was dropped. Stored backlog forecasts older than 90
days go in the same pass, except each workspace's newest 60, which scoring keeps reading, and
its newest 60 forecasts at least 90 days old per model version 9 and later, which calibration
reads.

### `orbit gc journal`

Without --confirm this only reports. Only applied rows of this workspace, and of workspace ids
that are no longer registered, are selected; another registered workspace keeps its own window.
An applied row is a commit decision already published to its task, so recovery never reads it
again. Prepared and committed rows, which recovery replays, aborted rows, and each task's newest
applied row are never deleted.

### `orbit ps`

Every field except the lock is what the process wrote about itself. A process that cannot write
under its authority, such as a sandboxed one, is not listed. A partial list is never presented
as the whole: when something could not be read, or when this command runs inside an
Orbit-managed activity, where pids are not host pids, the result says it is incomplete and why
(`complete` and `reasons` with --json).

### `orbit agents rank`

One row per model, its crews and effort levels pooled. Each measure (escaped regressions, review
outcome, implementer CI failures, implementer-fault final recoveries, crew-caused rework,
tool-call errors) is compared with what the fleet achieves on the same task tiers, divided by
the season's noise scale, weighted, and shrunk toward the other eligible models. Measures Orbit
does not record yet are shown as unmeasured and leave the weights.

The ranked window (--window, 30 days) ends --settle-lag (14 days) before --until, so late
escaped regressions have arrived; --live ends it at --until instead and is provisional. A model
needs at least 30 implemented tasks and at least one assessed tier with at least 5 tasks to be
ranked, and the board needs three such models. A ranked model spanning exactly one assessed tier
is flagged 'single tier: <tier>'.

Models whose scores are not distinguishable share a band. Within each band, models are ordered
by descending score; exact score ties are ordered by lowest tier-adjusted cost, then model name.

### `orbit agents vision-probe`

Runs one canary per crew outside any delivery: a generated PNG of a random six-character code is
staged for the crew's executor through its spec.image_input declaration, and the agent must
return the code. Prints one row per crew: its executor, the declared mode, and the result (seen,
image_not_seen, no_image_input, vision_off, no_cli_runtime, failed or timeout), plus any visual
hold two consecutive misses placed on it.

### `orbit mcp init`

New entries register agent-only authority, as bare `orbit mcp serve` does. Existing operator
entries retain their launch and workspace binding; remove the entry first to replace it with
agent authority. `--federated` instead adds a separate client entry for the session-unbound mux
and preserves the default v1 entry. For the operator-authorized integration (workflow dispatch
and `orbit.command.exec`), pass `--operator` or use `orbit workspace init --mcp`.

### `orbit mcp listen`

Each accepted connection is an independent MCP session against the same server-local tool
surface, resolved and audited exactly as a stdio session is. The socket accepts a connection
only when the peer's user id is the server's. A different user is refused before any MCP message
is read. It binds loopback unless a wider bind is asked for explicitly.

A remote TCP peer has no local user id and is refused; reach the listener through an SSH tunnel
as this user. HTTP requests, including those sent by browser pages, are closed before their
bodies can be dispatched as MCP messages.

### `orbit consensus`

Orbit checks the mandate's rights before classifying a write. A write in leader_approval,
quorum_approval or operator_only returns consensus_held and opens a decision request. Leader
readers record a verdict. Quorum seats cast sealed ballots. The operator settles requests while
shadow is on. no_approval calls and orbit.resident.checkpoint proceed without a consensus hold.
In config.toml, [consensus.tools] overrides the shipped lists and [consensus.decisions] assigns
decision tags.

### `orbit run concurrency`

Adjusts the worker ceiling of a live `orbit run auto` window, or of a replica's `orbit run auto
--pull` drain, in place. The run ID, its deadline, its completion authorization and every child
already dispatched are preserved. Raising the ceiling takes effect on the next admission pass.
Lowering it stops new admissions until enough children finish, and it never cancels a task
already in flight.

`--if-revision` refuses the change when the ceiling has moved: pass the revision `orbit run
show` reported.

### `orbit task settle-merged`

A blocked, in-progress or review task settles when its Orbit delivery pull request is merged
into its target branch and no run or claim of its own is live. The task records a landing note
naming the pull request and merge commit. No work starts, so another task's claim on the same
files does not refuse it. Each `orbit run auto` pass does the ordinary settlement from the
recently merged pull requests.

### `orbit workspace readiness`

Run in a replica checkout. Each row reports the relevant readiness evidence and its state (pass,
warn, fail or skipped), the message and, when there is one, the command that fixes it:

```text
  registered   the registry names this checkout a replica and its owner
  owner-host   `orbit doctor`'s hosts row: an entry for the owner, reachable, same protocol
  owner-probe  the owner preflight `orbit run auto --pull` runs: the owner admits this replica
  forge        `orbit doctor`'s forge-remote row
  providers    `orbit doctor`'s provider-auth rows: no account excluded after a login failure
  clock        `orbit doctor`'s clock-unit row: the scheduler unit is installed and armed
  pull         `orbit doctor`'s pull-gates, pull-protocol and pull-settlements rows
  drain        whether a pull window is live: a live window requires a verified worker
               identity. Unresolved liveness is `warn` when no verified live window is found.
               An exited worker does not count as a live window (informational: never fails).
```

Exits 1 when a row fails. An owner checkout is refused with its role (`not_replica_checkout`). A
fresh checkout that was never initialized on this host is refused before the report runs and
told to run `orbit workspace init`. A checkout that was initialized but whose workspace
registration was removed keeps its local state, so it reaches the report and is refused with
role `unregistered` (`not_replica_checkout`).

To register it again, use the original `--name` value (or the checkout directory name if it was
initialized without `--name`): `orbit workspace init --role replica --name
<original-workspace-name> --owner <owner-machine-id>`.

### `orbit workspace source-remote`

Repository-move workflow:

1. Run `show --json` and save the old remote. Record any `workspace publication show --json`
settings. Existing publication bindings must be removed explicitly before moving.
2. Run `rebind --remote <URL> --dry-run --json`.
3. Apply without `--dry-run`, update the checkout's Git origin separately, then run `show` again
   to verify. Rebind also reconciles the task-registry source pairing; repeat it to repair a
   transfer made with an older Orbit version. Equivalent SSH and HTTPS URLs identify the same
   repository.
4. If publication was configured, after the source rebind run `workspace publication bind` with
   the reviewed publication remote, a new publication ID and an unused publication branch:
   ```sh
   orbit workspace publication bind \
     --remote "<reviewed-publication-remote>" \
     --publication-id "<new-publication-id>" \
     --branch "<unused-publication-branch>"
   orbit workspace publication show --json
   ```
   `bind` creates the missing binding; `rebind` requires an existing binding and replaces its
   lineage. Orbit never rewrites old snapshots.
5. To roll back, remove any new publication binding and rebind to the saved old source remote.
