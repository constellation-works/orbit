---
title: Dashboard analytics
description: "Read delivery trends, cost, forecasts and model rankings in the Orbit dashboard, and run experiments."
reader: "an operator judging how delivery and its models are performing"
question: "what do the dashboard's Analytics, Agents and Experiments views show, and how do I read them?"
---

The dashboard's Analytics views show how delivery is trending, what it costs,
how long the backlog will take to drain, and which models do the work best.
Read this page to pick the view that answers your question and to read its
figures.

## Analytics

**Analytics** shows how delivery is trending on the host you are viewing.
**Reliability → Pipeline** covers every workspace on the host; the other
views below show the selected workspace. The dashboard time window (`1h`,
`24h`, `7d`, `30d`, or **all**) drives Metrics and Cost; the other views have
their own windows.

Across the charts, a hollow point rests on too few samples to trust, usually
fewer than three. Work that cannot be measured, such as a task with an
unpriced model, is left out and counted, never drawn as zero.

### Metrics

**Metrics** answers whether implementation is getting slower, how many
tasks are finishing, and what each task costs in tokens and rework.

| Trend | Counts |
|---|---|
| **Implementation time** | Wall-clock time of implementation runs, by complexity. **Succeeded** (default) counts runs that committed a candidate; **All** adds failed, cancelled, and no-diff runs. |
| **Tasks completed** | Tasks that reached done, grouped by complexity, plus rejected and archived counts. |
| **Tokens per task**, **Tokens** | Mean and total normalized tokens of the tasks that closed in each bucket. |
| **Turns to first edit** | Tool calls before the first file edit in a task's first implement invocation. |
| **Lines changed** | Lines added and deleted by landed deliveries. `workflow.test_paths` and `workflow.non_code_paths` set which paths count as tests or non-code. |
| **Delivery friction** | Recoveries, PR auto-fixes, merge conflicts, failed CI, cost, and tokens. **Per done task** divides by the tasks done in the same bucket. |
| **Defects** | Bug tasks filed, grouped by **Lineage** (what `regression_from` names as the cause) or **Origin** (the review or sweep that filed them). |

On the **Implementation time** tab, **Actors within a complexity** always
covers the last 30 days. On **Tasks completed**, **Outcome by complexity**
shows the all-time distribution.

Four trends count events rather than averaging runs — **Tasks completed**,
**Defects**, **Tokens** (the total, not **Tokens per task**), and **Lines
changed** — and each offers a **Count view** control with three readings of
the same buckets. The other trends (**Implementation time**, **Tokens per
task**, **Turns to first edit**, **Delivery friction**) have no such
control. Switching views redraws the buckets already loaded and refetches
nothing; the address remembers each trend's Count view, but not the selected
trend. A shared link opens on **Implementation time**; select a count trend
to see its remembered view.

- **Per bucket** plots each bucket on its own: how much landed between one
  bucket boundary and the next.
- **Cumulative** plots a running total from the start of the window. Each
  series' last point is its sum since the window started, and empty buckets
  stay flat; read the slope for the rate in any stretch and the last point
  for the window total.
- **Per day** plots the trailing 24 hours ending at each bucket's close,
  which smooths bursty short buckets (5-minute or hourly) into a daily rate
  you can compare across the window.

A window opens on **Per day** at `7d` and `30d` and on **Cumulative**
otherwise (`1h`, `24h`, `all`), unless you have already picked a view for
that trend, which wins whenever the window can still draw it. **Per day**
is offered only when the buckets tile a day evenly and are no wider than a
day — the 5-minute, 1-hour, 6-hour, and 1-day widths. Longer **all**
histories widen to weekly (or wider) buckets, so **Per day** drops out
there; at 1-day buckets it reads the same as **Per bucket**, one day per
point. In every view the last bucket is still in progress, so its point is
partial.

