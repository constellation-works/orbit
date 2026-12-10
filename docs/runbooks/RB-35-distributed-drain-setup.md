---
id: RB-35-distributed-drain-setup
type: runbook
summary: Set up a distributed drain: keep one owner, register followers as replicas, transfer tasks, open SSH owner access, probe the owner, verify the setup and roll it back.
reader: "an operator making one host the owner of a repository and the others its followers"
question: "how do I set up one owner and its followers, check the setup, and undo it?"
tags: [operations, distributed-drain, multi-host]
paths: ["crates/orbit-core/src/unit/distributed/**", "crates/orbit-cli/src/command/task/lint.rs", "crates/orbit-core/src/app/task/context_repair.rs", "crates/orbit-web/src/api/distributed.rs"]
related_features: [distributed-drain, federated-mcp, host-registry, remote-access]
related_artifacts: []
last_validated: 2026-11-29
---

# Set Up an Owner and Its Followers for a Distributed Drain

Use this runbook to collapse a repository to one owner, register the other hosts as its followers, check the setup and undo it. Before you start, read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) and run [Inspect before mutating](./RB-36-distributed-drain-inspection.md) on every host.

## Procedure: owner and follower setup

### 1. Choose the owner and stop competing drains

On the host that will remain owner, keep its checkout as `owner`. On every
other host that currently owns a copy of the same logical workspace:

1. Stop owner-side admission: cancel or wait out `orbit run auto`
   windows on that host. Stopping a drain stops new
   admissions; it does not cancel live children.
