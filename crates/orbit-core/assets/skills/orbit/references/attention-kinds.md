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

`review_waiting` also lists a `review` task, checked in order: a newest delivery run ended `held` on a `delivery_*` refusal, else a current `completion.hold` rule, else a current unmet-criteria hold. Each yields an item even without a settled review certificate.

A live newest delivery run (`pending`/`running`/`retrying`) suppresses `delivery_hold`/`completion_hold` checks (`current_review_hold` returns no hold) but not a separately checked unmet-criteria hold. A `review` task with no hold and no settled certificate awaiting approval/reset yields no `review_waiting` item.

`detail.waiting_on` is `delivery_hold`, `completion_hold` or `unmet_criteria_held`.

A delivery hold names `detail.code`, the PR (`detail.pr_number`/`refs.pr_number`), and the run (`detail.run_id`/`refs.run_id`). For `delivery_forge_observation_unavailable`, `next` is `orbit.run` `resume` (`orbit --workspace '<ws>' job resume <run>`); otherwise `orbit.run` `show` (`orbit --workspace '<ws>' run show <run>`); each carries `input` `{id: <run>, workspace: <ws>}`.

A completion hold names `detail.rule`, `detail.field`, `detail.pattern`, and `detail.matched`; `next` merges the PR and approves the task. On one task, delivery holds precede completion holds, which precede unmet-criteria holds.

A readable unmet-criteria report names `detail.run_id`, the `partial_only`/`landed`/`excluded` flags, and `detail.criteria`; `next` inspects the hold and approves, or accepts a partial shortfall only when `partial_only && landed && !excluded` (excluded tasks keep inspect-and-approve).

When the unmet-criteria report is unreadable, the item still reports `detail.waiting_on` `unmet_criteria_held` with `partial_only`, `landed`, and `excluded` all false, omits `detail.run_id` and `detail.criteria`, and `next` inspects the task (`orbit.task.show`).

Completion and unmet-criteria holds are low severity; a delivery hold is medium. Reading attention never resumes a run, merges a pull request, or approves a task. Settled-certificate cases are unchanged: `waiting_on` `approval` (approve the review) or `review_budget` (reset the budget).

`review_delivery_stalled` lists a `review` task with an open delivery PR and no active delivery/repair. An owner landing stop or recorded base-suspect/base-red hold qualifies at once; a conflicting PR or failed required check after 30 minutes from the later of head-ref update and last completed check on that head.

Severity starts medium, rising on age thresholds. The item names PR, head, and blocker; its action re-dispatches stopped landing (green base) or repairs the PR. The same state feeds the board pill/banner. It clears when repair starts, the PR closes/merges, or the task leaves `review`.

`merge_settlement_refused` lists a `review` task whose delivery PR has merged but the external-merge sweep refused to settle. Within an episode, consecutive same-reason/same-head refusals dedupe; an intervening different refusal re-arms a seen one (A → B → A: three entries; an immediate repeated A: none).

`refs` carries `task_id` and `pr_number`; `detail` carries `code`
(`unmet_criteria_held`, `unverified_merged_head` or `settlement_refused`),
`pr_number`, `head_sha` and optional `merge_commit`.

Severity starts at medium and follows the regular age thresholds. For `unmet_criteria_held`, `next` suggests approving or accepting an eligible partial shortfall (`orbit task update <id> --approve`, with `orbit task settle-merged <id>` in `also`).

For `unverified_merged_head`, `next` suggests reconciliation on the owner (`orbit task reconcile-review inspect <id>`) for a protected stopped follower handoff, or reviewing the merged PR head (`gh pr view <pr_number>`, approval and settlement in `also`) for an unclaimed task. For other refusals, `next` suggests `orbit task settle-merged <id>`. It clears when the task leaves `review`.

## Red CI

`ci_red` reads the provider behind `github.run.list` for the workspace base branch, cached per workspace for 60 seconds under a 10-second source timeout. The current base-branch head is the fetched remote-tracking branch (`origin/<base>`), not the lagging local branch; advancing it invalidates the cache. With no fetched head, the source degrades as `source_unavailable` rather than treating any reported head as current.

Workflows are distinguished by provider workflow id (same-named files decided separately; run numbers count per workflow); `detail.workflow` keeps the display name, with fallback to the name when no id is supplied. A workflow with a completed current-head run is decided by its newest such run.

