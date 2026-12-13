---
type: context
summary: "Which crew does Orbit's own work, such as task piloting and recovery, and how to choose it with a pool for each purpose."
created_date: 2026-12-10
reader: "an operator choosing which crew handles Orbit's own work, such as task piloting and failure recovery"
question: "which crew does Orbit's own work, and how do I choose it?"
---

# Crew pools for Orbit's own work

Orbit's own work draws its crew from the pool for its purpose, which you set in `workflow.purpose_crews`. Most purposes fall back to a complexity pool until you do. Final recovery does not: while unset it uses its own built-in pool, and `[]` turns it off. Review has its own rules too. A pool is a list of crews; see [How Orbit picks a crew for a task](06-crews.md#how-orbit-picks-a-crew-for-a-task).

**On this page**

- [Give each purpose its own pool](#give-each-purpose-its-own-pool)

<a id="purpose-crew-pools"></a>

## Give each purpose its own pool

A purpose is a kind of work Orbit runs or files for itself, such as piloting tasks or
recovering a failed step. Each purpose can draw its crew from a weighted pool of its own.
Write it like a [complexity pool](06-crews.md#weights).

```toml
[workflow.purpose_crews]
task_pilot = ["luna:3", "sonnet:1"]
failure_recovery = ["sol"]
auto_fix = ["luna"]
baseline_red_repair = ["opus"]
```

| Purpose | Key | Chooses the crew for | While unset or `[]` |
|---|---|---|---|
| Task pilot | `workflow.purpose_crews.task_pilot` | `task_pilot_pipeline`'s pilot activities | `workflow.low_complexity_crews` |
| Failure recovery | `workflow.purpose_crews.failure_recovery` | Step-failure and PR conflict recovery | `workflow.medium_complexity_crews` |
| Final recovery | `workflow.purpose_crews.final_recovery` | The [final-recovery](26-final-recovery.md#final-recovery-pool) activity | Its own default. There is no other route |
| PR auto-fix | `workflow.purpose_crews.auto_fix` | [`--auto-fix`](27-pr-repair.md#pr-auto-fix-repairs) repairs | `workflow.low_complexity_crews` |
| Automatic review | `workflow.purpose_crews.review` | [Automatic review](11-review.md#review-and-operation--automatic-review): after-landing review tasks, and the reviewer before landing while the next row is unset | The review's existing rules |
| Pre-landing review | `workflow.purpose_crews.pre_landing_review` | Before-PR and before-landing review | `workflow.purpose_crews.review` |
| Red-base repair | `workflow.purpose_crews.baseline_red_repair` | Tasks the red-base re-check files (`baseline-red-repair` tag) | The task's matching [type pool](06-crews.md#pools-for-a-kind-of-task), when it has one, then its complexity pool, then `default_crew` |
| Sweep tasks | `workflow.purpose_crews.sweep_tasks` | Tasks the CI failure sweep files (`ci-failure-sweep` tag), tasks the Dependabot and code-scanning sweeps file, and merged-head repairs a review reconciliation files (its follow-up tag) | The same as red-base repair |
| Pilot-warning triage | `workflow.purpose_crews.pilot_warning_triage` | The triager of each held task-pilot assessment (`escalation_triage_pipeline`, subject `pilot_warning`) | `workflow.hard_complexity_crews` |

Final recovery keeps its own rules: it has no fallback, and `[]` turns it off. Automatic
review keeps its own rules too. It is required for a review layer before landing, and it
avoids the crew that implemented the reviewed work.

### The order a purpose draw follows

The first rule that applies wins.

1. **Explicit crew.** A `crew` on the task, on the auto-task template or in the activity
   input is used as it is, and the purpose is skipped. An activity's explicit `crew`
   also beats its `crew_config_key`.
2. **Purpose pool.** The purpose's pool, drawn by weight: once per run for an activity,
   and at creation for a task. Disabled crews are skipped. `--allow-crew` narrows the
   draw, and a pool with no permitted member fails as a complexity pool does.
3. **Earlier route.** A purpose whose pool is unset, `[]` or wholly disabled resolves to
   the right-hand column above. So does a pilot pool with no member that can inspect
   source.

Within the purpose pool, some crews are passed over:

- For activity draws, crews under a [usage limit](20-provider-limits.md#stop-sending-work-to-an-account-near-its-limit)
  or a [failure hold](07-crew-recovery.md#provider-failure-holds) are skipped while
  another member is left.
- At task creation, limited members are skipped. If none remain, the task stays
  unassigned, and admission tries again.
- The task pilot keeps only members that
  [inspect source natively](21-crew-details.md#pilots-and-triage-need-a-crew-that-can-inspect-source).

On the earlier route, only the tasks the red-base re-check and the sweeps file
(`baseline_red_repair`, `sweep_tasks`) consult a matching [type pool](06-crews.md#pools-for-a-kind-of-task),
before their complexity pool. The activity purposes `task_pilot`, `failure_recovery`, `auto_fix` and
`pilot_warning_triage` go straight to their complexity pool (`hard` for
`pilot_warning_triage`).

### How a task gets a purpose

A task's purpose comes from its tags. A `crew-purpose:<purpose>` tag names one of the
`task_pilot`, `failure_recovery`, `auto_fix`, `baseline_red_repair`, `sweep_tasks` and
`pilot_warning_triage` purposes. `final_recovery`, `review` and `pre_landing_review` keep
their own routes, so the tag is silently ignored for them. The former sweep names
(`ci_failure_sweep`, `merged_head_repair`, `dependabot`) still read as `sweep_tasks`. Without one, the purpose comes from the tag the system
filed the task with. An auto-task template names a purpose for the tasks it mints by
adding a `crew-purpose:<purpose>` tag.

A task drawn from its purpose pool records `crew_source: purpose:<purpose>`. Admission
keeps that crew while it is still an enabled, positive-weight member of the pool.
Otherwise it draws again, as for a stale pool assignment. Admission writes the crew it
runs back to the task; see [The write-back after admission](21-crew-details.md#the-write-back-after-admission).

| Case | What the purpose task does |
|---|---|
| A usage limit or failure hold covers its crew | Draws from the pool's other enabled, positive-weight members, keeping their weights and the run's allowlist. Then the complexity pool |
| Its pool is unset, `[]` or wholly disabled | Falls back to its matching type pool, when one exists, then its complexity pool |
| Every pool member is held or limited | Tries its other members, then the complexity pool. Never the type pool |
| Its complexity changes | Keeps its crew, because the purpose does not depend on the tier |

### See which pool a purpose used

`orbit config show --all` lists **Crew purposes**: each purpose's resolved pool, the key
it came from and that key's layer. It leaves out `pre_landing_review`, which is only a
plain key row. The default text view leaves that block out, because
each purpose key is already a row. `--json` always includes `crew_purposes`, except with `--scope global` or `--scope workspace`.

`orbit run show` prints one `Activity Crew:` line per pool a run drew from. It names the
crew, the key and the draw's source. `--json` adds `activity_crew_draws`, with a `rule`
of `default_crew`, `purpose_pool`, `purpose_unset_fallback`, `final_recovery_pool` or
`complexity_pool`.

Purpose pools are read from the current configuration when a run first draws. They are
then frozen in its state, like a complexity draw. A run that froze a complexity-pool draw
before purpose pools existed keeps it on resume.

<a id="system-work-draws-from-the-complexity-pools"></a>

### What Orbit's own work uses while its purpose pool is unset

Orbit's own work draws from the [complexity pools](06-crews.md#set-up-the-pools) like a task does,
unless its purpose pool is configured. This table is the route each kind of work keeps
while its purpose pool is unset.

| Work | Pool | Why |
|---|---|---|
| Shipped auto-task templates, such as code review, QA sweeps and doc duties | The template's `complexity` | The minted task carries no crew, so it draws like any crew-less task |
| Task pilot (`task_pilot_pipeline`) | `low` | Piloting reads tasks and writes a bounded proposal |
| Pilot-warning triage (`escalation_triage_pipeline`) | `hard` | Triage judges a held pilot assessment, which needs the strongest tier |
| Step-failure recovery and PR conflict recovery | `medium` | Recovery diagnoses failures in work of any tier, so it is not low work. Medium is also the tier an unassessed task is verified on |
| [`orbit run auto --auto-fix`](27-pr-repair.md#pr-auto-fix-repairs) repairs of failed required checks and merge conflicts on the drain's PRs | `low` | The repair is bounded to one named blocker, on a candidate that already passed its gates |

For an auto-task template, a `template.crew` setting or an explicit template `crew`
still wins. For `delivery-code-review`, a set `workflow.purpose_crews.review` wins over
both. The definition's own crew applies only while that key is unset, and
`orbit auto-task show` and `update` say so when it names one.

Recovery never inherits the failed task's crew: it draws from its own pool. A repair
whose pool the run cannot use stops instead of escalating to another pool.

How these activities draw and which crews can pilot are under
[How an activity draws from a pool](21-crew-details.md#how-an-activity-draws-from-a-pool). Renamed and
retired pool keys are under [Old pool keys](21-crew-details.md#old-pool-keys).
