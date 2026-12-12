# Tools: registry tool details and provenance

Contents:

- [Registry tool details](#registry-tool-details)
  - [GitHub run logs](#github-run-logs)
  - [GitHub auth status](#github-auth-status)
  - [GitHub tag, pull-request and check reads](#github-tag-pull-request-and-check-reads)
  - [Resident tools](#resident-tools)
  - [Distributed drain tools](tool-surface-registry-drain.md#distributed-drain-tools)
  - [Experiment tools](#experiment-tools)
  - [Artifact and recovery tools](tool-surface-registry-drain.md#artifact-and-recovery-tools)
  - [Workflow tools](#workflow-tools)
- [Model provenance](#model-provenance)
  - [Historical agent invocations](#historical-agent-invocations)
- [Missing operations](#missing-operations)

## Registry tool details

Detail for tools whose registry description (`orbit tool show <tool>`,
`orbit tool list`) is kept to a sentence or two. The notice tools are under
[Fleet notices](tool-surface-notices.md#fleet-notices), `orbit.task.block_triage` under
[Pilot-warning triage](tool-surface-pilot.md#pilot-warning-triage) and `orbit.agents.scorecard`
under [Agent scorecards](tool-surface-scorecards.md#agent-scorecards).

### GitHub run logs

`github.run.logs` reads a bounded excerpt of one GitHub Actions run's logs:
failed steps by default, or the full log, plus runner checkout evidence.

- **Narrowing.** Scope the excerpt to a named step (`step`, usually with `job`),
  a byte window (`byte_start`/`byte_end`, 0-based, end-exclusive) or a line
  window (`line_start`/`line_end`, 1-based, end-exclusive). A window combined
  with `step` applies within the step section. An absent step or window fails
  without returning other log bytes. The response reports the selection and its
  `selected_bytes`/`selected_lines`.
- **Step mapping in a raw job log.** Steps are named only by their
  `Run <command>` display group, which closes before the command runs, so a
  step matched there includes its post-group runtime output until the next
  `Run` step. A workflow `name:` that differs from its `Run <command>` cannot be
  reliably mapped in a raw log and fails with an explicit unsupported-mapping
  error instead of a not-found error. Omit `step` and read by `job` with `scope`
  or a byte/line window to recover.
- **Limits.** The source stream is read incrementally with an 8 MiB stdout limit
  and a process timeout. A separate `diagnostic_unit` retains a unique complete
  failing runner command up to 256 KiB; display truncation does not imply
  missing command evidence. Source-limit exhaustion is retryable.
- **Recovery.** When the run-scoped read succeeds with no output, GitHub says
  the parent run is still in progress, or GitHub serves the run's log archive as
  an invalid zip, the excerpt can be recovered from the log API of a verified
  completed job belonging to that run; `failed` scope is restricted to
  unsuccessful jobs. `source` and `source_jobs` identify the recovery. Other
  errors remain errors.
- **Earlier attempt.** A `job` the latest attempt does not list is read only when its own metadata shows this run, completed, and unsuccessful under `failed` scope.
- **Cache.** A completed job's or run's log is kept under `state/github-run-logs/`
  in the Orbit data root (`ORBIT_ROOT` when set, else `~/.orbit`), so paging one
  log in windows downloads it once. The directory is `0700` and each entry a
  `0600` file, written through a staging file and renamed into place. Agent
  sandboxes mask the directory, so an agent reads a cached log only through this
  tool's bounded, redacted response.
- **Redaction.** Before any byte is stored, each span the response redactor would
  rewrite is overwritten with `*` bytes of the same length, so byte and line
  coordinates stay those of the log GitHub served. Every read of a cached log, the
  read that fills the cache included, renders from that masked copy, so a cold and
  a warm read return the same output.
- **Read rules.** Every read first asks GitHub for the job's or run's status under
  the caller's current credential and checkout. The cache serves a read only when
  that request succeeds and reports the job or run completed. Keys use the host and
  repository GitHub reports, not the `repo` text the request names:
  - a job-scoped read (`job`): run, job and scope;
  - a run-scoped read: run, attempt and scope, so a rerun never serves an earlier
    attempt's log;
  - the job-log fallback: run and job, not scope, kept apart from the run-scoped
    entry for that job.

  A refused or failed status request is a plain read, never a cached log.
- **Never cached.** A job or run that is not completed, an empty log, a log whose
  secret the redactor finds only across lines, a read whose status request failed,
  and a status answer that names no host and repository. A read past the 8 MiB
  source limit fails and stores nothing.
- **Bounds.** Entries older than 24 hours are not served. Successful stores
  best-effort prune expired entries and staging files, then oldest entries above
  256 MiB. Publication and cleanup share one lock, with at most 2 seconds of
  advisory-lock wait per store. On contention the store and cleanup are skipped,
  so the directory can temporarily exceed the size target; cleanup preserves
  entries replaced since classification.
- **Earlier releases.** Earlier releases kept unredacted logs in
  `cache/github-run-logs/`. Orbit does not read those files; it removes them when
  the cache is next opened or an agent sandbox is prepared.

### GitHub auth status

`github.auth.status` preflights the GitHub CLI surface: whether a GitHub CLI is
present on this execution lane (`available`) and whether it holds usable
credentials there (`authenticated`). Neither is an error: record a
capability-unavailable outcome, not a clean result.

Top-level `quota` fields: `agent_reserve_percent`, `background_reserve_percent`,
`delivery_reserve_percent`; `quota.resources[]` entries: `limit`, `remaining`,
`reset_at` (`state: unknown` if unreadable), per-class `calls`/`refused` counters
and refusal flags; `delivery_mutations_refused`: hold-only.


### GitHub tag, pull-request and check reads

`github.tag.list`, `github.pr.state`, `github.pr.delivery` and
`github.ref.checks` are read-only; a sandboxed agent's broker runs them on the
host with its credential.

- `github.tag.list` with `name` answers `found` for that exact tag, never a
  prefix match; without `name` it lists up to `limit` tags.
- `github.pr.state` answers `state`, `draft`, head, base, `merge_state` and
  `review_decision`.
- `github.pr.delivery` answers GitHub's `pull_request` and `head_push`, the
  head's latest push or `null`.
- `github.ref.checks` with `branch` answers each required check (branch
  protection and rulesets) and one `outcome`: `failed`, `pending` (also while
  one is missing), `passed` or `no_required_checks`. `required_complete:
  false` means the rulesets were unreadable.

### Resident tools

`orbit.resident.grant` widens or narrows a resident mandate's authority: its
rights (`dispatch`, `promote`, `merge`, `plugin_upgrade`, `refresh`, `recover`,
`promote_held`, `answer_triage`, `jobs`, `config`, `auto_task`, `accept_shortfall`,
`archive_superseded`) and covered workspaces.

- **Widening** (`add`, `workspaces`) is the human's. From an operator it applies
  at once. From any other caller it changes nothing and raises one
  `resident_authority` decision request that quotes `quote` verbatim and names
  your session; the authority changes only if a human answers `grant`. An open
  request for the same addition is returned, not duplicated; any authority
  change supersedes it.
- **Narrowing** (`remove`, `drop_workspaces`, a shorter deadline) applies at once
  for any caller that can write the assignment and is recorded with that caller.
- A call may not widen and narrow at once. Output is
  `{outcome, authority, request?}` with `outcome` `granted`, `requested` or
  `narrowed`.

`orbit.resident.metrics` reports the resident widening measures over a window,
derived read-only from task history, decision requests, checkpoints and audit
rows:

- provider token usage and model-price-derived cost, per cycle, total and split by progress or idle; missing usage or prices leave totals unavailable;
- manual interventions (per mandate and per active mandate-day);
- escalation load (per mandate-day and per human-day, median answer latency,
  share answered with the recommended option, expired-unanswered);
- reversal rate (resident decisions and actions a human undid within 7 days,
  each counted once);
- crashed-cycle recovery cost (cycles without a checkpoint, time to the next
  good checkpoint, recovery slot minutes, repeated actions, human interventions
  needed).

With `baseline`, the same measures are reported for an interactive assignment
task. A measure that cannot be derived reports `not_derivable`, never zero.

### Experiment tools

Mutating experiment verbs (`create`, `update`, `clone`, `start`, `pause`,
`resume`, `reweight`, `assign`, `conclude`, `abandon`, and CLI-only `delete`)
require operator capability; agent sessions are refused. `show`, `list` and
`readout` are read-only.

- `orbit.experiment.create` defines a new draft experiment: its arms (one
  control plus treatments, each with a weight and an overlay), the tasks it
  enrolls (`population`), its primary metric, guardrails and sample rules. Arms
  and overlays are validated on write and each overlay's digest is recorded; a
  draft assigns nothing.
- `primary_metric` selects the whole-task metric the verdict is read on:
  `total_tokens`, `cost_usd`, `lead_time`, `first_pass_acceptance`,
  `review_repairs`, `step_recoveries`, `final_recoveries`, `failed_checks`,
  `merge_conflicts`, `delivery_done_rate`, `escaped_regressions`,
  `lines_changed`, `cost_per_line`, or `lead_time_per_line`.
  - `cost_per_line` and `lead_time_per_line` divide arm totals by reviewable
    lines and require a `lines_changed` guardrail. Step-local metrics
    (`implement_tokens`, `implement_duration`, `turns_before_first_edit`,
    `result_bytes_before_first_edit`) are exploratory and may be used as
    guardrails, never as `primary_metric`.
- `orbit.experiment.update` edits a draft experiment's name, hypothesis, arms
  (the given list replaces every arm), population, metrics and sample rules.
  Only a draft can be edited; a started experiment is refused and changes only
  through `pause`, `resume`, `reweight`, `conclude` or `abandon`, or is cloned
  into a new draft.
- `orbit.experiment.clone` copies an experiment's definition (hypothesis, arms
  with current weights and overlays, population, metrics, sample rules, mode)
  into a new draft under a new name and a fresh assignment salt; retired arms
  are not copied and the source is unchanged.
- `orbit.experiment.start` starts a draft experiment, opening segment 1 and
  freezing its definition. It is refused unless `experiments.enabled` is true,
  while 3 experiments are already running, and unless the definition is
  complete: at least two arms with unique names, exactly one control, positive
  weights, a primary metric, and config values only for keys on
  `experiments.config_keys` (validated and stored for compatibility, with no
  per-run effect).
- `orbit.experiment.reweight` changes a running or paused experiment's arm
  weights, retires arms, or both; each call opens a new segment recorded in the
  event log with weights before and after so tasks stay distinguishable.
- `orbit.experiment.assign` forces a nonterminal task with no arm assignment, or
  with an `explicit_crew` exclusion for this experiment, into an active arm of a
  running experiment (shadow or live), recording `forced=true`. Existing arm
  assignments, other exclusions and overlapping experiment surfaces are refused.
- `orbit.experiment.conclude` concludes a running or paused experiment,
  recording the chosen arm (or none), the reason, and the readout JSON at that
  moment on the conclusion event (which `orbit experiment show` returns). A
  chosen arm files one proposed task naming the experiment, arm, readout verdict
  and overlay; no arm files nothing. Assignment stops.
  - A fresh admission gets no overlay from the concluded experiment, but another
    running live experiment whose population the task matches can still apply
    its overlay to that admission. Already-admitted runs and claims keep their
    captured treatment for supported surfaces (instructions, skills, tools,
    crew), including on resume.
  - Allowlisted config values remain stored in the capture for compatibility but
    have no per-run effect. Concluding changes no configuration or repository
    file.
- `orbit.experiment.delete` (operator CLI only) deletes a draft, concluded or
  abandoned experiment with its arms, events and assignments. It is refused for
  running or paused experiments, any that ran live and assigned tasks to arms
  (their crews and runs cite it), and any experiment concluded with an arm (its
  promotion task names it), including shadow experiments. Shadow experiments
  concluded without an arm applied nothing and can be deleted.
- `orbit.experiment.readout` compares experiment arms read-only (outcomes,
  intervals, differences, verdict) from its assignments and Orbit records;
  `--metric` narrows the report while the verdict stays on the primary metric
  and guardrails. Estimator, exclusion and verdict details:
  `https://orbit-cli.com/how-to/experiments/#read-the-readout`.

### Workflow tools

- `orbit.run` action `show` (`orbit.workflow.run.show`) fetches one durable
  workflow run by ID (operator only). The full response puts agent invocation
  outcome, failure reason and parsed answer (summary, findings, next steps and
  extra result fields; stdout blob references retain full provider output) under
  top-level `agent_invocation`, or at `run.agent_invocation` with
  `view: bounded`.

## Model provenance

MCP tool schemas do not accept `model` or `agent`. Attribution comes from the
session: a managed run's `ORBIT_AGENT_NAME` and `ORBIT_AGENT_MODEL`, or the
crew named by `orbit mcp serve --orchestrator`. On task creation, `created_by`
records that family; a full model ID is additionally retained once as
`created_by_model`. The CLI's `--model` is the explicit override on
`orbit tool run` and the human task commands that still take it.

Family
inference on that path is case-insensitive: `gpt-*`, `o1*` and `o3*` identify
codex; `claude-*`, `opus*`, `sonnet*` and `fable*` identify claude; `gemini-*`,
`grok-*`/`grok3*` and `muse-*` identify their respective families. Unknown
values are refused, and trusted runtime identity takes precedence over a
self-reported override. An `agent` input is refused.

Audit `session_model`
ignores tool input. For an MCP call it is the brokered job's resolved crew
model, otherwise a managed run's `ORBIT_AGENT_MODEL`, otherwise the
`--orchestrator` crew's configured model, otherwise `clientInfo.name`.
`clientInfo` stays audit-only: it is `self_reported_actor`, and `session_model`
only in that last position. It is not `created_by` and it is not the
authenticated role.

### Historical agent invocations

Host invocation and explorer delegation have been removed. Dispatch work
through tasks and `orbit run ship`, or use the provider's CLI for a one-off
question. Historical invocation answers remain readable with
`orbit run show <RUN_ID>` and `orbit run logs <RUN_ID>`.

## Missing operations

A CLI-only operation is not a nonexistent product feature. It requires process
access on the owning host, within the user's authority. Where the session
requires all durable operations through a particular MCP connection, stop and
report a missing operation instead of using CLI, SQLite, HTTP, or another MCP
server as a fallback. Read-only source inspection remains separate from durable
control-plane operations.

Drain and recovery tool details are in [tool-surface-registry-drain.md](tool-surface-registry-drain.md).
