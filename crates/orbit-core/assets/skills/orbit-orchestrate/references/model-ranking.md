# Model ranking

## Contents

- [Not the agent scorecards](#not-the-agent-scorecards)
- [Read the board](#read-the-board)
- [What each row measures](#what-each-row-measures)
- [Eligibility, sparse evidence and board qualification](#eligibility-sparse-evidence-and-board-qualification)
- [Tie bands, uncertainty and cost](#tie-bands-uncertainty-and-cost)
- [Verify before quoting JSON](#verify-before-quoting-json)
- [Calibration is a separate operator write](#calibration-is-a-separate-operator-write)
- [Using a board to select a crew](#using-a-board-to-select-a-crew)

`orbit agents rank` is evidence from past work about the implementer
models behind crews you compare. It authorizes no change to
crew configuration, task crew assignments, complexity mappings or
dispatch policy; make those only under the operator's existing
authorization, with the reason recorded as for any crew exception.

## Not the agent scorecards

Different questions, different populations; never quote one as the
other.

|  | Model ranking | Agent scorecards |
|---|---|---|
| Command | `orbit agents rank` | `orbit agents scorecard --role <role>` |
| One row per | Model, pooling every crew and recorded effort that ran it | Model and recorded effort, labelled `model @ effort` |
| Population | Implementer work only | The selected role: `implementers`, `reviewers` or `pilots` |
| Ordering | Tie bands on a qualified board, highest score first in each; cost then model name break exact ties | Ranked rows, then unranked below-support or unjudged rows |

A pooled row names its crews and, in JSON, an `effort_split` of
completed implementation invocations by recorded effort — a description,
not a split ranking. For one model at two efforts, or another role, use
the scorecard.

The dashboard serves the same payload at `GET /api/agents/rank`, taking
the CLI's `window`, `until`, `settle_lag`, `execution` and `live`
selections.

## Read the board

Start settled; narrow only when the question needs it:

```bash
orbit agents rank
orbit agents rank --json
orbit agents rank --window 90d --json
orbit agents rank --window 30d --until 7d --json
orbit agents rank --window 30d --execution all --json
orbit agents rank --live --json
orbit agents rank --help
orbit agents rank calibrate --help
```

| Selection | Default | Meaning |
|---|---|---|
| `--window <WINDOW>` | `30d` | Ranked window length, such as `7d` or `30d`. Must be a time window; a count window such as `last500` is refused. |
| `--until <WHEN>` | now | An RFC 3339 instant or a duration ago such as `7d`. Without `--live` the window is `[until - settle-lag - window, until - settle-lag)`. |
| `--settle-lag <DURATION>` | `14d` | How far before `--until` the window ends, so late escaped regressions arrive. |
| `--execution <SCOPE>` | `managed` | Derived-execution scope counted: `managed`, `all` (managed plus interactive) or `interactive`. Unclassified tasks count in none. |
| `--live` | off | Rank the window ending at `--until`, not the settled cutoff; unsettled and provisional. |

Execution derives from a task's runs, never an agent. Quote `managed`
for delivery work; widen to `all` only when interactive implementation
is in question, and say so.

Settled is the default because escaped regressions surface after
landing. A `--live` board (JSON `"live": true`, `"provisional": true`) is
an early look: never present it as settled or calibrate from it.

## What each row measures

Each measure compares a model's actual count with the fleet's on the
same tiers, over the season's noise scale, weighted. `score` shrinks the
composite toward the other eligible models (`K = 30`); unshrunk
`raw_score` is 100 plus the measured contributions, give or take
rounding. Measure columns and JSON `contribution` are pre-shrinkage
points.

| Measure | Weight | Units | Reading |
|---|---|---|---|
| Escaped regressions | 30 | Implemented tasks | Severity-weighted escaped regressions, deduplicated against pre-landing review charges, versus the size-adjusted expectation; fewer helps. |
| Review outcome | 20 | Reviewed deliveries | `+1` per first-pass accept, `-1` per reject, `-0.5` per accept-with-fixes, versus tier expectations. |
| Implementer CI failures | 10 | Implemented tasks | Required-check failures on the model's candidate heads classed as code failures. |
| Implementer-fault final recoveries | 10 | Implemented tasks | Final-recovery decisions faulting the implementer. |
| Crew-caused rework | 5 | Implemented tasks | Crew-caused rework, excluding review verdicts. |
| Tool-call errors | 5 | Tool calls | Tool calls in implementing activities classed expected or denied. |

A measure not yet recorded is `unmeasured`: shown with its reason, no
text-board column, null `contribution` in JSON, out of the weight
denominator, so neutral. A recorded measure that never varied in the
calibration sample is `no_scale` and also leaves the denominator.
Boards with different `weights_measured` score different evidence;
check before comparing. The measured set changes as recording lands:
read the board's `measures` list, not the table above.

Failure evidence in Rank is not yet fully deduplicated. Review verdicts
and crew-caused rework are both measured, and crew-caused rework excludes
review verdicts, so a review reject is not also counted as crew rework.
Two failure terms are unmeasured: implementer CI failures and
implementer-fault final recoveries. Rank does not subtract their failures
from crew-caused rework. Tool-call errors are unmeasured as well.

Rank regroups the implementer scorecard's counts and expectations and
never re-attributes them. A board's `measures` list gives each measure's
status and reason.

The intended counting order, for when CI and final recoveries are
integrated, is the order the board reports as `counting_order`: each
underlying failure is charged once, to the first match of reviewer
verdict, CI failure on a candidate head, final recovery, then crew-caused
rework. That order is a target, not deduplication in effect today.

## Eligibility, sparse evidence and board qualification

A model is eligible only with all of:

- at least 30 implemented tasks in the window;
- at least one assessed tier with at least 5 tasks
  (the `unassessed` tier does not count);
- at least one measure with units and a noise scale (a composite).

An eligible model spanning exactly one assessed tier is flagged, not rescored:
`single_tier` names the tier (`single tier: <tier>` in the text board
and the dashboard Rank table; the tier or `null` in JSON).

Tasks whose runs recorded no model are unattributed: counted in the
fleet expectation and `unattributed`, never a row.

An ineligible model shows task count, score and `ineligible_reason`
but no rank or interval. Never promote it by score, and never read a
missing model as bad — it may have too few tasks, too narrow a tier
spread, or only unattributed work.

A board needs at least three eligible models to qualify. Otherwise JSON
reports `"qualified": false` with the eligible count, the text board
awards no bands or ranks, and scores are only descriptive.

## Tie bands, uncertainty and cost

On a qualified board, a model starts a new band when any model already
in the current band beats it in at least 95% of 1000 paired bootstrap draws
(`paired_probabilities` in JSON), resampled within each model's tiers
with expectations and scales fixed. Bands take dense ranks — `1`, `2`,
`3` however many share one — and a shared band reads `=`, such as
`2=`.

An eligible row's `interval` is the bootstrap `p10`–`p90` score range,
printed `P10-P90`; the paired probability, not overlap, decides bands.

Within a band, rows sort by score; exact ties by known cost ratio,
cheapest first, then name, with unknown costs after priced rows by name.
The JSON `cost` object reports:

- `per_task`: the model's recorded cost per priced task;
- `expected_per_task`: the fleet's cost per task on the same tier mix;
- `ratio`: `per_task ÷ expected_per_task`, so `1` costs what the fleet
  costs on that mix, below `1` less and above `1` more;
- `coverage`: the share of the model's tasks with a recorded cost;
- `cost_unknown`: true when coverage is below 0.8 or no ratio exists.

Cost never enters the score or bands, and row order is no routing or
cost recommendation. A cheaper lower-band model has not beaten the band
above.

## Verify before quoting JSON

Run with `--json` and check the header before quoting any row:

```bash
orbit agents rank --json
```

- `since`, `until`, `requested_until`: the window served; `until` is the
  settled cutoff (`--until` when live), `requested_until` the `--until`
  before the settle lag.
- `settle_lag`, `live`, `provisional`: quote settled (`live` false)
  unless deliberately reporting live.
- `execution`: the derived-execution scope counted.
- `qualified`, `eligible_models`: whether ranks exist, and for how many.
- `scales_source`, `season`: `season` with a number when a calibrated
  season's scales apply, or `window_estimate` with a null `season` when
  estimated from this window.
- `measures`: each measure's `status` (`measured`, `unmeasured` or
  `no_scale`), `weight`, `scale` and `reason`; then each row's
  `weights_measured`, per-measure `status`, `actual`, `expected`,
  `residual` and `contribution`.
- `counting_order`: the target order failures are charged in, as described
  under What each row measures; it does not report deduplication already done.
- Per row: `eligible`, `single_tier` and `ineligible_reason`, `units`,
  `tasks_by_tier`, `crews`, `score` against `raw_score`, `rank`,
  `rank_label` and `band_size`, `top_band_ineligible_reason` (non-null
  when scored on less measured weight than the best-covered models, so
  it cannot hold rank 1), `interval`, and the `cost` object.
- `unattributed.tasks`, `execution_split`, `not_scored`: work seen but
  not scored.

When a field contradicts the story (a rank from `"qualified": false`, a
settled claim from `"provisional": true`, a comparison across different
`weights_measured`), the payload is right.

## Calibration is a separate operator write

```bash
orbit agents rank calibrate
orbit agents rank calibrate --window 90d --until 7d --json
```

`rank calibrate` freezes a new season's noise scales from the settled
window into workspace state, appending, never editing or replacing.
Later boards use the newest season under the current measure definition
and report `"scales_source": "season"`.

Reading never needs calibration: with no season, the ranking estimates
scales from the window and says so. Calibrate only when an operator
authorizes the persistent write, such as to hold scales steady across
compared boards. It refuses `--live` and a
window with no implemented work; widen `--window` or move `--until` and
retry only under the same authorization.

There is no `rank --freeze` or snapshot command: `calibrate` is the only
ranking write, and settled/`--live` chooses the window. Teach and script
no other spelling.

## Using a board to select a crew

1. Read the settled, default-scope board; note window, measured weights,
   qualification and scales source before any row.
2. Map models to crews through `crews` counts; a pooled model is
   evidence about the model, not one crew's configuration or effort.
3. Prefer a higher-band model only on a qualified board with both
   eligible. Within a band, models are indistinguishable on quality and
   reliability; cost is a visible trade-off.
4. When the preferred model is ineligible, unmeasured where it matters,
   or absent, report insufficient evidence instead of its score, and fall
   back to the configured complexity mapping and the operator's cost and
   provider constraints.
5. Record the board (window, execution scope, settled or live, scales
   source) with any crew exception so it can be reproduced; it does not
   itself authorize the change.
