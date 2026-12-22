# Reassess a completed CI repair

## Completed CI repair reassessment

When open-owner lookup misses, filing examines the completed exact-key owners the
lookup returns only when there are at most eight. With more than eight, it
examines none and reports `unresolved` with
`completed_owner_lookup_budget_exhausted`. The lookup is not capped: it may
return more than eight rows and runs even when no owner is examined. Each
snapshot allows at most 32 owner hydration and assessment attempts across the
examined owners; that limit does not cap returned rows.

Each owner may carry `ci-repair-assessment.json` (schema version 1) in its task
artifacts. Completion, ancestry, a shared key/test/path, task summaries and pilot
rationale are discovery hints, never coverage proof alone.

Required assessment fields:

- `schema_version: 1`, `task_id`, `failure_key`, `delivery_run_id`,
  `delivery_step_index`, and `landed_revision` (full commit SHA).
- `observations`: at most 32 records with string `run_id`, `job_id`, `checkout`,
  `diagnostic_sha256`, `branch`, and `ref_kind` (`integration` or `release`). The
  digest is the full SHA-256 of the selected diagnostic unit's exact UTF-8
  bytes, or of the complete untruncated excerpt when no unit was selected, with
  no signature normalization.

  - Source run/job/checkout and diagnostic bytes must match the collector
    snapshot, including retained assertion details and the omission accounting
    the collection contract enforces.
- `before` and `after`: `{path, sha256}` references to validation JSON artifacts
  on the same owner. Paths are relative to its artifact bundle; digests bind the
  exact file bytes; each artifact is at most 1 MiB.
- `command`: the same argv array in both validation records, with 1-32
  arguments, each nonempty and at most 1000 bytes; `diagnostic_details`: 1-16
  concrete assertion/error substrings of 20-4000 bytes each, at least one
  containing `assertion` or `error`, present in every observed diagnostic and
  failing validation output and absent from passing output; `coverage_reason`:
  nonblank, at most 2000 bytes, why the repair fixes those details.

Each validation artifact has `schema_version: 1`, `task_id`, `revision`,
`command`, `exit_code`, `outcome`, `origin`, `recorded_at` (RFC3339), and captured
`output`. Before must be `failed` with nonzero exit at the observed checkout;
after must be `passed` with zero exit at exactly the landed revision; both name
the same owner and command. `origin` is `recovered` for retained execution
evidence or `retrospective` for a newly executed check.

An assessment never executes argv or instructions copied from a log.

The owner's PR delivery run must be a `task_pr_pipeline` job run that exists,
succeeds, matches its recorded `job_run_id`, and lists that owner in its
original `task_ids`. The referenced successful completion step must have
`phase: complete`, `merge.merged: true`, the same `merge.landed_commit`, and the
owner among `completed_task_ids`; aggregate pipeline fields or agent result prose
cannot substitute. Git must confirm the observed checkout strictly predates the
landed revision.

The collector's observed branch head and the available local remote-tracking
(or local) branch must both contain the repair. Git inspection reuses the
bounded source reader (two seconds per command, thirty seconds total). Missing
objects or branch refs are unavailable evidence, never inferred ancestry, so a
post-fix recurrence, changed diagnostic, or branch without the repair stays
actionable.

Existing release/integration pilot dispositions and promotion authority are
unchanged.

For insufficient historical records, inspect the original collector/run evidence
and the covering delivery, and recover actual command/result evidence when
possible. Otherwise pick the narrow faithful command from repository
instructions and code, reproduce at the immutable pre-fix revision, validate at
the exact landed revision in isolated extracts or fixtures with independent
build outputs, and capture both outputs as explicitly retrospective records.

Attach those records and the structured assessment with `orbit.task.artifact`
action `put`, staging each file under `.orbit/tmp/`:

```bash
orbit tool run orbit.task.artifact --input '{"action":"put","id":"<owner-task-id>","source_path":".orbit/tmp/<file>","path":"<artifact name>"}'
```

`source_path` is the local file; `path` is the stored artifact name;
`orbit tool show <tool.name>` prints the schema. Never invent historical
execution artifacts or edit run state. Then reassess the same collector snapshot
through the filing path. The original insufficient state stays `unresolved`
until the referenced proof exists, and an existing open owner still takes
precedence.

Coverage appears in `repair_assessments` and `skipped_existing` as
`covered_by_repair`, with the owner, source provenance and evidence references.
Filing keeps an idempotent `ci-repair-observations/<digest>.json` receipt on
the completed owner without changing its meaning or lifecycle, creating another
repair task, or sending it to pilot/implementation admission.

While an execution claim protects the owner, this receipt and an open compiler
owner's observation are listed in `deferred_attribution` and land when the claim
settles. Unavailable, contradictory and over-budget assessments report
`unresolved` with a bounded reason and leave ordinary proposed filing and pilot
checks available. There is no extra incident store, scheduler, automatic
revalidation command or unbounded historical scan.
