# Landing, jobs, auto-tasks and config

### Landing

To land, call `orbit.workflow` action `land` with the mandate's own workspace and the
`task_id` of a task in `review`. It
merges the task's delivery pull request under the forge's branch protection and
moves the task to `done`. Anything that holds it back answers
`task_landing_refused` with the reason and leaves the task in `review`: record it
as `refused`, and never merge any other way.

When a call's outcome is unknown,
repeat it: a pull request that already merged settles without merging again.
A task whose pull request is still open cannot be moved to `done` directly; the
update answers `resident_done_pr_open`.
Tasks you file stay `proposed` unless you hold `promote`. Name every task you
file or dispatch in the checkpoint's `actions[]`, so later cycles
can find it again.

### Jobs, auto-tasks and config

These rights reach any covered workspace on this host. Name the covered
workspace when it differs from your own.

- `jobs`: call `orbit.pipeline.invoke` with `job_name` and explicit `input`
  (for `store_gc_pipeline`, use `input: {}`). Using `default_input: true`
  with `workspace` requires an operator. To cancel
  a run, call `orbit.pipeline.cancel` with `run_id` and `confirm: true`.
  Resident cycle and drain jobs are reserved. Invocation of `store_gc_pipeline`
  ships on the leader approval list.
- `auto_task`: call `orbit.auto_task` with action `add` or `update`, when the
  cycle activity tool policy admits them. Both ship on the leader approval
  list. Neither mints a task immediately.
- `config`: call `orbit.config.set` with `key` as a plain dotted string, and
  `value` and `old_value` each as JSON text such as `"main"` or `true`
  (`old_value` is `null` when the key is unset). Every call ships on the leader
  approval list.
  - `old_value` is a binding: read the key first. A call whose key changed is
    refused as `consensus_lapsed`, and a held approval lapses the same way.
  - The write goes to the covered workspace's own `config.toml`.
  - A resident is refused any key under `consensus`, `acts`,
    `resident.seats`, `resident.default_rights`, `resident.keeper` or
    credentials as `resident_config_floor`.

For a held call, provide `consensus.reason`, `consensus.evidence` and
`consensus.undo` so the broker can open the request. Record its ID and wait for
approval.
