# Workspace tuning: keeping a task out of the drain

## Keeping a task out of the drain (`no-drain`)

Use the reserved `no-drain` task tag when an interactive session owns a
task and no automatic drain should pick it up. It is a tag, not a policy
key: there is no exclusion list to configure.

- **Apply it** with `hold: {reason, until}` in `orbit.task.add` or
  `orbit.task.update`. Supply a reason and a release condition as single-line
  text. The write adds `no-drain`. If you also send a replacement tag list,
  include `no-drain` and every tag to keep. Tag-only writes remain supported.
- **Automatic admission skips it.** `orbit run auto` drains, pull-drain
  followers and any other automatic admission pass never admit a backlog
  task carrying the tag.
- **Automatic approval skips it too.** Drain-window auto-approval never
  approves a proposed task carrying the tag, even with a clean
  assessment; the hold is recorded under the tag's reason. An assessment
  pass may still assess the task.
- **Explicit dispatch still works.** Claiming the task to `in-progress`
  by hand and running it with an explicit single-task dispatch
  (`orbit run ship <task-id>`) both still work.
- **Release it** with `orbit.task.update` and `hold: {}`, or by sending
  the full tag list without `no-drain`. This clears the record and takes the
  tag out of the next admission decision.
- **Verify the exclusion** with `orbit run readiness` and the
  backlog-exclusion listing: an excluded task is reported with the
  tag's reason (`no_drain_tag`), with the recorded reason and release condition
  when supplied. Re-run the check to confirm that releasing the hold removed
  that exclusion.
