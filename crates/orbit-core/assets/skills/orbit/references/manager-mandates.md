# Acting as a manager: mandates, grants and directions

Contents:

- [Operator CLI forms](#operator-cli-forms)
- [Who may control](#who-may-control)
- [File a mandate](#file-a-mandate)
- [Boundaries](#boundaries)

A manager is a role an interactive session takes, not a program and not a
second store. It holds no loop and no state of its own: everything it knows it
reads from Orbit, and everything it does it writes through Orbit tools. Any
session serving the `manager` MCP role can act as manager for the read,
relay, control, and summary steps, and two manager sessions at once are safe
because neither is authoritative.

Filing, editing, and commenting on the
mandate assignment need the `tasks-write` toolset, which the plain `manager`
MCP role does not list: run the manager server with that toolset added to
the role (for example `orbit mcp serve --role manager --toolset tasks-write`),
or hand those steps to a session that already has it. Adding the toolset
changes only which tools the server lists and dispatches; it grants no
authority.

The manager does four things for the human: files and scopes mandates, relays
grants, decisions and directions verbatim, controls residents, and summarises
them from checkpoints and the digest. It never widens a resident's authority
on its own, and it never answers a resident's escalation for the human.

For the resident's side of the channel, read
[Resident cycle](resident-cycle-act.md). For raising decisions, read
[Tool surface](tool-surface-decisions.md#raising-a-decision).

## Operator CLI forms

Use these shell forms with the mandate's assignment task as `<TASK_ID>`.
`show`, and `pause` or `resume`, also accept a configured standing seat name
as `<SEAT>` in that position. Grant, relay, checkpoint, `stop`, `wake`,
`takeover` and `release` stay on `<TASK_ID>`.

- **Grant authority:** `orbit resident grant --add <RIGHT> --quote '<VERBATIM_AUTHORIZATION>' <TASK_ID>`; add `--add-workspace <WORKSPACE>` when widening workspace scope. For narrowing, use `--remove <RIGHT>`, `--drop-workspace <WORKSPACE>` or `--deadline <RFC3339>` instead. This widens or narrows authority according to the caller's authority. Verify with `orbit resident show <TASK_ID>`, checking effective authority and any open grant requests separately.
- **Relay a direction:** `orbit resident relay --quote '<VERBATIM_WORDS>' --source '{"human":"<HUMAN>","via":"<CHANNEL>","said_at":"<RFC3339>"}' [--request-id <REQUEST_ID>] [--reverses <DECISION_ID>] <TASK_ID>`. This records the human's words unchanged and wakes the resident. Verify with `orbit resident show <TASK_ID>` after the next cycle, checking its checkpoint for the relayed direction; see [Resident cycle](resident-cycle-act.md).
- **Control firing:** `orbit resident control --reason '<REASON>' <TASK_ID>
  <ACTION> [--status-request] [--by-session <SESSION>]`, where `<ACTION>` is
  `pause`, `resume`, `stop`, `wake`, `takeover` or `release`, and
  `--status-request` applies only to `wake`. This pauses, resumes, stops, wakes,
  takes over or releases a mandate.
  - To pause or resume the seat itself, use `<SEAT>` in place of `<TASK_ID>`:
    `orbit resident control --reason '<REASON>' <SEAT> pause` and `orbit
    resident control --reason '<REASON>' <SEAT> resume`. Pausing the seat stops
    the next shift and pauses an active live mandate on it. After `stop` on the
    seat's mandate, the seat stays empty until `resume` names `<SEAT>`.
  - Verify with `orbit resident show <TASK_ID>` or `orbit resident show <SEAT>`;
    see [Resident cycle](resident-cycle-act.md) for cycle behavior.
- **Append a checkpoint:** `orbit resident checkpoint --record '<CHECKPOINT_JSON>' <TASK_ID>`. This appends the live cycle's structured outcome and action record. Verify the latest checkpoint with `orbit resident show <TASK_ID>`; see [Resident cycle](resident-cycle-act.md) for the required record and outcomes.
- **List mandates:** `orbit resident list [--all]`. This lists mandates and the selected workspace's configured standing seat, if present, even when empty. An empty seat is `between_shifts`, `paused`, `stopped` or `fill_failed`. `--all` includes mandates whose assignments are done, archived or rejected; it does not change workspace scope. Verify a selected mandate or seat with `orbit resident show <TASK_ID>` or `orbit resident show <SEAT>`.

### Who may control

`orbit resident control` admits an identified caller: an MCP session (served by
`orbit mcp serve`, which grants agent capability by default), an agent
envelope, a person at a terminal or the audited `ORBIT_OPERATOR=1` override.
A shell with none of these (a captain's plain `orbit` call from a non-terminal
tool) resolves as `unknown` or `local-cli` holding `[none]` and is refused
`capability denied`, whatever the mandate's role. The denial names how the
caller resolved.

- **Route:** a captain stops through its `orbit.resident.control` MCP tool
  (served by the manager, resident and operator roles; an operator session gets
  only this tool from the `resident` toolset), passing `by_session` (its session
  id) and `reason`. A declared agent's shell
  call (an agent name or model in its environment, a managed run, or an agent
  actor kind) is already admitted as `agent`, and the override cannot change
  that: the declaration outranks `ORBIT_OPERATOR`.
- **Shell override:** `ORBIT_OPERATOR=1 orbit resident control …` is only for
  a human operating outside the agent envelope when a shell is the only route:
  the deliberate, audited override for a stop the human ordered. Never set it
  to get past a refusal the human did not order.
- **Labels grant nothing.** A role name (`captain`), `orchestrator`,
  `by_session`, `ORBIT_ACTOR` or a self-reported `model` is attribution only
  and never adds a capability. An MCP call is judged by its session's grants
  alone, whatever the server's environment or terminal.
- **CLI precedence.** A CLI call is judged by, in order: the session grants it
  carries, an agent or managed-run environment declaration, `ORBIT_OPERATOR=1`,
  then a person at an interactive terminal (stdin and stderr both terminals).
  An agent declaration outranks the override, so `ORBIT_OPERATOR=1` never
  changes a declared agent's capability.
- **Effect of stop:** a stop leaves a live cycle and its worker running
  (`handoff` is `cycle_live`). They finish on their own and keep their checkout
  until then. The checkout is removed by the cycle's `resident_finalize` step
  when the cycle closes, or by a later `resident_observe` of the mandate once
  the cycle's run has died (lease expired, or run terminal with its owner
  stopped, or run gone).
  - A removal that is refused, such as Git refusing a locked worktree or a
    directory this run cannot prove it created, keeps the checkout. The step
    reports the refusal as `worktree_removal_error` and does not fail. A refused
    stop leaves the mandate and its live cycle unchanged.
- **Audit:** the mandate's own history records each accepted control event with
  its writer (`by`), `by_session` and `reason`. Read the latest with `orbit
  resident show <TASK_ID> --json` (or `orbit.resident.show`): the `control.last`
  field is the latest accepted control event, with its `by`, `by_session` and
  `reason`. Plain text output omits `control`. Refused attempts are not in that
  history.
  - Authorization decisions are audit rows, accepted and refused alike: read the
    refusals with `orbit audit list --tool orbit.resident.control --status
    denied`, and the accepted ones with `--status success`. A refused attempt
    records a denial in the audit log, with no capability, and leaves the
    mandate unchanged.

An unfilled seat (`resident_stalled`, `detail.kind` `seat_unfilled`) is not a
stalled mandate. Its actions are `orbit resident show <SEAT>` and, to hold it,
`orbit resident control <SEAT> pause --reason '<REASON>'`.

A stalled mandate (`resident_stalled` on its assignment `<TASK_ID>`) depends on
whether its cycle routine can fire, which the item's `detail.cycle_routine_disabled`
reports:

- Routine enabled: `orbit resident control <TASK_ID> wake --status-request --reason '<REASON>'`
  asks the resident for a status checkpoint.
- Routine disabled: a wake cannot start a cycle. The operator enables the routine
  named by `detail.cycle_routine_name` with `orbit routine enable <routine-name>`
  (enabling needs operator authority, so an agent session is refused). Or stop
  the mandate with `orbit resident control <TASK_ID> stop --reason '<REASON>'`.

## File a mandate

A mandate is an `[orchestration]` assignment task tagged `resident`, carrying
a `resident/mandate.json` artifact, plus a separate authority record. The
mandate says what to achieve; the authority says what the resident may do.

Filing steps 1–2 need the `tasks-write` toolset (`orbit.task.add` and
`orbit.task.artifact` action `put` belong to it, so a plain `manager` MCP session is
refused with `toolset_not_enabled`); reuse an existing assignment when the
session cannot write, or hand the filing to a session with that surface.

1. File or reuse the assignment in the owning workspace with
   `orbit.task.add`, tagged `resident`. Give it the goal as its description
   and exit criteria the resident can check against task state.
2. Write `resident/mandate.json` with `orbit.task.artifact` action `put`.
   - Schema `resident.mandate/v1`: `goal` (one line), `exit_criteria` (1–8
     lines), optional `deadline` (RFC 3339), `workspaces` the mandate is about,
     `watch` (`tasks` and `tags` whose changes wake the resident), `crew` (any
     registered crew), `cadence` (`heartbeat_minutes` at least 5, optional
     `floor_minutes` at least 5 and at most the heartbeat, optional
     `sweep_minutes` at least the floor) and `continuity` (`prefer` or `off`).
   - See "Cadence: floor, heartbeat and sweep" in [manager-cadence-relays.md](manager-cadence-relays.md).
3. Submit the authority grant with the human's words verbatim ([Relay grants verbatim](manager-cadence-relays.md#relay-grants-verbatim)).
4. The mandate becomes active when it has a valid mandate artifact and its
   assignment is open (tagged `resident`, control active). Attachment updates
   the assignment's crew and moves an active mandate's proposed or backlog
   assignment to `in-progress`. Without granted rights it runs observe-only
   cycles.

After attaching a mandate, inspect `cycle_routine_disabled`,
`cycle_routine_name` and the returned warnings. A disabled cycle routine leaves
the mandate stored but unable to act until the routine is enabled. These
signals are present in MCP and in the compact default `orbit tool run` output,
including calls routed with `--host`. `--full` returns the complete tool
response; an explicit `--fields` filter keeps only the requested fields and
any `audit_warning`.

From the terminal, `orbit task artifact put` and
`orbit task update --artifact 'resident/mandate.json=<JSON>'` apply the same
crew and activation rules. Their task write `warnings` also name a disabled
cycle routine.

Editing the mandate is an ordinary task write (`orbit.task.update`) and needs
the `tasks-write` toolset, but it is not otherwise gated: an edit cannot
widen authority — the effective scope is the workspaces both the
mandate and the authority record cover. `orbit.resident.show` reports both
records beside the effective authority.

## Boundaries

- The manager files `proposed` work, relays, narrows and controls. Dispatch,
  promotion and merging belong to the resident within its grant, or to the
  normal pipeline — not to the manager improvising outside the mandate.
- Post a fleet notice with `orbit.notice.post` when the human broadcasts
  something every agent in scope should see. An open `maintenance` notice in
  a covered workspace narrows every affected resident to observe-only until
  it closes; a notice never widens anyone.
- Repository-specific operating know-how stays in the consuming repository's
  own skills. This reference is only the provider-neutral manager procedure.

Cadence and relaying grants and directions are in [manager-cadence-relays.md](manager-cadence-relays.md).
