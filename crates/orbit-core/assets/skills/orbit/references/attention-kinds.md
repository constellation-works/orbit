# Operator attention: item kinds

Contents:

- [Final-recovery wait](#final-recovery-wait)
- [Open act requests](#open-act-requests)
- [Review waits](#review-waits)
- [Red CI](#red-ci)
- [Untriaged friction](#untriaged-friction)
- [Runtime kinds](#runtime-kinds)
- [Host health](attention-kinds-hosts.md#host-health)
- [Fleet notices](attention-kinds-hosts.md#fleet-notices)
- [Stalled residents](attention-kinds-hosts.md#stalled-residents)
- [Tripped routines](attention-kinds-hosts.md#tripped-routines)
- [Standing-drain keeper](attention-kinds-hosts.md#standing-drain-keeper)
- [Held ready tasks](attention-kinds-hosts.md#held-ready-tasks)
- [Parked locks](attention-kinds-hosts.md#parked-locks)
- [Provider-limit waits](attention-kinds-hosts.md#provider-limit-waits)
- [Stale owner base](attention-kinds-hosts.md#stale-owner-base)

## Review waits

`review_waiting` also lists a `review` task, checked in this order: a newest delivery run that ended `held`
on a `delivery_*` refusal, else a current `completion.hold` rule, else a current unmet-criteria hold. Each yields
an item even without a settled review certificate.

A live newest delivery run (`pending`, `running` or `retrying`) suppresses the `delivery_hold` and
`completion_hold` checks (`current_review_hold` returns no hold), but it does not suppress a current
unmet-criteria hold, which is checked separately and can still yield an item. A `review` task with none
of these holds and no settled certificate awaiting approval or a budget reset still produces no `review_waiting` item.

`detail.waiting_on` is `delivery_hold`, `completion_hold` or `unmet_criteria_held`.

A delivery hold names the refusal code (`detail.code`), the pull request (`detail.pr_number` and `refs.pr_number`) and the run (`detail.run_id` and `refs.run_id`); for `delivery_forge_observation_unavailable` its `next` is `orbit.run` action `resume` with command `orbit --workspace '<ws>' job resume <run>`, and for any other `delivery_*` code it is `orbit.run` action `show` with command `orbit --workspace '<ws>' run show <run>`, each carrying `input` `{id: <run>, workspace: <ws>}`.

A completion hold names the rule (`detail.rule`), the field, the configured value and what matched (`detail.field`, `detail.pattern`, `detail.matched`); `next` is to merge the pull request and approve the task. A delivery hold is reported ahead of a completion hold, and either is reported ahead of an unmet-criteria hold, on the same task.

An unmet-criteria hold with a readable report names the reporting run (`detail.run_id`) with the `partial_only`,
`landed` and `excluded` flags and the held criteria (`detail.criteria`); `next` is to inspect the hold and approve
the task, or accept the partial shortfall only when `partial_only` holds, the task has landed, and it is not
excluded (`partial_only && landed && !excluded`; an excluded task keeps the inspect-and-approve prompt).

When the unmet-criteria report is unreadable, the item still reports `detail.waiting_on` `unmet_criteria_held`
with `partial_only`, `landed` and `excluded` all false, omits `detail.run_id` and `detail.criteria`, and `next`
is to inspect the task (`orbit.task.show`).

A completion hold and an unmet-criteria hold are low severity; a delivery hold is medium. Reading attention does not resume a run, merge a pull request or approve a task. The settled-certificate cases are unchanged: `waiting_on` `approval` (approve the review) or `review_budget` (reset the budget).

`review_delivery_stalled` lists a task in `review` with an open delivery PR and
no active delivery or repair. An owner landing stop or a recorded base-suspect
or base-red hold can appear immediately. A conflicting PR or a failed required
check qualifies after 30 minutes, measured from the later of the head ref update
and the last completed check on that head.

Severity starts at medium and rises through the regular age thresholds. The item
names the PR, head and blocker. Check the suggested action to re-dispatch
stopped landing when the base is green or repair the PR otherwise. The same
state supplies the task board pill and detail banner. It clears when repair
starts, the PR closes or merges, or the task leaves review.

`merge_settlement_refused` lists a `review` task whose delivery PR has already
merged, but the external-merge sweep refused to settle it. Within the current
review episode, consecutive refusals with the same reason and merged head are
deduplicated. If a different refusal intervenes, a previously seen refusal can
be recorded again and becomes current: A → B → A produces three history
entries, while an immediate repeated A adds none.

`refs` carries `task_id` and `pr_number`; `detail` carries `code`
(`unmet_criteria_held`, `unverified_merged_head` or `settlement_refused`),
`pr_number`, `head_sha` and optional `merge_commit`.

Severity starts at medium and follows the regular age thresholds. For
`unmet_criteria_held`, `next` suggests approving or accepting an eligible
partial shortfall (`orbit task update <id> --approve`, with `orbit task
settle-merged <id>` in `also`).

For `unverified_merged_head`, `next` suggests
reconciliation on the owner (`orbit task reconcile-review inspect <id>`) for a
protected stopped follower handoff, or reviewing the merged PR head (`gh pr view
<pr_number>`, with approval and settlement in `also`) for an unclaimed task.
For other refusals, `next` suggests `orbit task
settle-merged <id>`. It clears when the task leaves `review`.

## Red CI

`ci_red` reads the provider behind `github.run.list` for the workspace base branch, cached per workspace for 60 seconds and bounded by a 10-second source timeout. The current base-branch head is the fetched remote-tracking branch (`origin/<base>`), not the local branch, which can lag behind it; advancing that head invalidates the cache. When no fetched head is available the source degrades as `source_unavailable` instead of treating any reported head as current.

Workflows are told apart by the provider's workflow id, so two workflow files that share a display name are decided separately (run numbers count per workflow); `detail.workflow` keeps the display name, and a provider that supplies no id falls back to the name. A workflow with a completed run on the current base-branch head is decided by its newest such run.

A workflow whose runs on the current head are all still pending is decided by its newest completed run on the base branch visible in the 100-run branch listing, whatever head it ran on, so a base that keeps landing while red stays red behind its pending newest head, and a newer green completion clears it; `detail.reported_head_sha` names the run's head and `detail.base_head_sha` the current head.

When the 100-run branch listing is full and a workflow pending on the current
head has no completed result in that listing, Orbit issues one filtered
follow-up per such workflow — its newest completed runs on the base branch by
numeric workflow id — within the same 10-second source deadline, then re-decides
candidates over the combined runs.

A usable recovered completion clears the degradation: a newer green completion
clears the item and a `failure`/`timed_out` reports the recovered run. Recovered
runs join the cached 60-second listing, so a cached read reuses them without a
provider call.

If no usable completion is recovered, the workflow gets a workflow-specific
degraded entry with code `source_unavailable`. Its `subject` uses the same key
as workflow grouping: `id:<workflow_id>` for any supplied workflow ID, numeric
or nonnumeric; `name:<workflow>` when the ID is absent but the workflow name is
present; or `run:<run_id>` when neither is present.

A filtered lookup is attempted only when the workflow ID is numeric. The
degraded entry remains when no numeric ID is available, the deadline expires
first, or the filtered read fails or returns no qualifying completed run
(matching ID and branch, with conclusion, run ID and timestamp).

A workflow with no run on the current head is not decided: an older head's
result alone is not current, and pending or unknown observations are never
green. The deciding run of a workflow that failed or timed out is high severity
and critical after both age thresholds. Its `since` is that run's `updated_at`,
or its `created_at` when the provider supplies no usable update time.

`detail.since_source` names the field used (`updated_at` or `created_at`), and
`detail.since_is_proxy: true` labels it an onset-time proxy, not an exact
completion timestamp.

When a CI-sweep repair task already exists for the failing run, `refs.task_id` names it and `next` shows that task.

A task recorded against an earlier run of the same workflow on the base branch counts too: later pushes fail under run ids it never recorded.
Otherwise `next` is `github.run.view`.

While a task commit is pending, the repair-task lookup is skipped rather than settling the pending commit: the red item still reports the failing run with `github.run.view`, and a `source_unavailable` degraded entry for `ci_red` names the pending commit as the reason the association is unavailable.

When that repair task is still in `backlog` more than an hour after it was
filed, carries an `os:<platform>` tag, and no live host of that OS is serving
the workspace (this host, or a follower whose executor census row is live), no
drain can claim it. The item then says so.

- `reason` ends with `repair <id> waits for a macos host (os:macos) and none is
  serving`.
- `detail.os_stranded_repair` carries `task_id`, `required_os`, `age_seconds`
  and `waits_for`.
- `next` is `orbit.workflow` `action: auto` to start a drain (run it on a host
  of that OS), with the task's `orbit.task.show` under `also`.
- A live matching host, a task already `in-progress`, `review`, `done` or
  `archived`, or one inside the hour adds nothing.
- The fingerprint changes when a stranded repair appears or changes, not as its
  age grows.

Missing provider authentication or a timeout yields `degraded` code `source_unavailable` without failing the call; on the workspace owner, a workspace with no recognisable remote contributes nothing and no degradation; a direct read on a replica checkout degrades with `source_unavailable` before the remote is checked, whether or not it has one; a candidate read (Orbit's own fan-out) on a replica contributes nothing and no degradation. `--exclude-kind ci_red` makes no provider call.

Each workspace allows at most one active `ci_red` provider worker at a time (capped process-wide at 16), and every phase (`auth`, `list`, `history`) checks the deadline before starting the next call so a timed-out read stops at the phase boundary and subsequent polls wait on the in-flight slot instead of spawning overlapping calls. Local host health runs before live CI, and the `ci_red` provider read is clamped inside the 12-second outer workspace deadline (holding back a 500ms return reserve) so a slow GitHub provider degrades only `ci_red` while preserving healthy non-CI items instead of collapsing the workspace into `source_timeout` rows.

Provider diagnostics redact secrets and distinguish which phase stalled or failed:

- `phase=auth`: `github.auth.status` timed out, failed, or reported missing authentication (with `auth_ms`).
- `phase=list`: initial `github.run.list` timed out or failed (with `auth_ms` and `list_ms`).
- `phase=history`: initial listing succeeded, and filtered history enrichment reported `attempted`, `succeeded`, `failed`, `skipped_deadline`, `timed_out`, `auth_ms`, `list_ms`, and `history_ms` on each workflow's `source_unavailable` entry. Incomplete history passes (`timed_out` or `skipped_deadline > 0`) are not cached so the next healthy read recovers immediately.
- `phase=budget`: the workspace read deadline was exhausted before auth check started.
- `phase=worker_cap`: the process-wide provider worker cap was reached.
- `in_flight=true`: the caller waited on an already-running worker for the same workspace without starting an overlapping provider call.

Every `ci_red` item reports `detail.freshness`: `live` (fetched on this read), `cached` (within the 60-second cache TTL, with `cached_at` and `cache_age_seconds`), or `stale_cached` (preserved from an expired cache entry for the exact same `(base_branch, head_sha)` when a live refresh failed or timed out, with `cached_at`, `cache_age_seconds`, and `refresh_incomplete: true`, always accompanied by `ci_red` `source_unavailable` degradation; in a cache-only resident read past TTL, `refresh_incomplete` is `false`). Stale cached runs are never substituted for a different branch or base head, and unknown CI is never reported as green.

### Safe independent checks while `ci_red` is degraded

- Keep watches intact; do not mutate live subscriptions, credentials, or drains in response to a transient timeout.
- Read healthy non-CI attention directly with `orbit attention --exclude-kind ci_red --json`.
- Isolate whether auth or run listing is slow with `orbit tool run github.auth.status` and `orbit tool run github.run.list --input '{"branch":"<base>","limit":100}'` (or `gh run list --branch <base> --limit 100`).
- Orbit returns healthy non-CI items alongside `degraded` entries without suppressing incomplete status. A downstream consumer that fails closed on any non-empty `degraded` array discards healthy items on the consumer side rather than Orbit dropping them.

## Untriaged friction

`friction_untriaged` lists friction records still `open`, with `since` at `created_at`, low severity (medium after the first age threshold), and `next` as `orbit.friction` action `update` with `status: triaged`. Triaged and resolved records are not listed.

## Runtime kinds

Runtime kinds read stored runs without reconciliation. `run_failed` reports recent failed,
timed-out or interrupted runs, suppressing older attempts superseded by a newer submission
of the same job/task and runs already named by a blocked item. On the workspace owner a run
whose task is terminal is omitted.

A replica cannot read the owner's task status, so a failed
run that names a task is still listed and `run_failed` is `degraded` with code
`source_unavailable` (task records on a replica are not authoritative; read the workspace
owner). A failed run that names no task is not degraded for that reason.

A failed PR watcher is marked `detail.superseded` and directs the reader to the
current task when the owner task points to a newer verified delivery for that
task. The current attempt and unverified run IDs retain ordinary advice.
`detail.held_claim` is true only while a claim for the run is still live.

`detail.claimed_leaf` is true when the run was a claimed leaf, including after
the claim settled as `failed`, `landed` or `revoked`. A settled claim does not
present as held. Severity is high when `held_claim` is true.

`run_stuck` detects a gone
owner before reconciliation or a run beyond its bound:

- a run that declares a deadline (a
  drain's stamped or extended window, or an explicit deadline/timeout in its input) is stuck
  only past that deadline plus 120 minutes, or when its pipeline `updated_at` or step activity
  has stalled for 120 minutes — a drain inside its window whose pipeline is still advancing is
  not stuck, and its item names `declared_deadline` and `last_progress_at`;
- a run that declares
  no bound is stuck beyond 120 minutes.

Each item carries `detail.owner_liveness`: `alive`, `stopped`, or `unknown`.
`unknown` means the owner cannot be judged here, including a foreign PID
namespace or an unavailable platform probe; it is not evidence of either life
or death. The cause and recovery advice remain unchanged.

`detail.current_step_id` and `detail.current_step_status` name the latest
recorded step and its state. `current_step_source` is `step_row` for a persisted
step row, `audit` when no step row exists but the run's step-lifecycle audit
trail records a step (with null status while still in flight), or `none` when no
step is recorded (both fields null). No step is inferred, and no step output or
log text is included.

Linux uses
`/proc` start identity with PID-namespace fencing; macOS uses libproc with a bounded `ps`
fallback. Unavailable identity is not proof of death; the age bound still applies. Active
runs remain visible beyond the 48-hour failure window.

`claim_stale` uses owner-side claim inspection and says “possibly stale”: reservation expiry,
a missing/terminal local bound run, unresolved merge intent or invalidated landing are
diagnostics. A remote run missing locally proves nothing.

Its recovery advice uses `orbit.task.recover` action `recover_claim`, with
`claim_id` and `workspace` known; `needs` declares `reason`, `request_key`,
`expected_phase` and `status` (a status the task lifecycle allows, such as
blocked or backlog). Read `detail.phase` and inspect the claim before supplying
operator inputs.

The advice's summary says who may call it: an operator, or a resident cycle
holding `recover` once the reservation has expired and the claiming host reports
no live run. Attention never executes recovery, resume or cancellation. Generic
resume advice preserves the action's ordinary admission guards.

Host, fleet and provider kinds are in [attention-kinds-hosts.md](attention-kinds-hosts.md).


## Final-recovery wait

`final_recovery_wait` reports a backlog task held after final recovery. Its
detail names the condition, why the task waits and when the wait expires.
Admission resumes once the dependency is done, the base's required checks
pass, or for a `provider: <name>` wait, both any provider hold or outage has
ended and no live gating usage limit holds that provider (a limit clears when
its reset passes or a below-limit reading replaces it). A standing wait
contributes no decision request.

## Open act requests

`act_open` reports one item per open `act_request` decision on every registered
host (derived on each workspace owner like the other task-level kinds, and never
duplicated as `decision_open`). Each item carries `refs.decision_id` (the
request id) alongside its holder `refs.task_id`, `detail.gate` (`act_request`),
`detail.act_count` and optional `detail.filer`.

Severity is high (`authority` tier). `next` links to `orbit.decision` action
`show` (`orbit --workspace '<ws>' decision show <id>`) so the operator inspects
Orbit's card before answering, with allowed answers in `also`. The item clears
as soon as the request is answered, superseded or expired.

`act_failed` reports an act request a pre-approved `[[acts.allow]]` line
settled with no press (answered by `act:allow`) whose run failed, timed out or
ended with no outcome. It carries `refs.decision_id`, `detail.entry`,
`detail.words`, `detail.state` (`failed` or `unknown`) and, when the run
started, `detail.run_id` and `detail.code`. Severity is high. `next` is
`orbit decision show <id>`. The item stays while its holder task is open.
