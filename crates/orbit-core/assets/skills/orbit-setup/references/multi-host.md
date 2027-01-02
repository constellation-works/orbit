# Workspaces on multiple hosts

## Contents

- [Owners and replicas](#owners-and-replicas)
- [Uncertain pull outcomes](#uncertain-pull-outcomes)
- [What travels](#what-travels)
- [Task-ID allocation](#task-id-allocation)
- [Register and select a host](#register-and-select-a-host)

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
host entry alone.

`orbit doctor --check hosts` judges every registered host, so the two can
disagree. `forge`, `providers`, `clock` and `pull` read the matching `orbit
doctor` rows (`forge-remote`, `provider-auth`, `clock-unit` and `pull-*`);
`owner-probe` is the owner preflight `orbit run auto --pull` runs.

It exits 1 when a row fails; `--json` prints the same report as the dashboard's
`GET /api/workspaces/<id>/replica-readiness`, which takes a registered workspace
ID (an unknown ID is a 404).

An owner checkout is refused with `not_replica_checkout` and its role (`owner`).
A fresh checkout that was never initialized on this host fails the write-free
open before the report with a `workspace_error` that tells you to run `orbit
workspace init`.

A checkout that was initialized and then removed from the registry (`orbit
workspace remove` keeps the checkout's local state) still opens, so the report
refuses it with `not_replica_checkout` and the role `unregistered`. To register
it again, pass the name used by its original registration. If it was initialized
without `--name`, use the checkout's directory name:

```bash
orbit workspace init --role replica --name <original-workspace-name> --owner <owner-machine-id>
```

From the dashboard, open **Observe › Fleet › Workspaces** and select the
workspace’s **Not here** or **Suggested** cell for the target host. **Not here**
alone does not guarantee a registration form: **Register here** appears only
when exactly one owner reports its base branch and ship mode and the row has no
ownership conflict. If the drawer says **Conflict**, resolve the owner claim
first.

If it says **Owner details unavailable**, make sure exactly one owner is
reported with its base branch and ship mode, then reopen the cell. That
command-plus-form pair is the pre-submission state.

Reopening the same still-unreported cell after submitting shows the in-flight or
completed receipt under **Register here** without the terminal command and
without a new registration: the receipt is retained even when the row is now
conflicting or owner details are unavailable.

When available, the drawer's form checks the checkout path, shows what will be
written, registers on confirmation and then shows the readiness report. It needs
the operator session (`orbit web serve --operator`), an existing checkout whose
`origin` matches the owner's remote, and, to add the host entry for the owner,
that host's SSH target for it.

Registration does not start work. After it completes, use **Start pulling (1h)**
below the readiness report to explicitly start a one-hour pull on the replica,
unless that report is refused with a typed code (see below). For an existing
replica, select its **replica** cell in the same view; its drawer’s readiness
report has the same button.

If Fleet detects an ownership conflict after registration succeeds, the receipt
and readiness result remain visible while Fleet withholds the pull command and
**Start pulling (1h)**. Once the owner claim is resolved and Fleet no longer
marks the row as conflicting, the controls return unless readiness has a typed
refusal (see below).

On a row that is already conflicting, the drawer offers no new registration and
no suggestions. The replica cell still shows its readiness report, but Fleet
withholds the pull command and **Start pulling (1h)** while the conflict
remains.

A registration can also be retired after it succeeds. Once Fleet has seen the
target carry the workspace as a replica, a later probe that answers without the
workspace marks the registration as lost while Fleet is reading the readiness
report. A later probe that sees the target as a replica clears that mark, and an
inconclusive probe leaves it unchanged.

When the read settles, Fleet retires the registration while the mark is still
set: replica → answering absence → unknown retires even when the pending read
returns a report, while replica → answering absence → replica keeps the
completed receipt and readiness report. After retirement, the cell returns to
fresh registration: the command and **Register here** form again, where the row
allows them.

An offline or unreachable probe alone does not mark the registration as lost.

If the report cannot be read, Fleet shows the reason. On a non-conflicting row,
it also keeps the pull command and **Start pulling (1h)** only when that says
nothing about the workspace: a host that does not serve the report, or a read
that failed or timed out. On a Conflict row, an uncoded error appears with the
owner-claim note above, and Fleet offers neither pull control.

When the target refuses the workspace with a typed code (`not_replica_checkout`,
`unknown_workspace` or `workspace_unavailable`, such as a checkout that was
removed or went inactive since the table loaded), Fleet shows the refusal reason
and withholds both controls; a Conflict drawer also retains the owner-claim
note.

A target on an older build answers an unknown workspace with its message but no
code. On a non-conflicting row, Fleet cannot tell that refusal from a failed
read, so it keeps the pull command and **Start pulling (1h)** until that target
is updated. Starting a pull requires the operator session.

On success, the report shows the run state and selector, with the run ID linked
to the run as the receipt. An info icon at the end of the receipt line holds the
start's `Warning:` and `Note:` lines, one per line. Open it on hover, focus or
tap to read them in full. After the run ends, the receipt reads as the last run
and keeps the icon.

A start that returned neither has no icon, and its receipt shows only the run
and its link. A settings-drift `Warning:` names each of
`workflow.required_validation_commands`, `review.baseline_commands` and
the owner-decided `pr.*` settings that differs from the owner's.

Its remedy is in that same icon: copy the owner's values into this replica's
`<workspace>/.orbit/config.toml`, then start a new pull. In the owner's checkout
of the workspace, print them one key at a time:

```bash
orbit config get workflow.required_validation_commands
orbit config get review.baseline_commands
orbit config get pr.title_template
```

Each claim captures the owner's two command lists and pull request settings, and
its leaf uses those. The replica's own values apply only to a claim from an older
owner. `orbit doctor` on the replica reports the same comparison as its
`pull-gates` check for the latest drain.

An owner on an older build reports no gates: the warning says to upgrade the
owner or make the same copy, and no setting is compared. A drain that recorded
no owner `pr.*` settings (from an older owner or follower build) compares at most
`pr.required_fields` beside the two lists, so no warning does not show that the
others match.

For the terminal equivalent, change to the replica checkout on that host and run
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
whether the target took the start. The two cases read differently:

- No answer, such as a lost connection: Fleet says `Orbit could not be
  reached. It is not known whether this arrived.` and that the target may have
  started the pull.
- A 408, 429 or 5xx status, or a 2xx reply whose body cannot be read: Fleet
  shows **Outcome unknown** with the reason, and says the target may have
  started the pull.

In both cases the **Start pulling (1h)** button is then replaced by **I checked,
start again**.

Any other refusal, such as a 4xx response, means the start did not happen: Fleet
shows `Not started:` with the reason and keeps **Start pulling (1h)** available
while the row allows a start.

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

## Task-ID allocation

Give independently allocating hosts distinct prefixes at first initialization:

```bash
orbit init --non-interactive --machine-name <name> --task-prefix <PREFIX>
```

Reserved prefixes are refused; a prefix cannot be renamed. For legacy hosts that
must share a prefix, `init --task-id-start <N>` or `workspace init
--task-id-start <N>` sets a forward-only numeric floor in this host's task
registry, not a reserved range or cross-host lock. The ID space is bounded, so prefer distinct
prefixes over guessed disjoint ranges.

## Register and select a host

On the calling machine:

```bash
orbit host add <ssh-target>
orbit host list
```

`add` reads the remote identity, task prefix included. On the CLI or federated
MCP, an ID-only task show/update routes to the host whose prefix the ID carries,
with no SSH command or `--workspace`. An explicit workspace selects that store
instead; writes still obey the sole-writer rule. Workspace-scoped operations
(task creation, listing, eligibility) do not route by prefix.

The routed-tool list and typed-error remedies:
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

Upgrading, planned downtime, scheduling and verifying another host are in [multi-host-operations.md](multi-host-operations.md).
