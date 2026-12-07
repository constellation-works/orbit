# Operational logs: cost accounting and admission diagnostics

## Prompt-Size Cost Accounting

A prompt-size tier is chosen per model request from its whole input-side
prompt: uncached input, cache reads and cache-creation tokens, including a
separate longer-lived cache-write bucket when reported. With per-request
usage, each request at or above a tier's threshold is priced wholly at that
tier; requests below use base rates. Invocation-wide totals cannot show which
requests reached the threshold.

Orbit derives an estimate from the recorded model, time and usage against its
versioned model-rate table. A provider-reported amount, when available, is
separate. Neither promises an external invoice or states current provider
prices.

An unknown derived cost is unavailable, not zero: no rate row covers the
model and time, input and cache buckets are inconsistent, or a tier might
apply but per-request usage was not captured. Without per-request usage, an
invocation total below the threshold keeps base-rate cost known; a total at
or above it leaves cost unknown. A captured empty list means all relevant
requests stayed below the capture floor; a missing list means request detail
was unavailable.

To check a figure, open **Analytics › Cost**, choose workspace and window, and
review **Provider-reported** and **Derived estimate** with their coverage
counts. Use **Same-invocation comparison** only when its count is nonzero; the
separate totals can cover different invocations. Model token totals are
normalized usage attribution, not a cross-provider cost ranking.

If derived coverage is short, check whether a rate applies for the model and
time, then whether request-level usage exists for invocations that could have
crossed a threshold. A coverage gap is not evidence of zero usage or spend.

## Delivery Profiles and Admission Diagnostics

Inspect these read-only surfaces when work waits despite a free worker slot:

```bash
orbit run profiles --json
orbit run profiles --accuracy --json
orbit run readiness --json
orbit config keys --json
orbit config show
```

Profiles summarize per-delivery CPU and memory on this host by workspace, work
class and complexity (`auto-task:<template>` profiles omit complexity). Each key
has a union window across crew models and one per crew model, each over its last
`profile_window` completed deliveries regardless of age or Orbit version.
Resumed or retried deliveries are excluded.

Sparse keys fall back to broader profiles; check sample counts and spread first.
`BUILD_FLAG` marks no-diff work using more than one core for two consecutive
minutes, listing its deliveries; templates that build by design, such as QA
sweeps, are exempt. It is evidence, not proof of a defect.

`--accuracy` compares forecasts recorded in `shadow` or `enforce` with
measured host load 5, 10, 20 and 30 minutes ahead, and reports shadow
admission differences. Error is forecast minus measured (negative =
underestimate). Unmeasured points are reported separately and establish no
accuracy. Forecast modes and settings: [configuration-settings-workflow.md](configuration-settings-workflow.md#common-settings).

Forecast fit, the fixed worker-slot ceiling and sustained resource throttling
are separate admission checks; diagnostics authorize no policy change.

Readiness names `host_shutdown_scheduled` with the scheduled time and mode.
New unattended admissions hold within the fixed 180-minute window; later
schedules stay visible while admissions continue. Running work is untouched.
Report the schedule; preserve the hold and operator capacity policy rather
than raising concurrency, changing forecast thresholds or cancelling a
shutdown automatically.
