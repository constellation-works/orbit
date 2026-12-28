# Read the backlog forecast

## Contents

- [Backlog forecast](#backlog-forecast)

## Backlog forecast

The Tasks drain card's **Backlog forecast** link shows **Time to drain**,
**Cost** and **Tokens**, each one p50–p90 range (cost in whole dollars; a
missing percentile reads **unknown**). Once time to drain has a quantile, a cost
or tokens total with no quantiles keeps an **Unknown** row with its reason in
the tooltip and accessible text.

It resamples delivery history and simulates the drain's admission behavior:
dependencies, file locks, dispatch order, CPU and memory fit, blocked, failed
and retried runs, review modes, and expected regression rework. The link's
tooltip gives the cost range to the cent below $100 and to the whole dollar from
$100, with the backlog and in-progress counts.

**Analytics › Forecast** uses the same USD precision and adds assumptions and
how earlier forecasts scored, but its range can differ: the Tasks card uses the
default 30-day history with no new arrivals, while Analytics reflects its
selected **History** and **Scenario**.

When the adjusted forecast is unavailable the card link reads **Backlog forecast
unavailable** and shows only the muted fallback rows with a drawable percentile,
labelled **Pre-regression baseline**, with no **Unknown** rows;

when the whole baseline has no quantile but its schedulable subset does, the
muted rows are that subset's figures, labelled **Pre-regression baseline, ‹n› of
‹N› schedulable tasks**, leaving a subset cost or tokens with no quantile out;

the reason, freshness and baseline caveat stay in the link tooltip and
accessible text (with the same subset count in the tooltip and accessible
caveat), and with no drawable baseline the link shows the unavailable state
without figures.

Time to drain excludes tasks whose effective `not_before` is still future and
tasks admission excludes with `no-drain`. The Forecast task table shows
scheduled work as **starts YYYY-MM-DD**; **Outside this drain** lists scheduled
starts and exclusion reasons separately, and the drain card summarizes those
holds too.

Their work hours, tokens and cost stay in spending totals without occupying
simulated slots or extending time to drain; their regression follow-up is
outside this drain. Already-running tasks stay in the drain even if their tags
or scheduled date change. Operator schedule overrides are respected. A
dependency on held work stays unforecastable until that work becomes startable
or finishes.

Model 19 separates these drain and spending populations; calibration keeps
earlier model versions apart.

This differs from the [`machine.auto_concurrency`
forecast](orchestration-dispatch.md#drain-admission-and-capacity), which checks
resource fit for the next admission and can affect which work proceeds when
enforcement is enabled. Backlog Forecast estimates the whole drain's time and
cost and never decides or changes live admissions.

Exploring scenarios or switching tabs starts, stops, prioritizes or admits no
work: dispatch authority stays with the ship and drain commands in [Entry
points](orchestration-dispatch.md#entry-points), admission with the drain's
ceiling and [readiness](orchestration-readiness.md).

A switch above the panel picks **Backlog forecast** (this section) or
**Resource forecast** ([resource view](orchestration-resource-forecast.md#resource-forecast-view)).
Each view reads only when first shown and on its own refresh, so switching
never refetches the other. The Backlog forecast has three tabs, each with its
own address; switching tabs never refetches and changes nothing.

- **Forecast** (`#analytics/forecast`): totals, the scenario switch, the task
  table in dispatch order, scheduled and excluded work with reasons, and the
  collapsed wait breakdown.
- **Accuracy** (`#analytics/forecast/accuracy`): the calibration card compares
  actuals against p50 and p90 for task hours, task cost, task tokens and the
  whole backlog (well calibrated: about half of actuals under p50, nine in ten
  under p90), with the newest earlier model's task-hour score below the table.
  Residual charts, stored forecasts and the method note (which tasks were
  sampled, since when) sit behind it.
- **Data gaps** (`#analytics/forecast/data-gaps`): a short statement of where
  the figures stand and why, then only nonzero coverage checks, in one
  **Open gaps** card. Its **This backlog** and **History** groups flow across
  two columns where the width allows, and in one column when the card is narrow.
  Each check has a count and a definition behind its info icon. The tab label
  carries the open-check count; the header says how many other checks are clear.
  - A group that continues into the second column repeats its heading there, so
    the rows share lines and each column names the group. A group that fills
    its own column keeps a single heading.

  - A collapsed **Details** section holds any schedulable-subset figures and
    their limits, the proposed-work reason when its totals are withheld, the
    unavailable-forecast note with its evidence, a partial-history note when
    historical checkpoints could not be read, and the full coverage checklist.

The Forecast tab's **Scenario** switch picks which tasks the figures forecast:

- **Current backlog** (default): backlog and in-progress tasks, no new
  arrivals.
- **With N proposed**: the same plus the N proposed tasks approved, from the
  response's if-approved evidence. The time-to-drain tile notes the p50 change
  against the current backlog. Disabled while no proposed-work forecast exists
  (for example, nothing proposed in this workspace); a proposed selection the
  response cannot back reads as the current backlog.

  - Under **With new arrivals** the time-to-drain tile still carries the
    if-approved figures, since that read includes them.
- **With new arrivals**: adds tasks arriving at the recent rate, refetching for
  that assumption; the info note beside the switch states it with recent
  filing and completion rates. An arrival sample missing tokens or cost leaves
  that simulation's total for that measure unavailable (never zero); time to
  drain and the other measure stay independent. A simulation reaching a bound
  withholds its totals and points back to Current backlog.

Every total is one p50–p90 range: a missing percentile reads **unknown**, a
total with neither **Unknown**, never zero. If the regression-adjusted forecast
is unavailable, the tiles show the labelled pre-regression baseline with one
warning line and a **Why** link into Data gaps; under a proposed scenario the
warning names that scenario's reason. An unschedulable task says why in place
of its start, and unforecastable dependencies withhold full totals in favor of
the schedulable subset.

To verify the card, open a single-workspace dashboard's Tasks drain card and
follow the forecast link to **Analytics › Forecast**. The header names the
source: **Stored** with the snapshot's age when the default view comes from the
newest stored snapshot, or **Live** when computed for the read (hover for
computation time); **Refresh** recomputes live. The card uses the default read:
30-day history, no new arrivals, the drain's leaf-run ceiling.

The default read may come from the newest stored snapshot while it is under 120
minutes old, so its ceiling is the drain's when stored. `refresh=1`, other
inputs, or no recent enough snapshot compute live, with the live ceiling. Only
the default read is stored and scored: the **History** select and **With new
arrivals** refetch; **With N proposed** figures come from the same response's
if-approved evidence without refetching.

The switch's pressed button names the displayed scenario, with the proposed
count in its label. The diagnostics read is
`GET /api/diagnostics/backlog_forecast`; `lookback_days`, `concurrency` and
`arrivals=on` change its assumptions, so omit them to compare with the card.
The aggregate dashboard has no workspace-specific forecast.