The host can send the buckets just before the window so the first
**Per day** points already sum a full 24 hours. Current hosts send a full
lead even when recorded history starts inside the window. When a host sends
no lead buckets (as older hosts do), the leading points sum less than 24
hours and draw hollow (the chart notes "hollow = fewer than 24h of history",
and the tip says why) until a full day of buckets sits behind them. A hollow
point is an incomplete sum. **Lines changed** can include negative Net code
and Net tests values, so missing history can raise or lower its sum. Activity
in the day before the window can still draw a **Per day** chart when the
window itself holds nothing.

**Turns to first edit by provider** compares providers on the same turn
count. Each row shows measured tasks, median and mean turns, and the
measured rate (measured tasks over that provider's tasks). A starred row
has too few measured tasks to trust. The tag filter picks which tasks
count; the provider filter does not narrow this table. When nothing
qualifies, the card says so instead of drawing zero: either no measured
tasks in the window, or no matching measurements among the selected tags.

**Measurement coverage** explains what those figures rest on. **Measured**
is the share of matching tasks with a recorded first edit; **trace
coverage** is the share of first implementation runs with a populated
trace. A task can therefore count as unmeasured while its trace exists
(no detectable edit), or as untraced while work happened. The card breaks
down the gap: empty or unavailable traces, incomplete traces, runs with no
detectable edit, runs with no implement call, and, when a provider is
selected, unattributed and other-provider runs. Treat every gap as unknown
evidence, never as zero turns.

### Codebase

Open **Codebase** when a path keeps showing up in regressions, blocked runs,
or rejections, or when tasks keep reserving the same files. Its window
defaults to `90d`. Group by **File**, **Directory**, or **Crate**. **Min.
tasks** (default 15) is the smallest sample a ranked row needs.

| Signal | Rate |
|---|---|
| **Regressed** | Done tasks that later regressed at a recorded defect site under the path. |
| **Footprint miss** | Tasks widened onto the path mid-run, over tasks that declared it. |
| **Blocked** | Tasks blocked by a run failure, over tasks that declared it. |
| **Rejected** | Tasks rejected after a run, over tasks that had a run. |

A task declares a path by listing it in its context, which is not always the
diff that landed. Select a path to see the tasks that
regressed and the files that land with it. **Coupling & locks** lists paths
that tasks reserve together and the time tasks waited on each file's lock.

From a terminal, for the active workspace:

```bash
orbit codebase analytics --window 30d --rollup file
orbit codebase show path/to/file.rs
orbit codebase related path/to/file.rs
```

Flags are in the [CLI reference](/reference/cli/#observe).

### Resources

**Resources** shows the profiles that forecast admission uses: what one
delivery of each kind costs this host in CPU and memory, minute by minute
since admission. A profile appears once a delivery the drain admitted here
finishes. Forecast admission for a window is `off`, `shadow`, or `enforce`
(`orbit run auto --auto-concurrency`); the host default is
`machine.auto_concurrency.mode`.

- A dimmed series is **sparse**: it has fewer deliveries than
  `machine.auto_concurrency.min_profile_deliveries` (default 10), and
  admission uses a wider profile instead.
- In **% of host** units, the dashed line is the admit threshold: 90% of
  cores by default (`machine.auto_concurrency.admit_cpu_percent`) and 75% of
  memory. It bounds the whole host's forecast, not the one delivery drawn.

From a terminal, `orbit run profiles` prints the profiles, and
`orbit run profiles --accuracy` compares recorded forecasts with what the
host measured. See the [CLI reference](/reference/cli/#workflows).

### Forecast

**Forecast** estimates how long the backlog takes to drain and what it
costs, by replaying recent delivery history. It covers backlog, in-progress,
and blocked tasks; review and someday tasks are left out. Every figure is a
range: **p50** (as likely over as under) and **p90** (nine times in ten it
finishes under).

- **Scenario** chooses the tasks forecast: **Current backlog** (default,
  assumes no new tasks arrive), **With N proposed** (as if they were
  approved), or **With new arrivals** (at the recent filing rate).
- **unknown** in a tile means the figure cannot be computed. It is never
  zero, and the tile's info icon gives the reason.
- A task is excluded from the full totals when it depends on work the drain
  cannot start, or is blocked with no return history or an unsupported return
  tail. Any exclusion withholds the full totals.
- The note under the totals then gives how many tasks the schedulable subset
  covers and any drain, cost and token figures the forecast has for them,
  labelled as a subset estimate, not a full total.
- When the subset has no figures, the note says why instead.

The **Data gaps** tab lists what reduces confidence in the forecast. Open
the **Accuracy** tab to check earlier forecasts against what happened: a
well-calibrated forecast has about half of actuals under p50 and nine in ten
under p90, and a share more than five points off its target is amber. Each
model version is scored only on its own forecasts.

The **Actual vs forecast** card shows one bar per stored forecast with a
usable residual for the selected measure, oldest first, for the measure
picked with **Work hours**, **Cost**, or **Tokens**. Each bar is the median
across tasks whose first not-started stored forecast for that model version
is that snapshot of how far the actual ran from the forecast p50. That
population matches Calibration and excludes in-progress and repeated
snapshots, so tasks of different sizes compare on one scale: zero sits on
the p50 line, bars above it ran over the forecast and bars below it came in
under. A finished task counts only when both its measured actual and the
forecast p50 are positive, so a finished task with no measured usage leaves
no bar. The axis end is set by the bulk of the bars, not the most extreme
one: it reaches at least half to double the p50, and otherwise the 95th
percentile of the bars' |residual|, with the top labelled how far over and
the bottom how far under. A bar farther than that end is striped and clipped
at the axis end instead of stretching the scale; the chart heading reports
the extreme clipped ratios — the lowest under-run and the highest over-run,
when present — while each clipped bar's own ratio appears on hover. A hollow
bar rests on a median of fewer than five finished tasks, so a single noisy
task cannot read as a systematic bias; the heading counts both clipped and
hollow bars. A second chart shows **Whole-backlog time to drain** only for
settled forecasts whose whole-backlog total scored, which can take up to 90
days. Settlement alone does not guarantee a drain bar: the drain residual is
also null without a positive observed drain time and p50, for example when
the forecast has exclusions. Earlier model versions are muted and start a new
labelled segment because their quantiles are not comparable. When nothing is
scored yet the card says so: a task chart waits for a finished task with
measured usage whose first stored forecast for that model version was taken
before work started, and the drain chart waits for a settled forecast with a
scored whole-backlog total.

The **Calibration** card rolls the same history into hit rates: **Task
hours**, **Task cost**, **Task tokens**, and **Whole backlog** time to drain,
each with its share under p50, share under p90, and scored count. A forecast
whose p90 lies beyond the 90-day horizon still has its p50 scored. It is left
out of the share under p90, and the scored count says how many samples are
**without p90**. A line under the table says how many stored snapshots have a
drain p50 only. When stored
snapshots withhold whole-backlog totals because some tasks are unforecastable,
the card also lists **Schedulable subset** (or **Subset baseline** when
regression follow-up was withheld). Opening **Calibration detail** separates
**Adjusted whole-backlog totals**, **Pre-regression baseline**, **Schedulable
subset**, and **Pre-regression baseline (schedulable subset)**. The baseline
leaves out unsupported regression work and is scored separately against the
same observed totals, including regression follow-ups. Subset series score
only the schedulable tasks and their filed regression fixes (never counting
unforecastable tasks as drained) and settle at the same 90-day cutoff under
model 9 and later; earlier models settle once the subset has no pending tasks.
No drain result is shown before then, even when the p50 has already passed. A
forecast that has not drained by the cutoff has no drain time to score: read
each drain rate beside the **not drained** count in **Calibration detail**.
When a forecast has no adjusted prediction, it stays unscored and only the
baseline or subset baseline counts.

When no stored snapshot of the current model carries whole-backlog drain
quantiles, **Actual vs forecast** explains why instead of promising 90-day
settlement and shows the schedulable subset's scored count (when present). When
a snapshot has no scorable series at all, **Stored forecasts** lists it as
`unscorable` with the reason rather than awaiting settlement.

### Cost

**Cost** shows managed-execution spend and token use, grouped by task
ownership. Interactive session overhead is excluded.

**Provider-reported** dollars come first. **Derived estimate** is an estimate
with its own coverage. Do not add the two: compare them under
**Same-invocation comparison**. `<$0.01` is a non-zero amount under one cent,
and **unknown** means the figure was not reported.

### Reliability

**Pipeline** covers every workspace on this host. A rate whose sample is too
small shows raw counts and **n too small**. Its window is `1h`, `24h`, `7d`,
or `30d`; with the dashboard on **all** it uses `7d`.

**Tools** summarizes tool failures over `24h`, `7d`, or `30d`; a dashboard
window of `1h` or **all** uses `24h`. Cards marked **capped** cover only the
newest failures in the window, so per-tool failure rates may be understated.

## Agents

**Agents** is an Analytics view that ranks the models behind each agent role
in the selected workspace. Each row is one model at one recorded reasoning
effort (`model @ effort`).

| Tab | Ranks |
|---|---|
| **Rank** | Implementer models by score and cost per task. Agents opens here. **Not ranked** lists models still short of eligibility. |
| **Implementers** | Implementing models. Credits landed work and first-pass accepts; counts review rejects, reviewer repairs, crew-caused rework, and escaped regressions. |
| **Reviewers** | Reviewers, by how their verdicts turned out. Findings and fixes that held earn; false rejects, failed fixes, and missed regressions lose. How often a reviewer accepts is never scored. |
| **Pilots** | Task-pilot models, by how well their context selectors predicted the files each task landed and whether they assessed the right complexity tier. |

Implementers, Reviewers, and Pilots default to the **Last 500** delivery
attempts. Select a row for its breakdown. **How the score works** lists every
term with its weight.

On **Rank**, a shared rank such as `2=` is one band: models the data cannot
separate at the stated confidence. Rows inside a band still follow score
order; cost breaks exact score ties, then model name, and cost never moves
a model between bands. An arrow at the edge of the interval column means
an interval end (p10 or p90) runs past the chart edge; read the exact values
in the **Score** column or the row tip. This band is separate from the
resampling interval: a narrow interval means a stable score, not membership
in a higher band.

**Not ranked** holds models short of the evidence gate across tasks and
tiers. Their scores are unshrunk previews without bands, so do not compare
them with ranked scores. Each entry shows how far it is from the gate, for
example tasks so far and tiers with enough tasks each.

Select a ranked row for its **By tier** breakdown: tasks, score, and cost
per task for each tier. Dimmed tiers have very few tasks: shown, not
trusted. A model measured on fewer signals can sit below the top band even
with a higher score, and its row marks the reason; a model with too few
reviewed deliveries has review outcomes left out of its own score. The
per-tier chart point is scored on that tier's tasks only, before the
shrinkage behind the headline score, so do not read points from different
tiers, or from single-tier models, as directly comparable.

| You see | Meaning |
|---|---|
| A greyed, unranked row | Fewer than 10 units of work. |
| **p10–p90** | How much the score moves when the row's own work is resampled. On Implementers, whole peer rows are resampled too, which moves the escaped-regression expectation. A narrow band means a stable score. |
| A dash for cost | Missing or unpriced telemetry, not free work. Cost never changes the score. |
| **Provisional** (Reviewers) | Only PR gate reviews up to 14 days old at scan time, including one exactly 14 days old, are provisional. A later `review_missed` regression can still lower a gate reviewer's score after the review leaves this window. Sweep review-job units are never provisional or eligible for `review_missed` charges. |
| **accepts often** (Reviewers) | The reviewer's accept rate is 10 or more points above other reviewers' on the same task tiers. Shown, never scored. |
| **unjudged** (Reviewers or Pilots) | No score or rank; the row is left out of the fleet average. |

For Pilots, **unjudged** means zero assessed tasks and no supported term.
Settled warning evidence stays visible; warning terms need 10 settled
assessments to score. With that support, warning terms can score without
assessed tasks, but the row stays unranked until it meets assessed-task
support.

On Implementers, the **execution** control picks which tasks count:
**Managed** (default, implemented by a delivery run), **Interactive** (worked
in an interactive session, with no cost or run-time record), or **All**.

On Reviewers, the **reviews** control picks which work counts: **Gate**
(the dashboard default, PR review gate settlements), **Sweep** (review jobs
that filed findings), or **All** (both together). Each scope has its own
units, ranks, and fleet average: Gate ranks gate reviewers against gate work,
Sweep ranks sweep jobs against sweep work, and All ranks both populations
together against their combined fleet.

From a terminal, `orbit agent scorecard --role <role>` ranks one role over
its own `--window` (`30d` by default), and
`orbit agent show --role <role> --crew <crew> --model <model> --effort <effort> --window <window>`
lists that row's tasks, using its model and effort and the scorecard's window.
The HTTP API defaults to **All** when `reviews=` is omitted, so it ranks
gate and sweep work together unless narrowed to **Gate** or **Sweep**.

### Experiments

**Experiments** shows the experiments in the selected workspace: how close
each arm is to its minimum sample and what the readout says so far. With an
[operator session](/how-to/dashboard/access/#authorization) you can create, edit, start, and conclude
an experiment here. On an experiment's page, a running experiment offers
**Pause** and a paused one offers **Resume**; each asks for an optional reason
and shows any refusal beside it. Pause enrolls no new tasks until you resume,
and tasks already assigned keep their arm. Resume is refused while three other
experiments are running. Reweight, clone, and abandon stay in the terminal.
See [Run an experiment](/how-to/experiments/).

Open an experiment for its detail:

| You see | Meaning |
|---|---|
| Verdict badge | `collecting`, `no verdict`, `winner <arm>`, `no difference`, or `inconclusive`, with the reasons behind it. |
| `shadow` badge | The experiment assigns tasks and applies nothing. |
| **Health** | The readout's warnings: arm counts that do not match the weights, an arm whose overlay changed (`drifted`), outcomes still open, or a primary metric with no data yet. |
| **Difference from control** | The dot is the difference and the bar its 95% interval. A bar that crosses zero is a difference the sample cannot tell from none. |

To conclude a running or paused experiment, use its **Conclude** card: pick
the winning arm or **No winner**, give a reason, and submit. Choosing an arm
files one proposed task to make that arm's overlay the default. Concluding
changes no configuration or repository file.

### Create, edit, and start an experiment

With an operator session, **New experiment** opens a form:

- **Mode**: `shadow` (the default) or `live`, which applies each arm's
  supported overlays.
- **Population**: an empty filter enrolls every task.
- **Arms**: one control and one or more treatments, each with a weight and
  overlays for the crew pool, instructions, tools, and skills. The config
  section accepts only keys allowed by `experiments.config_keys`; values are
  retained for compatibility and have no per-run effect.
- **Guardrails**: a metric and a threshold such as `-5pt` or `+0.5`.

**Save draft** creates a draft, which has **Edit** and **Start**. **Save and
start** shows the arms, weights, population, and mode, then saves and starts
on confirmation. If Orbit refuses the start, the draft stays saved and open
in the form. Once an experiment has started, its definition can no longer be
edited.

Orbit checks the definition as `orbit experiment add`, `update`, and
`start` do, and shows each message next to the field it names. Starting is
refused while `experiments.enabled` is false or three experiments are already
running.

