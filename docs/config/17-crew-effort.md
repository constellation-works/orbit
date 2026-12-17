---
type: context
summary: "How hard a crew reasons and how to set it: a crew's own effort, an effort named with the crew, and efforts the draw chooses."
created_date: 2026-12-10
reader: "someone tuning how much a crew reasons before it answers"
question: "how hard does a crew reason, and how do I set that?"
---

# Crew reasoning effort

A crew reasons as hard as its `effort` says. Set it in the crew's table, name it with the crew as `<crew>@<effort>`, or leave it to the draw with `<crew>@auto`. A crew is a named provider and model; see [Define a crew](06-crews.md#define-a-crew).

## Set how hard a crew reasons

Choose capability with the model, then tune `effort` within it. Effort is how much the
model reasons before it answers.

| Provider | Accepted `effort` | Rendered as |
|---|---|---|
| `claude`, `codex`, `muse` | `low`, `medium`, `high`, `xhigh`, `max` | `--effort` · `model_reasoning_effort` · `--reasoning-effort` |
| `antigravity` | `low`, `medium`, `high` | `--effort` |
| `grok` (`grok-4.7`, `grok-4.6`) | `low`, `medium`, `high`, `xhigh` | `--reasoning-effort` |
| `grok` (`grok-4.5`) | `low`, `medium`, `high` | `--reasoning-effort` |
| `grok` with any other model, and every other provider | none | — |

A crew's `effort` that its provider does not accept is ignored for that crew, never
remapped. Examples are `max` on Grok, or `effort = "hard"`. A warning names the file, the
crew, the value and the accepted values. `orbit doctor` lists ignored properties with the
fix, and `orbit config set` refuses a value that load would drop. The provider can still
reject an accepted value for one particular model.

A selected crew's provider, model and effort each override an activity's inline
baseline.

### Name the effort with the crew

Wherever you name a crew, you can add an effort: `<crew>@<effort>`. In a pool, the usual
`:<weight>` follows it.

```toml
[workflow]
hard_complexity_crews = ["opus@medium:100", "opus:100", "sol:100"]
```

This works in the complexity, type, purpose, review and final-recovery pools, in
`workflow.default_crew`, in a task's or auto-task's `crew`, and in `--crew` and MCP `crew`
inputs.

The reference runs that crew at that effort. It wins over the crew's own `effort` and the
activity's inline baseline. Without `@effort`, the crew's own `effort` applies, as
before.

`opus@medium` and `opus` are separate pool members, each with its own weight. Runs,
scorecards and experiments record them under those names. They still share the crew's
provider account, holds and limits. A
[provider failure hold](07-crew-recovery.md#provider-failure-holds) or a pull-drain
exclusion on either one covers the whole family.

A crew table's unsupported `effort` is only ignored, but a reference's is refused. Load
and `orbit config set` refuse a reference effort the provider or model does not accept,
such as `grok@max` or `luna@hard`. The error names the reference and the accepted values.
This is why crew names may contain neither `:` nor `@`.

### Let the draw choose the effort (`<crew>@auto`)

A pool entry can leave the effort to the draw: `opus@auto`, or `opus@auto:100` in a
weighted pool. The crew needs bands in `workflow.auto_effort.bands`, which map what the
draw knows about the work to an effort.

```toml
[workflow.auto_effort]
bands.opus = [
  { complexity = ["hard", "xhard"], effort = "xhigh" },
  { below_files = 4, effort = "medium" },
  { below_lines = 400, effort = "medium" },
]
```

Each band sets an `effort` and at least one condition. The first band whose every
condition the draw's signal meets chooses the effort.

On one in ten seeded `@auto` draws with another effort available, Orbit explores
by running a different effort named by the crew's bands or its own `effort`
setting; if that setting is unset, the provider default may also be tried. This
applies to implementer, task-pilot and reviewer draws; an explicit task-pilot
escalation uses its specified effort. With no signal or no matching band, the
crew's configured `effort` (or the provider default if it is unset) is the
policy choice, though an exploration draw may still use another available
effort.

| Condition | Met when |
|---|---|
| `complexity = [..]` | The signal's tier is listed (`low`, `medium`, `hard`, `xhard`) |
| `below_files = N` | The signal counts fewer than `N` files |
| `below_lines = N` | The signal counts fewer than `N` reviewable lines |

Only these pools accept `@auto`:

- the implementer pools, `workflow.<tier>_complexity_crews` and
  `workflow.type_complexity_crews`;
- `workflow.purpose_crews.task_pilot`;
- the two review pools, `workflow.purpose_crews.review` and
  `workflow.purpose_crews.pre_landing_review`.

Any other pool refuses it, and so does a crew without bands, `workflow.default_crew`, a
task's `crew` and `--crew`. The refusal comes at load, from `orbit config set` and on run
overrides.

Each role resolves its effort at admission, from the best signal it has.

| Role | Signal |
|---|---|
| Implementer | The task's assessed complexity, and its declared footprint: the number of distinct files its `context_files` name. It never reads the final diff, so `below_lines` never matches |
| Task pilot | The filed complexity only, because the pilot is what produces a size |
| Reviewer | The candidate's reviewable lines, as `workflow.non_reviewable_paths` counts them, its changed files, and the reviewed tasks' highest settled complexity |

The implementer's footprint is the size the task-risk forecast uses before dispatch.

Tune the bands from the size curves under Analytics › Agents › Implementers.
Orbit ships none.

| Key | Default | What it does |
|---|---|---|
| `workflow.auto_effort.bands` | `{}` | **Advanced.** Per crew, the ordered bands a `<crew>@auto` pool entry resolves through. Name the crew as in its `[crews.<name>]` table, never as `<crew>@<effort>` |

Each band needs an `effort` the crew's provider and model accept, and at least one of
`complexity`, `below_files` and `below_lines`. Bounds must be above `0`.

What the run records, how Orbit tries other efforts, and when a pilot is run again at a
higher effort are under [Details](21-crew-details.md#what-an-auto-effort-draw-records).
