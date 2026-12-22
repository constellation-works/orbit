# Landing and jobs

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

### Jobs

The `jobs` right reaches any covered workspace on this host. Name the covered
workspace when it differs from your own.

- Call `orbit.pipeline.invoke` with `job_name` and explicit `input`.
  Using `default_input: true` with `workspace` requires an operator. To cancel
  a run, call `orbit.pipeline.cancel` with `run_id` and `confirm: true`.
  Resident cycle and drain jobs are reserved.
- A direct `orbit.pipeline.invoke` of `store_gc_pipeline` from a live
  cycle that lacks `jobs` is refused as `capability_denied` by the
  pipeline capability, because dispatch does not forward that call to
  the home broker.
- When the call is forwarded, it is refused as `resident_act_route`
  only after the earlier live home-broker checks
  pass: the `default_input: true` floor (`capability_denied`), an
  uncovered, unknown or ambiguous explicit `workspace` or an uncovered
  `workspaces` selector (`resident_scope_refused`), and, with
  `workspace` omitted, the deadline (`resident_right_refused`). Raise
  it as an act ([Acts](resident-cycle-authority.md#acts)).
