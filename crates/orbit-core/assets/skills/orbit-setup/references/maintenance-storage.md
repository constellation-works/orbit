# Maintenance: stores, retention and evidence

## Contents

- [Audit events](#audit-events)
- [Store retention](#store-retention)
- [Admission receipt storage](#admission-receipt-storage)
- [Logs](#logs)
- [GitHub run-log cache](#github-run-log-cache)
- [Search indexes](#search-indexes)
- [What is evidence and must not be edited](#what-is-evidence-and-must-not-be-edited)

## Audit events

```bash
orbit audit list --since 1h --status failure
orbit audit stats --since 7d
orbit audit export --output audit.json
orbit audit prune --older-than 90d --confirm
```

The audit store records who called what, when, and whether it was denied. It
grows until pruned. Prune requires `--confirm`; export first if the history
matters.

## Store retention

The host store (`~/.orbit/orbit.db`) also keeps every run's audit events and
pipeline state, and the commit decision of every task transition (the task
commit journal). Each workspace keeps the blobs those events name under
`.orbit/state/audit/blobs/`. Three commands bound them; each only reports until
you pass `--confirm`:

```bash
orbit gc audit                        # rows and bytes past retention.audit_days, and unreferenced blobs
orbit gc audit --confirm              # delete them
orbit gc runs                         # terminal runs past retention.runs_days that still keep pipeline state, plus stored backlog forecasts older than 90 days
orbit gc runs --confirm               # drop that state and prune those forecasts; the run, its steps and summary stay
orbit gc journal                      # applied commit journal rows older than 14 days
orbit gc journal --confirm            # delete them; unsettled rows and each task's newest stay
orbit gc audit --older-than-days 30   # one-off window instead of the configured one
```

`retention.audit_days` defaults to 60 days and `retention.runs_days` to 30 days. New config
writes and command overrides below 30 are refused, because Reliability Pipeline
echo dedupe and forecast-accuracy limiter shares need 30 days of run state.

Older files with a shorter window load as 30 days with a warning; the file is
left intact. Persist the correction with `orbit config set retention.runs_days
30` (`--global` for the global file). Keep audit retention at 60 unless you have
a reason.

`gc audit` prunes the host-wide command audit, this workspace's run audit, and
run audit of unregistered workspace ids, then removes blobs no remaining audit
row, run step or pipeline state names. Other registered workspaces keep their
own window. Always kept: a blob written in the last 24 hours, one named by a
pending-publication marker newer than the cutoff, or one a write in progress
marked pending.

`gc runs` selects only success, failed, timeout, cancelled and interrupted runs
of this workspace and of unregistered workspace ids. It never touches a held run
(review evidence can still resume it) or any non-terminal run. The run row,
steps and summary stay, so `orbit run show`, run history and the Cost page keep
working; `archived_at` records when pipeline state was dropped.

The same pass prunes per-minute run and host resource history
(`run_resource_minutes`, `host_resource_minutes`) and admission forecasts older
than 30 days, regardless of the run window, except rows kept at any age: each
workspace, work class and complexity's newest 200 deliveries, the newest 10,000
forecasts, and host minutes from the oldest kept forecast onward.

The same pass also prunes stored backlog forecasts (`backlog_forecasts`)
older than 90 days, regardless of the run window, except each workspace's
newest 60 rows, which are kept at any age. Scoring and the residual
correction read the newest stored rows and the 90-day observation window
behind them, and a workspace idle past the cutoff still keeps its newest
rows, so calibration keeps working on the retained window.

Each workspace also keeps its newest 60 rows per model version (9 and later) at
least 90 days old: the mature samples calibration scores, which the newest 60
rows alone stop covering once younger rows fill them.

Auto-concurrency profiles and forecast accuracy keep working on those rows;
older raw samples are lost. Durable lock-denial facts and commit outcomes
preserve Lock contention and succeeded implement_one durations after pruning;
upgrade backfills existing evidence before GC.

Health Events, Incidents, Denials, `orbit audit` and the diagnostics friction
view lose raw history past the audit cutoff, with no rollups. Task-store
Codebase rankings and friction stats keep working. See the [state and backup
runbook](https://github.com/constellation-works/orbit/blob/main/docs/runbooks/RB-17-state-and-backup.md)
for each setting's history boundary.

`gc journal` deletes applied task commit journal rows older than 14 days, for
this workspace and unregistered workspace ids. Recovery replays only prepared
and committed rows; an applied row is already published to its task and kept
only to diagnose recent transitions. Prepared, committed and aborted rows stay,
as does each task's newest applied row.

The window is shorter because the journal grows fastest: at about 600 rows of
about 80 KB a day, 60 days would pass 2.5 GiB. Rows are selected by one read
with no write lock, then deleted by key in batches. The `store-gc` routine runs
it daily with the audit and run sweeps.

Deletes run in batches of 1,000 rows, each its own short write transaction, so
running workers are not starved. Freed pages stay in the database file; each
report shows the freelist, and `VACUUM` returns it to the filesystem. Run it
yourself while nothing is using Orbit:

```bash
sqlite3 ~/.orbit/orbit.db 'VACUUM;'
```

`orbit doctor --check store-retention` reports audit, run and journal candidates
with the host store size, free pages and largest tables and indexes. Bare runs
defer this check; `--deep` shows the store size only when it warns. Workspace payload
is a lower bound and excludes indexes and other tables; host candidates use the
current workspace's windows and exclude index space.

A store over 1 GiB warns
regardless of routine status. Review all three plans before enabling the
seeded `store-gc` routine ([automation-scheduler.md](automation-scheduler.md)).
VACUUM returns free pages, not retained live data.

On a replica checkout the same cron routine runs against that host's own store
without calling the owner; enable it there when this machine is the only place
those rows live. A delivery- or state-triggered copy stays owner-only.

## Admission receipt storage

Workspaces admitting tasks for replica checkouts keep admission request history
outside ordinary store GC. Logical payload accounting and permanent replay
tombstones are not file-size reclaim; for that, see Store retention above.

```bash
orbit doctor admission-receipts          # read-only inspection
orbit doctor admission-receipts --json
```

Run it on the owning checkout or through the owner's federated selector; a
replica refuses owner tools and names the owner. The report has three totals,
each a count and logical payload bytes: full admission receipts, permanent
tombstones, and claim-mutation receipts.

Logical bytes count UTF-8 JSON payload lengths only, excluding row keys,
indexes, free pages and write-ahead log state; they are not filesystem usage.
The inspection refuses while a commit is pending recovery; recover first, then
re-run.

Compaction is explicit, never automatic: admission does not scan receipt
history, so idle payloads accumulate until an operator runs it. Capture the
read-only report before and after. Run it only when deliberately authorized:

```bash
orbit doctor admission-receipts --compact
```

Under the exclusive admission boundary it first recovers pending commits, then
replaces eligible full receipts with permanent tombstones, which keep only the
originating machine identity, request identity and input digest in the same
persisted encoding as replay.

Eligible: idle receipts with no claim, and receipts whose claim settled, except
failed or revoked claims that kept a pull request (their full receipt authorizes
later external-merge settlement). Unsettled claims (claimed, running,
handed-off, repair-pending) keep full receipts, as does a receipt whose claim
record is missing.

Reservation expiry and age never count as settlement; there is no age-based
tombstone deletion.

Replay stays refused: an exact replay of a tombstoned request reports expiry, a
changed-input replay reports a mismatch; neither admits. Repeated runs are
idempotent and report the count compacted plus the resulting storage snapshot.

Claim-mutation receipts are reported but pruned separately, seven days after
settlement; this command does not prune them. Never delete receipts by age or
edit the store; use only the inspection and `--compact`.

## Logs

The global JSONL trace at `~/.orbit/state/logs/orbit.jsonl` opens lazily, on
the first emitted record. That write checks the active file's size and starts
roll-and-prune only when it exceeds its budget; the rolling step may check the
size again before renaming.

Long-lived processes separately run rotation and archive pruning at startup,
even when the active file is within budget:
`orbit mcp serve`, `orbit mcp listen`, `orbit web serve`, and `orbit clock tick`.

Outside invocations that run startup maintenance, a command that emits no file-routed records—such as `orbit --help`
when it emits no file-routed diagnostics—neither opens the file nor walks the
log directory. Plugin discovery can emit a warning while help builds the
command surface; that record can open the log.

Budgets are fixed in code, not tunable: seven days of archives, 500 MiB total, a
100 MiB active-file threshold. The former `runtime.log_retention_days`,
`runtime.log_max_total_mb` and `runtime.log_max_file_mb` keys are ordinary
unknown settings; delete them from `config.toml`.

```bash
orbit log -n 120
orbit log --level warn --since 1h
```

For a host-level incident, see
[operational-logs-triage.md](operational-logs-triage.md).

## GitHub run-log cache

`github.run.logs` keeps a completed job's or run's log on the host, so paging it
in byte or line windows (or by step) downloads it once. Its limits are fixed.

- **Location.** `<Orbit data root>/state/github-run-logs/` (`$ORBIT_ROOT` when
  set, else `~/.orbit`), a `0700` directory of `0600` files named
  `<sha256>.log`. Each entry is written to a staging file and renamed into
  place, so a partial download is never read.
  - A sibling lock file serializes publishes and removals; a removal deletes
    only the file it classified, so a concurrent fresh entry under the same name
    survives. An older unredacted directory is never read and is removed when
    the cache next opens or an agent sandbox is prepared.

- **Redacted before storing.** Before any byte reaches disk, staging files
included, terminal control sequences are removed and every span the response
redactor would rewrite is overwritten with same-length `*` bytes, so byte and
line coordinates match the served log. A log
whose secret is found only across lines is not cached. Every read of a
completed log, including the one that fills the cache, renders from the masked
copy, so cold and warm reads match. Only complete logs are stored.

- **Read rules.** Every read first asks the hosting service for the job's or
  run's status under the caller's current credential and checkout; the cache
  serves only when that succeeds and reports completed.
  - Keys use the host and repository from the status answer, never the request's
    repository text or placeholders: a job-scoped read keys on run, job, scope
    and any chosen `attempt`, after checking the job belongs to that attempt; a
    run-scoped read keys on run, attempt (the chosen one, else the latest) and
    scope, so a rerun never serves an earlier attempt; the job-log fallback keys
    on run and job, not scope, apart from the run-scoped entry for the same job.
  - When a run-scoped read prints nothing, is refused as not yet complete, or
    fails on an invalid-zip log archive, and the tool recovers from a completed
    job's own log, that whole-job log is cached too, so another window of the
    job reuses it. The recovery still reports the job and its `job_api_log`
    source through `source` and `source_jobs`.
  - A refused or failed status request falls through to the plain read,
    returning the provider's own error, never a cached log. A cache read or
    write failure is a miss, never a read error.

- **Never cached.** A job or run not completed, an empty log, a log over the
8 MiB source read limit, a log with a secret found only across lines, a read
whose status request failed, and a status answer naming no host and repository.

- **Bounds.** Entries older than 24 hours are not served. Successful stores
best-effort prune expired entries and staging files, then oldest entries above
256 MiB. Publication and cleanup share one lock, with at most 2 seconds of
advisory-lock wait per store. On contention the store and cleanup are skipped,
so the directory can temporarily exceed the size target; cleanup preserves
entries replaced since classification.

- **Access boundary.** Broker-only: every agent sandbox masks the directory, so
a confined worker reads a cached log only through the tool's bounded, redacted
response.

- **Inspection.** No command, and responses carry no hit flag; do not expect
one. List `<Orbit data root>/state/github-run-logs/` for entries; the lock,
`<Orbit data root>/state/github-run-logs.lock`, sits beside it under
`<Orbit data root>/state/`. Read `source` and `source_jobs` on a
`github.run.logs` response to tell a run-scoped read from a job-log recovery;
`github.auth.status` shows quota state, not cache state.

- **No settings.** Nothing to configure; do not invent keys.

## Search indexes

```bash
orbit doctor --check search-index         # search-index coverage
orbit search reindex                       # rebuild task chunks
```

Indexing is idempotent. Reindex after bulk task imports or a restore.
→ [search.md](../../orbit/references/search.md)

## What is evidence and must not be edited

Files under `.orbit/state/job-runs/`, `.orbit/state/audit/` and
`~/.orbit/state/` record what happened. Never edit them to clear a warning or
make a run look successful; fix the cause and re-run, leaving the failed run as
history.

For a validated task snapshot and same-authority recovery, use
[publication-bind.md](publication-bind.md). It does not back up logs,
credentials or scheduler state.

`orbit task export` and `orbit task import` move task bundles as portable
archives; `orbit task reindex` rebuilds the registry index from on-disk bundles
after a restore. Never delete `tasks/index.sqlite` to fix drift: it holds the
allocator's issued-id high-water mark for every workspace. If it is lost, stop
Orbit processes, reindex every workspace, and set the mark with
`orbit workspace init --force --task-id-start <N>` above every id ever issued;
Orbit refuses new task ids until then.

`orbit task export --output <archive.tar.zst> --ids <id>,<id>` selects tasks
(no IDs exports all). `orbit task import <archive.tar.zst>` defaults to
renumbering collisions and rewriting references; choose `--on-conflict fail` or
`skip` deliberately. Inspect the returned ID mapping.

For a read-only mirror of another host's tasks, use `--on-conflict owner-wins`:
it replaces only bundles whose task-ID prefix belongs to that host, never
touches locally minted IDs, and is safe to re-run. Import is not publication's
strict same-authority, identical-retry recovery; never use it to bypass a
publication ownership or divergence error.
