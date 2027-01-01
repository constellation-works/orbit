---
title: Set up a distributed drain
description: "Let a second machine pull tasks from the machine that owns your backlog, run them, and hand back pull requests."
reader: "an operator with a backlog on one machine and spare capacity on another"
question: "how do I let a second machine pull work from my backlog and run it?"
---

To let a second machine run tasks from your backlog, register it as a
**replica** of the machine that owns the backlog, then start a pull
[drain](/how-to/continuous-delivery/) on it. A distributed drain spreads one
backlog across machines. The **owner** keeps the task store and decides what
runs. A replica pulls tasks over SSH, runs each one locally, and hands back a
pull request. The owner lands it.

:::tip[Let your agent do it]
On the second machine, ask your agent to **set this repository up as a replica
of `<owner host>`**. The `orbit-setup` skill registers the replica, checks that
both machines match, and probes the owner. Then ask it to **start a pull
drain**. The `orbit-orchestrate` skill runs the drain and follows up on any
task that fails.
:::

## How it fits together

- **One owner per workspace.** Sharing Git history does not share Orbit state.
  If two machines already own the same repository, collapse them to one first:
  see [Turn a second owner into a replica](#turn-a-second-owner-into-a-replica).
- **Matching builds.** Every replica runs the same Orbit version and
  distributed-drain protocol as the owner. A mismatch is refused.
- **The owner's checks.** A replica runs the owner's
  [`workflow.required_validation_commands`](/reference/config/#settable-keys).
  If the replica's own list differs, the drain warns when it starts.
- **SSH is the access control.** Anyone who can `ssh` to the owner owns it. To
  shut a replica out, remove its key from the owner's `authorized_keys`.
- **Landing stays on the owner.** Replicas never merge. Approve each handoff
  on the owner's dashboard, or set `workflow.distributed_completion = "done"`
  on the owner to land every validated handoff.

The owner sends a replica only the tasks it can run. The rest wait in the
owner's backlog until a machine that qualifies asks for work.

| The task has | It goes to a machine that |
|---|---|
| A crew | Can run that crew: enabled, with the provider CLI installed. |
| An `os:macos`, `os:linux` or `os:windows` tag | Runs that OS. A crew's executor can also restrict its OS. |
| A `ui` tag | Has a verified browser kit (`orbit config browser-kit status`). |
| `requires_labels` | Has every label in its `machine.labels`. The machine's OS counts as a label. |

When several tasks qualify, work that only the asking machine can run goes
first. After that, scarcer work leads within a priority. The owner's local
drain follows the same order.

**Review runs on the replica.** If the owner sets
`review.timing = "before_landing"`, or lists the replica's machine ID in
`review.before_landing_hosts`, the replica reviews each pull request it opens
and hands back the evidence. The replica must be able to run the owner's
reviewer crew: `workflow.purpose_crews.pre_landing_review`, or
`workflow.purpose_crews.review` while that is unset. The deprecated
`before_pr` value has the same requirement and reviews before the pull
request opens.

## Set it up by hand

On the second machine, run `orbit init` and pick a task prefix different from
the owner's. Then register the owner as a host; see
[Run Orbit across hosts](/how-to/multi-host/) for what registration stores.

```bash
orbit host add <owner-ssh-target>
orbit host list    # the owner is reachable, with no SKEW
```

Register the checkout as a replica. `orbit config get machine.id` on the
owner prints its machine ID.

```bash
cd <repo>
orbit workspace init --role replica --owner <owner-machine-id>
orbit workspace readiness
```

`orbit workspace readiness` runs on the replica and reports checks relevant to
starting a pull. Its `owner-probe` row is an owner preflight: it asks whether
the owner admits this replica, using a read-only check that submits nothing.

This diagnostic does not guarantee that the pull will start. Pull startup runs
earlier local checks, including crew availability and Git protection, which
can refuse before contacting the owner.

Every row reports a state and a message. A failed row may also name the command
that fixes it, on a `fix` line; some failures name none. An `owner-probe`
failure provides a `fix` in two cases: `orbit host add <ssh-target>` when this
host has no route to the owner, and `orbit host show <owner>` when the owner
preflight times out. Other failures, such as a protocol mismatch between the
two builds, have no fix, and the message gives the cause.

The command exits 1 when a row fails. Rerun it after each fix, or add `--json`
for the full report, where a row without a fix has `"fix": null`.

## Start the pull drain

On the replica, from the replica checkout:

```bash
orbit run auto --pull <workspace> --host <owner> --for 8h --concurrency 3
```

`<workspace>` is the owner's workspace name or `ws_*` ID, and `<owner>` is the
host's name or machine ID from `orbit host list`. Without `--host`, pass the
full `<owner-machine>/<ws_id>` selector that
[federated MCP](/how-to/mcp-integration/#register-the-federated-mux)
discovery reports.

Each claimed task runs locally: it implements, validates, pushes, and opens a
pull request. The replica hands the pull request to the owner, which moves
the task to `review`.

`orbit run show <drain-run>` lists the crews this machine can run and why the
others were left out. If a provider's sign-in fails, the task returns to
`backlog` and the drain stops taking tasks for that provider account's crews.

## Stop, cancel, and settle

| You want to | Run on the replica |
|---|---|
| Stop claiming; let running tasks finish and hand off | `orbit run auto --stop` |
| Cancel the drain; wait for launched tasks | `orbit run cancel <drain-run> --confirm` |
| Cancel the drain and stop its running tasks now | `orbit run cancel <drain-run> --confirm --force` |

`--stop` also delivers any result still waiting to reach the owner. It is
safe to repeat. `orbit doctor` on the replica warns while results are waiting.

`run cancel` returns immediately. Claims the drain has not launched go back to
the owner's `backlog`. The drain reports `cancelling` until its launched tasks
finish, then `cancelled`; follow it with `orbit run show <drain-run>`. An operator
MCP session on the replica can make the same cancel, without `--force`, with
`orbit.pipeline.cancel`.

With `--force`, the stopped tasks' claims return to the owner's `backlog`. If
a task's stop cannot be confirmed, its claim stays on the owner and the
command exits 1.

Cancelling one task's run returns that task to the owner's `backlog` and
keeps its candidate available to resume. Add `--block` to leave the task
`blocked` for manual recovery.

## Recover a failed task

A task that fails on a replica goes to `blocked` on the owner, with a summary
naming the replica's run. `orbit run show <run>` on the replica has the
detail. After three failed claims in a row the drain stops asking for work, and
`orbit run show <drain-run>` prints a `Breaker:` line.

The drain does not stay stopped: after a cooldown (15 minutes by default) it
asks for one probe task, and a probe that hands off closes the breaker. Fix the
cause and move the blocked tasks back to `backlog`. If the drain's window has
ended, start a new drain.

Nothing reclaims a stuck claim on its own, and a dead replica holds its claims
until you recover them. On the owner's dashboard, open the task's
**Delivery** tab and use **End this attempt** (**Move the task** when the attempt
already failed). Its dialog says what will be lost, asks for a reason, and offers
only the statuses the task can move to, such as `blocked` to diagnose or
`backlog` to retry.

## Recover missing settlement evidence

A replica's runs never appear in the owner's run history. The owner knows a
failed run's build and failing step only from the evidence the replica sent
when it settled the claim:

```bash
orbit run settlements --no-reconcile --json
```

Each entry in `settlements` has a `claim_id` and a `run_evidence` object. Read
its `provenance` first:

| `provenance` | Meaning |
|---|---|
| `null` | The owner holds no run record. The build and failing step are unknown, not absent. |
| `settlement` | The replica sent the record with the settlement. |
| `hydrated` | An operator fetched the record afterwards. |

When a record is present, `build_state` or `root_cause_state` of `unrecorded`
means the record itself lacks that field.

To fetch missing records, run this on the owner as operator. Agents are
refused.

```bash
orbit run settlements-hydrate --follower-workspace <workspace> --limit 10 --json
```

`--follower-workspace` is the workspace name or `ws_*` ID on the replica where
the runs happened. Narrow the selection with `--claim`, `--task`, `--machine`
or `--since`. The command visits claims newest first, 25 per run by default
and at most 100. When the output's `remaining` is above zero, pass
`next_after_claim_id` as `--after` to continue.

Each row in `rows` reports one `outcome`:

| Outcome | Meaning |
|---|---|
| `hydrated` | The record was stored as the claim's evidence. |
| `replayed` | The claim already held the same record. |
| `conflict` | The claim holds a different record and keeps it. |
| `mismatch` | The replica answered with a record that does not belong to this claim, or the run is still live. Hydrate after the task ends. |
| `absent` | The replica holds no such run. |
| `unreachable` | The replica did not answer. Retry later. |
| `no_leaf_run` | The claim never started a run. |

Stored evidence never changes. A default run skips claims that already hold
evidence; add `--recheck` to revisit them. Hydration starts, retries and
cancels no work.

## Turn a second owner into a replica

Do this only when two machines each own a checkout of the same repository. Keep
one as owner and demote the other, from the checkout you demote. Do not delete
the `[machine]` table in `~/.orbit/config.toml`, `workspaces.json` or the store
to force the switch.

1. Stop owner-side admission: cancel or wait out its `orbit run auto` drains.
   Stopping a drain stops new admissions. It does not cancel live runs.
2. Settle in-flight runs, pull requests and path reservations. Drain or move
   tasks that must keep their IDs.
3. Note the workspace name from `orbit workspace show`.
4. Remove the registration and register the checkout again as a replica, using
   the owner's machine ID.

A checkout registered as an owner cannot be rebound in place: `orbit workspace
init --role replica` and `orbit workspace role` both refuse with "refusing to
rebind". Removing the registration changes the registry only. The checkout's
`.orbit/` directory and its tasks stay.

```bash
ORBIT_OPERATOR=1 orbit workspace remove <workspace-id>
orbit workspace init --role replica --name <original-workspace-name> --owner <owner-machine-id>
```

Reuse the original name with `--name`. If you first initialized the workspace
without `--name`, use the checkout directory's name. `ORBIT_OPERATOR=1` makes a
shell that has no terminal an operator.

For a drain on one machine, see
[Run a delivery window](/how-to/continuous-delivery/).
