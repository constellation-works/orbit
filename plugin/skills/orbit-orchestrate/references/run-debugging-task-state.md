# Match a run to its task state

## Historical agent invocations

Operator invocations and delegated explorers are no longer submitted. Stored
runs keep their answers and captured output, read with `orbit run show <RUN_ID>`
and `orbit run logs <RUN_ID>`. An old trusted-host admission cannot authorize a
new run or a resume; use a task workflow for new work.

## Check Task State

```bash
orbit tool run orbit.task.show --full --input '{"id":"<task_id>"}'
```

Check status/history, plan/execution_summary, comments, workspace_path, external_refs/PR metadata, dependencies/resolved_dependencies. If implementation succeeded but a later step failed, the task may already hold a useful execution summary — preserve it.

### Replay task-pilot assessment (operator only)

When an acceptance criterion depends on task-pilot behavior, replay it on the
operator path with disposable fixture tasks, filed through the normal task flow
so they land in `proposed`. Tag each `no-drain` and `no-auto-approve`, which
keeps automatic drains and proposed-task approval away while still allowing
pilot assessment. Include a fixture expected to produce the promotion hold and
a control whose complete, selectable request should not be held.

For each fixture, request a full assessment with operator authority, then
inspect the task and its attention view:

```bash
ORBIT_OPERATOR=1 orbit task repilot <id> --full
orbit task show <id>
orbit attention --kind pilot_warning --task <id> --json
```

Compare the assessment and any `pilot_warning` promotion hold with the
expected outcome; the control should have no pilot warning. After recording
the results, archive every fixture with `orbit task archive <id>`.