2. Reconcile in-flight runs, pull requests, and reservations ([migration
   section](./RB-40-replica-cleanup.md#migration-recipe-leftover-epic-child-review-and-reservations)) **before** changing the role.
3. Move tasks that must keep their IDs, or drain them on the demoted host
   first.

Do not delete the `[machine]` table in `~/.orbit/config.toml`, `workspaces.json`, or the store to force
the switch.

### 2. Re-register the demoted checkout as a replica

From the follower checkout, using the **owner's** machine id:

```bash
orbit workspace init --role replica --owner <owner-machine-id>
orbit workspace show
orbit workspace role <workspace-id> replica --owner <owner-machine-id>
```

A checkout that is registered as an owner cannot be rebound in place: both
commands refuse with "refusing to rebind". Once its drains are quiet, drop the
registration (registry only; `.orbit` and its tasks stay) and register it again:
Capture its name with `orbit workspace show` before removal. Reuse that name
with `--name` during replica registration; when it was initialized without
`--name`, use the checkout directory name.

```bash
ORBIT_OPERATOR=1 orbit workspace remove <workspace-id>
orbit workspace init --role replica --name <original-workspace-name> --owner <owner-machine-id>
```

Check the replica with `orbit workspace readiness` (`--json` for the report
the dashboard reads from `/api/workspaces/<id>/replica-readiness`). Rows combine
existing registry and doctor checks with report-specific probes: the registry;
`owner-host`, which judges the `hosts` check for the selected owner's host
entry alone (`orbit doctor`'s `hosts` row judges every registered host, so the
two can disagree); `orbit doctor`'s `forge-remote`, `provider-auth`,
`clock-unit` and `pull-*` rows; the owner preflight `orbit run auto --pull`
runs (step 6); and live pull-window status. The `drain` row reads durable
running pull-drain records and ignores workers whose recorded PIDs have exited.
When the records and any needed stored pipeline state are readable, a verified
live worker (its PID is alive and its process start identity matches the saved
identity) reports a live window (`pass`), even if another worker's liveness is
unresolved. If no live window can be verified but a running worker has unknown
liveness or an unverifiable identity, the row warns (`warn`). If all recorded
running workers have exited, or there are no running pull-drain records, the
row is skipped (`skipped`) because no live window exists. An error reading the
drain records or a verified live worker's stored pipeline state also warns
(`warn`), including when that worker's PID and process start identity have been
verified. A failing row exits 1 and names its fix when the check has one.
The readiness owner preflight has one five-second budget for SSH, discovery
and both protocol probes. If it times out, check the owner's SSH route and
drain service and retry readiness. The other rows still report their results.

The dashboard registers the same replica from **Observe › Fleet › Workspaces**:
select the target host’s **Not here** or **Suggested** cell to open its drawer.
**Not here** alone does not guarantee a **Register here** form. It appears only
when exactly one owner reports its base branch and ship mode and the row has no
ownership conflict. Resolve the owner claim if the drawer says **Conflict**. If
it says **Owner details unavailable**, make sure exactly one owner reports its
base branch and ship mode, then reopen the cell. That form is the
pre-submission state. Reopening the same still-unreported cell after submitting
shows the in-flight or completed receipt under **Register here** without a new
registration command: the receipt is retained even when the row is now
conflicting or owner details are unavailable. When available, the drawer’s
form sends `POST /api/workspaces` to that host through the host forward (dry run
first), and can add the host entry for the owner when given its SSH target.
Route and refusals:
[host commands](../design/host-registry/specs/host-commands.md#replica-registration-and-the-owners-host-entry).

`workspace init` and `workspace role` print the recorded role and owner
(`--format json` carries `role` and `owner_machine_id`). A replica role always
needs `--owner`; the refusals name the flag and say the id is the owner's
`machine.id`. `workspace role` validates or reasserts; it is not a takeover. A replica must
not originate owner-only task mutations or publish/restore the owner's live
task set. Route those operations to the owner. See
[multi-host setup](../../crates/orbit-core/assets/skills/orbit-setup/references/multi-host.md).

The role change also keeps the host's local friction corpus. List it on the
replica with `orbit friction list --status open`, then close each legacy report
with `orbit friction resolve <ID>` or an audited `orbit.friction` action `update` with
`status: resolved` and disposition evidence. These operations resolve only
existing records in the replica's local workspace partition; the owner's
records are untouched even when IDs collide. New reports, reopening, and actual
re-homing still require owner authority. No owner connection or store migration
is needed to close local legacy reports. See
[friction lifecycle](../../crates/orbit-core/assets/skills/orbit/references/friction-lifecycle.md#closing-legacy-records-on-a-replica)
for tool inputs and audit behavior.

### 3. Transfer remaining tasks from evidence, not by copying the store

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

Use `--on-conflict=owner-wins` only for a repeatable mirror of IDs the owner
already minted. Do not rsync `~/.orbit/orbit.db` or task bundles between
machines as a substitute. Publication restore is same-authority recovery, not
cross-host ownership transfer; see [state-and-backup.md](./RB-17-state-and-backup.md)
and [task-publication.md](./RB-19-task-publication.md).

### 4. Restore pruned selectors only from recorded history

Filesystem-missing selectors are valid declarations. Do not delete them, and
do not guess replacements. Inspect first:

```bash
orbit task lint <task-id>
orbit task lint
```

Description path checks expand simple comma brace groups (including multiple
groups), up to 64 resulting paths, and report each missing member separately.
Malformed, nested or larger patterns are checked literally. A path immediately
introduced by `create`, `create a`, `create file`, `create a file`, `new file`,
`e.g.`, `for example` or `such as` is treated as a creation target or example.
A path after `to` is a destination when `move` or `rename` appears in the
preceding six words on that line. Matching ignores case and surrounding Markdown
quotes, parentheses, commas and colons. These local markers exempt only that
occurrence: move sources and unmarked missing references still report errors.
This description heuristic does not change declared selector validation.

Re-declare selectors an **older prune recorded in that task's history**:

```bash
orbit task lint <task-id> --restore-pruned
orbit task lint --restore-pruned
```

`--restore-pruned` never invents scope. Unrestorable entries stay unrestorable;
supply own `context_files` yourself. Empty context holds no context lock.
Distributed pull admission, an explicit ship and a single-slot local drain
admit selector-free backlog tasks on the next pass. A local drain or ship with
more than one slot waits for this host's task pilot to prepare one
(`awaiting_footprint`), then runs it only alone (`awaiting_exclusive_slot`),
unless an operator tagged it `readiness-waived` or no preparation routine is
enabled: either waiver admits it like ready work, beside other editing work,
with no file lock or whole-tree reservation. Undeclared edit conflicts are
handled at landing by rebase and conflict repair. Operator task-scope reservation
still requires a declared surface. A live task-pilot preparation (its reservation
from prepare, then its checkpoint) still holds its tasks until that run settles.

Reservation TTL on a pulled claim is 14,400 seconds (four hours). Expiry does
**not** revoke the claim, admit another worker, or shrink the frozen
non-pruned footprint. Status-derived locks on `in-progress` and `review` tasks
keep the declared selectors, including files that do not exist yet.

A claimed implementer may add files anywhere the work requires; the frozen
footprint is a scheduling hint, not a delivery gate. Every added path the
footprint does not cover becomes a widening request, derived from the final Git
candidate rather than the implementer's reported selectors. The owner
independently checks the diff and accepts the widening even when another live
claim, in-progress/review selector or reservation names the path. Acceptance
records exact file selectors, a `context_files_widened` history entry and the
enlarged live claim; the original receipt stays immutable. Only Git or `.orbit`
metadata, environment files, symlinks and malformed paths are refused, with
exact paths. Protected metadata names and environment patterns (including `.envrc`)
ignore ASCII case on every host: `.Orbit/`, `.GIT/`, `.ENV` and `.Env.local`
are refused even on Linux. Both peers require the same protocol revision (currently 10;
widening arrived in 3).


### 5. Establish SSH owner access (no destination callers file)

SSH login to the owner **is** owner access. There is no
`~/.orbit/mcp-callers.toml`, forced-command acceptance, KeyBound proof, or
replacement destination identity registry. `--remote-caller-machine-id` is an
attribution label, not a credential.

On the follower, register the owner and serve federation from the caller:

```bash
orbit host add <owner-ssh-target>
orbit host list            # owner reachable, same binary_version and protocol_fingerprint
orbit mcp init --federated --client <client>
orbit mcp serve --mode federated --operator
```

Without `--operator` on the **calling** side, remote sessions hold `agent`.
Managed agent sessions cannot acquire operator by changing tool input or
launching a privileged child. To deny a caller, remove its key from the
owner's `~/.ssh/authorized_keys`. Details:
[remote-access-mcp.md](../../crates/orbit-core/assets/skills/orbit-setup/references/remote-access-mcp.md).

### 6. Read-only probe (never a health check for admission)

Run the diagnostic CLI on the **owner**, locally or through an operator SSH
shell. Both `orbit.drain.probe` and `orbit.drain.receipt.lookup` require an
identified caller (`agent` or `operator`). A non-interactive shell uses an
agent envelope or `ORBIT_OPERATOR=1`.

```bash
orbit tool run orbit.drain.probe --input '{
  "caller_version": "<this-binary-version>",
  "caller_schema": 9,
  "caller_before_pr": false
}'
```

The probe reports owner machine, binary version, distributed-drain protocol
schema `8`, this session's capabilities, diagnostic caller machine,
owner-resolved ship configuration (`ship.before_pr`, `ship.before_landing`),
and `review`: the review switches with their sources — before-PR and
before-landing on/off and minutes, after-landing enabled and its next batch
due. Declaring version, schema, or `caller_before_pr`
also reports the **first refusal admission would raise**, in admission order. It creates no receipt, reservation, claim, or
task. A replica destination refuses the tool instead of answering about
itself, naming its owner. Run the diagnostic CLI there; the follower runtime
uses its internal owner selector. Do not call pull as a health check: a pull is an admission, and an
admitted claim is real work the owner holds until it settles.

Expected refusals you may see (and must not work around):

| Error | Meaning |
|---|---|
| `capability_refused` | Destination is a replica, or the session lacks agent/operator identity |
| `version_mismatch` | Caller binary version differs from the owner |
| `protocol_skew` | Caller and owner request fingerprints differ (or the owner predates fingerprints); refused before pull, with both fingerprints in the diagnosis |
| `protocol_mismatch` | Legacy probe report for differing integer revisions; current followers surface typed `protocol_skew` |
| `ship_mode_unsupported` | A remote caller targeted a local-only ship workspace |
| `before_pr_unsupported` | Owner's `review.timing` is `before_pr` or `before_landing` and it ships local-only, or the executor's leaf does not run the review gate (an older binary) |

### 7. Receipt lookup after uncertainty

A receipt is historical evidence, not current execution authority.
`not_found` is not proof an earlier request cannot still arrive, and it never
licenses a replacement request under a new ID.

```bash
orbit tool run orbit.drain.receipt.lookup --input '{
  "request_id": "<request-id>"
}'
```

Returns `found` (original receipt plus current claim phase), `expired`
(non-reusable tombstone), or `not_found`. Naming another machine's namespace
requires operator capability:

```bash
ORBIT_OPERATOR=1 orbit tool run orbit.drain.receipt.lookup --input '{
  "request_id": "<request-id>",
  "machine_id": "<other-machine-id>"
}'
```

Idle receipts compact to permanent tombstones in v1. Unsettled claims keep
full receipts. Do not delete request rows by age. At the shipped 60-second
idle sleep (`idle_sleep_seconds`), one drain leaves 1,440 request identities per
day even after compaction. Stop a refill pass after the first idle response; the
next poll uses a **new** request ID. The follower's own copy is bounded: when it
allocates a new request it prunes its idle and refused rows to the newest
10,000 (about a week of one drain's polls). Settled claims are never pruned.

## Verification

On the owner:

```bash
orbit --version
orbit workspace show
orbit doctor
orbit config get review.timing
ORBIT_OPERATOR=1 orbit tool run orbit.drain.probe --input '{
  "caller_version": "<owner-version>",
  "caller_schema": 9,
  "caller_before_pr": false
}'
ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims --input '{}'
curl -s -H 'Host: localhost:7878' http://localhost:7878/api/distributed/claims?workspace=<workspace-id>
```

From a follower session aimed at the owner selector, repeat the probe with
that follower's `orbit --version`. Confirm:

- versions and schema match;
- the probe admits (`admits: true`), and with the owner's `review.timing`
  at `before_pr`, the follower's drain lists the owner's review crew as runnable
  (`Crews:` in `orbit run show <drain-run>`);
- the probe created no task, reservation, or claim (`orbit task locks list`
  unchanged);
- `orbit job resume` of a known claimed leaf still refuses;
- no leftover callers file is treated as an ACL.

After starting a drain ([step 8](./RB-37-follower-drain.md#8-start-the-followers-pull-drain)), confirm the first claim end to end: the
owner's `orbit.drain.claims` shows it `running` on the follower's machine,
the follower's `orbit run show <leaf-run-id>` shows the claimed PR leaf and its `Claim:` line, and
after handoff the owner task is in `review` with the PR attached and nothing
merged. With before-PR review on, the owner task also carries
`review-gate.json` and the reviewer's verdict comment, and the follower's
audit holds one brokered `orbit.task.artifact` action `get` and one
`orbit.task.artifact` action `put` for the leaf (the smoke procedure in the
[claimed-review artifacts runbook](./RB-03-claimed-review-artifacts.md) reads
them).

## Rollback

Stop the follower's drain with `orbit run auto --stop` and let its live
leaves settle, or cancel them (each cancelled leaf settles its claim as a
failure) and recover their claims on the owner's dashboard. Leave the replica registered but idle. Restore the
demoted host as an owner only by a deliberate, documented re-init after
quiescing the current owner — this runbook does not perform that reversal.
Preserve schedule files; do not bulk-disable routines as cleanup.
