---
title: Scheduling YAML
description: "Choose a scheduling definition and configure shared triggers."
reader: "An operator writing a scheduling definition."
question: "Which scheduling file do I need, and what do they share?"
---

Use an [auto-task file](/reference/auto-task-yaml/) to file tasks, or a [routine file](/reference/routine-yaml/) to start catalog jobs. [Routines and auto-tasks](/concepts/scheduling/) explains the model, and [Schedule recurring work](/how-to/recurring-work/) covers the clock.

Both files live under `.orbit/` in a checkout, which Git ignores, so a definition applies to that checkout on that machine. A file with an unknown key or an invalid value is skipped; it never fires with defaults.

## Names and `enabled`

A name uses lowercase letters, digits, `-` and `_`, starting with a letter or digit.

| | Auto-task | Routine |
|---|---|---|
| Path | `.orbit/auto_tasks/<name>.yaml` | `.orbit/routines/<file>.yaml` (`.yml` is also read) |
| Name rule | The file stem equals `name`. | `name` is unique across every routine on this host. The file stem can differ. |
| `enabled` absent | Enabled | Enabled |

`enabled: false` keeps the file and its history. From the CLI:

```bash
orbit auto-task toggle <name> off   # disable an auto-task; on enables it
orbit routine disable <name>        # disable a routine; enable reverses it
orbit routine pause <name>          # this machine only, not in the file; resume clears it
```

`orbit workspace init` seeds the shipped definitions. The `worktree-gc` and `task-pilot` routines start enabled, and the rest start disabled, including the `host-health` auto-task. A seeded routine is named `<stem>-<workspace>`; `orbit routine list` prints the names. `orbit workspace sync` refreshes a seeded file without turning a routine on. It does turn off a `host-health` auto-task that no operator has configured; `orbit auto-task toggle host-health on` turns it on and keeps it on.

A replica checkout schedules only a cron routine whose target is the worktree-GC or store-GC job. A delivery, state or condition trigger stays with the owner, even on those jobs.

## Definition fields

