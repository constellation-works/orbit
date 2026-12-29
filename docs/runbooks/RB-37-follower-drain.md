---
id: RB-37-follower-drain
type: runbook
summary: Start a follower's pull drain and read what it claims, runs, hands back and settles with the owner.
reader: "an operator starting or watching a pull drain on a follower host"
question: "how do I start a follower's pull drain, and how do I read what it is doing?"
tags: [operations, distributed-drain, multi-host]
paths: ["crates/orbit-core/src/unit/distributed/**", "crates/orbit-cli/src/command/run/auto.rs"]
related_features: [distributed-drain, federated-mcp]
related_artifacts: [ORB-13663]
last_validated: 2026-11-29
created_date: 2026-12-10
---

# Start and Run a Follower's Pull Drain

Start a follower's pull drain and read what it claims, runs and settles with the owner. First read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) and finish [owner and follower setup](./RB-35-distributed-drain-setup.md#procedure-owner-and-follower-setup) steps 1 to 7: matching binaries, a replica role, a working probe and, when the owner uses `review.timing` `before_pr` or `before_landing`, an installed review crew on this host; starting a drain is the explicit rollout, so run this command on the follower from its replica checkout.

```bash
orbit run auto --pull <selector> --for 8h --concurrency 3
```

Contents:

- [8. Start the follower's pull drain](#8-start-the-followers-pull-drain)
- [Start or inspect a drain in the dashboard](#start-or-inspect-a-drain-in-the-dashboard)
- [Check the owner and admission requirements](#check-the-owner-and-admission-requirements)
- [Choose a window and crews](#choose-a-window-and-crews)
- [Read readiness](#read-readiness)
- [Compare validation gates](#compare-validation-gates)
- [Read what the drain claims and runs](#read-what-the-drain-claims-and-runs)
- [Check forecast capacity](#check-forecast-capacity)
- [Follow each admission](#follow-each-admission)
- [Read a leaf and its handoff](#read-a-leaf-and-its-handoff)
- [Check remote tool requirements](#check-remote-tool-requirements)
- [Understand claimed mode](#understand-claimed-mode)
- [Read the owner bridge](#read-the-owner-bridge)
- [Recover an unavailable owner route](#recover-an-unavailable-owner-route)
- [Read claimed review artifacts](#read-claimed-review-artifacts)
- [Read refused requests and owner outages](#read-refused-requests-and-owner-outages)
- [Read a deferred owner admission](#read-a-deferred-owner-admission)
- [Handle a busy owner](#handle-a-busy-owner)
- [Read leaf settlement and failure classes](#read-leaf-settlement-and-failure-classes)
- [Requeue a claim after a failed landing](#requeue-a-claim-after-a-failed-landing)
- [Recover an unpushed review fix](#recover-an-unpushed-review-fix)
- [Find or prune a kept candidate](#find-or-prune-a-kept-candidate)
- [Inspect the crew window](#inspect-the-crew-window)
- [Wait for the review crew](#wait-for-the-review-crew)
- [Inspect the failure breaker](#inspect-the-failure-breaker)
- [Wait for settlements](#wait-for-settlements)
- [Reclaim follower disk space](#reclaim-follower-disk-space)
- [Control or extend the drain](#control-or-extend-the-drain)
- [Close the feature](#close-the-feature)


## 8. Start the follower's pull drain

The owner holds the tasks and lands deliveries; the follower is a replica that pulls work from it. A claim reserves a task for the follower. A leaf is the local run for that claim, and its settlement hands the outcome back to the owner.

Owner and pull drains accept windows up to 24 hours. CLI `--for`, HTTP
`POST /api/workflows/auto` (`for_duration`), and MCP `orbit.workflow` action `auto`
(`for_seconds`) refuse a longer window before creating a run, with
`for_seconds must be a whole number from 1 to 86400 (24 hours)`.

The CLI
keeps its one-pass shorthand when `--for` is omitted or zero; HTTP asks for one
pass explicitly with `one_pass: true`, and MCP requires a positive window.


## Start or inspect a drain in the dashboard

On a replica, the Tasks dock's **Drain** tab starts a pull from the owner with
its **Start a window** card. The card posts `pull` and `host` (resolved as
`--host` is) with `for_duration` and, when set, `concurrency` to
`POST /api/workflows/auto`; it sends no `allow_crew` and no one-pass or
owner-only option.

A running pull window shows in the card's status pill as
**Pull drain** (or **Pull drain · admissions stopped**), links its run in the
card footer, and is closed by **Stop**, which also stops admissions on this
replica. The card is status only: it shows no claim budget, claims by stage or
refused settlements.

The run detail still reports them as `pull_occupancy`
(`occupied` and `reviewing`), `claimed_leaves` and `refused_settlements`. The
budget uses the allocator's workspace-wide `pull_occupancy` reading, counting
launching admissions, terminal leaves awaiting settlement and other workspace
leaves once each. Review credit is capped at the live concurrency ceiling:
`occupied − min(reviewing, N) < N`.

The `claimed_leaves` list holds only this
drain's running claimed leaves; an empty list does not mean capacity is free.


## Check the owner and admission requirements

`<selector>` is the owner's host-qualified selector from federated discovery
(`orbit_workspace_list`, e.g. `hm_owner/ws_orbit`); an owner with no host entry
(`orbit host add`) is refused as an unknown selector, and the message says so. Before anything is
submitted, the command refuses unless:

| Check | Requirement |
|---|---|
| Replica | This checkout is a **replica**, and the selector names **its** owner machine and **its** logical workspace. |
| Owner probe | The owner answers the probe **as that machine** and would admit this executor now (binary, protocol schema, before-PR review, ship mode). |
| Review crew | When `review.timing` is `before_pr` or `before_landing`, this host can resolve the owner's review crew; if it cannot, admission is refused with `before_pr_reviewer_unavailable`. |
| Allowed crews | Every `--allow-crew` name is a crew this host configures (none blank). |


## Choose a window and crews

Without `--for` (or with `--for 0s`) the drain makes **one** admission pass:
it requests up to `--concurrency` claims once, admits no replacement as they
settle, and ends when they have. Over an empty backlog it asks once and ends.

A stop or cancel before that pass takes it away; a retried or resumed drain
never makes a second one.

`--allow-crew sol,luna` restricts which crews this drain declares to the owner
for its whole life, resume included: the owner hands it only tasks on those
crews (or on a crew resolving to the same provider, model and account), and
other tasks stay in its backlog on their own crews.

It changes no configuration, task crew
or owner pool.

The owner's review crew for `review.timing` `before_pr` or `before_landing` is
not restricted by this flag but must still run here.

If nothing allowed is runnable, each pass reports
`no_runnable_crew` and requests nothing; restart without the flag or with a
crew that runs here.

A temporary capacity backoff or usage limit instead reports
when its exclusions lift and the same drain resumes; this also applies to
effort-qualified restrictions such as `sol@high`.

A pull drain never approves `proposed` tasks: `--pull` conflicts with
`--approve-proposed`, and only the owner approves work. The replica's dashboard
Drain card follows the same rule: readiness reports `replica: true` and the
**Proposed tasks** control is disabled with that reason. Start an
approve-proposed window (`orbit run auto --approve-proposed`, or **Approve
qualifying** in the owner's Drain card) on the owner.


## Read readiness

Readiness uses one shared snapshot across `orbit run readiness`, MCP
`orbit.workflow` action `auto` with `mode: "status"`, and
`GET /api/workflows/auto/readiness`. MCP status accepts `task` (one id or a
list), `concurrency`, `limit` (1–500, default 50), and `allow_crew` (configured
crew names). HTTP accepts `task` and `allow_crew` as comma-separated query
values, plus the same concurrency and limit.

Omitted crew selection uses the
live drain's restriction, if any. All three JSON responses include `replica`
and `validation_env_warning` (null when no warning applies). CLI text prints
that warning when present. Selection never reserves work or starts a drain.

Readiness and automatic admission batch the Git history lookup for completed
prerequisites. A running process can reuse that evidence for the same base
commit and prerequisites. A result that also depended on commits outside the
base is reused only while those Git refs can be verified unchanged.

Readiness
uses the current task and run state on each request, and reads the local
tracking ref without fetching. Admission can refresh the tracking ref when
the dependency check would hold work.

Readiness reports this machine's active `orbit host offline` marks under
`acknowledged`, with one entry per host and its reason and optional deadline. This is an observation. Registered routes, lockstep and pull admission still apply.


## Compare validation gates

Every admission receipt captures the owner's
`workflow.required_validation_commands` and `review.baseline_commands`, whether
or not review is on. A claimed leaf validates against those captured gates,
replays its implementer's sandbox deferral against them, and its review
confirms baseline claims against them. It does not use this host's lists.

A deferral or replay refusal names the gate list it checked and its source. This host should still declare the same lists as the owner. `.orbit/` config
is untracked, so this host's copy can drift.

A claim admitted by an older
owner build that captured no gates falls back to this host's lists, and the
leaf logs a warning. Each claim also captures the owner's
[pull request settings](../config/12-delivery.md#which-hosts-settings-apply),
and the leaf opens its pull request by those. At submission the drain records
the lists and settings the owner's probe reports.

`orbit run auto --pull` prints a `Warning:` line naming each
setting that differs, and the `pull-gates` row of `orbit doctor` reports the
same comparison for the latest drain. Read the owner's values in the owner's
checkout of the workspace, one key at a time:

```bash
orbit config get workflow.required_validation_commands
orbit config get review.baseline_commands
orbit config get pr.title_template
```

Copy them into this host's `.orbit/config.toml` and start a new drain.

Older records report less. An owner that reports no validation gates draws a
warning to upgrade it or make the same copy, and no setting is compared. A
drain that recorded no owner `pr.*` settings (from an older owner or follower
build) compares at most `pr.required_fields` beside the two lists, so no warning
does not show that the other `pr.*` settings match. Leaves of such an owner use
this host's own `pr.*` settings.

An empty required list is
not a refusal: the drain starts with a `Note:` line saying no required
validation runs here.


## Read what the drain claims and runs

The drain is an ordinary durable run of `workspace_pull_pipeline`:

On its first iteration the drain runs a provider preflight over every crew
this host configures. A crew is runnable when it is enabled, its provider's
executor resolves, and that executor's CLI is found where a leaf would
launch it.

The preflight starts no provider and checks no login; a provider
with no signed-in user is caught by its first claimed leaf (below). The
result is kept for the drain's window. Every pull request declares the
runnable crews and this host's OS, and the owner admits only tasks this host
can run.

Tagged `no-diff-expected` work is claimable: the follower's leaf
hands off `NoDiff` instead of opening a PR, needs no `no-diff.json` from a
review, runs no required validation command or replay on its clean base
(the owner accepts that skip without logs while its copy of the task keeps
the tag), and refuses a change as `no_diff_expected_changed` (remove the
tag to ship code).

A skip from a leaf built before this exemption still
carries the logs, which an upgraded owner accepts; a newer leaf's skip
refused by an owner not yet upgraded as `required validation missing` stays
pending on the follower and settles once the owner upgrades.

Pin work that must stay on the
owner with an `os:` tag or a crew. If no
crew is runnable, the drain requests nothing and reports
`no_runnable_crew`. After you install a missing CLI, start a new drain to pick it up. Auth failures may recover in the same window through a declared probe (below).


## Check forecast capacity

Under `machine.auto_concurrency.mode = "enforce"` on the follower, each
pull request names the work its host load forecast has room for, and the
owner skips the rest as `capacity_unavailable`; they stay in its backlog. A recurring `auto-task:` template the follower has a profile of is judged
by that profile and stays refused while it does not fit.

A template the
follower has no profile of yet is judged by its base class (`no-diff` when
the task carries `no-diff-expected`, otherwise `change`), so a host that
has never run a template can still claim it.

Owner and follower must run
builds with the same pull request fingerprint, so neither applies a rule
the other does not (`protocol_skew` otherwise). See
[`machine.auto_concurrency`](../config/02-machine.md#how-pull-drains-use-forecasts).


## Follow each admission

Each iteration first carries earlier admissions forward — retries an
unanswered request under the **same** ID, binds, launches, and delivers a
finished leaf's settlement — then, while the window is open, tops free slots
up with new pull requests, each persisted before it is sent.


## Read a leaf and its handoff

Each claim runs as one local `task_claimed_pr_pipeline` leaf: implement,
validate on the exact candidate, push, open the PR, hand off. The owner
observes the PR itself and moves the task to `review`. **Nothing lands until
the owner approves the handoff** on its dashboard. A leaf whose implementation proves no change is needed hands off `NoDiff`
instead.

The implementer writes `no-diff.json` (or `already-landed.json`)
and its validation logs beneath `.orbit/tmp/`, returning their artifact paths
and scratch `source_path`s as `no_diff_artifacts`, unless it takes the
report-free `already_resolved` route below. Commit imports these
bounded files through the claim and verifies them before the leaf skips PR
preparation and publication.

Required task artifacts (such as ledgers and
screenshots) use a separate `task_artifacts: [{path, source_path}]` output
on both diff and no-diff deliveries, including `no-diff-expected` tasks. Sources must be regular files beneath the leaf's `.orbit/tmp/`, at most
1 MiB each.

Commit validates the entire batch before attachment and refuses
missing files, scratch escapes, invalid or duplicate artifact paths, and
names colliding with either clean-tree report or its declared logs, naming
the refused path.

The engine's `no-diff-handoff/<claim>.json` checkpoint
and `validation/<claim>/` logs are reserved too, and so is the `review-`
namespace (any ASCII case): only the review gate writes there, so a path in
it is refused before attachment, naming the namespace and the path. `no_diff_artifacts` still admits only the report and its logs.

Owner-mode
agents continue using `orbit.task.artifact` action `put`. The handoff pins that verifier report; the owner rechecks it against its live
base and completes without a PR under the same completion authority. A moved
base or changed report requires fresh validation; a skip flag alone is refused.

The report-free route [ORB-22407]: when the tests that show the base already
resolves the task run only outside the agent sandbox, the implementer returns
`already_resolved`
`{"selectors": ["cargo test -p <crate> --test <target> [<filter>]"]}` or
`{"selectors": ["cargo test -p <crate> --lib [<filter>]"]}` with its
execution summary and no `no_diff_artifacts`. Commit settles that as
`verified_already_resolved`, embedding the selectors and summary, when neither
clean-tree report artifact exists.

`claim_validate` then runs the required
commands on the base and replays each selector on the base, outside the agent
sandbox in a detached worktree, pinning each passing log beside theirs.

A
failing replay fails the claim with its output (the owner blocks the task); an
empty list, more than 16 selectors, a selector outside that grammar, or a run
that executes no test or prints a skip is refused. A candidate that also
changes the base is refused for this outcome.

A supplied report stays
authoritative: one that is malformed or fails verification is refused, never
replaced by the selectors, and a summary alone is refused.


## Check remote tool requirements

Before a follower receives a claim, the owner excludes tasks whose immutable
`required_tools` cannot be satisfied in a remote claimed implementer. The
pull receipt names the required tool and restriction in `deferred_conflicts`:
`orbit.task.update` is denied in claimed mode; owner coordination outside
the closed bridge is unavailable.

`orbit.search` and `orbit.task.list` are
inside the bridge and satisfiable, so they do not hold a task. These tasks
stay in backlog without a claim, worktree or failed leaf,
and the follower may select another eligible task. Plain and auto-task
records follow the same rule.

The owner's ordinary local activity admission
still decides its own requirements; no tool grant or requirement is changed.


## Understand claimed mode

The implement step runs in **claimed mode**. The agent sandbox denies
`~/.ssh`, so a sandboxed agent on a follower has no route to the owner; it
does not need one. It works from the injected task envelope, is not granted
`orbit.task.update` (nor is any recovery agent the leaf launches, such as
`step_failure_recovery`).

Its read-only `orbit.task.show` is scoped to the
claimed task through the run's coordinator. It returns its execution summary
in the step output. `claim_handoff` carries that summary in the typed
handoff, and the owner writes it as the task's `execution_summary` when it
accepts.

The leaf's delivery gate judges that same summary, so a retry is
not refused on the `Outcome: failed` a previous attempt left on the owner;
do not clear it by hand.

Do not loosen the sandbox or add SSH credentials to it to "fix" a
leaf; an agent that reports an unreachable owner store is a prompt or
binary mismatch, not a transport problem (check the follower's binary is
current).


## Read the owner bridge

An agent in a claimed leaf reaches the owner only through the run's coordinator: the step runner's broker outside the sandbox. The bridge admits these calls in the owner workspace the claim is bound to:

| Calls | Scope and restrictions |
|---|---|
| `orbit.search`, `orbit.task.list`, `orbit.task.show`, `orbit.task.artifact` action `get` | Federated scope, tasks outside that workspace and another task's remote `review-*` artifacts are refused; no call goes to another workspace. |
| `orbit.task.add` | The new task is `spawned_from` the claimed task and related to nothing else, except for the review findings described below. |
| `orbit.friction` action `add` | During the claimed task, if it names one. |
| `orbit.task.artifact` action `put` | On the claimed task. |
| `orbit.notice.post`, `orbit.notice.show`, `orbit.notice.close` | Notices are stored on the owner. |

A claimed `delivery-code-review`, `code-review`, `qa-sweep` or `qa-full-sweep` auto-task's finding may also name its culprit as `regression_from`. Area tasks qualify through `no-diff-expected` together with `full-code-review` or `qa-full-sweep`. The owner checks that the culprit belongs to the claimed workspace and the claim is active.

Notices are stored only on the
owner, and the claim binding supplies the posting task and run.

Its nested
`orbit`, from the CLI or MCP, hands those calls over; the coordinator takes
the task and claim from its own records, applies the activity's tool
policy, and carries them to the owner over this follower's SSH route, where
the claim fence refuses them once the claim is no longer active
(`stale_claim`).

Inside the sandbox, any other owner call is refused
(`claimed_owner_bridge_refused`) and none is tried over SSH. The claimed
implement step is still not granted `orbit.task.update` (above).

A claimed
task that must record a `regression_from` relation (a CI-failure sweep
repair) returns the culprit task IDs as its implementer output's
`regression_from`, and the owner records the relation when it accepts the
handoff. A settlement refused with `regression_from attribution was
refused` names a target the owner cannot resolve.

Retries cannot change
that, so recover the claim and requeue the task. A claimed review runs the duplicate `orbit.search` its brief requires
through the broker, in the owner workspace, before filing a finding; the
owner's triage remains the backstop. A search that asks for a federated
scope (`workspaces`, `workspace_scope` or `all_workspaces`) is refused.

A finding the owner still refuses arrives as the claimed task's
`unfiled-findings.json` artifact: file each entry on the owner, keeping its
relations. The implement step refuses `unfiled_findings` that is not an array
of `{title, description}` objects, before the commit, push or PR-open steps
run; its retry and recovery are the repair attempt.

A candidate already
published with plain-string entries (or a replay of its failed
`claim_handoff`) still hands off: the handoff rewrites each non-blank string
as `{title: <first sentence>, description: <the whole string>,
normalized_from: "string"}`, sets `normalized_string_entries` in the
artifact, and says so in the execution summary. Any other malformed entry, a
blank string or a non-array field, is still refused.


## Recover an unavailable owner route

If the coordinator is missing or gone, the call fails as
`owner_route_unavailable` and the agent ends its step on that code.

The
run skips step and final recovery, and the leaf releases its claim with the
`owner_route` class (below): the owner blocks the task for an operator
decision and the drain requests no more work for the rest of its window.

Check that
the follower's binary and launch pass `ORBIT_PLUGIN_BROKER` to the agent's
`orbit`, then explicitly requeue the held task before starting a new drain.


## Read claimed review artifacts

The before-PR reviewer's `review-*` reads (`review-manifest.json`, its
prior review evidence and the evidence the owner's hold names) and its
`review-report.json` write take the same route and are also checked against
the running review attempt. Refusals and their recovery are in the
[claimed-review artifacts runbook](./RB-03-claimed-review-artifacts.md); none is
fixed by loosening the sandbox.


## Read refused requests and owner outages

An owner that refuses a request is checked against its receipt first: a
committed claim is carried forward, and only a request the owner holds no
receipt for is closed (`Refused`) and its slot returned. An unreachable owner is reported in the iteration output and retried; the
drain never fails over to its own store.


## Read a deferred owner admission

The owner's own drain survives the same waits.

An admission pass that
times out on the task commit lock or the database (`lock_busy`) admits
nothing, releases any `enforce` gap-fit reservations it wrote for its
wave (any it cannot release expire with their TTL), records `last_pass_error_code: lock_busy` with the lock error,
which names the holder's pid and section, on
`pipeline_state.drain_last_pass`, and waits the drain's poll interval
before the next pass retries; `orbit run show` reads `Admission pass
deferred: consecutive_failures=N`.

Ten recorded deferred passes in a row
fail the drain with that error, and any completed pass resets the count. If the database lock also prevents the deferral or orphan-adoption
diagnostic from being saved, the worker warns and continues within its
existing drain window.

The next iteration retries; the last durable
diagnostic may be stale, and an unsaved pass does not increment its
counter. Other admission failures still fail the drain at once.


## Handle a busy owner

An owner that times out waiting on its task commit lock or its database
answers `lock_busy`.

So does an owner whose `orbit` exits on its locked store
before it answers the follower's SSH session (`session ended before answering
'initialize'; ssh stderr: ... error: store error: database is locked`): the
follower reads only the owner `orbit`'s final error, the last stderr line,
and only when ssh carried the remote command's exit.

An ssh failure (exit
255) or a lock error quoted only by an earlier warning stays an unreachable
owner, and a `tools/call` whose session ended that way stays
`outcome_unknown`, because it may already have run.

A
leaf's owner reads retry it twice before failing, and a step it still fails
releases the claim as `transient` and marks it `owner_busy`. The owner was
reached and decided nothing, so the release blames neither the follower's
host nor its crew.

The owner honours the mark only on a `transient` release,
and only for a task's first three busy releases within the release budget's
24 hours: those do not count against the task's release budget, and later
ones count like any other `transient` release, so a task the owner keeps
failing is eventually blocked rather than cycling across drains.

The drain backs its claims off instead: for 5 minutes from when the leaf
ended it requests nothing (`owner_busy_backoff:` refusal,
`crews.owner_busy_backoff` with `until`, `episodes` and `releases`), then
requests again in the same window, and the owner may hand the same task
straight back.

Releases that end within 5 minutes of the previous one, such
as several leaves that were running when the store locked, are one episode.

A third episode in one window suppresses the host for the rest of the window
(`host_suppressed:`, whose reason names the episode and release counts, and
`crews.host_suppressed_by_busy_owner`), because an owner that stays busy
across backoffs needs an operator; the follower host is not at fault, and
the refusal points at the owner's lock holders instead of the host.

Upgrade
the owner before its followers: an owner that predates the mark drops it
when it reads the release, records an ordinary `transient` release that
counts against the task's release budget of two in 24 hours (so the third
such release blocks the task), and holds the task from that drain for the
rest of its window, while the newer follower still backs off rather than
excluding the crew.

When these recur,
read the owner's `orbit.jsonl`: the `still waiting for advisory file lock`
warning names each holder of the lock by pid, section and call site, and
`advisory file lock held past its threshold` names a section that held it
for 2 s or more.

Its `slowest_step` and `slowest_step_ms` name where the
hold went, and `steps` lists the largest steps by their own time: `pending
recovery`, a lock wait such as `.task-commit.lock wait` (the partition) or
a bundle lock's, and the operation's `index freshness`, `index snapshot`,
`index query`, `index writer wait`, `envelope stamp write`, `index repair`,
`bundle read`, `envelope read` and `search docs read`.

A claim mutation's admission
section splits into `claim receipt`, `claim authority`, `claim decision`
and `claim commit`, and any commit into `commit intent`, `commit prepare`,
`commit decision` (the SQLite transaction) and `commit apply` (the bundle
writes and their syncs). `operation` is whatever of the
operation those steps leave over, and `unattributed` is time no step
claimed.

A section queued behind a waiting admission or recovery
names it as `queued exclusive waiter`, followed by the holders that waiter
is waiting on.


## Read leaf settlement and failure classes

Each leaf settles itself when it ends ([ORB-13663]): its worker records
the handoff (success) or a failure, then delivers it to the owner, retrying
for a few minutes if the owner is unreachable and no live drain carries the
claim.

Every drain pass, a cancel or `orbit run auto --stop` delivers
anything the leaf could not, and a drain pass also reconciles a launched
leaf whose worker died so its settlement is recorded and delivered.

A leaf
that was cancelled before it launched releases its claim instead: the task
goes back to `backlog` on the owner with a comment naming the drain.

A
pre-spawn launch failure also cancels the queued leaf and releases its claim
with class `environment`, holding the task for an operator and suppressing further
pulls on that host for the window.

If a child was spawned before registration or observer handoff
failed, the supervisor stops and reaps it when possible; launch intent stays
recorded until the run is reconciled. A pending run alone does not establish
that the worker never executed, so this case is not released as unlaunched.

A launched leaf that ends without its handoff settles with a typed failure
class. `candidate` (the work failed) and `task_input` (final recovery
rejected or archived the task) move the task to `blocked` on the owner, with
a summary naming the leaf run, its failed step and that step's error.

A carried final-recovery decision is checked against the task revision
captured atomically with that failure. Interrupted application can resume
from its receipt only while the same failure revision still stands; later
operator content changes or lifecycle transitions take precedence. Legacy
receipts without that revision leave the task blocked for explicit recovery.

External prerequisites, `environment` (missing validation tools or
`validation_route_unavailable`) and `owner_route` (the leaf cannot reach its
owner), keep release evidence but also block the task immediately, except an
`environment` release that carries an OS requirement (below). Read the leaf
error in `orbit attention`, resolve the prerequisite and explicitly requeue
the task.

No automatic blocked-task recovery runs and no release budget is
spent on these holds.

An `environment` release with an OS requirement returns
the task to `backlog` by itself when all of these hold: the release came from
a claimed leaf rather than the owner's own run; the owner understands the
field (an older owner holds the task for an operator); the blocker's
`requires_os` (`linux`, `macos` or `windows`, see
[agent-declared blockers](../config/30-validation-holds.md#agent-declared-blockers-stop-the-run))
names an OS other than the leaf's host; and the task's `os:` tags are absent
or include that OS.

The owner keeps the candidate, replaces the task's `os:`
tags with that OS's single tag (other tags stay), and records history event
`os_requirement_requeued` with the blocker. This is not a host failure: the
drain keeps pulling other work, and a host of that OS takes the task once it
pulls.

No operator step is needed unless no host of that OS is available. The
release blocks the task instead, for an operator to fix the cause and requeue,
when the run is the owner's own, the owner predates the field, the blocker
names no known OS, or the host already runs the named OS.

A placement
conflict also blocks the task, with a placement-conflict diagnostic, when the
task's existing `os:` tags conflict with the required OS (an unrecognized
`os:` value, or `os:` tags that do not include the required OS) or the
assigned crew cannot run on that OS.

The owner keeps the tags and the
candidate, and the host and crew are suppressed for the drain window (see the
host paragraph below). The remaining classes release the claim: the task goes back to `backlog` with
a comment naming the class and the reason.

The release classes are:

| Class | Reason |
|---|---|
| `operator_cancel` | `orbit run cancel <leaf-run>` or the dashboard's cancel, with its reason; `--block` fails the claim and blocks the task instead. |
| `provider` | The CLI failed authentication or its model was at capacity. |
| `baseline_red` | Required validation fails on the base exactly as on the candidate; the owner holds the task until the base passes. |
| `transient` | Validation could not reach the network after its reruns, the forge kept refusing the leaf's push past its retry window (`[forge_unavailable]`), an upgrade refused the agent mid-step, or the worker died. |
| `base_conflict` | The committed candidate could not be synchronized onto a base that moved. |

For `baseline_red`, when the follower has already recorded that command passing on the base branch's current tip, the release carries no hold and keeps the candidate. The task's next claim resumes it on that base.

An upgrade refusal reports `[upgrade_pending]`; see [in-flight agent steps during a binary swap](RB-46-binary-swap-handover.md#in-flight-agent-steps-during-a-binary-swap).

The failure
breaker does not count a release.

When the forge refuses a claimed PR
leaf's push for a server-side reason (`Internal Server Error`, `Service
Unavailable`, `missing necessary objects`, and the like), the leaf keeps its claim and retries the push
of the same reviewed head, past the usual backoff budget, for up to two
hours from the first refusal (the pipeline's `forge_retry.window_ms`).

The
claim stays live and the leaf's runtime stays busy, so an upgrade waits
for it as for a long agent step. Once the forge accepts, the same leaf
pushes that head and opens the pull request without implementing or
reviewing again.

When the window closes first, the leaf releases the claim
as `transient` and the release names the held head, its target ref, the
attempts and the first refusal; that candidate then stays only on the
follower.

A forge release blames neither the crew nor the host: the drain
keeps offering both, and the owner may hand the task straight back to the
same drain, whose next claim continues the kept candidate. After
`operator_cancel`, the owner withholds only the cancelled task from that
drain for the rest of its window.

The release still counts against the
task's release budget and keeps its candidate and settlement evidence;
unrelated work and required reviewers on the same crew remain eligible. Any other `transient` release stops the drain offering that crew for the
rest of its window.

After
`provider`, an authentication failure stops every crew sharing that provider
account (an `anthropic` crew is the same provider as `claude`, and a crew that
sets `env` is its own account), until a declared `auth_probe` re-admits it within
the window (without a declared probe it lasts for the window).

A capacity failure stops only the crew the leaf ran, and only for a backoff of 10 minutes
from when the leaf ended, doubling with each repeat for that crew in the
window up to an hour, after which the drain offers it again.

A usage limit stops no crew by itself:
the reading the leaf recorded on this host excludes the provider's crews as
`provider_limit` until it lapses. The leaf itself ends `held`, not
`failed`, with a `provider_limit` step naming the provider and the reset,
so it stays out of `orbit run history --state failed` and Incidents lists
it as `deferred`.

After `environment` or `owner_route` — failures of the host itself — it requests
no more work at all for its window (`host_suppressed:` refusal,
`crews.host_suppressed`); fix the host and start a new drain.

An `environment`
release that requeues its task under an OS requirement is not a host failure
and suppresses neither the host nor its crew (above). The exception is a
placement conflict (above): the release blocks the task with a
placement-conflict diagnostic, and the host and its crew are suppressed for
the drain window.

An owner whose
store stayed locked is not one of these: its `transient` release backs the
drain off briefly instead (`owner_busy_backoff`, above), and only repeated
episodes suppress the host, with guidance to clear the owner's lock holders.

In either
case (forge releases, and busy-owner releases within the task's allowance of three,
aside) the owner does not hand the released task back
to that drain, so it is not pulled straight back; another drain may still
take it unless it is blocked for an external prerequisite.

When the leaf had
committed a candidate, the release or block names it, and the task's next
claim continues it rather than starting over, unless the task's spec
changed or `orbit task update --discard-candidate` discarded it since.

A
claimed PR leaf that fails after its commit and before its push carries
the candidate to `refs/orbit/candidates/<task>/<run>` on `origin`, and the
release comment names that ref, so a claim on any host can fetch it.

When
that push fails (no push access, `origin` unreachable), the release says
why and the candidate stays only on the follower that made it: a claim on
that follower still continues it, and a claim on another host implements
fresh. Claimed-local leaves run on the owner and continue its candidates
from its own repository.

Returning a blocked task to the backlog for an
owner-local run (tagging it `os:linux` after a follower's review failure,
say) keeps its candidate too: the owner's own `task_pr_pipeline` continues
the candidate the failed claim kept, and its `resume_candidate` output
names the follower's run with `source_machine_id`.


## Requeue a claim after a failed landing

To requeue a claim stranded before landing — it pushed its candidate and
opened its pull request, then failed in its before-landing review or a
later step, so the owner blocked the task — run
`orbit task update <task> --status backlog` once the cause is fixed. The
move keeps the candidate; only `--discard-candidate` or a spec change
drops it.

The task's next claim is handed the candidate with its pull
request, continues on the same branch and pushes there under a lease on
the published head, so its `pr_open` reuses that pull request and the
task keeps one open PR.

If the branch advanced or was deleted on the
remote since that head, the push fails as `push_lease_lost` and the
remote branch is left as it is, even when the base also moved; a person
decides what to do with the newer commits. That lease is the adopted
published head.

It is separate from a before-landing repair preserved
after the pull request merged (`review_repair_after_merge`). Its `resume_candidate` output names the branch it
took over as `reused_branch`. A claim on the host that made the candidate
renames the earlier worktree's branch to `<branch>-superseded-<suffix>`;
that worktree and its commits are untouched.

When the branch cannot be
reused — a local copy at another commit, a branch never pushed at the kept
head, a candidate this host could not restore — `branch_reuse_refused` says
why, the leaf publishes on its own branch, and its `pr_open` closes the
earlier pull request with a comment naming the new one.

Check
`superseded_pull_request` in that step's output (`orbit run show
<leaf-run> --json`): `close_failed` means the earlier pull request is
still open, so close it by hand. To start over instead, add
`--discard-candidate`; that move closes the earlier pull request with a
comment.

A move made while a run or claim of the task is still live closes
nothing, so make it after the claim settles.

Either way, whichever
run publishes the task's next pull request closes any other open Orbit
pull request of the task (`closed_stale_pull_requests` in its `pr_open`
output), so a re-admitted task keeps one open pull request
([`[pr]` rules](../config/12-delivery.md#pr--pull-requests)).


## Recover an unpushed review fix

A leaf can also commit past the head it pushed and then fail: a
before-landing reviewer's fix is committed in the leaf's worktree before
the review settles, so a rejected or incomplete review leaves it there
unpushed. The leaf's failure hook then carries its local branch tip,
reviewer fix included, to `refs/orbit/candidates/<task>/<run>` on
`origin`.

Its `claim_candidate_carry` checkpoint reports `carry: durable`
with `head_sha` (the carried tip) and `published_sha` (the head on the PR
branch), and the settlement keeps the carried tip with that durable ref
and the pull request.

The task's next claim on any host resumes that tip,
so the reviewer's fix is not lost when the worktree is collected or the
task moves to another host; the review record's reviewer commit is
reachable from that ref.

Because the carried tip was never pushed to the
PR branch, the leaf does not take over the branch: `branch_reuse_refused`
names the unpushed head, and its `pr_open` supersedes the earlier pull
request as above. When the local tip is the pushed head, the hook reports
`carry: published` and pushes nothing.

When the carry push fails, it also
reports `failed`, with the local `head_sha`, the earlier `published_sha`
and `reason`; the settlement keeps the reviewer-fixed tip as host-local,
so the task's next claim on that host resumes the fix.

A claim elsewhere
implements fresh rather than treating the older published head as the
fixed candidate; recover the local tip before its worktree is collected.


## Find or prune a kept candidate

Every fresh start that
sets a kept candidate aside is in the owner's task history as a
`candidate_resume` event whose note begins `fresh:` and names the reason
(`not_durable`, `spec_changed` or `discarded`; `reason_code` `not_durable`,
`spec_changed` or `candidate_discarded` on an owner-local run), with the
claim and the machine that committed it: `orbit task show <task>` shows it.

The
same holds the other way round: an owner-local run held for a red base, a
missing validation tool or a provider failure pushes its candidate to
`refs/orbit/candidates/<task>/<run>` too, and the task's next claim on any
host continues it.

When that push fails, the candidate is host-local: the
hold's `candidate_held` history entry records the push error as
`carry_failure` (a provider-failure hold's comment quotes it as well), and
a claim on another host implements fresh with a `not_durable` reason.

Carried refs are not
deleted automatically; once a task is done, prune them on `origin` with
`git push origin --delete refs/orbit/candidates/<task>/<run>`, listing
them with `git ls-remote origin 'refs/orbit/candidates/*'`. A task
released twice within 24 hours for a typed failure class is blocked by the
next such failure, with one comment listing every reason; unblock it once the cause
is fixed.

The full diagnostic stays in the follower's run
(`orbit run show <leaf-run>`, and `.orbit/state/logs/<leaf-run>.worker.log`
on the follower). That run page carries a `Claim:` line (`pull_claim` in
`--json`): the owner task, claim, owner selector and admitting drain,
whether the leaf's outcome has reached the owner, and its `failure_class`.


## Inspect the crew window

`orbit run show <drain-run>` lists the crew window as `Crews:` lines
(`crew_window` in `--json`; the dashboard's run detail shows the same
panel).

The first line names the runnable crews.

Each excluded crew lists its source and reason:

| Source | Reason and duration |
|---|---|
| `preflight` | Disabled, executor unresolved, or CLI not found. |
| `provider_unavailable` | Authentication failure lists every crew sharing the account; model capacity lists that crew. Both include task and error. Capacity lifts at `(provider_unavailable until <time>)` in the same drain. |
| `leaf_released` | A claimed leaf was released for a `transient` failure other than a forge outage; lists task, class and reason. |
| `provider_limit` | The host's latest usage reading is at or over threshold. It prints `(provider_limit until <time>)` before the reading and `reading from host <machine-id>` after it, and lifts at `until` in the same drain. |

Usage readings come from the executor's local store, independently of the owner's login and usage limits. See [provider usage limits](../config/20-provider-limits.md#provider-usage-limits).

Each iteration's output carries
the same window as `crews`.

Auth exclusions also list provider, host, failure time, error class,
re-login hint, credential source and next probe time (`auth_exclusions`).

Doctor warns about these on live drains; the dashboard shows the same data.

Follow the hint on the named host.

A declared `auth_probe` first runs after
ten minutes, backs off to twenty then thirty minutes on failure, and
re-admits that account's crews when it passes.

Recovery is durable across
restart/resume; a later auth failure starts a new delay.

Only active auth
exclusions are probed while the drain is admitting. Claude ships a minimal
Haiku probe; other providers currently need a new drain after re-login. See [executor authentication recovery probes](../config/08-providers.md#re-admit-a-provider-after-an-authentication-failure)
for the declaration and credential-route details. Missing launchers,
refusal, crew and host exclusions retain their existing behavior.


## Wait for the review crew

When a capacity backoff holds the owner's review crew, the drain requests
nothing until it lifts: its `Requests held:` line is a
`before_pr_reviewer_unavailable` hold that names the review's timing
(before-landing or before-PR), the crew and the time it is backed off
until. No action is needed; the drain admits again on the first pass after
that time.


## Inspect the failure breaker

After three consecutive claims this drain admitted
settle as failures, its breaker opens: the drain stops requesting work
(`circuit_open`) and only keeps settling. Only failures that could be this
host's count.

A released claim (a provider failure or hold, a red base, a
review hold for owed host evidence, a forge hold, a cancel) and Orbit's
refusal of an implementer's handoff (`implementer output rejected before
delivery`, such as a deferral naming a command outside the owner's gate
list) neither extend nor reset the streak.

A refused handoff still blocks
its task for an operator to requeue. The breaker does not latch. After a cooldown, `breaker_cooldown_seconds`
in the drain's input (default 900, 15 minutes), it half-opens. It then
admits one probe claim, once nothing the drain claimed is unsettled;
while it waits the refusal reads `circuit_half_open`.

A probe that hands
off ends the streak and closes the breaker. A probe that fails reopens it
with the cooldown doubled for each failure past three, at most eight
times the cooldown (two hours at the default). A probe released back to
the owner leaves the streak unchanged, and a later pass probes again.

To change the cooldown, override the `workspace_pull_pipeline` job's
`breaker_cooldown_seconds` default in the workspace catalog. `orbit run show <drain-run>` prints the breaker on a `Breaker:` line:
open or half-open, the failure count, the failure classes newest first,
and when it half-opens (JSON `pull_breaker`: `failures`,
`failure_classes`, `opened_at`, `half_open_at`; null while closed).

The refusal is the `Requests held: circuit_open: …` line, and
`orbit run readiness` on the follower prints
`Pull drain requests held: circuit_open: …` (JSON
`pipeline_state.drain_last_pass.admission_refusal` and
`capacity.pull_drain_refusal`). Each iteration's output carries
`consecutive_failures`, `breaker` and `breaker_state`
(`closed`, `open` or `half_open`). While it is open, inspect the blocked tasks and their leaf logs, fix the
cause, and re-backlog them deliberately. The breaker probes again
by itself.

To skip the cooldown, start a new drain, which starts with the
breaker closed. A change to the drain's config does not reset the breaker.


## Wait for settlements

The run outlives its window until every admission has settled, so a leaf
that finishes late still hands off, and a later drain for the same owner
carries anything an earlier drain left behind. A second `orbit run auto
--pull` started meanwhile queues behind it and requests nothing until that
tail ends.

To keep a drain requesting, extend it instead (below).


## Reclaim follower disk space

Each iteration reclaims the `target/` build output of every settled leaf
whose worker has exited (`reclaimed_build_bytes` in the iteration output)
and keeps its checkout. A leaf's `target/` runs to gigabytes, so follower
disk does not wait on a GC schedule.

`orbit gc worktrees --confirm` on the
follower can then remove a leaf's checkout on the strength of a locally
settled, accepted handoff alone. Released claims and other settlements,
including handoffs the owner refused as obsolete, still require the task's
status, read from the owner over the claim's route.

A release returns the
task to backlog, so its checkout is retained. A worktree kept
as `skipped:owner_unreachable` carries the transport error in `detail`;
`skipped:no_owner_route` means the follower has no route to ask (owner
not registered with `orbit host add`, or an unregistered
checkout), not that the owner is down.

A status lookup failure without a
transport error is `skipped:owner_lookup_failed`, with the reason in
`detail`; it does not establish that the owner is down.


## Control or extend the drain

Operate it with the ordinary run commands: `orbit run show <run-id>`,
`orbit run concurrency <run-id> --set N` (MCP: `orbit_workflow` action `auto` with
`mode: "resize"`), `orbit run extend <run-id> --for 4h [--concurrency N]`,
and `orbit run auto --stop` (closes the window; live leaves keep running and
still settle).

`orbit run extend` moves the drain's deadline to the later of its current one
and now plus `--for` (at most 24 hours from now), on the same run: its leaves,
claims and settlements are untouched, and `--concurrency` retunes it as
`orbit run concurrency` does.

It also works in the settling tail after the
window closed, and the drain resumes requesting: each pass reads the window
from run state, not from the window answer its loop forwarded.

The pass that
finds the window closed and nothing left to settle records the close in the
same transaction that rereads the deadline, so an extension accepted before
it keeps the drain admitting and one requested after it is refused, never
reported as accepted on a drain that is ending.

A shorter window is a no-op
(`outcome: unchanged`).

It refuses a drain whose admissions were stopped
(`--stop`) or that is being cancelled, since an extension never reopens one,
and a drain started without `--for`, which makes its single pass only.

Each
request is audited on the run (`pipeline.run.window_extend.completed`, with
`previous_deadline` and `deadline`), and `orbit run show` prints the
`Window: extended to …` line.

The job's 6000-iteration ceiling bounds a drain
extended over days, but it does not guarantee a fixed wall time.

On a continuing
pass with no admissions, the drain uses `poll_sleep_seconds` when leaves are
unsettled, capacity is full, or the pass is throttled or incomplete; otherwise
it uses `idle_sleep_seconds`.

The settings are independent (shipped defaults: 30 seconds
polling and 60 seconds idle).

If all 6000 passes wait, those defaults account
for roughly 50–100 hours of configured sleep, depending on which setting each
pass selects, plus pass processing time.

Passes that admit work need not sleep,
and shorter configured waits can exhaust the ceiling before a 24-hour window
and its settling tail end.

At that ceiling the run fails with `loop_exhausted`
(naming the `drain` step, its iteration count and the ceiling) and a new one
carries its admissions.

The drain's `--concurrency`, as last
retuned, is the only ceiling on its leaves: the claimed leaf jobs declare no
active-run limit of their own.

On the follower, `orbit run readiness` with no
`--concurrency` and no local drain reports that ceiling.

Text prints
`Active leaf runs: <occupied>/<ceiling>` and the free slots left under it, plus
a `Leaf ceiling:` line. `--json` sets `capacity.max_active_leaf_runs`,
`capacity.free_slots`, and `capacity.limit_source` to `pull_run_input` for the
submitted value or `pull_run_control` after `orbit run concurrency --set` (or
`orbit run extend --concurrency`).

A live local drain still supplies the
ceiling instead (`run_input` or `run_control`), and with neither drain live
the report stays at 5 (`default`).

A leaf in its before-landing review (the owner's
`review.timing = "before_landing"`) runs no implementer but keeps its claim until it
settles.

Admission counts `occupied - min(reviewing, --concurrency)` against
`--concurrency` before each claim.

Reviewing starts after the persisted
before-landing admission has `applies=true`; validation and publishing before
that boundary count as implementing, while later review revalidation and
handoff remain reviewing.

The replacement credit is capped at
`--concurrency`, but reviewing leaves can exceed it as replacements reach
review.

With an unchanged ceiling and no pre-existing excess, total occupied
leaves stay at most twice the ceiling and implementing leaves at most the
ceiling.

Lowering it preserves running leaves, so existing excess can remain
temporarily.

Owner/local drains continue counting all in-flight children
against their ceiling. `orbit run show <run-id>` counts the `Claimed leaves:` it
carries by stage (`.claimed_leaves[].stage`), and so does the dashboard's run
page.

Review rebuilds still compete for repository build-budget slots. `--for`
is at most 24 hours.

The ship sweep is
retired (see [Retired ship-sweep](./RB-40-replica-cleanup.md#retired-ship-sweep)), and nothing in this section brings it back.


## Close the feature

To close the feature entirely, set `DISTRIBUTED_MUTATION_ENTRY_POINTS_ENABLED`
to `false` in `orbit-core` and rebuild: it is a source constant, not
configuration, so no key or environment variable can open or close it.