A workflow whose current-head runs are all pending is decided by its newest completed base-branch run in the 100-run listing, whatever its head: a base that keeps landing while red stays red behind its pending head, and a newer green completion clears it. `detail.reported_head_sha` names the run's head; `detail.base_head_sha` the current head.

When the 100-run listing is full and a workflow pending on the current head has no completed result in it, Orbit issues one filtered follow-up per such workflow — its newest completed base-branch runs by numeric workflow id — within the same 10-second deadline, then re-decides over the combined runs.

A usable recovered completion clears the degradation: newer green clears the item, and `failure`/`timed_out` reports the recovered run. Recovered runs join the cached 60-second listing, so a cached read reuses them without a provider call.

If no usable completion is recovered, the workflow gets a workflow-specific `source_unavailable` degraded entry. Its `subject` reuses the grouping key: `id:<workflow_id>` for any supplied ID (numeric or not), `name:<workflow>` when only the name is present, or `run:<run_id>` when neither is.

A filtered lookup is attempted only for a numeric workflow ID. The degraded entry remains with no numeric ID, on deadline expiry, or when the filtered read fails or returns no qualifying completed run (matching ID and branch, with conclusion, run ID, and timestamp).

A workflow with no run on the current head is not decided: an older head's result is not current, and pending/unknown is never green. A failed/timed-out deciding run is high severity, critical after both age thresholds; its `since` is `updated_at`, or `created_at` when no usable update time is supplied.

`detail.since_source` names the field used (`updated_at`/`created_at`); `detail.since_is_proxy: true` marks it an onset-time proxy, not an exact completion timestamp.

When a CI-sweep repair task already exists for the failing run, `refs.task_id` names it and `next` shows that task.

A task recorded against an earlier run of the same workflow on the base branch counts too: later pushes fail under run ids it never recorded. Otherwise `next` is `github.run.view`.

While a task commit is pending, repair-task lookup is skipped rather than settling it: the red item still reports the failing run with `github.run.view`, and a `source_unavailable` degraded entry for `ci_red` names the pending commit as the reason no association is available.

When that repair task is still `backlog` over an hour after filing, carries an `os:<platform>` tag, and no live host of that OS serves the workspace (this host, or a follower with a live executor census row), no drain can claim it, and the item says so.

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