<a id="auto-task-definitions"></a>
[Auto task definitions](/reference/auto-task-yaml/#auto-task-definitions).

<a id="one-schedule"></a>
[One schedule](/reference/auto-task-yaml/#one-schedule).

<a id="template-fields"></a>
[Template fields](/reference/auto-task-yaml/#template-fields).

<a id="dedupe"></a>
[Dedupe](/reference/auto-task-yaml/#dedupe).

<a id="preconditions"></a>
[Preconditions](/reference/auto-task-yaml/#preconditions).

<a id="completion-evidence"></a>
[Completion evidence](/reference/auto-task-yaml/#completion-evidence).

<a id="routine-definitions"></a>
[Routine definitions](/reference/routine-yaml/#routine-definitions).

<a id="one-trigger"></a>
[One trigger](/reference/routine-yaml/#one-trigger).

<a id="state-triggers"></a>
[State triggers](/reference/routine-yaml/#state-triggers).

<a id="blocked-tasks-final-recovery-decides"></a>
[Blocked tasks final recovery decides](/reference/routine-yaml/#blocked-tasks-final-recovery-decides).

<a id="delivery-routine"></a>
[Delivery routine](/reference/routine-yaml/#delivery-routine).

## Delivery triggers

`schedule.deliveries_landed` on an auto-task and `trigger.deliveries_landed` on a routine use the same object. It watches verified landings on one branch.

```yaml
schemaVersion: 1
name: landed-batch-review
enabled: false
schedule:
  deliveries_landed:
    branch: main
    threshold: 3
    max_wait_minutes: 360
    coverage: landed_code_review_v1
    max_items: 20
    retries: 1
template:
  title: Review a landed batch
  acceptance_criteria:
    - Each delivery in the batch has a verdict.
```

| Field | Required | Meaning |
|---|---|---|
| `branch` | Yes | Branch to watch. No leading `-` and no spaces. |
| `threshold` | Yes | Fire once this many uncovered deliveries are pending. 1 through `max_items`. |
| `max_wait_minutes` | Yes | Also fire when the oldest pending delivery has waited this long. Greater than 0. |
| `coverage` | Yes | `landed_code_review_v1` or `scoped_security_review_v1`. Under `scoped_security_review_v1`, the security coverage fires at once on a delivery that touches a trust boundary or an unmapped path, without waiting for `threshold` or `max_wait_minutes`. A delivery that only touches low-risk paths mints no security task. Under `landed_code_review_v1`, `threshold` and `max_wait_minutes` decide when review is due; a `security_policy` adds the risk check in [Ordinary coverage with a security policy](#ordinary-coverage-with-a-security-policy). |
| `max_items` | No | Deliveries in one batch, oldest first. Default 50, at most 50. |
| `retries` | No | Extra attempts after one that closed without accepted evidence. Default 0, at most 5. Each retry waits 5 minutes, and the budget ends 24 hours after the batch is frozen. |
| `security_policy` | No | Workspace extensions to the built-in path rules: `boundaries` (extra relative globs per trust boundary; `unmapped` is not configurable) and `low_risk_paths` (extra relative globs, used only when no trust boundary matched). Built-in boundaries always win. Accepted with either coverage; see [Ordinary coverage with a security policy](#ordinary-coverage-with-a-security-policy). Changing it leaves the existing consumer held with its debt retained. Settings adoption refuses with `security_policy_changed`. Restore the recorded definition to resume observation with its debt intact; to move to a new policy, follow [security-policy migration guidance](/how-to/recurring-work/#move-to-a-new-security-policy). |
| `owner_machine` | No | A machine id from `orbit host list`. Default: the workspace's registered owner. |

`orbit auto-task add --deliveries-landed '<JSON>'` takes the same fields and writes the
file disabled. For a new disabled definition with no recorded state,
`orbit auto-task show <name> --preview` lets you inspect the resolved owner, but
returns `disabled` without reading the branch head, so it cannot show a proposed
baseline. Resolve ownership before enabling. Once the owned definition is
enabled and before its first real evaluation records state, preview projects the
configured branch head as `would_baseline` without writing it. After a baseline
is recorded, preview reports that baseline and any existing debt.

- **Baseline.** The first evaluation records the current branch head and ignores older history.
- **Source.** With an `origin` remote, Orbit observes `origin/<branch>`, and a failed fetch waits and retries. With no remote, it observes the local branch.
- **Exclusions.** Under `landed_code_review_v1`, a landing with a passed before-PR review certificate does not count toward `threshold`. A certificate never excludes a landing from `scoped_security_review_v1`.
- **Owner.** Only the resolved owner files new work; other machines list the definition as `skipped`. With no resolvable owner it reports `ownership_unresolved`: register the workspace owner or set `owner_machine`.

`coverage: integrated_qa_v1` is retired. Existing files still load, but `orbit auto-task add` and `update` refuse it. The shipped `delivery-code-review` definition is seeded disabled.

`orbit auto-task recover` and `orbit auto-task reset` repair a stalled delivery consumer. See [Repair a delivery-triggered definition](/how-to/recurring-work/#repair-a-delivery-triggered-definition).

### Ordinary coverage with a security policy

A `security_policy` on `landed_code_review_v1` also classifies each landing by risk. Threshold and max wait still decide when a review is due, and the schedule adds these rules:

- **Due checks.** A pending landing that touches a trust boundary makes review due at once, with reason `security_boundary_triggered`. A pending landing on an unmapped path does the same, with reason `unmapped_security_change`. A landing that only touches low-risk paths does not; it counts toward `threshold` and `max_wait_minutes` as usual.
- **Exclusions.** A landing with a passed before-PR review certificate keeps its exclusion. It does not count toward `threshold`, is not classified, and cannot make review due at once.
- **Evidence.** Every batch frozen while the policy is set carries a security scope, including a batch whose landings are all low risk. Its `automation-coverage.json` must carry a `security` object alongside the ordinary review evidence, with:
  - `base` and `head` equal to the batch's revision range;
  - `affected_boundaries` equal to the boundaries the batch touches;
  - exactly one `boundary_evidence` entry per affected boundary, with a status other than `gap`, a non-empty `property` and `supporting_evidence`, and `examined_paths` that cover every changed path classified to that boundary;
  - `commit_coverage` that matches the batch's commits and their classifications;
  - no `unresolved_gaps`;
  - a `decision` of `clean` or `findings_recorded`, which must agree with the recorded findings:
    - `clean` is allowed only when the review recorded no findings: no delivery examination with a findings verdict, no `boundary_evidence` entry with status `finding_filed`, and no top-level `findings`. Any of these under `clean` is refused with `security_decision_inconsistent`.
    - `findings_recorded` requires at least one delivery examination with a findings verdict or one `finding_filed` boundary entry, and a `follow_up_owners` list that is nonempty with no blank entries. Each entry names the owner handle or private task ID that tracks the recorded findings. Without a finding, or with an empty list or a blank entry, the decision is refused with `security_decision_inconsistent`. Orbit's evidence template leaves `follow_up_owners` empty, so fill it in before you choose `findings_recorded`.
    - `incomplete`, `skipped` and `failed` never advance coverage; they are refused with `security_decision_not_certified`.

  Settlement refuses evidence that lacks the `security` object with `missing_security_report`.

## Condition triggers

`trigger.condition` on a routine and `schedule.condition` on an auto-task use the same object: a [CEL](https://github.com/google/cel-spec) predicate over the workspace's state. Each clock tick on the workspace owner evaluates it, and a subject fires once when the predicate becomes true: an auto-task files one task, a routine submits one run.

```yaml
schemaVersion: 1
name: release-prep
enabled: false
schedule:
  condition:
    scope: workspace
    when: >-
      board.eligible.empty && board.in_progress.count == 0 && board.open_runs.count == 0
      && (!has(self.last_fired) || now - self.last_fired > duration('72h'))
    for_minutes: 30
template:
  title: Prepare release
  tags: [release]
dedupe: skip_if_open
```

| Key | Default | Meaning |
|---|---|---|
| `scope` | Required | `task`: one subject per task the prefilter selects, bound as `task`. `workspace`: one subject; read `board`. `host` and `file` parse and are refused as `scope_unavailable`. |
| `when` | Required | The CEL predicate. It must be `bool`. |
| `rearm` | `!(when)` | The predicate that re-arms a fired subject. |
| `for_minutes`, `cooldown_minutes` | `0` | Hold before a fire, and minimum time between a subject's fires. At most 10080. |
| `max_fires_per_hour`, `max_fires_per_day` | `10`, `50` | Fire caps per definition. The daily cap is at least the hourly one. |
| `max_matches` | `20` | Matches admitted at enable, 1 through 1000. |
| `on_enable` | `baseline` | `baseline` or `fire_existing`: what enabling does with subjects already true. |
| `board_includes_own` | `false` | Count the definition's own filed tasks in `board`. |
| `hosts` | — | Host scope only. |
| `roots`, `glob`, `max_depth`, `settle_seconds`, `identity`, `hash_full_max_bytes`, `group_by`, `group_settle_seconds` | — | File scope only. |

### How a condition fires

Each subject is armed or fired. An armed subject fires when `when` has stayed true for `for_minutes`. A fired subject stays fired until `rearm` is true. A value that cannot be read, such as a `tasks['<ID>']` that does not exist, is unknown, not false: it never fires, never re-arms and restarts the hold.

- **Once.** A fire is recorded before its task or run is created, so a crash or a second clock cannot file it twice.
- **Enabling.** Enabling, or changing `when`, `rearm`, `for_minutes`, `scope`, the template or the job, marks subjects that are already true as fired without firing them, unless `on_enable: fire_existing`. An auto-task that would match more than `max_matches` subjects is refused; `orbit auto-task toggle <name> on --dry-run` shows the count. Such a routine stalls as `too_many_matches`.
- **Caps.** A fire past an hourly or daily cap, or inside a subject's cooldown, waits and fires when the cap allows.
- **Stalls.** A definition stalls as `oscillating` when a subject has fired three times in an hour, as `match_storm` when one pass finds more than `max_matches` new matches, and as `loop_suspected` when a fire's subject is itself at chain depth 5. A stalled definition fires nothing until you run `orbit automation clear-stall <name> --reason <text>`.
- **Dedupe.** A condition auto-task with `skip_if_open` waits while a task it filed is open, then files.

An auto-task template may use `{{subject.key}}`, `{{subject.fire_id}}`, `{{subject.revision}}`, and `{{subject.task.<field>}}` (task scope) or `{{subject.board.<field>}}` (workspace scope). A missing value renders as `(none)`. A routine's job input carries `subject` and `condition` (`fire_id`, `trigger`, `depth`, `subject`, `revision`).

### Guard a schedule with `when`

A cron, interval, delivery or state trigger can take a `when` guard: a workspace-scope CEL predicate, checked when the trigger is due. It cannot read `self`.

```yaml
schedule:
  cron: "0 9 * * 1-5"
  when: board.in_progress.count < 3
  guard_miss: wait
```

| Trigger | When the guard is false or unknown |
|---|---|
| `cron`, `every_minutes` | `guard_miss: wait` (default) keeps the slot due and fires the latest due slot once when the guard opens. On a routine it replaces `missed_run: skip`. `guard_miss: skip` records the slot as skipped. |
| `deliveries_landed` | The landed debt is kept and fires when the guard opens. |
| `state` | Due members are held and taken when the guard opens. |

Each held or skipped fire records `guard_false` or `guard_unknown`.

### What an expression reads

| Read | Fields |
|---|---|
| `task` (task scope) | `id`, `title`, `status`, `tags`, `type`, `priority`, `complexity`, `crew` (optional), `parent_id` (optional), `dependencies`, `created_at`, `updated_at`, `status_since`, `origin` (optional: `trigger`, `fire_id`, `depth`) |
| `tasks['<ID>']` | The same fields for one task. The index is a string literal. |
| `board` | `by_status['<status>']`, `by_tag['<tag>']` (literal keys), `drain_running`, and `eligible`, `backlog`, `in_progress`, `blocked`, `review` and `open_runs`, each with `count` and `empty` |
| `self` | `last_fired` (optional) and `fires_24h`. An auto-task also has `last_minted` and `last_minted_task` (optional), and, with a completion contract, `last_succeeded_at` (optional). |
| `auto_tasks['<name>']` | `last_succeeded_at` (optional): when the named auto-task's completion contract last accepted a result. The name is a string literal. |
| `now` | The evaluation time |

`last_succeeded_at` is absent until a result is accepted, so guard it: `!has(auto_tasks['release-prep'].last_succeeded_at) || now - auto_tasks['release-prep'].last_succeeded_at > duration('24h')`. A clause that reads it is unknown when the history cannot be read, the name is not a defined auto-task, or the auto-task declares no completion contract.

Statuses are spelled as stored: `proposed`, `backlog`, `in_progress`, `review`, `done`, `blocked`, `archived`, `rejected`, `someday`. Test an optional field before you read it: `has(task.origin) && task.origin.depth < 3`.

The language is a subset of CEL: literals, comparison and logic, `in`, `has()`, `size()`, `startsWith`, `endsWith`, `contains`, `lowerAscii`, `timestamp()` and `duration()` with their arithmetic and accessors, and `all`, `exists`, `exists_one`, `map` and `filter` over lists. `matches()`, map literals and other functions are refused.

### Load-time checks

A condition that fails a check fails to load. The error names the file, the clause (`trigger.condition.when`) and the line and column in the expression.

- The expression parses, every identifier and field exists in its scope, and the result is `bool`.
- A `task` scope has a top-level `&&` clause that limits the subjects: `task.status == '<status>'`, `task.status in [...]` or `'<tag>' in task.tags`.
- The expression is at most 4 KiB, 200 parse nodes and two nested comprehensions.

`orbit automation explain <name>` evaluates the condition over live state and writes nothing. It shows the matches, the closest misses and any stall. With `--subject <task ID>`, it shows each clause with the values it read. Use `routine:<name>` or `auto-task:<name>` when both kinds share a name.
