# Configuration: recovery settings

## Contents

- [Recovery settings](#recovery-settings)
  - [CI infrastructure reruns](#ci-infrastructure-reruns)

## Recovery settings

Read effective values with `orbit config show --all` before editing workspace
policy. The examples use installed commands; use the workspace's own generator
and authorized documentation checks for its files.

```toml
[workflow.generated_paths]
"generated-config-keys.json" = "orbit config keys --json > generated-config-keys.json"
```

The keys of `workflow.generated_paths` count as listed in
`workflow.unlocked_context_paths`: they take no context lock when the task has
at least one other path that remains locked. A leading `!` in that list keeps
what it matches locked, generated keys included, wherever it stands. Owner pull
admission and claim checks compare the resulting lock surface. A footprint made
entirely of otherwise unlocked entries, whether documents, generated paths or
both, keeps all its locks.

Generated paths have a separate recovery use: during conflict
recovery for a stopped rebase, the host takes each conflicting generated file
from upstream (the replayed side if upstream deleted it), runs each distinct
command once with the validation environment and stages its output. Ordinary
edits and conflict-free merges do not regenerate files. Relative globs use
`*` within a component and `**` across components; absolute paths and `..` are
refused. The agent resolves other files.

Each command has ten minutes; nonzero exit, timeout, remaining conflict
markers, or a change to HEAD, branch or index refuses the repair. Commands
must be trusted and must not stage or commit. Verify the certified
continuation's `regenerated_paths` and output.

```toml
[workflow]
unlocked_context_paths = ["**/*.md"]
# Example for config-documentation repairs: checks supported/effective policy.
unlocked_path_validation_commands = ["orbit config keys", "orbit config show"]
```

Unlocked paths control context locks, not edit permission. An all-matching
task still locks its entries. The globs are read when the process opens the
workspace. Keep code, build and CI definitions outside them.

For prose repairs, including conflict, step and final recovery, narrowing
compares the whole candidate tree with this run's last full pass of
`workflow.required_validation_commands`.
`workflow.unlocked_path_validation_commands` may narrow the pass only when
every changed path matches `workflow.unlocked_context_paths`, including its
`!` exclusions. Keys in `workflow.generated_paths` alone do not qualify a
path for narrowed validation.

A code change brought in by rebase requires the full list. The first
validation, a changed required list, another process resuming the run and a
claimed leaf all require a full pass. Empty narrowed commands keep the full
list.

Each validation log and step output records `validation_scope` (`full` or
`narrowed`, reason and compared trees); a narrowed pass never becomes the
comparison point and cannot satisfy completion evidence requiring the full
list. Verify that record, not an agent's account.

### CI infrastructure reruns

When every authenticated failure on a PR head is logged
infrastructure/transient, the watcher reruns the failed jobs instead of
starting a code-repair agent. The read-only
[GitHub evidence sweep](automation-built-in.md#github-evidence-sweeps) lists
such jobs under `infrastructure` without rerunning them.

One PR head gets at most 3 reruns. The first is immediate, then the waits are 60
and 120 seconds. Neither value has a key.

`workflow.ci_infrastructure_signatures` selects what counts: a failed job
matches only when a line it emitted starts with one of those prefixes. Declare
only failures a rerun can clear; anything else keeps its repair route. No
repair agent runs for a match.

`workflow.ci_infrastructure_retry.handoff_steps` covers a job that failed
while obtaining another job's output, whose log is often truncated or names no
failing command. Each entry is a step-name pattern matching the whole name,
case-sensitively, with `*` for any characters, such as
`["Download nextest archive part *", "Await the *"]`.

Orbit uses step names alone when every failed check on the PR head is answered
by an unsuccessful workflow job, all answering jobs belong to one workflow run,
and every unsuccessful job in that run has a `failure` conclusion and exactly
one reported failed step that matches a pattern. Default `[]` declares none.

When the shortcut does not apply, Orbit reads each ordinary workflow job
failure's log for classification. An unreadable log can leave a failure unknown.
Cancelled or timed-out jobs keep their conclusion-only route without reading
logs.

Behavior:

- The whole failure set must be logged infrastructure/transient; any
  candidate failure excludes it, including a candidate sibling beside a
  transient failure. Flaky failures, conclusion-only cancellation or timeout
  sets, and a failure whose log is only a ci-await timeout keep their existing
  single rerun instead of this budget.
- Reservations are durable per head across restarts and workflow runs,
  including unknown send outcomes. If no send outcome was recorded, later polls
  only observe the reservation. A new head gets its own budget.
- After a recorded first `ci_check_rerun_send_failed`, Orbit may attempt one
  more send under the same reservation after 60 seconds once a fresh
  authenticated read confirms the same workflow attempt is still completed. The
  error can be a refusal before any request was sent.
- Orbit claims that second send with `ci_check_rerun_second_send` before
  attempting it, so a crash observes without a third send. If the outcome stays
  unknown, inspect the run on GitHub, start the failed jobs again if needed,
  then retry the landing.
- The watch or completion deadline is never extended. Backoff uses durable
  reservation timestamps and avoids re-reading completed-job logs or
  authenticating another rerun while one is owed. Provider throttling uses the
  recorded read deferral and spends no attempt.
- Once the budget is spent, `ci_infrastructure_retry_exhausted` appears in
  task history naming `classification=transient` and the attempt count; no
  repair agent runs and the candidate stays in review. A passing retry resumes
  the existing observation with its merge authority unchanged.
- Inspecting or changing this policy grants no repair or merge authority.

Discover, read and, only where authorized to change policy (for example a
disposable fixture), set the keys:

```sh
orbit config keys | grep ci_infrastructure_retry
orbit config get workflow.ci_infrastructure_retry.handoff_steps
orbit config show --all | grep ci_infrastructure_retry
# Only where authorized to change policy:
orbit config set workflow.ci_infrastructure_retry.handoff_steps '["Await the *"]'
```

Confirm the exhausted-budget record in `orbit task show <task-id>` history.
Use `orbit config show --all` for effective values and provenance, and `orbit
doctor` to catch configuration errors before relying on a change.
