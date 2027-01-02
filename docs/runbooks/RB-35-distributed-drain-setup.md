---
id: RB-35-distributed-drain-setup
type: runbook
summary: "Set up a distributed drain: keep one owner, register followers as replicas, transfer tasks, open SSH owner access, probe the owner, verify the setup and roll it back."
reader: "an operator making one host the owner of a repository and the others its followers"
question: "how do I set up one owner and its followers, check the setup, and undo it?"
tags: [operations, distributed-drain, multi-host]
paths: ["crates/orbit-core/src/unit/distributed/**", "crates/orbit-cli/src/command/task/lint.rs", "crates/orbit-core/src/app/task/context_repair.rs", "crates/orbit-web/src/api/distributed.rs"]
related_features: [distributed-drain, federated-mcp, host-registry, remote-access]
related_artifacts: []
last_validated: 2026-11-29
created_date: 2026-12-10
---

# Set Up an Owner and Its Followers for a Distributed Drain

Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) and run [Inspect before mutating](./RB-36-distributed-drain-inspection.md) on every host before collapsing a repository to one owner and registering followers. Use this when two hosts claim the same workspace or you add a follower.

```bash
orbit workspace show
```

Run it on every host. Exactly one checkout of the repository should report role `owner`.

**Contents**

- [Terms and placeholders](#terms-and-placeholders)
- [Procedure: owner and follower setup](#procedure-owner-and-follower-setup)
  - [1. Choose the owner and stop competing drains](#1-choose-the-owner-and-stop-competing-drains)
  - [2. Re-register the demoted checkout as a replica](#2-re-register-the-demoted-checkout-as-a-replica)
  - [3. Transfer remaining tasks from evidence, not by copying the store](#3-transfer-remaining-tasks-from-evidence-not-by-copying-the-store)
  - [4. Restore pruned selectors only from recorded history](#4-restore-pruned-selectors-only-from-recorded-history)
  - [5. Establish SSH owner access (no destination callers file)](#5-establish-ssh-owner-access-no-destination-callers-file)
  - [6. Read-only probe (never a health check for admission)](#6-read-only-probe-never-a-health-check-for-admission)
  - [7. Receipt lookup after uncertainty](#7-receipt-lookup-after-uncertainty)
- [Verification](#verification)
- [Rollback](#rollback)

## Terms and placeholders

- **Owner**: the one host whose checkout holds the repository's tasks. It is the only writer of them.
- **Follower**: a host that pulls tasks from the owner and runs them. Its checkout is registered as a **replica**.
- **Drain**: Orbit's scheduler loop (`orbit run auto`) that picks up tasks. A follower runs a **pull drain**.
- **Claim**: a follower's hold on one owner task while it works on it.
- **Logical workspace**: the same repository on several hosts, under one `ws_*` id.

| Placeholder | Meaning |
|---|---|
| `<owner-machine-id>` | The owner's `machine.id`, from `orbit config get machine.id` on the owner |
| `<workspace-id>` | The logical `ws_*` id, from `orbit workspace show` |
| `<archive>` | A `tar.zst` file written by `orbit task export` |
| `<request-id>` | The durable ID of one intended admission request |
| `<owner-ssh-target>` | An SSH target or alias that already logs in as the owner |

## Procedure: owner and follower setup

### 1. Choose the owner and stop competing drains

On the host that will remain owner, keep its checkout as `owner`.

**Do not delete the `[machine]` table in `~/.orbit/config.toml`, `workspaces.json`, or the store to force the switch.**

On every other host that currently owns a copy of the same logical workspace:

1. Stop owner-side admission: cancel or wait out `orbit run auto` windows on that host. Stopping a drain stops new admissions. It does not cancel live children.
2. Reconcile in-flight runs, pull requests and reservations ([migration section](./RB-40-replica-cleanup.md#migration-recipe-leftover-epic-child-review-and-reservations)) **before** changing the role. A reservation is a lock a run holds on files while it works.
3. Move tasks that must keep their IDs, or drain them on the demoted host first.

### 2. Re-register the demoted checkout as a replica

From the follower checkout, using the **owner's** machine id:

```bash
orbit workspace init --role replica --owner <owner-machine-id>
orbit workspace show
orbit workspace role <workspace-id> replica --owner <owner-machine-id>
```

Both `workspace init` and `workspace role` print the recorded role and owner. `--format json` carries `role` and `owner_machine_id`.

A replica role always needs `--owner`. The refusals name the flag and say the id is the owner's `machine.id`.

`workspace role` validates or reasserts the role. It is not a takeover.

#### If the checkout is registered as an owner

A checkout registered as an owner cannot be rebound in place: both commands refuse with "refusing to rebind". Once its drains are quiet, drop the registration and register it again. Removal touches the registry only: `.orbit` and its tasks stay.

1. Capture the workspace name with `orbit workspace show` before removal. When it was initialized without `--name`, the name is the checkout directory name.
2. Remove the registration, then register it again with the same name:

   ```bash
   ORBIT_OPERATOR=1 orbit workspace remove <workspace-id>
   orbit workspace init --role replica --name <original-workspace-name> --owner <owner-machine-id>
   ```

#### Check the replica

```bash
orbit workspace readiness
```

Add `--json` for the report the dashboard reads from `/api/workspaces/<id>/replica-readiness`. A failing row exits 1 and names its fix when the check has one. The other rows still report their results.

Rows combine existing registry and doctor checks with report-specific probes:

| Row | What it checks |
|---|---|
| `registered` | The registry names this checkout as a replica and records its owner. |
| `owner-host` | The `hosts` check from `orbit workspace readiness`, scoped to the selected owner's host entry. `orbit doctor --check hosts` judges every registered host, so the results can differ. |
| `owner-probe` | The owner preflight check run by `orbit run auto --pull` (step 6): the owner admits this replica. |
| `forge` | The `forge-remote` row from `orbit doctor --all`. |
| `providers` | The `provider-auth` rows from `orbit doctor --all`. |
| `clock` | The `clock-unit` row from `orbit doctor --all`. |
| `pull` | The `pull-gates`, `pull-protocol` and `pull-settlements` rows from `orbit doctor --all`. |
| `drain` | Live pull-window status, read from the durable running pull-drain records. It ignores workers whose recorded PIDs have exited. |

The owner preflight has one five-second budget for SSH, discovery and both protocol probes. If it times out, check the owner's SSH route and drain service and retry readiness.

The `drain` row reports one of these:

| Situation | Result |
|---|---|
| A verified live worker: its PID is alive and its process start identity matches the saved identity. The records and any needed stored pipeline state are readable. | `pass`, a live window, even if another worker's liveness is unresolved. |
| No live window can be verified, but a running worker has unknown liveness or an unverifiable identity. | `warn` |
| All recorded running workers have exited, or there are no running pull-drain records. | `skipped`, because no live window exists. |
| An error reading the drain records, or a verified live worker's stored pipeline state. | `warn`, including when that worker's PID and process start identity have been verified. |

#### Register the replica from the dashboard

The dashboard registers the same replica from **Observe › Fleet › Workspaces**. Select the target host's **Not here** or **Suggested** cell to open its drawer.

**Not here** alone does not guarantee a **Register here** form. The form appears only when exactly one owner reports its base branch and ship mode and the row has no ownership conflict. If it does not appear, the drawer says why:

| Drawer says | What to do |
|---|---|
| **Conflict** | Resolve the owner claim. |
| **Owner details unavailable** | Make sure exactly one owner reports its base branch and ship mode, then reopen the cell. |

That form is the pre-submission state. Reopening the same still-unreported cell after submitting shows the in-flight or completed receipt under **Register here**, without a new registration command. The receipt is retained even when the row is now conflicting or owner details are unavailable.

When available, the drawer's form sends `POST /api/workspaces` to that host through the host forward (dry run first). It can add the host entry for the owner when given its SSH target. Route and refusals: [host commands](../design/host-registry/specs/host-commands.md#replica-registration-and-the-owners-host-entry).

#### What a replica must not do

A replica must not originate owner-only task mutations or publish/restore the owner's live task set. Route those operations to the owner. See [multi-host setup](../../crates/orbit-core/assets/skills/orbit-setup/references/multi-host.md).

#### Close the replica's legacy friction reports

The role change also keeps the host's local friction corpus. List it on the replica, then close each legacy report:

```bash
orbit friction list --status open
orbit friction resolve <ID>
```

You can instead use an audited `orbit.friction` action `update` with `status: resolved` and disposition evidence. These operations resolve only existing records in the replica's local workspace partition. The owner's records are untouched even when IDs collide.

New reports, reopening, and actual re-homing still require owner authority. No owner connection or store migration is needed to close local legacy reports. See [friction lifecycle](../../crates/orbit-core/assets/skills/orbit/references/friction-lifecycle.md#closing-legacy-records-on-a-replica) for tool inputs and audit behavior.

### 3. Transfer remaining tasks from evidence, not by copying the store

**Do not rsync `~/.orbit/orbit.db` or task bundles between machines as a substitute.** Publication restore is same-authority recovery, not cross-host ownership transfer. See [state-and-backup.md](./RB-17-state-and-backup.md) and [task-publication.md](./RB-19-task-publication.md).

On the demoted host, after drains are quiet:

```bash
orbit task export --ids <task-id>,<task-id> -o <archive>
# or, when the whole remaining set should move:
orbit task export --all -o <archive>
```

On the owner:

```bash
orbit task import <archive> --on-conflict=renumber
```

Use `--on-conflict=owner-wins` only for a repeatable mirror of IDs the owner already minted.

### 4. Restore pruned selectors only from recorded history

A selector is a file or directory path a task declares as its scope. Filesystem-missing selectors are valid declarations. Do not delete them, and do not guess replacements. Inspect first:

```bash
orbit task lint <task-id>
orbit task lint
```

Re-declare selectors an **older prune recorded in that task's history**:

```bash
orbit task lint <task-id> --restore-pruned
orbit task lint --restore-pruned
```

`--restore-pruned` never invents scope. Unrestorable entries stay unrestorable: supply your own `context_files` yourself.

#### How lint reads missing paths in a description

- Simple comma brace groups expand, including multiple groups, up to 64 resulting paths. Each missing member is reported separately.
- Malformed, nested or larger patterns are checked literally.
- A path immediately introduced by `create`, `create a`, `create file`, `create a file`, `new file`, `e.g.`, `for example` or `such as` is treated as a creation target or example.
- A path after `to` is a destination when `move` or `rename` appears in the preceding six words on that line.
- Matching ignores case and surrounding Markdown quotes, parentheses, commas and colons.

These local markers exempt only that occurrence: move sources and unmarked missing references still report errors. This description heuristic does not change declared selector validation.

#### How a task with no selectors is admitted

Empty context holds no context lock. The task pilot is the routine that prepares a task's selectors and crew before it runs.

| Who runs the task | What happens to a selector-free backlog task |
|---|---|
| Distributed pull admission, an explicit ship, or a single-slot local drain | Admitted on the next pass. |
| A local drain or ship with more than one slot | Waits for this host's task pilot to prepare it (`awaiting_footprint`), then runs only alone (`awaiting_exclusive_slot`). |
| The same, when an operator tagged the task `readiness-waived` or no preparation routine is enabled | Admitted like ready work, beside other editing work, with no file lock or whole-tree reservation. |

Undeclared edit conflicts are handled at landing by rebase and conflict repair. Operator task-scope reservation still requires a declared surface. A live task-pilot preparation (its reservation from prepare, then its checkpoint) still holds its tasks until that run settles.

#### Reservation expiry on a pulled claim

Reservation TTL on a pulled claim is 14,400 seconds (four hours). Expiry does **not** revoke the claim, admit another worker, or shrink the frozen non-pruned footprint. Status-derived locks on `in-progress` and `review` tasks keep the declared selectors, including files that do not exist yet.

#### Widening a claim's footprint

A claimed implementer may add files anywhere the work requires. The frozen footprint is a scheduling hint, not a delivery gate.

- Every added path the footprint does not cover becomes a widening request. It is derived from the final Git candidate, not from the implementer's reported selectors.
- The owner independently checks the diff and accepts the widening, even when another live claim, in-progress/review selector or reservation names the path.
- Acceptance records exact file selectors, a `context_files_widened` history entry and the enlarged live claim. The original receipt stays immutable.
- Only Git or `.orbit` metadata, environment files, symlinks and malformed paths are refused, with exact paths.
- Protected metadata names and environment patterns (including `.envrc`) ignore ASCII case on every host. `.Orbit/`, `.GIT/`, `.ENV` and `.Env.local` are refused even on Linux.

Both peers require the same protocol revision (currently 10; widening arrived in 3).

### 5. Establish SSH owner access (no destination callers file)

SSH login to the owner **is** owner access. There is no `~/.orbit/mcp-callers.toml`, forced-command acceptance, KeyBound proof, or replacement destination identity registry. `--remote-caller-machine-id` is an attribution label, not a credential.

On the follower, register the owner and serve federation from the caller:

```bash
orbit host add <owner-ssh-target>
orbit host list            # owner reachable, same binary_version and protocol_fingerprint
orbit mcp init --federated --client <client>
orbit mcp serve --mode federated --operator
```

Without `--operator` on the **calling** side, remote sessions hold `agent`. Managed agent sessions cannot acquire operator by changing tool input or launching a privileged child.

To deny a caller, remove its key from the owner's `~/.ssh/authorized_keys`. Details: [remote-access-mcp.md](../../crates/orbit-core/assets/skills/orbit-setup/references/remote-access-mcp.md).

### 6. Read-only probe (never a health check for admission)

**Do not call pull as a health check.** A pull is an admission, and an admitted claim is real work the owner holds until it settles.

Run the diagnostic CLI on the **owner**, locally or through an operator SSH shell. Both `orbit.drain.probe` and `orbit.drain.receipt.lookup` require an identified caller (`agent` or `operator`). A non-interactive shell uses an agent envelope or `ORBIT_OPERATOR=1`.

```bash
orbit tool run orbit.drain.probe --input '{
  "caller_version": "<this-binary-version>",
  "caller_schema": 10,
  "caller_before_pr": false
}'
```

The probe reports:

- the owner machine, binary version, and distributed-drain protocol schema `10`;
- this session's capabilities and the diagnostic caller machine;
- the owner-resolved ship configuration (`ship.before_pr`, `ship.before_landing`);
- `review`: the review switches with their sources, meaning before-PR and before-landing on/off and minutes, and after-landing enabled with its next batch due.

Declaring version, schema, or `caller_before_pr` also reports the **first refusal admission would raise**, in admission order.

The probe creates no receipt, reservation, claim, or task. A replica destination refuses the tool instead of answering about itself, naming its owner. Run the diagnostic CLI there. The follower runtime uses its internal owner selector.

#### Refusals you may see

Do not work around these.

| Error | Meaning |
|---|---|
| `capability_refused` | Destination is a replica, or the session lacks agent/operator identity |
| `version_mismatch` | Caller binary version differs from the owner |
| `protocol_skew` | Caller and owner request fingerprints differ (or the owner predates fingerprints); refused before pull, with both fingerprints in the diagnosis |
| `protocol_mismatch` | Legacy probe report for differing integer revisions; current followers surface typed `protocol_skew` |
| `ship_mode_unsupported` | A remote caller targeted a local-only ship workspace |
| `before_pr_unsupported` | Owner's `review.timing` is `before_pr` or `before_landing` and it ships local-only, or the executor's leaf does not run the review gate (an older binary) |

### 7. Receipt lookup after uncertainty

A receipt is historical evidence, not current execution authority. `not_found` is not proof an earlier request cannot still arrive, and it never licenses a replacement request under a new ID.

```bash
orbit tool run orbit.drain.receipt.lookup --input '{
  "request_id": "<request-id>"
}'
```

It returns one of:

- `found`: the original receipt plus the current claim phase;
- `expired`: a non-reusable tombstone;
- `not_found`.

Naming another machine's namespace requires operator capability:

```bash
ORBIT_OPERATOR=1 orbit tool run orbit.drain.receipt.lookup --input '{
  "request_id": "<request-id>",
  "machine_id": "<other-machine-id>"
}'
```

#### How long receipts are kept

- Idle receipts compact to permanent tombstones in v1. Unsettled claims keep full receipts. Do not delete request rows by age.
- At the shipped 60-second idle sleep (`idle_sleep_seconds`), one drain leaves 1,440 request identities per day even after compaction.
- Stop a refill pass after the first idle response. The next poll uses a **new** request ID.
- The follower's own copy is bounded. When it allocates a new request it prunes its idle and refused rows to the newest 10,000, about a week of one drain's polls. Settled claims are never pruned.

## Verification

On the owner:

```bash
orbit --version
orbit workspace show
orbit doctor
orbit config get review.timing
ORBIT_OPERATOR=1 orbit tool run orbit.drain.probe --input '{
  "caller_version": "<owner-version>",
  "caller_schema": 10,
  "caller_before_pr": false
}'
ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims --input '{"state":"active"}'
curl -s -H 'Host: localhost:7878' http://localhost:7878/api/distributed/claims?workspace=<workspace-id>
```

The claim listing filters to active claims with `state: "active"` (or to one task with `task_id`); an unfiltered listing also includes settled history and may be large.

From a follower session aimed at the owner selector, repeat the probe with that follower's `orbit --version`. Confirm:

- versions and schema match;
- the probe admits (`admits: true`) based on owner-side checks only (version, schema, and ship mode), not on follower crew resolution: a follower that cannot resolve the owner's review crew still sees `admits: true` when those checks pass;
- with the owner's `review.timing` at `before_pr` or `before_landing`, the follower checks the owner's review crew locally after the probe admits — at `orbit run auto --pull` submission preflight (and the `orbit workspace readiness` `owner-probe` row) and on each pull-drain refill pass — and refuses with `before_pr_reviewer_unavailable` when that crew cannot be resolved there; a resolvable crew shows as runnable in the follower's drain (`Crews:` in `orbit run show <drain-run>`);
- the probe created no task, reservation, or claim (`orbit task locks list` unchanged);
- `orbit job resume` of a known claimed leaf still refuses;
- no leftover callers file is treated as an ACL.

After starting a drain ([step 8](./RB-37-follower-drain.md#8-start-the-followers-pull-drain)), confirm the first claim end to end:

- The owner's `orbit.drain.claims` shows it `running` on the follower's machine.
- The follower's `orbit run show <leaf-run-id>` shows the claimed PR leaf and its `Claim:` line.
- After handoff, the owner task is in `review` with the PR attached and nothing merged.
- With before-PR review on, the owner task also carries `review-gate.json` and the reviewer's verdict comment.
- With before-PR review on, the follower's audit holds one brokered `orbit.task.artifact` action `get` and one `orbit.task.artifact` action `put` for the leaf. The smoke procedure in the [claimed-review artifacts runbook](./RB-03-claimed-review-artifacts.md) reads them.

## Rollback

**Preserve schedule files. Do not bulk-disable routines as cleanup.**

1. Stop the follower's drain:

   ```bash
   orbit run auto --stop
   ```

2. Let its live leaves settle, or cancel them. Each cancelled leaf settles its claim as a failure. Recover those claims on the owner's dashboard.
3. Leave the replica registered but idle.

Restore the demoted host as an owner only by a deliberate, documented re-init after quiescing the current owner. This runbook does not perform that reversal.
