# Operator attention: reading, filters and cursor

## What attention lists

`orbit attention` (CLI; MCP-advertised as `orbit_attention`, canonical id `orbit.attention`) is a read-only derived view. Task-level kinds are `pilot_warning`, `pilot_hold`, `blocked`, `decision_open`, `review_waiting`, `review_delivery_stalled`, `merge_settlement_refused`, `held_ready`, `provider_limit_wait`, `final_recovery_wait`, `parked_lock`, `act_open` and `act_failed`.

Runtime, record and host kinds are `run_failed`, `run_stuck`, `claim_stale`, `delivery_stale_base`, `ci_red`, `friction_untriaged`, `host_unhealthy`, `notice_open`, `resident_stalled`, `routine_tripped`, `drain_paused` and `drain_breaker_open`.

A `pilot_warning` has `detail.held: true` and stays low severity when the task has `no-auto-approve`, `no-drain`, a tag listed in `workflow.approval_hold_tags` (default `security`, `security-review` and `breaking-change`), or a recorded hold. A task of a human crew emits no `pilot_warning`; `orbit task list --pilot-warnings` still lists it.

Filter the held items out when looking for actionable warnings; other pilot warnings have `detail.held: false` and retain their normal severity and age escalation.

A `blocked` or `pilot_hold` item carries `cause` where the records say what it waits for: `blocker_kind`, unfinished `dependencies`, `duplicate_of` or `decision_id`. An item with an open request carries `answers` as `{option_id, changes}`; `changes: false` means choosing it only records the answer. Neither is read from the words of a reason.

