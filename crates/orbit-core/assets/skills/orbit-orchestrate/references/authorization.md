# Dispatch and completion authorization

## Contents

- [Choose the requested delivery behavior](#choose-the-requested-delivery-behavior)
- [Keep authorized work moving](#keep-authorized-work-moving)
- [Window expiry and stopping](#window-expiry-and-stopping)
- [Report an evidence-backed handoff](#report-an-evidence-backed-handoff)

## Choose the requested delivery behavior

Default shipping ends in `review`. PR mode stops with an unmerged PR (creating
it proves no merge); local mode may merge to the configured base before
`review`. Use `--complete` only when the user authorized delivery through
`done`:

```bash
orbit run ship <task-id> --complete
orbit run ship <task-id> --allow-crew <crew-a>,<crew-b>
orbit run auto --for 3h --concurrency 7 --complete
orbit run auto --for 3h --concurrency 7 --complete --allow-crew <crew-a>,<crew-b>
```

Numbers and crews are examples: use the requested duration, concurrency and
configured crews. If the user starts the drain, prepare work without launching
a second coordinator.

Prefer the MCP submission tool when it supports the options. `orbit_workflow`
action `ship` has no completion input (always review-only); for authorized
completion run `orbit run ship <task-id> --complete` on an authorized operator
surface on the owning host. Never invent a `completion` argument, silently
submit review-only, or use a local shadow store. See [tool-surface-routing.md](../../orbit/references/tool-surface-routing.md).

`--complete` is default-off and applies to that submitted run:

- PR mode requires a verified merged PR before `done`.
- Local mode requires merge and push before `done`.
- Completed `no-diff-expected` work may complete without a PR. It runs only
  commands its brief requires, with no workspace gates, required validation
  commands, or `no-diff.json` and workspace validation logs, in owner or
  claimed mode. Untagged no-op implementations still need validated no-diff
  evidence.
- Auto completion covers every task admitted in the window, even ones prepared
  later; don't drain the whole backlog when only named tasks were authorized.
- It does not promote proposed tasks, bypass repository protections, or
  authorize another window. GitHub auto-merge is not proof of merge.

`orbit run auto --approve-proposed` (MCP `approve_proposed: true`) separately
(default-off) lets the drain approve qualifying `proposed` tasks into the
backlog every pass, including ones filed mid-window. Use it only when promotion
was authorized too. Not combinable with `--pull`. `no-auto-approve` and
`no-drain` each block every automatic promotion authority: this drain's approval
and the CI sweep's admission. `no-drain` also keeps the task out of drains.

A tag listed in `workflow.approval_hold_tags` (default `security`,
`security-review` and `breaking-change`) blocks both too. A person's approval releases the proposal;
the tag stays.

`orbit run auto --auto-fix` separately (default-off) lets the drain repair
failed required checks and merge conflicts on its PRs and hand back eligible
earlier Orbit deliveries to their owner leaves, using
`workflow.purpose_crews.auto_fix`, else `workflow.low_complexity_crews` when the
purpose pool is unset, empty, wholly disabled or incompatible with the execution
host.

An enabled standing-drain keeper can also submit drains using the separate
default-off `workflow.standing_drain.complete`, `approve_proposed` and `auto_fix`
settings. Configuration does not authorize an operator action; follow the user's instructions.

If it has usable candidates, `--allow-crew` narrows that pool; excluding every
candidate refuses the draw instead of triggering the fallback. The drain allows
three repairs per PR and never merges: add `--complete` only if `done` delivery
is authorized. Not combinable with `--pull`. See
[orchestration-auto-fix.md](orchestration-auto-fix.md#auto-fix-authorization).

Use the configured base branch and ship mode; `--base` and `--mode` are
deliberate user overrides, so inspect effective inputs. Never swap a user's
branch for a hardcoded convention. Full semantics:
[orchestration-completion.md](orchestration-completion.md).

## Keep authorized work moving

Under continuous completion, add no unrequested blocking pre-merge review.
Post-merge review, QA and CI feed repair tasks through pilot and promotion;
branch protections still apply.

`--concurrency` sets the worker limit. Before changing it, inspect active leaf
runs, system activities and resource pressure. Never start a second drain for
capacity; if the version supports a live update, follow its advertised command
and authority.

Read-only `orbit run profiles` and `orbit run profiles --accuracy` explain
resource use and forecast quality. `machine.auto_concurrency.mode` `shadow`
records forecast decisions; `enforce` applies them within the worker ceiling.
Neither authorizes resizing a drain or changing machine policy. An authorized
local drain may pick a mode with `--auto-concurrency`; that authorizes neither
submitting work nor changing global settings.

Inspect effective settings before blaming capacity for a wait; without operator
authorization, never raise concurrency or forecast thresholds, disable
forecasting, or start another drain to bypass it.

`orbit run readiness --json` names `host_shutdown_scheduled` when a shutdown or
reboot is within the fixed 180-minute hold: new unattended admissions wait,
running work continues. Later schedules are reported while admissions continue.
Preserve the schedule; diagnostics don't authorize cancelling it or overriding
the hold. See [operational-logs-cost.md](../../orbit-setup/references/operational-logs-cost.md#delivery-profiles-and-admission-diagnostics).

Sustained host pressure throttles admissions: readiness tasks read
`resource_throttled`, and `orbit run readiness`, `orbit run show <drain>` and
start/ship responses name the resource, value, threshold and since-when.
Workers continue. Report and wait; unless asked, never raise `--concurrency`,
start another drain, or disable `workflow.resource_throttle`.

On Linux it also reads disk I/O stall (`io full`, from `/proc/pressure/io`); a
host saturating disk before CPU holds admissions with CPU idle, so lower the
drain ceiling or build slots, not the mark. While only CPU is held,
`no-diff-expected` auto-tasks (marked `cpu-light`) still start in up to two
reserved slots; one waiting on that spent budget reads `cpu_light_budget_full`.

A task whose frozen delivery batch is within two hours of its deadline already
sorts ahead of same-priority backlog; don't make it critical to beat the
throttle. Delivery-coverage auto-tasks accept `automation-coverage.json` only
from their own Orbit run: dispatch with `orbit run ship <task-id>` (singleton,
no drain), not a manual session.

`--allow-crew` is an **allowlist** of configured crews. An explicit `ship`
refuses an excluded task before creating its run; an auto drain skips excluded
backlog tasks; neither remaps. It is run-scoped, checked against resolved crew
identity including system activities, and doesn't cancel running workers.

On a replica pull drain (`--pull <selector> --allow-crew ...`) it limits the
crews the drain declares to the owner for its whole life, resume included; the
owner's before-PR reviewer is unrestricted but must run on that host. Diagnose
with:

```bash
orbit run readiness --allow-crew <crew-a>,<crew-b> --json
```

Recrewing a task is a separate operator action. Preserve explicit user choices,
such as leaving one expensive run alone. For a provider restriction
mid-window, follow [walkthroughs.md](walkthroughs.md); don't reset the clock or
drop `--complete`.

## Window expiry and stopping

The window bounds new admissions; tasks admitted before the deadline keep
completion authority and may finish later. Expiry is not cancellation; an
unfinished worker doesn't justify extending. Check the coordinator's persisted
deadline and terminal state, not the conversation clock.

A user stop overrides the supervision plan: stop new actions and say whether
workers remain active; stopping supervision is not cancelling workers. For an
authorized cancellation, inspect ownership and target only the intended run:

```bash
orbit run show <run-id> --json
orbit run cancel <run-id> --confirm
```

Cancelling a parent may affect children; check first when replacing a
coordinator, keeping unrelated workers and the original deadline. Lacking a safe
supported replacement, report it; never overlap drains or edit the store.

New work needs covering authorization; explicit repair or deployment
instructions may exceed a drain window, so judge the session scope rather than
re-asking. A later unrelated request doesn't inherit a past window's completion
permission.

## Report an evidence-backed handoff

Record workspace/host, coordinator deadline and outcome, live child run IDs,
completed task/PR evidence, queued work and blockers, next step, changes to
restore, and pending binary install, asset sync or service restart. Task/run
comments can hold recovery context; a summary never replaces live state.

Measure clearly defined cohorts:

- PRs merged in the window versus runs started and finished in it, naming
  pre-existing work that landed.
- Pipeline duration or cycle time with its start/end definition, sample size
  and median/p90.
- Failed attempts, retries, cancellations and recovered tasks separately, so no
  task counts twice as delivery.

Compare history on the same branch, timezone and duration. Squash merges make
raw commit counts incomparable; report merged PRs or first-parent landings
alongside. Commit counts prove nothing about difficulty,
quality or human-only authorship. Never infer spend from tokens or invent
missing costs.
