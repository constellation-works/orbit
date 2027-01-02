# Operator attention: item kinds

Contents:

- [Final-recovery wait](#final-recovery-wait)
- [Open act requests](#open-act-requests)
- [Review waits](attention-kinds-review.md)
- [Untriaged friction](#untriaged-friction)
- [Runtime kinds](#runtime-kinds)
- [Red CI](attention-kinds-ci.md)
- [Host, fleet and provider kinds, and memory stalls](attention-kinds-hosts.md)

A local `review_waiting` delivery hold is not current when the task's history, after that run finished, records that its candidate was discarded, that the task was requeued, or that a claim was handed off. A run held after those events still reports its own delivery hold. The checks and the next step are in [Review waits](attention-kinds-review.md#review-waits).

## Untriaged friction

`friction_untriaged` lists friction records still `open`, with `since` at `created_at`, low severity (medium after the first age threshold), and `next` as `orbit.friction` action `update` with `status: triaged`. Triaged and resolved records are not listed.

## Runtime kinds

Runtime kinds read stored runs without reconciliation. `run_failed` reports recent failed/timed-out/interrupted runs, suppressing attempts superseded by a newer submission of the same job/task and runs named by a blocked item; on the owner, terminal-task runs are omitted. `detail.error_sentence` says in plain words what stopped the run: the run's own step code, else the sentence of the failed child run that its run page names as the root cause. It is null when neither has a code Orbit defines.

A replica cannot read owner task status, so a failed run naming a task is still listed and `run_failed` degrades as `source_unavailable` (replica task records are not authoritative; read the owner). A failed run naming no task is not degraded for that reason.

A superseded failed PR watcher is marked `detail.superseded` and directs the reader to the current task when the owner task points to a newer verified delivery. Current-attempt and unverified run IDs retain ordinary advice. `detail.held_claim` is true only while a claim for the run is live.

`detail.claimed_leaf` is true for a claimed-leaf run, including after the claim settled as `failed`, `landed`, or `revoked`; a settled claim never presents as held. Severity is high when `held_claim` is true.

`run_stuck` detects a gone
owner before reconciliation or a run beyond its bound:

- a run declaring a deadline (a drain's stamped/extended window, or an explicit input deadline/timeout) is stuck only past that deadline plus 120 minutes, or when pipeline `updated_at`/step activity stalls for 120 minutes — a drain in-window with an advancing pipeline is not stuck, and its item names `declared_deadline` and `last_progress_at`;
- a run declaring no bound is stuck beyond 120 minutes.

It also reports a live run stalled on its own memory limit (`detail.cause` `memory_pressure`), including a claimed run on another host: [memory stalls](attention-kinds-hosts.md#memory-stalls).

Each item carries `detail.owner_liveness`: `alive`, `stopped`, or `unknown`. `unknown` means the owner cannot be judged here (foreign PID namespace, unavailable probe); it evidences neither life nor death. Cause and recovery advice are unchanged.

`detail.current_step_id`/`detail.current_step_status` name the latest recorded step and state. `current_step_source` is `step_row` (persisted row), `audit` (no row, but the lifecycle audit trail records a step; null status in flight), or `none` (nothing recorded; both fields null). No step is inferred; no step output/log text is included.

Linux uses `/proc` start identity with PID-namespace fencing; macOS uses libproc with a bounded `ps` fallback. Unavailable identity is not proof of death; the age bound still applies. Active runs remain visible beyond the 48-hour failure window.

`claim_stale` uses owner-side claim inspection and says “possibly stale”: reservation expiry, a missing/terminal local bound run, unresolved merge intent, or invalidated landing are diagnostics. A remote run missing locally proves nothing.

A `handed_off` claim raises no `claim_stale` item when its task is in `review`, a current review hold (`completion_hold`, `delivery_hold`, or `unmet_criteria_held`) explains the wait, and the only diagnostics are `reservation_expired`, `bound_run_terminal`, or `bound_run_absent` (`review_waiting` already shows that wait). An unresolved merge intent, invalidated landing, missing review hold, or non-`review` status still reports `claim_stale`.

When the reservation expired but the bound run is known alive (`detail.run_alive`), `next` inspects the run and offers no recovery.

Otherwise, recovery advice uses `orbit.task.recover` `recover_claim` (`claim_id`, `workspace` known); `needs` declares `reason`, `request_key`, `expected_phase`, and a lifecycle-allowed `status` (e.g. blocked/backlog). Read `detail.phase` and inspect the claim first.

The summary names who may call it: an operator, or a resident cycle holding `recover` after reservation expiry with no live run on the claiming host. A `claim_stale` item wakes a resident holding `recover` only for `claimed` or `running` claims without `detail.run_alive`. Attention never executes recovery/resume/cancellation; generic resume advice keeps ordinary admission guards.

Host, fleet and provider kinds are in [attention-kinds-hosts.md](attention-kinds-hosts.md).

## Final-recovery wait

`final_recovery_wait` reports a backlog task held after final recovery; detail names the condition, wait reason, and expiry. Admission resumes when the dependency is done or base required checks pass, or (`provider: <name>` waits) any provider hold/outage ends and no live gating usage limit holds the provider (clears at reset or on a below-limit reading). A standing wait contributes no decision request.

## Open act requests

`act_open` reports one item per open `act_request` decision on every registered host (derived on each workspace owner like other task-level kinds, never duplicated as `decision_open`). Each carries `refs.decision_id`, holder `refs.task_id`, `detail.gate` (`act_request`), `detail.act_count`, `detail.question` (Orbit's own question string, never the asker's unverified `request.summary`), optional `detail.target_task` (`id` and nullable `title`), and optional `detail.filer`.

Severity is high (`authority` tier). `next` links to `orbit.decision` `show` (`orbit --workspace '<ws>' decision show <id>`) so the operator inspects Orbit's card before answering, with allowed answers in `also`. It clears when the request is answered, superseded, or expired.

`act_failed` reports an act request a standing act (a pre-approved command line) settled with no press (`act:allow`) whose run failed, timed out, or ended without an outcome. It carries `refs.decision_id`, `detail.entry`, `detail.words`, `detail.state` (`failed`/`unknown`), and, when the run started, `detail.run_id` and `detail.code`. Severity is high; `next` is `orbit decision show <id>`. The item stays while its holder task is open.
