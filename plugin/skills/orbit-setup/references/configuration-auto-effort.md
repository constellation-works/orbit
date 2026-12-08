# Configuration: automatic effort selection

## Contents

- [Automatic effort selection: `<crew>@auto`](#automatic-effort-selection-crewauto)

## Automatic effort selection: `<crew>@auto`

A pool entry `<crew>@auto` (or `<crew>@auto:100` in a weighted pool) leaves
the effort to each draw. At admission the draw resolves it through the crew's
ordered effort bands; the run's crew identity is the resolved reference,
`<crew>@<effort>`, or the bare crew when the crew's configured effort applies
and names none. The resolution record keeps the pool entry:
`auto_effort.requested` is `<crew>@auto`, and the source note contains
`<crew>@auto` (see Verify below).

**Where `@auto` is allowed.** Only in:

- the implementer complexity pools `workflow.low_complexity_crews`,
  `workflow.medium_complexity_crews`, `workflow.hard_complexity_crews`,
  `workflow.xhard_complexity_crews`;
- the per-type implementer pools, `workflow.type_complexity_crews`;
- `workflow.purpose_crews.task_pilot`;
- the review pools `workflow.purpose_crews.review` and
  `workflow.purpose_crews.pre_landing_review`.

Refused everywhere else (any other pool, `workflow.default_crew`, a task's
`crew` field, `--crew` and other run-time overrides) at configuration load, on
`orbit config set`, and on run overrides. A crew without bands (below) is
refused the same way.

**Bands.** `workflow.auto_effort.bands` maps each crew by its bare
`[crews.<name>]` name, never a `<crew>@<effort>` reference, to an ordered band
list. Default `{}`: no crew has bands, so every `@auto` entry is refused until
an operator configures them. Each band sets an `effort` the crew's provider
and model accept plus at least one condition. The first band whose conditions
the signal all meets chooses the effort.

| Condition | Meets it when |
|---|---|
| `complexity = ["hard", "xhard"]` | The signal's tier is listed. Only `low`, `medium`, `hard` and `xhard` are valid; `unassessed` is refused. |
| `below_files = N` | The signal counts fewer than `N` files (`N` above 0). |
| `below_lines = N` | The signal counts fewer than `N` reviewable lines (`N` above 0). |

A band with no condition, a bound of 0, an unknown crew key, an empty band
list, or an effort the provider and model reject fails configuration load
naming the band. To drop a crew's bands, remove its key; an empty list is
refused.

Each role resolves from its best signal at admission:

| Role | Complexity signal | Size signal |
|---|---|---|
| Implementer | The task's assessed tier | `below_files` counts the distinct files the task's declared context files name (the pre-dispatch footprint). An implementer never has a line count, so `below_lines` never matches it. |
| Task pilot | The task's filed tier only | None; the pilot is what produces a size. |
| Reviewer | The reviewed tasks' highest settled tier | `below_lines` counts the candidate's reviewable lines and `below_files` its changed files. |

A condition on a signal the role lacks does not match. With no signal or no
matching band, the draw falls back to the crew's configured effort: the bare
crew when its table sets no `effort`, otherwise `<crew>@<effort>`. A task keeps
its `@auto` member while the resolved effort moves; each admission re-resolves
against the current tier and footprint.

**Exploration.** A fixed `0.1` (10%) of seeded draws run at another effort the
crew can resolve to (one its bands name, or its configured effort), so each side
of a cutover keeps getting data. The roll is seeded per draw (task for
implementers, run and partition for pilots, run and candidate head for
reviewers), so a retried selection resolves alike.

A task's creation draw, or a draw with no subject to seed it, never explores. An
explored draw records `explored: true` with the policy reference it replaced.

**Bounded pilot escalation.** Only for a task pilot that ran at an `@auto`
resolution, and only once.

When the pilot raises the task above its filed tier to a tier whose band maps to
a higher effort than it ran at, or reports confidence `medium` or `low` (target:
the highest effort the crew's bands name), the assessment is held back and the
task is re-piloted once at the higher effort; that second assessment applies.

A target at or below the pilot's effort never escalates (a crew whose table sets
no effort counts as below every band effort), and the re-pilot never escalates
again.

**Example.** Replace `example-crew` with a crew defined on the host, and
name it with `@auto` in a supported pool:

```toml
[workflow.auto_effort]
bands.example-crew = [
  { complexity = ["hard", "xhard"], effort = "xhigh" },
  { below_files = 4, effort = "medium" },
]

[workflow]
medium_complexity_crews = ["example-crew@auto:100", "example-crew@medium:50"]
```

Order matters: a hard task with few files runs at `xhigh` because the
complexity band is first. The fixed-effort and `@auto` members are distinct
pool members; keep both only when both shares are wanted.

**Verify without dispatching production work.** Configuration proves the
policy is admitted, not that a draw used it:

1. Read it back: `orbit config get workflow.auto_effort.bands` and
   `orbit config show --all`, which must load without error and report each
   value's source. A band against an undefined crew, or with no condition,
   fails here, before any dispatch.
2. Confirm each `@auto` entry is in a supported pool and names a crew with
   bands (`orbit config show` lists the pools). Do not test an unsupported
   field by setting it; load and `orbit config set` refuse it.
3. A live rollout is proven only by a recorded resolution. After a real draw,
   inspect it (`orbit run show --json`, or the task's recorded crew
   selection). The implementer's crew selection stores it under
   `auto_effort`: `requested` (`<crew>@auto`), `resolved`, `policy`, `basis`
   (`band`, `fallback` or `escalation`), `band`, `explored` and `signal`.
   `band` is the zero-based matching band index, present only for basis
   `band`.

   The source note reads
   `auto effort <crew>@auto -> <resolved> (<basis>)`, basis being `band N`
   (one-based), `configured effort` or `pilot escalation`. An explored draw
   reads `auto effort <crew>@auto -> <resolved> (explored;
   policy <policy> by <basis>)`. A pilot partition draw appends this note to
   its `source`; an admitted reviewer to its `crew_source`. Until such a
   record exists, report the feature as configured, not rolled out.
