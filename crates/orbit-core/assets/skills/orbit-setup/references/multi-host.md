# Workspaces on multiple hosts

## Contents

- [Owners and replicas](#owners-and-replicas)
- [Uncertain pull outcomes](#uncertain-pull-outcomes)
- [What travels](#what-travels)
- [Upgrading a workspace together](#upgrading-a-workspace-together)
- [Task-ID allocation](#task-id-allocation)
- [Register and select a host](#register-and-select-a-host)
- [Planned downtime](#planned-downtime)
- [Scheduling and claims](#scheduling-and-claims)
- [Verify another host](#verify-another-host)

A repository checkout, a logical workspace and a machine's live task store are
different things; shared Git history does not synchronize Orbit's control
plane. Pick one authoritative owner per logical workspace and operate its tasks
through the CLI or MCP route to its live store.

## Owners and replicas

`orbit init` sets a stable machine ID, a display machine name and an immutable
2–5 uppercase ASCII-letter task prefix, under `[machine]` in the global
`~/.orbit/config.toml`. `orbit config show` reports the identity;
`orbit config get machine.id` prints one field. A workspace registration records
its logical ID, source repository, owner machine, local checkout and checkout
role.

From the repository being registered:

```bash
orbit workspace init --role owner --base-branch <integration-branch>
orbit workspace show
```

Omitting role keeps the local-owner default. On a second machine, register an
explicit replica with the owner's machine ID:

```bash
orbit workspace init --role replica --owner <owner-machine-id>
orbit workspace show
orbit workspace role <workspace-id> replica --owner <owner-machine-id>
```

Then check that the replica can pull, from the replica checkout:

```bash
orbit workspace readiness
```

It prints one row each for `registered`, `owner-host`, `owner-probe`, `forge`,
`providers`, `clock`, `pull` and `drain`, with a state (`pass`, `warn`, `fail`
or `skipped`), the message of the check behind it, and the fix command when that
check names one. `owner-host` judges the `hosts` check for the selected owner's
host entry alone. `orbit doctor`'s `hosts` row judges every registered host, so
the two can disagree. `forge`, `providers`, `clock` and `pull` read the matching
`orbit doctor` rows (`forge-remote`, `provider-auth`, `clock-unit` and
`pull-*`); `owner-probe` is the owner preflight `orbit run auto --pull` runs. It
exits 1 when a row fails; `--json` prints the same report as the
dashboard's `GET /api/workspaces/<id>/replica-readiness`, which takes a
registered workspace ID (an unknown ID is a 404).

An owner checkout is refused with `not_replica_checkout` and its role
(`owner`). A fresh checkout that was never initialized on this host fails the
write-free open before the report with a `workspace_error` that tells you to
run `orbit workspace init`. A checkout that was initialized and then removed
from the registry (`orbit workspace remove` keeps the checkout's local state)
still opens, so the report refuses it with `not_replica_checkout` and the role
`unregistered`. To register it again, pass the name used by its original
registration. If it was initialized without `--name`, use the checkout's
directory name:

```bash
orbit workspace init --role replica --name <original-workspace-name> --owner <owner-machine-id>
```

From the dashboard, open **Observe › Fleet › Workspaces** and select the
workspace’s **Not here** or **Suggested** cell for the target host. **Not here**
alone does not guarantee a registration form: **Register here** appears only
when exactly one owner reports its base branch and ship mode and the row has no
ownership conflict. If the drawer says **Conflict**, resolve the owner claim
first. If it says **Owner details unavailable**, make sure exactly one owner is
reported with its base branch and ship mode, then reopen the cell. That
command-plus-form pair is the pre-submission state. Reopening the same
still-unreported cell after submitting shows the in-flight or completed receipt
under **Register here** without the terminal command and without a new
registration: the receipt is retained even when the row is now conflicting or
owner details are unavailable. When available, the drawer's form checks
the checkout path, shows what will be
written, registers on confirmation and then shows the readiness report. It
needs the operator session (`orbit web serve --operator`), an existing checkout
whose `origin` matches the owner's remote, and, to add the host entry for the
owner, that host's SSH target for it.

Registration does not start work. After it completes, use **Start pulling
(1h)** below the readiness report to explicitly start a one-hour pull on the
replica, unless that report is refused with a typed code (see below). For an
existing replica, select its **replica** cell in the same view; its drawer’s
readiness report has the same button. If Fleet detects an ownership conflict
after registration succeeds, the receipt and readiness result remain visible
while Fleet withholds the pull command and **Start pulling (1h)**. Once the
owner claim is resolved and Fleet no longer marks the row as conflicting, the
controls return unless readiness has a typed refusal (see below). On a row
that is already conflicting, the drawer offers no new registration and no
suggestions. The replica cell still shows its readiness report, but Fleet
withholds the pull command and **Start pulling (1h)** while the conflict
remains.

A registration can also be retired after it succeeds. Once Fleet has seen the
target carry the workspace as a replica, a later probe that answers without the
workspace marks the registration as lost while Fleet is reading the readiness
report. A later probe that sees the target as a replica clears that mark, and
an inconclusive probe leaves it unchanged. When the read settles, Fleet retires
the registration while the mark is still set: replica → answering absence →
unknown retires even when the pending read returns a report, while replica →
answering absence → replica keeps the completed receipt and readiness report.
After retirement, the cell returns to fresh registration: the command and
**Register here** form again, where the row allows them. An offline or
unreachable probe alone does not mark the registration as lost.

If the report cannot be read, Fleet shows the reason. On a non-conflicting row,
it also keeps the pull command and **Start pulling (1h)** only when that says
nothing about the workspace: a host that does not serve the report, or a read
that failed or timed out. On a Conflict row, an uncoded error appears with the
owner-claim note above, and Fleet offers neither pull control. When the target
refuses the workspace with a typed code (`not_replica_checkout`,
`unknown_workspace` or `workspace_unavailable`, such as a checkout that was
removed or went inactive since the table loaded), Fleet shows the refusal
reason and withholds both controls; a Conflict drawer also retains the
owner-claim note. A target on an older build answers an
unknown workspace with its message but no code. On a non-conflicting row, Fleet
cannot tell that refusal from a failed read, so it keeps the pull command and
**Start pulling (1h)** until that target is updated.
Starting a pull requires the operator session. On success, the report
shows the run state and selector, with the run ID linked to the run as the
receipt. An info icon at the end of the receipt line holds the start's
`Warning:` and `Note:` lines, one per line. Open it on hover, focus or tap to
read them in full. After the run ends, the receipt reads as the last run and
keeps the icon. A start that returned neither has no icon, and its receipt shows
only the run and its link. A validation-gate `Warning:` names each of
`workflow.required_validation_commands` and `review.baseline_commands` that
differs from the owner's. Its remedy is in that same icon: copy the owner's
values into this replica's `.orbit/config.toml`, then start a new pull;
`orbit config get` on the owner prints them. `orbit doctor` on the replica
reports the same comparison as its `pull-gates` check for the latest drain. An
owner on an older build reports no gates, and the warning says to upgrade the
owner or make the same copy. For the terminal equivalent, change to the replica
checkout on that host and run
`orbit run auto --pull '<selector>' --for 1h`. If a start's outcome is unknown,
see [Uncertain pull outcomes](#uncertain-pull-outcomes) before starting again.

`workspace role` validates or reasserts an existing role; it is not a takeover
or role-conversion command. A replica must not originate owner-only task
mutations or publish/restore the owner's live task set; route those to the
owner. Copying a checkout or publication does not transfer ownership.
Conflicting identity/ownership declarations fail closed; do not delete registry
or identity files to get past them.

## Uncertain pull outcomes

Fleet sends a pull start once and never retries it. When the request gets no
answer, or the target answers 408, 429 or a 5xx status, Fleet cannot tell
whether the target took the start. It shows **Outcome unknown** and says the
target may have started the pull. The **Start pulling (1h)** button is then
replaced by **I checked, start again**. Any other refusal, such as a 4xx
response, means the start did not happen: Fleet shows `Not started:` with the
reason and keeps **Start pulling (1h)** available while the row allows a start.

A start that returns no run ID has no receipt link to follow. Fleet says its
end cannot be read and shows the same acknowledgment.

Before starting again:

1. Select **Run history on `<host>`** in the message. It opens that host's run
   history for the workspace, with every run state and window included.
2. Look for a run that began at or after the time you clicked **Start
   pulling**. If it is still pending or running, the start took effect. Wait for
   it to end instead of starting another: a second start queues another window
   behind the first.
3. If that run has ended, or no run began, select **I checked, start again**,
   then **Start pulling (1h)**.
4. Verify the new start. The receipt shows the new run ID, a state such as
   pending or running, and the selector it pulls from. When the run ends, the
   receipt reads `Last run <id> finished` (or its end state) and says it is no
   longer pulling.

The unknown state is kept only in the open dashboard page; Fleet does not store
it. After a reload, **Start pulling (1h)** appears again, so run step 1 before
starting from a reloaded page too.

In a terminal, an interrupted `orbit run auto --pull` has no acknowledgment
step. Before running it again, run `orbit run history --since <duration>` on the
replica host, where the pull drain runs. Use a relative duration such as `2h`,
add `--workspace <name>` to narrow the list, and look for a run that started at
that time.

## What travels

| Travels through Git | Stays on this checkout or host |
|---|---|
| Source and documentation | Workspace `.orbit/` (gitignored per-user state): config, routines, auto-task templates, resource overrides, plugin pins |
| Dedicated publication repository: explicitly published task snapshots | Machine identity (`[machine]` in the global config), workspace registry and owner/replica declarations |
| | Task coordination store, locks, reservations, run evidence, scheduler cursors and pauses |
| | Publication binding and last-success metadata, audit store, logs, search indexes |

A second host gets shipped definitions from `orbit workspace init`, not Git;
copy local edits across deliberately.

## Upgrading a workspace together

Layout version 9 fences older clients that cannot preserve skipped-step
checkpoint markers: older writers drop the marker, and older readers restore a
skipped step's null as an output on resume, changing downstream template
behavior. The fence protects the workspace; older binaries do not necessarily
reject the marker field itself. Layout version 8 also protects script output
files and parallel script-branch checkpoints.

Before any host opens or migrates a workspace to version 9, update the binary on
every host that can access it, replicas included, in one coordinated rollout.
Auto-task tool grants need the same lockstep: an older binary refuses a
definition or settings file setting `granted_tools`, so upgrade every host
before setting a grant. See [Granting tools to every minted
task](auto-tasks-managing.md#granting-tools-to-every-minted-task); inspect the
stored grant with `orbit auto-task show <name>`.

Two persisted records also need lockstep:

- A newer binary can write `candidate_ref` in a `SourceRepairBinding`; older
  binaries, not knowing the field, refuse the binding. It arrived in 0.54.0, so
  update every host reading these bindings together.
- A newer binary can write `model_refused` in an after-landing review hold;
  older binaries reject it as unknown data. Upgrade every host reading review
  state to 0.52.0 or later.

`orbit --version` shows a host's installed binary; `orbit host list` reports
live versions for registered hosts.

Inside an initialized workspace, `orbit update` immediately runs
`migrate --confirm` then `workspace sync` as post-replacement convergence. Run
outside any initialized workspace (no `--root` or `ORBIT_ROOT` selecting one),
both report skipped and nothing migrates. So update every host from outside the
workspace first, then migrate once:

1. Inventory the owner and every host with a checkout that can open the
   workspace. Stop active Orbit clients per the [upgrade
   procedure](maintenance-upgrades.md#persistent-mcp-clients-during-upgrades).
2. On each host, from a directory outside any initialized Orbit workspace (for
   example `$HOME`), with no `--root` or `ORBIT_ROOT` override, update Orbit
   while clients stay stopped. Check each version with `orbit --version`;
   `orbit update --check` reports release availability, not workspace
   compatibility.

   A JSON report with `"workspace_root": null` and the `migrate --confirm` and
   `workspace sync` steps skipped is the expected sign that nothing migrated
   yet. Do not run `orbit update` inside the shared checkout until every host
   is updated: it would migrate on the first host, ahead of the lockstep, and
   step 3 would then report nothing pending.
3. Once every host has a compatible binary, inspect pending changes with
   `orbit migrate` and apply them with `orbit migrate --confirm` if needed. Do
   not let an older host open a workspace with a newer layout version than it supports.
4. Run `orbit doctor` on each host and `orbit migrate` to confirm the workspace
   opens cleanly with nothing pending. Reconnect clients only after all hosts
   pass.

If the rollout stops before migration, keep clients stopped until all hosts are
updated. A host still on an older binary after migration must update before
opening the workspace again.

Task publications are the supported explicit snapshot path; source Git sync is
not live task replication. Publication inspection keeps the snapshot's
authority/freshness labels and imports no records. See
[publication-bind.md](publication-bind.md).

## Task-ID allocation

Give independently allocating hosts distinct prefixes at first initialization:

```bash
orbit init --non-interactive --machine-name <name> --task-prefix <PREFIX>
```

Reserved prefixes are refused; a prefix cannot be renamed. For legacy hosts that
must share a prefix, `workspace init --task-id-start <N>` and `tasks.id_start`
set a forward-only numeric floor, not a reserved range or cross-host lock; a
shared config file shares the floor. The ID space is bounded, so prefer distinct
prefixes over guessed disjoint ranges.

## Register and select a host

On the calling machine:

```bash
orbit host add <ssh-target>
orbit host list
```

`add` reads the remote identity, task prefix included. On the CLI or federated
MCP, an ID-only task show/update routes to the host whose prefix the ID
carries, with no SSH command or `--workspace`. An explicit workspace selects
that store instead; writes still obey the sole-writer rule. Workspace-scoped
operations (task creation, listing, eligibility) do not route by prefix. The
routed-tool list and typed-error remedies:
[tool-surface-routing.md](../../orbit/references/tool-surface-routing.md#task-ids-and-host-selection).

For a remote workspace-scoped call, pass `--host <name-or-machine_id>` with
`--workspace <workspace-name-or-ws_id>` to `orbit tool run`; Orbit reads the
host's live list and copies its matching selector. For a follower drain, from
the replica checkout:

```bash
orbit run auto --host <owner-name> --pull <workspace-name-or-ws_id> --for 8h
```

Without `--host`, `--pull` needs the full host-qualified selector copied
unchanged from federated discovery. Host-local commands (`workspace`, `doctor`,
`run show`) take no routing flag; run them on the execution host. Registration,
the doctor's `hosts` row and retired destinations-file recovery:
[remote-access-mcp.md](remote-access-mcp.md).

## Planned downtime

Acknowledge a host that will be unreachable on purpose (maintenance, say) as
offline so attention and doctor do not report a failure. Run on each machine
that reaches it:

```bash
orbit host offline <host> --reason "<why>" [--until <RFC 3339 timestamp>]
orbit host show <host>
orbit host online <host>
```

`<host>` is the name or `machine_id` from `orbit host list`; only registered
remote hosts can be marked, not this machine. `--reason` is required; trimmed of
surrounding whitespace, it must be non-empty with no control characters.
`--until` takes an RFC 3339 timestamp after the mark is set, for example
`2026-12-01T09:00:00Z`; without it the mark lasts until `orbit host online`.
Running `offline` again replaces the whole mark: reason, deadline, set time and
operator.

The mark records the reason, set time and operator: the login of the user who
ran `orbit host offline`, or this machine's name if that login cannot be read.
It lives in this machine's host registry, not Git or the workspace. Attention
and doctor read the local registry, so set the mark on each machine whose view
should show it.

While the mark is active:

- `orbit host list` and `orbit host show` report the host
  `acknowledged offline` with its reason; `host show` also prints `since` with
  the operator, and `until` when set. Plain `host list` has no deadline column;
  `orbit host list --json` and `orbit host show --json` carry `offline.until`,
  absent when unset.
- `(responded)` joins that state in the plain REACHABLE column of `host list`
  and the `reachable:` line of `host show` when a probe reached the host and
  recorded no error. `host show` always probes; `host list` probes unless run
  with `--no-probe`, which never shows `(responded)`. A probe that recorded an
  error (such as a different identity answering) keeps the plain label.
- `orbit attention` lists the host once under `acknowledged`, does not probe it,
  and raises no `host_unhealthy` item.
- `orbit doctor` reports it in the `hosts` row as acknowledged, not a warning or
  error.
- Workspace auto readiness lists it under `acknowledged`.

The mark changes only those views; nothing gates on it. Pull drains, replica
pulls and routed tool calls still try the host. To stop a drain admitting new
work meanwhile, run `orbit run auto --stop` in the checkout where it runs:

- A pull drain runs on the follower, in the replica checkout pulling from the
  host. Stop it there; stopping the owner's checkout does not.
- A local drain runs in its own workspace checkout; stop it there.

Each stop pauses only its own checkout and leaves live leaves running. See
[distributed drain setup](../../orbit/references/setup/distributed-drain-setup.md).

At its `until` time a mark stops counting: attention probes the host again and
the views above stop showing it. `orbit host online` also clears an expired
mark; on an unmarked host it reports the acknowledgement already clear and
writes nothing.

## Scheduling and claims

Cron routines have no machine pin: every host with a registered owner checkout
and an enabled clock evaluates them against its own store. These two seeded
state routines declare `trigger.state.owner_machine` and `trigger.state.branch`:

- `task-pilot`
- `resident-cycle`

The pins come from the seeding host's stable machine id and the registered base
branch, and only that machine evaluates their state triggers; copy those
definitions with the pins in mind. See
[automation-routines.md](automation-routines.md#the-seeded-routines); seeded
names via `orbit routine list`. Definitions and enablement are per-user,
gitignored checkout state; copy changes deliberately. Last-fire timestamps and
pauses stay host-local.

Two hosts running the same cron routine evaluate it independently, and
`overlap: forbid` is local; pause it on hosts that should not run it.

```bash
orbit config set --global machine.name <new-name>
```

Renaming changes only the display name; `orbit config set` refuses the
read-only `machine.id` and `machine.task_prefix`. State routines pin the id, not
the name, so renaming needs no routine rewrite.

Workspace claims coordinate operators on **the same authoritative store**.
`--claim-token` or `ORBIT_WORKSPACE_CLAIM_TOKEN` presents an existing claim
token; it neither acquires a claim nor synchronizes independent stores. Never
use a token to justify shipping one logical backlog from two independent
owners: route both operators to the owner and partition work through its task
selectors and reservations.

## Verify another host

Before enabling work there, check machine identity, source remote, workspace
role/owner, tool capabilities, routine pins and the actual executable/version.
`orbit sweep --dry-run` and `orbit doctor` give local evidence. From a client,
discover through the authoritative MCP connection and use the returned
workspace selector, keeping federation's host qualification. See
[remote-access-mcp.md](remote-access-mcp.md).

Matching binaries, a replica role and a working owner probe are installation;
the rollout is an explicit `orbit run auto --pull <selector>` on the replica.
There is no destination callers file and no follower merge. Command-first
setup, the pull drain, migration and claimed-attempt recovery:
[distributed-drain-setup.md](../../orbit/references/setup/distributed-drain-setup.md).
