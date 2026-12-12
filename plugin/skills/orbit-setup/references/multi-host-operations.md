# Workspaces on multiple hosts: operations

## Contents

- [Upgrading a workspace together](#upgrading-a-workspace-together)
- [Planned downtime](#planned-downtime)
- [Scheduling and claims](#scheduling-and-claims)
- [Verify another host](#verify-another-host)

Upgrading, planned downtime, scheduling and verifying a host in a workspace that several hosts share. The owner, replica and pull model is in [multi-host.md](multi-host.md).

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
and an enabled clock evaluates them against its own store. These three seeded
state routines declare `trigger.state.owner_machine` and `trigger.state.branch`:

- `task-pilot`
- `resident-cycle`
- `act-council`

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
`orbit clock tick --dry-run` and `orbit doctor` give local evidence. From a client,
discover through the authoritative MCP connection and use the returned
workspace selector, keeping federation's host qualification. See
[remote-access-mcp.md](remote-access-mcp.md).

Matching binaries, a replica role and a working owner probe are installation;
the rollout is an explicit `orbit run auto --pull <selector>` on the replica.
There is no destination callers file and no follower merge. Command-first
setup, the pull drain, migration and claimed-attempt recovery:
[distributed-drain-setup.md](../../orbit/references/setup/distributed-drain-setup.md).
