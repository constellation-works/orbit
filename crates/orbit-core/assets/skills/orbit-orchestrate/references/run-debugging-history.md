# Follow parent and child runs in history

## Contents

- [Check Parent And Child Runs](#check-parent-and-child-runs)
- [Settlement hydration](#settlement-hydration)

## Check Parent And Child Runs

A parent gate/auto run can fail through a child, and children can outlive a parent's gate failure:

```bash
orbit run history --json
orbit run show <run_id> --json
orbit run events <run_id> --json | rg '<run_id>|<task_id>'
```

Look for `input.task_ids` overlap between candidate runs, parent events invoking/waiting on another `jrun-*`, child run ids in gate/auto/`invoke_and_wait` step output, and parents still `pending`/`running` after a child failed. Report the run with the first real failure as primary, parent/child fallout separately.

A gate or auto run that failed only through its child records that leaf in its `--json` `root_cause` (`leaf_run_id`, `task_id`, `step`, `code`; null when it failed on its own); `orbit run history --state failed --incidents` shows one row per leaf, folded parents in `cascaded_run_ids`.

`orbit run history --failures` (not combinable with `--incidents`) shows one row per task and root cause: the root-cause run, its step and crew, the cause's full first line, and `orbit run show` for it (`--json`: `failures`). On a drain, `orbit run show` names the same root-cause run in the failed-leaf warning, states each task's current status, and omits the `orbit job resume` line once the task has left `blocked`.

None of these is a failure: a red base or a before-landing review awaiting a decision ends the run `held`; a cancelled child ends its waiting parents `cancelled`; a claimed leaf stopped by its provider's usage limit ends `held` with step code `provider_limit`, a message naming the provider and reset, and the claim returned to the owner. A CI sweep whose only gaps are run-scoped retryable collection errors succeeds with outcome `deferred` and a `deferred_count`.

Neither lists under `--state failed`; Incidents lists both under the `deferred` class.

A run an Orbit upgrade stopped at a step boundary ends `interrupted` with step code `upgrade_quiesce`; the clock resumes it once the generation settles.

This designed pause is no failure: `--failures` and `--incidents` drop it and parents echoing it, counting them in a top-level `upgrade_paused` (only when nonzero; one per root run; also printed as the `Upgrade-paused, not failures:` line); a plain history row carries `upgrade_paused: true`; the reliability counts report `upgrade_paused` outside the failure rate.

A claimed leaf's settlement reports `accounting.outcome: upgrade_paused` with reason `upgrade_quiesce`.

Other stops, such as `process_not_found` (worker lost or killed), stay failures — except a recorded host-manager stop: if the supervisor's recorded worker exit shows `systemd` sent the terminating signal with no memory-limit (`oom_kills`) or task-limit (`tasks_refused`) breach, reconciliation settles the orphan `held` with step code `operator_stopped`, excluded from `--failures`, `--incidents` and reliability counts.

An unknown, unreadable or other sender (including `orbit`), a signal-free exit, or a `systemd` signal after a memory- or task-limit breach stays an `interrupted` failure; `operator_stopped` never counts in a failure query, even if an earlier writer left a failure state.

Classification reads only an already-recorded exit row: reconciliation that beats the supervisor writes `interrupted` / `worker_terminated`, and the later exit note cannot change it. A run already holding an error when the upgrade stopped it keeps that cause and counts as failed.

`orbit run history --task <id>` lists runs whose `input.task_ids` array
contains the task or whose top-level `input.task_id` matches.
Call the MCP tool `orbit_run` with `action: "list"` to filter by task. The
default view takes `task_id` directly:

```json
{"action":"list","task_id":"<task-id>"}
```

The bounded view adds `view: "bounded"` and requires an explicit workspace
selector:

```json
{"action":"list","view":"bounded","workspace":"<selector>","task_id":"<task-id>"}
```

`orbit run history --json` prints `{"runs":[<job-run>]}`; `--failures` prints
`{"failures":[{task_id, run_id, step, crew, cause, show}]}`; it and `--incidents` add `upgrade_paused` when an upgrade paused a listed run.

ROLE says
how a run was submitted (top-level directly, child by a parent; older run ids read
unmarked). `--incidents` folds listed runs echoing one leaf into one row (the
leaf's, if listed): CASCADED counts them, `.cascaded_run_ids` names them.

`--failures` folds them per task and root cause: RUN_ID, STEP and CREW are the
root-cause run's; CAUSE is its one-line error, without ERROR's 60-character cap. `--no-reconcile` reports stored records as-is;
without it, stale-run reconciliation finalizes an orphaned pending or running run
as interrupted, releases its task reservations, and settles with their owner the
pull claims an ended drain or leaf left.

## Settlement hydration

Hydrate settled claims lacking leaf-run evidence: in `orbit run settlements
--no-reconcile --json`, such a claim's `run_evidence.provenance` is null (no
evidence row; its `build_state` and `root_cause_state` read `unrecorded` and say
nothing about the run).

Default hydration selects these after the supplied filters, independent of
follower reads, so a claim whose run is absent or follower unreachable still
takes a page slot and returns `absent` or `unreachable`. `--recheck` adds claims
holding evidence.

With `provenance` `settlement` or `hydrated`, evidence is held; an `unrecorded`
`build_state` or `root_cause_state` there means the leaf's run record had no
build or failing step — final, never hydrated. With `--recheck`, held evidence
stays immutable: no leaf run returns `no_leaf_run`, follower lookup `absent` or
`unreachable`, claim/run validation `mismatch`.

Only a valid observation past those checks returns `replayed` (identical) or
`conflict` (different). Listing settled claims needs no operator capability:
`orbit run settlements --since 7d --no-reconcile --json`.

Authority: `orbit run settlements-hydrate` is operator-only (on the owning host) and bounded; agent sessions, managed scans and claimed workers are refused. It writes only immutable `hydrated` evidence, changing no claim, task or run.

```bash
orbit run settlements-hydrate --follower-workspace <workspace> --task <task-id> --json
```

`orbit run settlements-hydrate --help` lists the filters (`--claim`, `--task`, `--machine`, `--since`), paging options and `--recheck`. Outcomes, claim matching and JSON shape: [the owner surface reference](../../orbit/references/setup/distributed-drain-owner-surface.md#read-only-owner-surface).

Verify the result:

- Read each row's `outcome`: `hydrated` — stored now; `replayed` — same evidence already held (with `--recheck`); `conflict` — different evidence held and stands, do not overwrite; `mismatch` — the follower's run is not the claim's bound terminal claimed-leaf job, or the leaf is still live (hydrate after it ends); `absent` — the follower holds no such run, legacy evidence stays `unrecorded`; `unreachable` — retry later; `no_leaf_run` — the claim has no leaf run.
- While `remaining` is nonzero, repeat with `--after <next_after_claim_id>` and the same filters.
- Reread `orbit run settlements --no-reconcile --json`: a hydrated claim's `run_evidence.provenance` reads `hydrated`. A field still `unrecorded` is final; do not fill it from the owner's record, a current build or the settlement text.

Hydration reads follower runs via the operator-only `orbit.run` action `observe` route: stored records, no reconciliation (including the discovery before the read) or mutation. A nonterminal leaf is a mismatch. Ordinary inspection, `orbit.run` action `show`, requires operator capability and refuses agent sessions.

On the owning host a shell can use `orbit run show <RUN_ID>`; the MCP route needs operator capability; both reconcile on open. Followers lacking the observe route cannot be hydrated safely.