Missing provider authentication or a timeout yields `degraded` code `source_unavailable` without failing the call. On the workspace owner, a workspace with no recognisable remote contributes nothing and no degradation; a direct read on a replica degrades before the remote is checked, whether or not it has one; a candidate read (Orbit's fan-out) on a replica contributes nothing and no degradation. `--exclude-kind ci_red` makes no provider call.

One `ci_red` worker runs per workspace (process-wide cap 16). Each phase checks its deadline before the next call, so timed-out polls wait on the in-flight slot instead of overlapping. Host health runs first; the read is clamped in the 12-second workspace deadline (500ms reserve), so slow GitHub reads degrade only `ci_red`.

Provider diagnostics redact secrets and name the stalled phase:

- `phase=auth`: `github.auth.status` timed out, failed, or unauthenticated (`auth_ms`).
- `phase=list`: the initial `github.run.list` timed out or failed (`auth_ms`, `list_ms`).
- `phase=history`: listing succeeded; enrichment reports `attempted`/`succeeded`/`failed`/`skipped_deadline`/`timed_out` with `auth_ms`/`list_ms`/`history_ms`. Incomplete history is not cached, so the next healthy read recovers at once.

Every `ci_red` item reports `detail.freshness`: `live` (fetched this read), `cached` (within the 60-second TTL, with `cached_at`/`cache_age_seconds`), or `stale_cached` (an expired same-`(base_branch, head_sha)` entry kept on failed refresh, with `cached_at`/`cache_age_seconds`, `refresh_incomplete: true`, and `source_unavailable`; resident past-TTL cache-only reads: `false`).

Stale cached runs are never substituted for another branch or head, and unknown CI is never green.

While `ci_red` is degraded, keep watches intact and mutate no subscriptions, credentials, or drains. Read healthy items with `orbit attention --exclude-kind ci_red --json`; isolate a slow phase with `orbit tool run github.auth.status` or `orbit tool run github.run.list --input '{"branch":"<base>","limit":100}'`.

Orbit never suppresses incomplete status; a consumer failing closed on any `degraded` entry discards healthy items on its own side.

## Untriaged friction

`friction_untriaged` lists friction records still `open`, with `since` at `created_at`, low severity (medium after the first age threshold), and `next` as `orbit.friction` action `update` with `status: triaged`. Triaged and resolved records are not listed.

## Runtime kinds

Runtime kinds read stored runs without reconciliation. `run_failed` reports recent failed/timed-out/interrupted runs, suppressing attempts superseded by a newer submission of the same job/task and runs named by a blocked item; on the owner, terminal-task runs are omitted.

A replica cannot read owner task status, so a failed run naming a task is still listed and `run_failed` degrades as `source_unavailable` (replica task records are not authoritative; read the owner). A failed run naming no task is not degraded for that reason.

A superseded failed PR watcher is marked `detail.superseded` and directs the reader to the current task when the owner task points to a newer verified delivery. Current-attempt and unverified run IDs retain ordinary advice. `detail.held_claim` is true only while a claim for the run is live.

`detail.claimed_leaf` is true for a claimed-leaf run, including after the claim settled as `failed`, `landed`, or `revoked`; a settled claim never presents as held. Severity is high when `held_claim` is true.

`run_stuck` detects a gone
owner before reconciliation or a run beyond its bound:

- a run declaring a deadline (a drain's stamped/extended window, or an explicit input deadline/timeout) is stuck only past that deadline plus 120 minutes, or when pipeline `updated_at`/step activity stalls for 120 minutes — a drain in-window with an advancing pipeline is not stuck, and its item names `declared_deadline` and `last_progress_at`;
- a run declaring no bound is stuck beyond 120 minutes.

Each item carries `detail.owner_liveness`: `alive`, `stopped`, or `unknown`. `unknown` means the owner cannot be judged here (foreign PID namespace, unavailable probe); it evidences neither life nor death. Cause and recovery advice are unchanged.

`detail.current_step_id`/`detail.current_step_status` name the latest recorded step and state. `current_step_source` is `step_row` (persisted row), `audit` (no row, but the lifecycle audit trail records a step; null status in flight), or `none` (nothing recorded; both fields null). No step is inferred; no step output/log text is included.

Linux uses `/proc` start identity with PID-namespace fencing; macOS uses libproc with a bounded `ps` fallback. Unavailable identity is not proof of death; the age bound still applies. Active runs remain visible beyond the 48-hour failure window.

`claim_stale` uses owner-side claim inspection and says “possibly stale”: reservation expiry, a missing/terminal local bound run, unresolved merge intent, or invalidated landing are diagnostics. A remote run missing locally proves nothing.

Recovery advice uses `orbit.task.recover` `recover_claim` (`claim_id`, `workspace` known); `needs` declares `reason`, `request_key`, `expected_phase`, and a lifecycle-allowed `status` (e.g. blocked/backlog). Read `detail.phase` and inspect the claim first.

The summary names who may call it: an operator, or a resident cycle holding `recover` after reservation expiry with no live run on the claiming host. Attention never executes recovery/resume/cancellation; generic resume advice keeps ordinary admission guards.

Host, fleet and provider kinds are in [attention-kinds-hosts.md](attention-kinds-hosts.md).


## Final-recovery wait

`final_recovery_wait` reports a backlog task held after final recovery; detail names the condition, wait reason, and expiry. Admission resumes when the dependency is done or base required checks pass, or (`provider: <name>` waits) any provider hold/outage ends and no live gating usage limit holds the provider (clears at reset or on a below-limit reading). A standing wait contributes no decision request.

## Open act requests

`act_open` reports one item per open `act_request` decision on every registered host (derived on each workspace owner like other task-level kinds, never duplicated as `decision_open`). Each carries `refs.decision_id`, holder `refs.task_id`, `detail.gate` (`act_request`), `detail.act_count`, and optional `detail.filer`.

Severity is high (`authority` tier). `next` links to `orbit.decision` `show` (`orbit --workspace '<ws>' decision show <id>`) so the operator inspects Orbit's card before answering, with allowed answers in `also`. It clears when the request is answered, superseded, or expired.

`act_failed` reports an act request a pre-approved `[[acts.allow]]` line settled with no press (`act:allow`) whose run failed, timed out, or ended without an outcome. It carries `refs.decision_id`, `detail.entry`, `detail.words`, `detail.state` (`failed`/`unknown`), and, when the run started, `detail.run_id` and `detail.code`. Severity is high; `next` is `orbit decision show <id>`. The item stays while its holder task is open.