For `run_stuck`, `detail.owner_liveness` is `alive`, `stopped`, or `unknown`; `unknown` means the owner cannot be judged, not that it is alive or dead. `current_step_source` identifies a `step_row`, `audit`, or `none`; see [runtime kinds](attention-kinds.md#runtime-kinds). `detail.cause` `memory_pressure` means the run is alive but stalled on its own memory limit.

Reading it never dispatches or approves work. Open decisions fold into the hold, block or review they decide; open act requests appear separately as `act_open` (never folded into `decision_open`) across every registered host, carrying the request id and linking to `orbit decision show <id>`, and disappear once answered, superseded/withdrawn, or expired. `next` suggests a command and, when available, its exact tool/input; `needs` names arguments the operator must supply.

`review_delivery_stalled` names the owner-side PR, blocker and next action when landing stopped, its current head has been conflicting or failing a required check for 30 minutes without an active delivery or repair, or its newest delivery run was cancelled or interrupted before review finished (30 minutes after the run ended, excluding drafts, holds and reviewed heads). The task board shows the same warning. See [Review waits](attention-kinds-review.md#review-waits).

## Kind filters and scope

Kind filters select sources before any reads. Reading attention starts no session hooks or background work, and suggested recovery or cancellation commands grant no authority.

Scope defaults to the current workspace; `--workspace` repeats, and `--all` reads every active workspace. On a machine with registered hosts (`orbit host list`), `--all`, `--host`, `--workspace` or a call from outside any workspace reads every in-scope host in parallel within a 20-second budget; the federated MCP server fans out for `host`, `all`, or a workspace, including a host-qualified selector.

A session bound to one host-qualified workspace stays on that checkout only when the call names none of those. Each host reports only what it is authoritative for: an owner its task-level kinds, every host its own health. Every item names its `host`, and federated items carry the workspace `selector`.

A host that does not answer, answers under another machine id, or lacks the tool is a `host_unhealthy` item (`critical` when it owns an in-scope workspace) plus a `degraded` entry; `--exclude-kind host_unhealthy` hides the item, never the `degraded` entry. A bound MCP session refuses `all`, `host` and other workspaces with `scope_not_permitted`.

An active `orbit host offline` mark lists the host once under `acknowledged`, with the operator's reason and any deadline. Attention skips probing that host. Treat the entry as planned downtime until the deadline or until the operator runs `orbit host online`.

Agents can read task-level kinds; `run_failed`, `run_stuck`, `claim_stale`,
`delivery_stale_base` and `host_unhealthy` need the Operator capability and otherwise report
`degraded` code `capability`. A live resident cycle also reads them, read-only, for the workspaces
its mandate covers and no others (host health is withheld while any selected workspace is outside
the mandate); this gives it no write capability.

While its home workspace has a pending task commit, the cycle cannot verify its scope and these runtime kinds report `capability` degradation until an ordinary task read recovers the commit. Attention leaves the pending commit untouched. Replica records are never substituted for their owner.

## Tool surface and filters

MCP advertises `orbit_attention` (canonical id `orbit.attention`) in `tasks-read`, included by the default surface and every role: operator, manager, resident, agent and reader. A role selects the tool surface; it grants no operator capability and never widens a bound workspace.

Filters are `workspace`, `all`, `host`, `kind`, `exclude_kind`, `awaits`, `severity`, `status`, `tag`, `task`, `crew`, `orchestrator`, `older_than`, `since`, `limit`, and MCP `view` (`full` or `short`; CLI `--short`). CLI flags use kebab-case.

Repeated tool filters accept strings or arrays. Filters combine AND across fields, OR within a field; exclusions win. Task filters exclude taskless items. Durations accept `90m`, `36h`, `3d`. The public page defaults to 100, maximum 500. Prefer `view: "short"` for routine reads.

Over MCP, agents call the advertised `orbit_attention` tool with the same filter names — for example `{"view": "short"}` for a routine read, `{"kind": ["pilot_hold", "blocked"]}` for task kinds, or `{"exclude_kind": ["ci_red"]}` to read healthy items while `ci_red` is degraded (see [red CI](attention-kinds-ci.md)).

The shell forms below assume an operator shell holding the Operator capability (an interactive terminal supplies it): a shell with neither capability is refused with `capability_denied` before filtering — including `orbit tool run orbit.attention` from such a shell — so a sandboxed agent uses only the `orbit_attention` MCP tool.

```sh
orbit attention --short --json
orbit attention --kind pilot_warning --status proposed --json
orbit attention --all --severity high --json
orbit attention --host build-box --exclude-kind host_unhealthy --json
orbit attention --since '<cursor.next from the previous read>' --json
orbit tool run orbit.attention --input '{"view":"short","kind":["pilot_hold","blocked"]}'
```

Each item's `awaits` says who settles it: `operator` (only an operator or a person can), `agent` (an agent or Orbit does) or `held` (held on purpose). An item without it comes from an older host and counts as `operator`.

## Response envelope

The full envelope (`view: "full"`, the default) includes `items`, resolved `filters`, `counts`, `cursor`, `degraded`, an explicit `message` and, across hosts, `hosts` with each host's reachability. A read with `awaits` adds `others`: the other parties' items counted by kind, and their open incidents. A workspace filter is echoed after it is resolved. An empty `message` names the hosts and workspaces actually read.

With `view: "short"` (CLI `--short --json`), the response returns `counts`, `degraded` (`{scope, kind, code}`, with no `awaits`, `message` or `subject`), `cursor`, and compact `items` (`{severity, kind, awaits, workspace, host, ref, age_s, reason}`), omitting `reason_full`, `next`, `detail`, `fingerprint`, `filters`, and nested `task` tags/title. `wait_grant` stays in the response when `wait_grant: true` is supplied.

`orbit attention --short` prints one line per item (`<severity> <kind> <workspace> <ref> [<age>] — <1-line reason>`) with no `Next:` block plus a one-line counts/degraded summary. Federated reads strip `view` from hops and project once.

`degraded` means a source or host was unreadable or capped; empty is not all-clear. Each full-envelope entry's `awaits` says whose items could be missing; `operator` unless every item of the unread kind waits for an agent or is held, or a capped entry dropped no operator item. An owner of a named workspace who was not among the hosts read is `degraded`, not an empty all-clear. `candidate_read` is reserved for Orbit's own fan-out; never send it. NDJSON writes items followed by a summary record.

## Delta cursor

Retain `cursor.next` (opaque `atc1.` token) and pass it as `since`. New or materially changed items return; unchanged ones remain silent. Time alone leaves fingerprints unchanged except at a severity threshold. One cursor spans every host; while any source is degraded it keeps the hashes it already held, so a host that comes back does not repeat items already shown. Items omitted by `limit` remain unseen and return on a later poll.

Resolved items disappear; there is no resolved-items feed. A cursor is stateless, contains hashes, grants no authority and expires after 24 hours. `cursor.status` is `none`, `accepted`, `expired`, `invalid` or `unsupported`; unusable cursors return the full list and a fresh token, never an error. Preserve an old token if a call fails. No session hook, schedule or notification is installed.

## Waiting without a model turn

- Call `orbit_attention` with `wait_grant: true` over MCP on a session bound to the intended host's workspace: a direct host session (such as `orbit mcp serve --role agent`), or a federated session bound to that host-qualified workspace with no `all`, `host` or `workspace` argument (while that host is not offline). Then run `ORBIT_ATTENTION_WAIT_TOKEN=<wait_grant.token> orbit attention wait --since '<cursor.next>' --workspace <ws> --timeout 30m`.
- A federated fan-out read (unbound, or passing `all`, `host` or `workspace`) refuses `wait_grant: true` with `wait_grant_not_permitted` before sending any hop.

The grant lasts two hours, covers only the workspaces that read named, and gives agent-level reads (operator kinds stay `degraded`); a shell without one is refused with `capability_denied`, and so is a plain `orbit attention` that names `--workspace`, `--host` or `--all`: a selector is not a capability.

Exit `0`: a nonempty delta and next cursor; items can be new or materially changed. Exit `3`: timeout with no change. Exit `4`: the `degraded` set changed. Exit `5`: the final read failed; no envelope is printed and the `wait` record carries the error. Earlier reads may have succeeded, so exit `5` alone does not show that every poll failed.

No additional poll starts once the wait deadline passes. A read started before it can finish afterward, returning a delta (exit `0`), changed `degraded` set (exit `4`) or error (exit `5`). Its ordinary workspace read timeout is independent of the remaining wait budget. A change the last read does not see can appear on a later wait.

A timeout still lists `degraded`; `wait.all_sources_readable` is false while any source is unreadable: not all-clear. Re-mint when the grant expires.

## Fixed values

These values are fixed in code, not settings: `cursor_ttl_hours=24`, `age_bump_hours=[24,72]`, `run_window_hours=48`, `run_stuck_after_minutes=120`, `ci_cache_seconds=60`, `source_timeout_seconds=10`, `fanout_budget_seconds=20`, `per_workspace_item_cap=200`.

The former `attention.*` keys are removed: they are ordinary unknown settings, `orbit config get`/`set` report an unknown key, and there is no config readback for them; delete them from config. Querying attention changes none of these fixed values.
