# Read the resource forecast

## Resource forecast view

**Analytics › Forecast › Resource forecast**
(`#analytics/forecast/resources`) shows the `machine.auto_concurrency`
admission forecast that `orbit run profiles` prints, from the same profiles
and accuracy report, building none of its own. Header cards show:

- the drain's admission mode (off, shadow or enforce) and its source: the
  host's `machine.auto_concurrency.mode`, or a mode set explicitly at drain
  start;
- the host's cores and memory;
- the admit thresholds as percentages and absolute limits;
- the live baseline: the drain's newest recorded admission pass, as the Tasks
  drain card draws it, with its peaks and admit or hold decisions.

Three tabs, each with its own address:

- **Profiles** (`#analytics/forecast/resources`): one row per delivery
  profile — delivery count, horizon, peak CPU and memory and the minute each
  lands, per-delivery p50/p90 peaks, spread and build-like deliveries. Sparse
  profiles, which fall back to their base class, are badged; a filter narrows
  to change, no-diff, auto-task or sparse profiles. Per-minute curves are in
  **Analytics › Resources**.
- **Accuracy** (`#analytics/forecast/resources/accuracy`): forecast error per
  offset over the newest 5,000 host forecasts (`orbit run profiles
  --accuracy`), in two tables: the covered cohort (the forecast against its
  saved baseline plus the deliveries it covered — the admission model's own
  error), then the whole host, which also counts deliveries admitted after the
  forecast.

  - Each shows paired minutes, mean and absolute CPU/memory error, and the share
    measured above the forecast. Only covered-cohort rates above their thresholds
    are marked: CPU (a mean forecast) above 60%, and memory above 10%. The
    whole-host table adds unmeasured minutes. Both tables list their worst CPU
    and memory misses.
  - Memory is a calibrated tail estimate. It is the profiled mean plus an
    empirical multiplier of 2.6 standard deviations, floored at the largest
    survival-weighted profile p90, with flat memory added afterward and no
    p90-sum ceiling. The covered-cohort under-rate target is 5%; the 10% mark
    above is that target doubled.
- **Decisions** (`#analytics/forecast/resources/decisions`): per drain run,
  newest first — mode, passes and admissions, tasks enforce held, and tasks
  shadow would have held or added, plus sent and held pull request counts
  when it sent any. Hovering a count lists its task ids; a run link opens that
  drain's recorded admission pass (`orbit run show <run-id>`).

The view is read-only. Change the mode or thresholds with the
`machine.auto_concurrency.*` settings in
[configuration-settings-workflow.md](../../orbit-setup/references/configuration-settings-workflow.md#common-settings).
