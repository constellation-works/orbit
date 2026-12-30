---
type: design
title: "Design: host-side broker for agent-initiated plugin calls"
summary: "Design: a per-run host broker runs plugin backends for sandboxed agents, so agent sandboxes can be denied state/plugins and the plugin secret store"
owner: claude
status: Draft
feature: plugins
doc_role: spec
tags: [plugins, security, sandbox, secrets, ipc]
paths: ["crates/orbit-core/src/adapter/engine_host/actions/sandbox/**", "crates/orbit-exec/src/linux_sandbox/**", "crates/orbit-exec/src/macos_sandbox/**", "crates/orbit-runtime/src/host/plugin/**", "crates/orbit-engine/src/activity_job/cli_runner/plugin_broker.rs", "crates/orbit-tools/src/plugin/backend/**"]
related_features: [policy-sandbox, plugins]
related_artifacts: [ORB-13038, ORB-13008, ORB-13009, ORB-14017, ORB-14194, F2026-09-230]
created_date: 2026-09-26
updated_date: 2026-12-29
last_validated: 2026-12-29
---

# Design: host-side broker for agent-initiated plugin calls

Status: the broker, confinement, client forwarding and agent mask are implemented
(§8). The design remains Draft; implementation does not establish design approval.
The broker server exists (§4.2, "As implemented"): every
sandboxed agent step gets a per-run socket with kernel peer authentication. With
`ORBIT_PLUGIN_BROKER` set, nested CLI and MCP plugin calls forward to it after checking the
server UID. The broker executes authenticated requests for exec-backed plugin tools through
the audited dispatch, under the run's own record and the §5 profile (§4.4, "As implemented").
It also runs the read-only `github.*` tools on the host, so they authenticate with the host's
`gh` while the sandbox keeps `~/.config/gh` masked (§3), and it carries a claimed worker's
owner calls [ORB-14260], including a before-PR reviewer's review-artifact reads and report write, to the
claim's remote owner, so SSH runs outside the sandbox that masks `~/.ssh` (§3, "Claimed-owner
calls").
Every sandboxed agent run masks plugin state and secrets (§6, "As implemented").
Builds on [2_design.md](../2_design.md) §3 ("Plugin secrets") and §4.2–§4.3, and on the agent
sandbox described in [policy-sandbox 2_design.md §7](../../policy-sandbox/2_design.md#7-sandbox--exec-primitives).

A plugin backend holds credentials for the service it wraps, either in its own
`{{plugin_state}}` or in the host secret store. Without this design any sandboxed agent worker
could read both, because the agent sandbox left the global root readable for the nested `orbit`
its tool calls run. This note moves agent-initiated plugin calls out of the agent sandbox. The nested `orbit`
forwards the call over an authenticated Unix socket to a broker in the host process that
dispatched the agent. The broker spawns the confined backend, so the agent sandbox can then
deny `state/plugins/` and `state/plugin-secrets/` outright.

## 1. Threat model

**Asset.** A plugin's durable credentials: the files under `<global_root>/state/plugins/<ns>/`
(`{{plugin_state}}`) and the plugin's file in `<global_root>/state/plugin-secrets/`. pulsar's X
OAuth refresh token is the first real case. Anyone holding it can post as the account until the
operator revokes it.

**Adversary.** A CLI agent worker (claude, codex, gemini, grok) that Orbit dispatched under an
agent sandbox (Bubblewrap on Linux, `sandbox-exec` on macOS) and that is hostile. It has
been prompt-injected, or it simply misbehaves. It runs as the operator's UID, has a shell and
any program the host has, sets its own environment, and may call every tool its activity
allowlist exposes, plugin tools included.

**What the design guarantees.** Such an agent can *use* a plugin tool it is allowed to call, and
receives that tool's output. It cannot read a plugin's state or secret bytes, directly or
through any process running inside its sandbox. It cannot make a backend run with a caller
identity, workspace or tool ceiling other than the one Orbit dispatched it with.

**Out of scope.**

- Same-UID processes outside any Orbit sandbox: the operator's shell, the dashboard, an
  executor configured `sandbox: off` or running a bare `allow_fallback`. They can already read
  every file the operator can. The broker still serves them where it exists, but makes no
  confidentiality claim about them.
- Root, the kernel, and a host that mounts the global root at a second path the agent sandbox
  does not mask (§6.4).
- A backend that leaks its own credential in its tool output. The output reaches the caller by
  design, so keeping credentials out of it is the plugin's job.
- Which tools an agent may call. Activity allowlists and `permissions.orbit_tools` are
  unchanged.

## 2. Why a direct deny in the agent sandbox is not enough

ORB-13008 first asked for `state/plugins/` to be added to the agent sandbox's read denies. Its
worker showed that this breaks every plugin call an agent makes [F2026-09-230]. Every process an
agent starts inherits the agent's restrictions, and neither platform lets a descendant widen
them again:

- **Linux.** Bubblewrap keeps a private root and mounts the host's top-level entries
  read-only beneath it (`crates/orbit-exec/src/linux_sandbox/root.rs`). The agent shares
  the host network via `--share-net`. A deny for a directory has to
  be a mount over it, and every descendant sees the same mount table. A nested `orbit` spawns
  the plugin backend under its own Landlock ruleset (`spawn_under_linux_landlock_boundary`), but
  Landlock can only take access away. It cannot unmask a path hidden by the surrounding mount.
  Any nested user namespace the agent creates receives that mount locked, so it cannot unmount
  it either.
- **macOS.** A `sandbox-exec` profile applies to the process and all its descendants. The
  backend's own plugin profile is checked in addition to the agent's, never in place of it, so
  a `(deny file-read* (subpath …/state/plugins))` in the agent profile also denies the
  backend's re-allow of its own `{{plugin_state}}`.

So the process that needs the credential (the backend) and the process that must not reach it
(the agent) cannot both be descendants of the same sandboxed process. At least one of them has
to be spawned from outside the agent sandbox.

The former in-sandbox path had two more defects, even before a deny was added. Neither agent
profile grants writes to `state/plugins/` or `state/plugin-secrets/`
(`append_linux_runtime_write_roots` and `append_host_cache_write_root` in
`crates/orbit-core/src/adapter/engine_host/actions/sandbox/` grant the host cache and no
Orbit store). So an agent-initiated call
cannot:

- create a missing `{{plugin_state}}` or write to it, even when the backend holds an `fs.write`
  grant there;
- take the secret store's per-plugin lock file. Every `secret_updates` rotation from such a
  call is therefore refused. With X, which invalidates the old refresh token when it issues a
  new one, a refused rotation loses the account's only valid token.

These were the code-derived gaps that motivated the design, not live-host measurements.
The implemented broker fixes both, because the backend and the store writes run on the host.

### Alternatives considered

- **Envelope-only delivery with a host-only store.** Keep spawning the backend inside the
  sandbox, and deliver secrets in `context.secrets` (as ORB-13009 does) from a store the
  sandbox cannot read. This fails for two reasons. First, something inside the sandbox still
  has to read the store to fill in the envelope. Second, the backend still needs
  `{{plugin_state}}` readable inside the sandbox, so the same deny breaks it. The value would
  also pass through the nested `orbit`, whose memory and pipes an ancestor in the agent's
  process tree can inspect.
- **A host daemon (`orbit web serve`, a system service).** Dispatch does not require a daemon:
  a drain, `orbit run ship` or a clock tick run agents without one. A shared daemon would also
  have to work out which run a connection belongs to, and it would be one process serving
  every run's calls. A broker scoped to one run already knows the run's identity, workspace,
  allowlist and filesystem profile, and it lives exactly as long as the agent does.
- **Descriptor inheritance (a `socketpair` passed like `ORBIT_PLUGIN_CALLBACK_FD`).** Orbit
  spawns a plugin backend directly, so it controls which descriptors the backend inherits. An
  agent's nested `orbit` is started by a third-party CLI and its tool runner, and each of them
  decides whether descriptors survive. The broker is reached through a filesystem path instead,
  and the kernel authenticates the peer (§4).

## 3. The boundary

```text
agent sandbox (bwrap / sandbox-exec)            host: run-pipeline-worker process
+----------------------------------------+      +--------------------------------------+
| claude / codex                         |      | run broker (one per agent run)       |
|   -> orbit tool run pulsar.post        | UDS  |   authenticate peer -> this run      |
|   -> orbit mcp serve (tools/call)  ----+----->|   authorize with the run's allowlist |
|                                        |      |   read secrets, audit                |
| state/plugins/, state/plugin-secrets/: |      |   spawn backend -------------------->+--> plugin backend
|   masked (sentinel only, no bytes)     |      |                                      |    (plugin profile
+----------------------------------------+      +--------------------------------------+     ∩ agent profile, §5)
```

**Rule.** Inside an agent sandbox that has a broker, a plugin tool call is never run in-process.
The nested `orbit` sends it to the broker, and the broker is the only party that reads the
plugin's secrets or spawns its backend. Built-in tools with a host route described below keep
that route.

**Ordinary built-ins.** Every other agent-facing registered tool also runs on the host, through
the same broker, so the call is decided for the run the broker authenticated and not by the
nested process's environment. The host runs it on a copy of its runtime whose Orbit identity
names (every `ORBIT_` name and the reserved task identity names) are replaced by the run's own
envelope, recorded in `PluginBrokerRun` when the step runner built the agent's environment, and
whose working directory is the request's checked `cwd`. That copy decides for a confined caller,
as the nested process would, although the host process is not confined. A run whose envelope
does not describe a managed run gets no ordinary call. `ORBIT_OPERATOR` and the broker locator
never reach that copy, whatever the run recorded. Names outside Orbit's, such as the forge
credentials a `gh` read needs, stay the host's. The call is admitted only if the tool is
agent-facing and active, the run's activity policy allows it, and it is not one of the tools the
caller always runs itself (`runs_in_caller`, decided from the tool's registration, not its
name): `proc.spawn`, which must start its program inside the caller's sandbox;
`orbit.pipeline.wait`, which can block for up to a day and would hold one of the broker's call
slots for that time (only its sleeping loop runs in the caller: each status check is a
`pipeline_wait_check` request the host answers, §4.3); and every external tool the operator
registered, which has no sandbox of its own and relies on the caller's. A plugin tool is not
one of them, since its backend gets its own sandbox wherever the call runs. The broker refuses
a name nothing on the host registered.
A call on a resident cycle's host route below is ordinary when the run is not a cycle: a decision
raise, a workflow action, a recovery verb, a job invocation or cancellation, a configuration
write, an auto-task definition edit, a drain observation or a move to `done` from any other run
is decided by the run's agent capability, as in process. A cycle's own calls keep their routes.
The nested `orbit` keeps the caller-side tools, a claimed worker's coordination calls (routed as described
below), a call the owner makes for a remote worker, and a read-only call its adapter opened in a
workspace other than the run's own (an id-routed `orbit.task.show` or `orbit.task.artifact.get`,
or any read naming another workspace), which keeps the policy the nested process applies to it.
Any call that is forwarded and was opened in another workspace, whatever its kind, names that
workspace, and the broker refuses it: a write, a plugin tool and a host-credentialed read (below)
alike. A resident cycle's writes that may reach another covered workspace
(`orbit.pipeline.invoke`, `orbit.pipeline.cancel` and `orbit.task.resume_delivery`) take their
target from the input's `workspace` instead, and the adapter's selector does not decide where
they go. Without an input `workspace` they write the run's own, so one opened in another workspace
(`--workspace`, or an MCP session bound to it) is refused like any other call: name a covered
workspace in the input to reach it. In a run bound to a claim, a coordination tool outside the owner
calls is refused too: the claim's owner holds the task's records, not this host. A `cwd` under the Linux sandbox's working-directory alias (`/tmp/orbit-workspace`) is refused
with a message naming the run's worktree, because the host cannot tell which directory the
alias bound. This changes where a call runs, not what the sandbox may write.

**Host-credentialed reads.** One exception among built-ins is a closed list of read-only
GitHub tools: `github.auth.status`, `github.pr.delivery`, `github.pr.list`, `github.pr.state`,
`github.ref.checks`, `github.run.list`, `github.run.view`, `github.run.logs` and
`github.tag.list`. Each runs `gh`,
which needs the host account's `~/.config/gh`, and every agent sandbox masks that directory
(policy-sandbox [2_design.md](../../policy-sandbox/2_design.md) §7.1). A resident cycle reads
tags, a pull request's draft flag and a branch's required checks this way [ORB-34696]. A
sandboxed caller's `orbit.attention` reads each review delivery's evidence through
`github.pr.delivery` under the caller's own session, so the stall it reports comes from the
host's credentials; a refused or failed read degrades `review_delivery_stalled` to
`source_unavailable`. A caller without a broker reads through its own forge, and resident due
checks read only the cached observation [ORB-35584]. Brokered review reads carry the shared
source deadline through the socket and both provider requests. They identify the selected
workspace's public GitHub repository, pin the host to github.com and verify the returned
repository before caching; an unrecognized origin or mismatched response degrades the source.
The optional `deadline_ms`
input is a Unix-millisecond deadline that bounds connection establishment and the whole socket
exchange. A full listener queue or a response still arriving at the deadline is refused as a
degraded source, however steadily the response progresses. With
`ORBIT_PLUGIN_BROKER` set, the nested `orbit` forwards these like a plugin
tool, and the broker runs them on the host with its own `gh` credentials, in the run's
worktree. Their output is the tool's own bounded, redacted projection; no token, config or
credential enters the sandbox. Forwarding a `GH_TOKEN` into the sandbox was rejected: the
agent and every command it runs could read it, and it would bypass the tools' redaction.
Nothing that changes GitHub is on the list.

These reads are the exception to a read-only call staying in the nested process when it was
opened in another workspace: that process holds no credential to run one. The nested `orbit`
forwards it naming the opened workspace, whether the tool input named it or the adapter selected
it (`--workspace`), and the broker refuses it with `serves only this run's workspace`, so it is
never answered from the run's own repository. Two `orbit.attention` reads of a covered workspace
are not opened in another workspace. Each names that workspace's repository in its input, so it is
forwarded without a workspace and the broker reads the named repository:

- `review_delivery_stalled`: `github.pr.delivery`.
- `ci_red`: `github.run.list`, for the base branch listing and each per-workflow history read,
  after a `github.auth.status` probe, which reads no repository and is forwarded the same way.

A sandboxed `ci_red` read names the repository for the caller's own workspace too, pinned to
github.com (`repo: github.com/<owner>/<repo>`), and refuses an answer whose run URLs belong to
another repository. A workspace whose `origin` is not a recognized github.com repository degrades
`ci_red` to `source_unavailable` without a provider call, so the broker never infers one from its
own checkout. A caller without a broker lists runs from the workspace's checkout.

**Managed notice writes.** Nested CLI and MCP calls forward `orbit.notice.post` and
`orbit.notice.close` to the activity's broker. The broker checks its activity policy and
passes the job-run and task binding from the dispatch record to the notice handler.
Claimed workers use their owner route. If a managed invocation has no trusted binding
available, the write is refused. See [notice authority](../../fleet-notices/specs/notice-authority.md).

**A resident cycle's ship.** A resident cycle's `orbit.workflow` action `ship` is brokered for a similar
reason: started inside the cycle's read-only sandbox, the leaf's worker could neither write its
worktree nor start its own agent sandbox. With `ORBIT_PLUGIN_BROKER` set and the managed-run envelope
naming a resident cycle's run, the nested `orbit` forwards the call. The broker refuses it unless the
job run it serves is a cycle, then runs the ship through the tool host for that run, so the cycle guard
decides the live grant, the `dispatch` right and the workspace and writes the action ledger row.

For every brokered resident action (ship, decision raise, land, refresh, re-pilot, requeue, delivery recovery and a move to `done`), the managed-run environment is a routing hint. Only the
broker's authenticated run can exercise the resident exemption. An in-process call still faces
the operator capability check and cannot use a resident grant or replay its ledger entries.

**A resident cycle's drain status.** The nested client forwards
`orbit.workflow` with `action: auto` and `mode: status` for the cycle's workspace.
The broker uses the authenticated run to invoke the regular readiness read with agent
capability and the activity's policy. Core checks the live cycle and workspace. Other
covered workspaces use the existing workspace-local status route. Drain controls require
operator capability.

**A resident cycle's re-pilot, requeue and delivery recovery.** `orbit.task.recover` action `repilot`
submits a pilot run whose worker, like a ship's leaf, must start beside the cycle's read-only
sandbox; action `requeue` restores a held task and its preserved candidate; and action
`resume_delivery` starts a recovery leaf for a stopped delivery's preserved candidate or continues
its unchanged completion after a host-authenticated GitHub core quota hold clears. The latter
two need to write state the read-only sandbox cannot write. The nested `orbit` forwards all three on
the same terms as the ship, and the broker runs them through the tool host for the run it serves. The
cycle guard decides the live grant and workspace, requiring `dispatch` for `repilot` and `requeue`
and `recover` for `resume_delivery`. Delivery recovery may target another covered workspace on the
same host.

**A resident cycle's decision raise.** A cycle escalates with `orbit.decision` action `raise`, whose
workspace-wide raise lock lies in `.orbit`, which the cycle's sandbox mounts read-only. The nested
`orbit` forwards the raise on the same terms as the ship, and the broker runs it through the tool host
for the run it serves. The sandbox gains no write grant. The handler still refuses a task no human crew
holds, and the request's filer is the run's identity, never one the input names.

**A resident cycle's landing, refresh and move to `done`.** `orbit.workflow` action `land`, and an `orbit.task.update`
whose `status` is `done`, reach the forge with the host's `gh` credentials, which the cycle's sandbox
does not hold. The nested `orbit` forwards them on the same terms as the ship, and the broker runs them
through the tool host for the run it serves, so the cycle guard decides the live grant, the `merge`
right and the open pull request. The broker carries no other `orbit.task.update` for a cycle.

`orbit.workflow` action `refresh`, which updates a delivery pull request's branch, needs the same host credentials and is forwarded on the same terms.

**Claimed-owner calls.** The broker also carries a claimed worker's
owner calls (`CLAIMED_OWNER_TOOLS`): `orbit.task.show`, `orbit.search`, `orbit.task.list`,
`orbit.task.add`, `orbit.friction` action `add`, `orbit.task.artifact` action `get`, `orbit.task.artifact` action `put`,
`orbit.notice.post`, `orbit.notice.show` and `orbit.notice.close`. A claimed leaf's
task lives on its owner, another machine reached over SSH, and every agent sandbox masks
`~/.ssh` (policy-sandbox [2_design.md](../../policy-sandbox/2_design.md) §7.1), so the worker's own
SSH route can only fail host-key verification. With `ORBIT_PLUGIN_BROKER` set, the nested
`orbit` of a worker whose claim names a remote owner sends exactly these calls to the broker.
The agent subprocess environment carries the broker locator into nested `proc.spawn` commands;
the listener still authenticates the sandbox peer and applies the run's tool policy.
The broker carries them only for the run bound to the claim, whose task is the claimed task,
and takes the task, claim and owner from those records, never from the request. Each call is
scoped to the claim. Search, task listing, task show and artifact get read the claimed
workspace and may name any task in it ([ORB-19270]), except that a `review-*`
artifact of another task is refused on both owner routes under the narrower,
activity-dependent scopes below. The binding, not the request, supplies the
owner's workspace, so the owner answers only from that workspace, and a task show or ordinary
artifact get naming a task the owner does not hold there is refused as `claimed_owner_bridge_refused`
after a task-only check on the owner. An artifact put names the claimed task. A new task must name the
claimed task as `spawned_from` while the claim is active, and may relate to nothing else, except that
a claimed review or QA task's finding may also name the task that introduced it as `regression_from`
([ORB-14792]), when the claimed task carries a finding-filing provenance tag or the area-task tags
(the `regression_from` rule below lists them); a friction may name only the claimed task as the one it
was found during. A notice is stored only on the owner and attributed to the claim's task and run; its
request's `orchestrator` attribution never crosses the broker. Internal
(`_`-prefixed) fields are refused; task show and artifact calls also use closed field
allowlists. The activity's own tool policy still applies.
For `orbit.task.show`, supplying `limit`, `comments_offset`, `history_offset` or
`artifacts_offset` selects the owner's existing bounded detail view. The broker supplies
the workspace and `view: "bounded"`; the caller cannot supply `workspace`, `snapshot` or
`view` in the broker payload. The response carries `task`, the three detail arrays and
their `*_pagination` metadata. The owner validates the page size (1–50, default 25) and
nonnegative integer offsets. A paginated call accepts only `id`, `model` and those four
pagination fields: `field`, `fields` and `run_id` are refused with the accepted fields
named, since the bounded owner view cannot honor them. Without pagination, the existing
task projections remain available. The claimed task's delivery projection still uses only the
leaf's delivery route, and every delivery projection refuses pagination; artifact get/put keep
their own allowlists. An artifact get that names a write-target field (`out`,
`destination_path` and the same names the ordinary registry refuses) stays refused, names that
field, and explains the inline result and `orbit task artifact get <id> <path> --out <file>`.
A worker whose owner is on its own machine reaches the owner store in
process, and its nested `orbit` applies the same request checks first, so it gets the same
workspace reads and refusals, including the `review-*` and `delivery_run_refused` refusals
below; only the bounded view is not selected for it. Its `review-*` reads and writes go to the
run's broker, since only the run's records identify the running reviewer and its admitted
attempt. The broker applies the same reviewer, final-recovery and findings-read scopes for
local and remote owners; the worker binding alone cannot authorize a review read.
Claimed mode keeps `orbit.task.update` denied, while `orbit.task.show` remains available as a
read scoped to the claimed workspace. The claimed task's own `regression_from` relation does not cross
the broker either: the implementer returns the culprit in its output, and the owner records the
relation when it accepts the handoff ([distributed-drain design](../../distributed-drain/2_design.md),
claimed-mode implementation).

The broker holds no copy of the claimed task, so it admits a `regression_from` relation by shape
alone. The owner decides. It accepts one only while the claim is active. The claimed task must
carry a finding-filing auto-task provenance tag (`auto-task:delivery-code-review`,
`auto-task:code-review`, `auto-task:qa-sweep` or `auto-task:qa-full-sweep`), or carry
`no-diff-expected` together with `full-code-review` or `qa-full-sweep` for an area task.
Area tasks use these durable tags because they are filed by a coordinator rather than minted
by the scheduler. The target must be a task in the owner's workspace. Any other
claimed task's `regression_from` is refused as before. A worker cannot change the claimed task's
tags. The owner records the claim, bound run and executing machine as the new task's first
comment.

`orbit.search` and `orbit.task.list` read the owner's authoritative records in the claimed
workspace, so a claimed worker can check for duplicate findings before filing. The binding
supplies the destination; search refuses federated `workspaces` and `all_workspaces` scope,
including their aliases, and both tools refuse internal (`_`-prefixed) fields. Task show and
artifact get read any task in the claimed workspace ([ORB-19270]), except another
task's `review-*` artifact (refused on both owner routes under the activity-dependent
`review-*` scopes below); artifact put stays on the claimed task, and
`orbit.task.update` remains denied.
A finding the owner still refuses
is returned in the implementer's `unfiled_findings` output. The claimed handoff attaches it to
the claimed task as `unfiled-findings.json` (schema version 1, the task, claim and run, and the
finding objects), through the claim, and notes the count in the handed-off summary.

An artifact call's path is decided in its canonical form, the key the owner stores the artifact
under (surrounding whitespace, a leading `./`, duplicate slashes and `.` components removed), and
the owner receives that form. A path such as ` review-gate.json` or `./review-gate.json` is
therefore the gate's `review-gate.json`, never an ordinary artifact.

A `review-*` artifact (the prefix matched without ASCII case) is the review gate's and keeps its
stricter scope. Task show and artifact reads validate their fields before task-scope checks;
`task_id` remains an unadvertised alias for `id` when `id` is absent, and requests that set both
are refused. Artifact puts have route-specific ordering. On a local owner, the claimed-task check
comes before canonicalizing the path or validating the remaining put fields. A brokered ordinary
put canonicalizes its path, validates its fields, then checks the claimed task. A brokered
`review-*` put canonicalizes its path and checks the claimed task before review-specific field
validation, so a wrong-task review put with an extra field reports
`claimed_owner_bridge_refused` first. A `review-*` call for a task other than the claimed task is
refused as `claimed_owner_bridge_refused` before any of the activity-dependent scopes below. The
broker carries it only for the
reviewer activity (`agent_review_repair`),
and only while the review ledger shows one open attempt, admitted by that leaf, whose reviewer
is running in this run before its deadline. A read may name the review contract's
`review-manifest.json`, `review-report.json`, `review-report-history.json` or
`review-evidence-hold.json`, or a `review-*` evidence artifact
the owner's current evidence hold names: a requirement's result, or the log that result names
for that requirement. The broker resolves which evidence paths are readable from the owner's
hold and results, never from the request; with no hold, none is. Evidence outside the `review-*`
namespace is an ordinary artifact of the claimed task. The manifest the owner returns must be
the running attempt's. A write may name only `review-report.json`, and must be a report that
parses against the review contract and names that attempt; no other `review-*` path is written,
so the broker never writes a certificate.

A claimed leaf's final recovery (`final_recovery`) diagnoses its run from the same gate evidence,
so the broker also carries its `review-*` reads, and nothing else of the namespace ([ORB-14661]).
The scope is read-only: a read may name only `review-manifest.json`, `review-report.json`,
`review-report-history.json`, `review-gate.json` or `review-baseline.json`, spelled exactly as
the canonical name (a name that only normalises to one, such as ` review-gate.json` or
`REVIEW-GATE.JSON`, is refused as `review_read_refused`), and a `review-*` write is refused as
`review_write_refused` whatever the activity's tool policy grants. The broker serves it only for
the claimed leaf the worker binding names (`not_claimed_leaf`), while that leaf's durable
admission agrees with the binding (`claim_unbound`) and is launched but not yet settling
(`claim_not_live`), and while the leaf's run is running with final recovery admitted for the
claimed task and not yet decided (`final_recovery_stale`). The owner's claim fence applies as
for any read.

Any activity of a claimed leaf but its final recovery may read `review-evidence-findings.json`,
named exactly: the findings an owner evidence run reported on a held candidate ([ORB-18667]).
The owner's comment keeps only a bounded summary, and the claim's kept candidate carries none, so
the repair needs the whole artifact. The broker carries the read while the leaf holds its claim
(the leaf refusals above), only when the leaf's admission receipt offered a kept candidate
(`no_kept_candidate`), and returns the owner's answer only when it is Orbit's system-written
findings (`findings_unverified`) on that candidate's held run and commit
(`findings_candidate_mismatch`). A respelled name is `findings_read_refused`; a write of the
artifact keeps the reviewer's scope.

On both owner routes, a review-artifact call naming another task is refused with
`claimed_owner_bridge_refused` before the activity-dependent scopes. For the claimed task,
final recovery goes through its recovery scope, and any other activity's findings read goes
through the findings scope; all remaining `review-*` calls go through the reviewer scope.
An ordinary `agent_implement` read of its own task's `review-report.json` or
`review-manifest.json` therefore fails the reviewer activity check with
`claimed_review_bridge_refused` on a local owner as on a remote owner. The running reviewer
can read the four review contract artifacts listed above and the hold-named evidence.

The claimed task's delivery view (`orbit.task.show` with `field: "delivery"`) is not forwarded:
the owner holds no record of the follower's leaf run, so its answer could only be "job run not
found" or another run's evidence. The broker answers it from the follower's own record of the
leaf, for any claimed worker of that leaf whose claim is live, and for its final recovery only
inside the recovery window above. `run_id` may be omitted or name the leaf; any other run is
refused as `delivery_run_refused`. Another task's delivery view is the owner's own record, so it
is forwarded like any other workspace read.

The nested `orbit` reads an artifact source inside the sandbox under `artifact.put`'s own
confinement and no-follow open, and sends only its bytes; the broker never opens a path the
agent names. The owner fences every call on the claim. It answers a read and takes a write only
while the claim could still take this worker's update: the claim must be running or handed off,
bound to this leaf, and still the task's current claim. A released, failed, revoked or
superseded claim is refused as `stale_claim`, and so is a claim bound to another run. An elapsed
reservation alone ends nothing: the claim stays active until the owner recovers it. The refusal
changes nothing on the owner, and it applies even while the follower's ledger still shows the
reviewer running. No other coordination tool is forwarded. Inside a masked sandbox, one is
refused as `claimed_owner_bridge_refused` before anything tries SSH. A worker whose owner is
local, or that runs unsandboxed, keeps its existing route, except that a sandboxed worker's
`review-*` read or write on a local owner goes to the broker, which serves a local owner for
nothing else.

**Where the broker lives.** It runs in the `orbit job run-pipeline-worker` process that
executes the agent step. `run_cli_backend` reaches `invoke_cli_provider`
(`crates/orbit-engine/src/activity_job/cli_runner/orchestrator/dispatch/subprocess.rs`), which spawns the sandboxed
provider through `spawn_child_with_optional_sandbox` (`crates/orbit-engine/src/sandbox_spawn.rs`), records the child
PID and, on Linux, its Bubblewrap PID namespace, and then blocks in `spawn_with_timeout` until
the provider exits. That process is outside the sandbox and stays alive for the whole agent
run. It already holds the run's authoritative context: run ID, task ID, workspace, the
activity's tool allowlist (`ORBIT_ACTIVITY_TOOLS`), and the resolved filesystem profile the
agent was sandboxed with. The per-run broker supplies the authenticated local socket; the
TCP listeners behind `orbit web serve` and `orbit mcp listen` are separate and are not reused
for this channel.

The broker is a bounded listener thread owned by that process. It starts before the agent is
spawned, and when the agent exits it is torn down together with any in-flight backend process
groups. A failure inside the broker never brings down the step runner. Plugin dispatch lives
behind `orbit-core`, not `orbit-engine`, so the listener reaches dispatch through the engine's
existing host seam (`RuntimeHost`) and not through a new crate dependency.

**Which calls it serves.** Every call a sandboxed nested `orbit` makes to a tool whose
registration is a plugin backend, plus the host-credentialed reads above, the claimed
worker's owner calls above, the ordinary built-ins above and the guarded
resident actions (`orbit.workflow` action `ship`, `orbit.decision` action `raise`, `orbit.workflow` actions `land` and `refresh`, `orbit.task.recover` actions `repilot`, `requeue` and `resume_delivery`, and
the move to `done` via `orbit.task.update`) below. That covers `orbit tool run <ns>.<verb>`, its
`orbit <ns> <verb>` spelling, and `tools/call` on an agent's `orbit mcp serve`. Tool listing,
schemas and `--help` still come from the nested `orbit`. Those need only the plugin rows,
install trees and grant witnesses, which stay readable. Calls that are not made from inside an
agent sandbox keep their current path: job steps (`plugin.tool_call`), clock ticks, the
dashboard, host MCP servers, and an operator's shell.

## 4. IPC and authentication

### 4.1 Socket and discovery

- The host binds a `SOCK_STREAM` Unix socket at
  `<global_root>/state/plugin-broker/<token>/broker.sock`. `<token>` is 16 random hex
  characters, fresh per run, and serves only to avoid collisions; it is not a credential. Each
  run owns its own `<token>` directory, so tearing one run down removes the socket and its
  directory without racing another run. Both directories are host-owned and mode `0700`, and
  neither is in any agent profile's write inventory, so no agent can replace or unlink another
  run's socket. The host refuses a `state` or `plugin-broker` directory that is a symlink or
  is owned by another UID, and any directory above the socket that other users can write,
  unless it has the sticky bit. A sweep skips a `plugin-broker` directory that is not `0700`.
- A run killed before teardown leaves its directory behind; the canceller and each later broker
  start sweep for them. Each run directory holds an `owner` file, `<pid> <starttime>` and a
  newline. A sweep removes a directory only when that record is exactly so in a regular file of
  this UID, the kernel has no process with that pid or the pid now names a process with another
  start time, and the directory holds nothing but this UID's socket and owner file. A directory
  whose owner could not be described is kept, since a failed lookup is not a dead owner, and so
  is one holding anything else.
- The socket path is exported to the agent as `ORBIT_PLUGIN_BROKER=<path>`, next to the existing
  managed-run envelope names (`ORBIT_RUN_ID`, `ORBIT_MANAGED_RUN_CONTEXT`, …). The value tells
  the client where to connect and proves nothing: authentication is the kernel's peer identity
  below.
- A path longer than `sun_path` allows (108 bytes on Linux, 104 on macOS) is not shortened by
  moving it to `/tmp`. Bubblewrap gives the agent a private `/tmp`, and macOS agents can write
  to the shared temporary roots. The launch is refused instead (§7). Standard
  global roots (`~/.orbit`) are far below the limit.
- The client checks that the server runs as its own UID (`SO_PEERCRED` / `getpeereid`) before
  it sends anything.

### 4.2 Peer authentication

The broker authenticates each **connection**, not a secret the client presents. The agent can
read everything in its own environment and, on macOS, the environment of other same-user
processes too, so a bearer token would authenticate nothing.

- **Linux.** Bubblewrap gives every agent run its own PID namespace (`--unshare-all`). When the
  host spawns the agent it already records that namespace (`bind_worker_namespace` in
  `crates/orbit-runtime/src/stored/recovery_authority/worker.rs`). On accept, the broker reads the peer's
  UID and host-namespace PID (`SO_PEERCRED`; `SO_PEERPIDFD` where the kernel has it, so a
  recycled PID cannot be substituted). It accepts the connection only if the UID is its own and
  `/proc/<pid>/ns/pid` is the run's namespace, whose leader still has the start time and boot
  ID it had when the broker found it. A process in another run's sandbox is in a
  different PID namespace and cannot join this one. A socket path visible through a read-only host
  mount still requires a peer in the recorded namespace.
- **macOS.** There are no PID namespaces. The broker reads the peer's audit token
  (`LOCAL_PEERTOKEN`, falling back to `LOCAL_PEERPID`) and walks its parent chain with
  `proc_pidinfo(PROC_PIDTBSDINFO)`, checking each PID's start time, until it reaches the
  `sandbox-exec` process it spawned for this run. A peer that is not a descendant of that
  process is refused. This includes an orphan reparented to `launchd`, so a tool call made from a
  daemonized grandchild fails closed.
- In both cases the broker checks the peer again after reading the request and before spawning
  the backend. A peer that exited in between is refused.

A refused connection is closed with no reply, and the refusal is logged with the peer PID and
the reason. Nothing reveals whether the socket belongs to a live run.

**As implemented** (`crates/orbit-runtime/src/host/plugin/broker/`, started from
`crates/orbit-engine/src/activity_job/cli_runner/plugin_broker.rs`):

- The run socket, peer authentication, framing, admission bounds, teardown and the client's
  transport are `cw_sandbox::broker`, a crate shared with other repositories. Orbit keeps the
  protocol in the frames, the dispatch, the client's time budgets, the error text and the logs.

- `run_cli_backend` asks the host for a broker through `RuntimeHost::start_plugin_broker`
  only when the provider runs under `linux-bwrap` or `macos-sandbox-exec`. It exports
  `ORBIT_PLUGIN_BROKER` for the bound socket and drops any value the environment allowlist
  forwarded. A bind failure (symlinked or foreign-owned directory, over-long path, `EACCES`)
  refuses the launch with the cause, and so does a run with no worktree to confine a brokered
  backend to: the sandbox grants no Orbit store, so a provider without its broker could
  change no Orbit record.
- The broker listens before the provider is spawned. Connections that arrive before the host
  has identified the sandbox wait up to 10 seconds for it. On Linux the anchor is the PID
  namespace of the leader found beneath the spawned `bwrap`; on macOS it is the spawned
  `sandbox-exec` process. If the sandbox cannot be identified, the broker refuses every
  connection for the rest of the run.
- The broker is dropped as soon as the provider exits, times out or fails to start, which
  stops the listener, cancels admitted calls, joins its workers and reclaims its MCP sessions,
  then removes the socket and its `<token>` directory. A worker killed by
  cancellation never runs that teardown, so each run directory carries an `owner` file (the
  host PID and its start time). Cancelling a run, and starting any broker, removes directories
  whose owner is gone.
- A nested PID namespace inside the sandbox (an agent running its own `bwrap` or
  `unshare --pid`) is a different namespace, so its processes are refused. This fails closed.

### 4.3 Protocol

Length-prefixed JSON frames: a 4-byte big-endian length, then that many bytes of JSON. There
is one request and one response per connection, a 4 MiB request cap, and the response is
capped at the host's existing tool-output limits. The broker checks the declared length
against the cap before it reads any of the body, so an oversized request is refused
(`plugin_broker_request_too_large`) without being buffered. Once a worker starts reading,
the complete prefix and body must arrive within a single 10-second deadline; partial
progress does not extend it. Expired or teardown-cancelled reads close without dispatch
or a reply. Reads check shutdown between socket waits capped at 50 ms (subject to OS scheduling).

```text
request:  {"schema_version":1,
           "kind":"call"|"pipeline_wait_check"|"invocation_report"|"call_state",
           "tool":"pulsar.post",
           "input":{…},"cwd":"…","workspace":…|null,"entry_point":"cli"|"mcp","dry_run":false,
           "call_key":"…"}
response: {"schema_version":1,"ok":true,"output":{…}}
          {"schema_version":1,"ok":false,"error":{"code":…,"message":…,"retryable":…,"detail":…}}
```

The request carries only what the caller legitimately chooses: the tool, its input, a `cwd` the
broker requires to lie within the run's worktree, and an optional workspace selector the broker
resolves against the run's own registry, except that a resident cycle's `orbit.pipeline.invoke`,
`orbit.pipeline.cancel` and `orbit.task.resume_delivery` with an input `workspace` take their target
from it (§4.4). Everything that decides authority comes from the
broker's own dispatch record and is never read from the request or the client's environment:
run ID, task ID, the activity's allowlist, the filesystem profile and the tool ceiling.
Consequently `context.task_id` and `context.job_run_id` (2_design.md §4.2 "Call identity")
are authenticated for brokered calls; ordinary host calls remain host-attested.

A request without `kind` is a `call`. A `pipeline_wait_check` makes one status check of an
`orbit.pipeline.wait` whose loop runs in a sandboxed caller, because the host owns run state.
Its tool is `orbit.pipeline.wait` and its input is `{"run_ids", "timeout_seconds", "first",
"deadline_passed"}`. The host checks the `cwd`, the workspace and the tool's gates as for a
call, and checks the whole input, `first` and `deadline_passed` included, before it writes
anything. The check reads only stored run state and answers `{"settled": false}` or
`{"settled": true, "result": …}` with the wait's answer. While an awaited run is unsettled, the
host first runs its own maintenance: a read-only pass lists the runs a stale-run pass would
finalize, and each is finalized under its own audit reservation, through the same reserve and
complete path as a tool call, as the internal operation `orbit.run.stale_finalize`, with the
host's role, the run as its target and the waiting run as its correlation. A run whose
reservation cannot be made is left as it is and logged, and the check is still answered. A wait settles when every awaited
run is settled or `deadline_passed` is set; at the deadline an active run reads as `timeout`.
The first check writes the wait's `pipeline.wait.started` record, and a settled check writes
`pipeline.wait.finished`. Both name the run's agent identity. A check writes no invocation row:
the caller's one row covers the whole wait. Between checks the caller sleeps and holds no
broker slot. A busy broker is retried at the next poll, except at the deadline, when the busy
error ends the wait. A broker that is gone ends the wait with `plugin_broker_unavailable`.
The caller never answers from its own reading of the stores. A caller without a broker keeps
the in-process wait.

An `invocation_report` records one invocation the caller observed and the host did not run: a
call that runs in the caller (an external tool, a read, the wait's own invocation), a failure
the caller met before the host answered (a busy or missing broker), a plain command refused
beside the broker (§6.3), or a command whose runtime did not open there. Its tool is `orbit.invocation.report` and its input holds only what
the caller observed: `command`, `subcommand`, `tool_name`, `target_type`, `target_id`,
`status`, `exit_code`, `duration_ms`, `error_message` and `arguments_json`, and a `key`: the
caller's key for the invocation, 1 to 128 ASCII letters, digits, `-` or `_`. Any other field,
an identity field among them, refuses the report. The host checks the `cwd` as for a call,
bounds and redacts the text again, and stamps everything else from its own dispatch record: a
new execution id, the time, the workspace, task, run, activity and role, its own pid and host,
and the caller's peer pid. The host stores the report in `caller_reports`, apart from the audit
rows, at most once per run and key: the run is the broker's run id from its own dispatch record,
which every broker has, an inspection run without a job run included. A report whose key is
already stored for the run answers `already_stored` and changes nothing. A success is accepted for a
plain command, a tool registered to run in the caller and a read-only tool; for a mutating tool
the host runs, or a name it does not know, only a failure or denial is. `tool show` and
`tool doctor` invoke no tool, so they name the one they inspect in `target_id`, never in
`tool_name`. A report never reserves,
completes or deletes an audit reservation.

The caller makes one key per invocation. Every writer that may report the invocation (the tool
dispatch, the command's guard and the command line's scope) sends the same key, and each tool
dispatch starts a new one. The client waits at most 10 seconds in all for a report. When the
invocation it reports already found the broker unavailable, or an earlier send of the same
report was not delivered or lost its answer, the report still tries, but briefly: at most
500 ms to connect and 2 seconds in all. A resend of a report whose answer was lost is stored
once, under its key. A report that fails is a warning: `audit report not delivered` when the
host has none (a busy, absent or refusing broker), `audit report delivery unknown` when it was
sent and its answer lost, so the host may hold it. A command line prints it on stderr; an MCP
call that succeeded carries it in the result's `_meta.orbit.audit_warning`, never in the
tool's document. Direct and locally routed MCP calls return only the warning summary.
Store and transport diagnostics stay local. The next call starts with a clear warning state.

A `call` may carry a `call_key`: 16 to 64 ASCII letters, digits, `-` or `_`. The nested client
makes one for each invocation from the OS random source and never sends a request twice. When
the host reserves the call (a mutating call, §4.4), it claims the key in the reservation's
transaction, in `orbit.db`'s `audit_call_keys`. The claim's scope is the broker as origin, the
run id from the broker's own dispatch record and the run's workspace. It binds the tool and a
`sha256:v2:` digest of the canonical JSON of the input, `cwd` and workspace as the request
named them. A key already claimed in its scope refuses the call before it runs, and no row is
written for it: `call_key_reused` when the tool and digest match, with the claiming call's
state in the message, and `call_key_mismatch` otherwise. Neither is retryable, and each carries
the claiming call's `execution_id` in its detail. A call the host does not reserve (a call
refused before its reservation, or a read, unless its plugin may store a rotated secret)
claims nothing. A claim stays while its call is reserved, and goes with the call's final row
when audit retention prunes that row. A request without a key is an unkeyed call, as from a
client that predates keys. A broker that predates them ignores the field.

A claimed worker's call that the broker delivers to the task's owner carries the key on. An
owner in the same process takes it with the call's session; a remote owner's routed
`tools/call` carries it as `_meta.orbit.call_key`. The owner's MCP server takes that field only
on a session bound to a worker at `initialize`, and refuses a malformed key before the call
runs; on any other session it is ignored. The owner claims the key in its own `orbit.db` with
the call's reservation, under origin `claim`, the binding's bound run and its owner workspace,
bound to the tool and the call's input as the owner received it. A repeat is refused as above.
An owner that predates keys ignores the field, so a lost owner reply from it stays unknown.

When a keyed call's answer is lost, the client's error is `outcome_unknown`, with the id
`broker:<tool>:key-<key>`, and names `orbit tool call-state --key <key>`. When the broker's own
delivery lost its answer, as a claimed worker's owner reply can be, the broker answers with code
`outcome_unknown`, never a plain failure; the client names the key in that error too, with the
key as `call_key` in its payload. That command sends a
`call_state` request: tool `orbit.call.state` and input `{"key": …|null}`. The host checks its
`cwd` as for a call and answers from its store, outside any activity's tool policy. It returns
the run's claim of that key, or the run's 50 newest claims, newest first. Each claim carries
`key`, `tool`, `input_digest`, `claimed_at`, `execution_id` and `state`: `pending`,
`unresolved`, `completed` (with its `status`, and its `owner_finding` when the operator settled
it), `unsettled` (completed, with its `status`, but with a step that has no receipt, such as a
remote owner's call whose answer was lost or a plugin call that timed out, so what that step
did is unknown) or `unknown`. Only
the run's own claims are read. Asked by key for a claimed worker's call that is `unsettled`,
the host asks the owner with a host-owned `orbit.task.show` projection, `call_state`, naming the
key. The owner answers from its claim under the worker's binding (the bound run and owner
workspace), or `null` when it holds none. The answer adds it to the call as `owner`: the
owner's claim with the same fields, `{"state":"unknown"}` for none, or
`{"state":"unreachable","code":…}` when the owner could not be asked, which leaves the call
unsettled. The listing without a key does not ask the owner. No claim means the outcome is
unknown, so
the caller checks the call's effect before repeating it. Two listed calls alike in tool and
digest cannot be told apart. The answer comes from the store, not from the broker's memory, so a
broker started again for the run gives the same one.

`secret_updates` never leave the host. The broker applies them with the store's compare-and-swap
exactly as the in-process host does and returns only `ok`/`output`/`error`. `entry_point` is a
hint for the audit row; it grants nothing.

A failed or refused reply for a ledgered resident write admitted before it failed also carries
the write's already-assigned key as an optional top-level `action_key` on the error envelope
(mirrored inside `error`; ORB-25284). It is omitted when no key was assigned — pre-admission
denials and non-ledgered calls — and changes no code, status or retryability, so clients that
ignore unknown fields keep working.

### 4.4 Execution and audit

The broker runs the call through the same audited dispatch the in-process path uses. The audit
row carries the usual plugin fields plus `brokered: true` and the peer PID. A forwarded call is
audited by the host alone: the nested `orbit` reports nothing for a call dispatched by the
broker, including a dispatched failure. Beside a broker the nested `orbit` writes no audit row
of its own at all. Listener refusals (`busy`, invalid or oversized requests), missing or
unusable responses, and every call that runs in the caller are sent to the host as one
`invocation_report` each (§4.3), for CLI and MCP calls, including host-global plugin tools and
host-credentialed reads. The CLI guard suppresses its row only after the report was delivered
or the broker owns the row.

A call that runs in the caller has no reservation; if its process ends first, no row is
written. Only a call the host runs reserves its record, on the host, before it runs.

Caller reports are evidence of what a caller said, not of what happened, so they are not audit
rows: `audit_events` holds only what Orbit recorded, and no reader of it (the
execution-exists and reservation-completion checks, the lock-denial trigger, listings,
exports, statistics, the dashboard, wake checks and every recovery path) sees a report.
`orbit audit list --reported` lists them; `orbit audit stats` and the dashboard summary carry
their count on its own, as `caller_reports`, outside every other total. Audit retention prunes
them by the same age as audit rows. `mcp`
backends are kept per caller context inside the broker, as §4.2 of the scope describes for any
runtime, and are reclaimed when the run ends.

**Limits.** A broker runs at most four calls at once and queues at most sixteen more. No tool
that waits on other work runs through it: `orbit.pipeline.wait` keeps its loop in the caller
and sends only its status checks (§3, §4.3). Anything
beyond that is refused with `plugin_broker_busy`, `retryable: true`. Each call's deadline is
the backend's `timeout_ms`, capped at `PLUGIN_TIMEOUT_CEILING_MS`. The client waits for that
deadline plus a fixed grace. Every exchange has one total deadline that covers connecting,
sending, waiting in the broker's queue and reading the answer, so neither a full queue nor an
answer that arrives a byte at a time can hold the caller past it: 610 seconds for a call, 10
seconds for an invocation report (2 seconds once the broker was found unavailable or its answer
did not come back), and for a wait status check what is left of the wait, but at least 5
seconds. A `github.pr.delivery` read's own `deadline_ms` can end its exchange sooner. When that
is the deadline that passed, before or after the request was sent, the error is
`plugin_broker_unavailable` naming the spent review budget, not an unknown outcome, because
the read changes nothing. The wait loop measures the time again after each check and sleeps
only what is left of its poll interval and of the wait. If the client disconnects, the broker kills the backend's process
group. A rotation the backend already reported is still applied, because it happened on the
service side regardless.

**As implemented** (`crates/orbit-runtime/src/host/plugin/broker/` for the server,
`crates/orbit-core/src/adapter/command/dispatch/brokered.rs` for execution):

- The step runner hands `RuntimeHost::start_plugin_broker` a `PluginBrokerRun` built from its
  own dispatch: run and job run ID, task ID, activity name, agent identity, workspace, the
  activity's allowlist or deny policy, and a `BrokeredCaller` (the worktree, the agent's
  resolved filesystem profile, its program allowlist or disallow list). A sandboxed run with
  no worktree cannot have a broker, so its provider is not launched.
- A worker parses the §4.3 request. `schema_version`, `tool`, an object `input` and an
  absolute `cwd` are required; `workspace` defaults to none, `entry_point` to `cli` and
  `dry_run` to false. A missing or invalid required field, or an invalid optional field,
  is `plugin_broker_invalid_request`; unrecognized fields are ignored.
- The request is refused with `plugin_broker_refused` when its `cwd` does not resolve inside
  the run's worktree, it names a workspace other than the run's (the run's own workspace is accepted under any of its spellings: logical id, registered name or task-partition id; a run with no recorded workspace accepts none), it asks for a dry run (the
  nested `orbit` answers those itself), or its `cwd` lies under the Linux sandbox's
  working-directory alias. A tool the caller always runs itself (`proc.spawn`,
  `orbit.pipeline.wait` and every external tool), a tool that is not agent-facing and active, and a tool outside the
  run's activity policy are refused too (§3). Claimed-owner calls of a run bound to a claim
  also pass the claim-specific scope checks described above; the same tools in a run without
  a claim are ordinary built-ins.
- A resident cycle's `orbit.task.resume_delivery`, `orbit.pipeline.invoke` and
  `orbit.pipeline.cancel` use the call's input `workspace` as their target, and the request's
  workspace selector is then not checked. With no input `workspace` the selector is checked as for
  any call, so a request the adapter opened in another workspace is refused with
  `plugin_broker_refused`, recorded as denied, and never applied to the run's own.
  `resolve_resident_write_destination`
  (`crates/orbit-core/src/app/resident/guard/scope.rs`) resolves it read-only before the call is
  reserved, and the reservation records it as `destination_workspace_id` beside the run's own
  workspace. Inside the call `open_resident_write_destination` resolves it again and refuses
  the call if it no longer resolves to the reserved workspace. A selector that does not resolve
  is refused before anything changes, and recorded as denied. A call that names no workspace
  stays in the run's own workspace. The broker still verifies that `cwd` lies inside the run's worktree.
  Recovery requires `recover`, and invocation and cancellation require `jobs`. A direct
  `orbit.config.set`, `orbit.auto_task.add` or `orbit.auto_task.update` call is never authorized
  by the `config` or `auto_task` rights. The cycle raises either write as an `orbit` act through
  `orbit.decision` action `raise`, and Orbit runs the approved call itself, so the resident never
  repeats it. Auto-task definition writes do not mint a task. These tools reach this routing step
  only when the cycle activity's tool policy admits them. A named workspace must resolve to one
  local owner workspace the grant covers on this host. On the live home-broker route, an explicit
  workspace outside the grant is refused as `resident_scope_refused` before act routing; a covered
  or omitted selector reaches the act route and is refused as `resident_act_route`. Either
  `PolicyDenied` reaches the agent as `plugin_broker_refused` (`crates/orbit-runtime/src/host/plugin/broker/protocol.rs`).
- The call runs through the same audited dispatch and tool chokepoint as an in-process call,
  with an `agent` session, the run's allowlist or deny policy, and the backend's `context`
  bound to the run's task and job run. An exec backend is confined by the §5 intersection.
  An `mcp` backend uses the same profile intersection and a broker-owned session pool.
  Each dispatched agent invocation gets its own pool, so even identical workspace/tool
  contexts in two invocations cannot share a child. Within a pool, the existing workspace
  and allowed-tools session keys still separate callers, and CLI and MCP calls reuse the
  matching child.
- An ordinary built-in runs through the registered-tool chokepoint on a runtime copy that
  carries the run's envelope in place of the host's Orbit identity names and the checked `cwd`
  as its working directory, so checks that read the environment, task context selectors and
  nested audit rows see the run and its worktree. Its reservations are owned by the run.
- A `github.*` read runs the built-in tool in the host process with the run's worktree as
  its workspace, so `gh` resolves the repository from the agent's checkout and reads the
  host's own config. It goes through the same audited dispatch, activity allowlist and
  `cwd` check as a plugin call; only the backend differs.
- One audit row per call, with `brokered: true`, `peer_pid`, the resolved `cwd` as the
  working directory (the directory the check resolved to, which is also where the backend
  runs, so repointing the link the caller named changes nothing; an ancestor of the
  resolved path swapped before spawn is not pinned), the role derived from
  the run's agent, and the run's task, job run and activity. None of it is read from the request, the tool input or the host's environment.
  Rows written before this change read back as not brokered.
- `secret_updates` are applied by compare-and-swap inside the dispatch, and the response
  carries only `output`. A backend's own structured error keeps its code, message, `retryable`
  and `detail`, unless its code is one the listener answers before dispatch
  (`plugin_broker_busy`, `plugin_broker_invalid_request`, `plugin_broker_request_too_large`):
  that becomes `plugin_broker_call_failed`, non-retryable. The client reads those three codes
  as "no broker audit row" and audits them itself, so a dispatched call must never answer
  with one. Host refusals map to `plugin_broker_refused`, schema failures to
  `plugin_broker_invalid_input`, and any other failure to `plugin_broker_call_failed`, all
  non-retryable.
- The worker watches the connection while dispatch runs. A disconnect or broker shutdown
  cancels that call. Exec supervision kills the process group from its wait loop; MCP
  checks cancellation during handshake, reply reads and nonblocking writes, retires the
  session and kills its process group. A caller waiting for another call's session lock
  can cancel without interrupting that other call. The next call can start a fresh session.
- Teardown joins the workers before releasing the invocation's pool. Idle MCP sessions
  are killed and reaped when the pool drops; no reference is retained in the host runtime's
  ordinary MCP backend. A response already received still applies its secret rotation
  before the broker tries to deliver it to the client.
- `crates/orbit-cli/tests/tool/plugin_broker_sandbox.rs` exercises both `orbit tool run` and
  MCP `tools/call` from a real Bubblewrap PID namespace against exec and MCP fixture
  backends. It checks the host-worker parent PID, shared session and host-owned task/run
  identity despite spoofed environment variables, then verifies teardown. It reports a
  skip where Bubblewrap cannot create a namespace. The existing engine sandbox harness
  separately covers provider exit, timeout and broker-start failure.
- A claimed worker's owner call
  (`crates/orbit-core/src/adapter/command/dispatch/claimed/owner.rs`) passes the same `cwd`,
  allowlist or deny-policy and agent-facing checks, then derives its scope from the runtime's
  worker binding and the run record, applies the call's scope and field checks, and
  routes through the runtime's owner coordinator, the route the step runner itself uses for the
  claim. Its own refusals carry `claimed_owner_bridge_refused`. A `review-*` artifact call
  outside the recovery and findings routes below goes on to `dispatch/claimed/review.rs`,
  which checks the reviewer activity and the review ledger's attempt before the claimed task.
  Its scope refusals carry `claimed_review_bridge_refused` and, for an attempt that is no longer running or a manifest
  for another attempt, `review_attempt_stale` or `review_manifest_stale`. A final recovery's
  `review-*` read and every claimed worker's delivery view of its claimed task go to `dispatch/claimed/recovery.rs`
  instead, which derives the leaf's liveness and its final-recovery window from the follower's
  admission and run state (`live_claimed_leaf` and `claimed_leaf_in_final_recovery` in
  `application/job/claimed.rs`) and projects the leaf's delivery locally. Any other activity's
  read of `review-evidence-findings.json` goes to `dispatch/claimed/findings.rs`, which binds it
  to the live leaf's kept candidate from its admission receipt. The nested `orbit`
  sends an artifact as base64 so a full 1 MiB artifact fits the request frame. The broker writes
  the one audit row (brokered, peer PID, the run's task and activity); the owner's row names the
  follower as caller over `ssh-mcp`. On the owner, a claimed worker's `orbit.task.add` is taken
  only while its claim is active and only `spawned_from` the claimed task, plus, for a claimed
  review or QA task that files regression findings (the tags in the `regression_from` rule in §3),
  `regression_from` a task in the owner's workspace.
- `crates/orbit-cli/tests/tool/claimed_review_bridge_sandbox.rs` drives a reviewer inside the
  real agent sandbox (Bubblewrap on Linux, `sandbox-exec` on macOS) through both the CLI and
  MCP against a real owner home reached by an `ssh` stand-in that needs `~/.ssh/known_hosts`,
  with the claim from a real probe, pull and bind. It checks that direct SSH fails inside the
  sandbox, that the manifest and report cross with exact bytes, that a lost answer is retried,
  and that stale, forged, cross-task and out-of-workspace requests, another activity and a
  stopped broker are refused. It skips where the platform sandbox cannot start.
  `dispatch/claimed/tests/review.rs` and `dispatch/claimed/tests/owner/broker.rs` cover the broker's
  scope and refusals, for the review artifacts and every other owner call, over the real socket
  on any Unix host, and that a masked sandbox never falls back to SSH.
  `dispatch/claimed/tests/recovery.rs` drives a final recovery on a leaf admitted, created, bound
  and launched through its durable pull admission: its gate-evidence reads and its delivery view
  succeed, and a write, another task or workspace, another run, a decided recovery, an ended
  run, a settling claim, an unnamed or respelled `review-*` path and another run's delivery stay
  refused without reaching the owner.
  `dispatch/claimed/tests/findings.rs` reads findings longer than the owner comment's budget
  from the same fixture's implementer, and checks that the gate's other artifacts, a write, a
  respelling, another task, a final recovery, a claim without a kept candidate, another run, a
  settling claim and findings on another run or commit or not written by Orbit stay refused.
- `crates/orbit-cli/tests/tool/github_broker_sandbox.rs` compiles the agent sandbox the way a
  launch does (credential and plugin masks, the host's execution-env policy) around a
  stand-in `gh` that needs the host's config. A direct `gh` fails inside it, `orbit tool run
  github.run.list` returns what the unsandboxed host call returns, the agent sees neither
  `~/.config/gh` nor a GitHub token, and the call leaves exactly one row, the broker's. It
  skips where Bubblewrap cannot create a namespace.
- `crates/orbit-core/tests/runtime/brokered_builtin.rs` checks that each host-credentialed read
  opened in another workspace is refused by the run's broker, with or without `workspace` in its
  input, and that reads from the run's own workspace run on the host.
- `crates/orbit-cli/tests/tool/claimed_recovery_launch_sandbox.rs` launches a claimed
  step-recovery provider through the engine's real provider launch, inside the platform agent
  sandbox, with the follower's runtime bound to a claim whose owner is another machine and a
  recording owner route. The host's outer environment names another run's broker. The provider
  must start with this run's own locator, and the built `orbit` it runs from its shell and
  through a `proc.spawn` child must each record owner friction during the claimed task. A
  control launch whose broker did not bind gets no locator and records nothing. The stand-in
  provider replaces a real one, which CI has no credentials for. It skips where the platform
  sandbox cannot start, and a skipped run is not evidence.

## 5. Confinement of a brokered backend

Once the backend moves to the host, the agent's sandbox no longer applies to it by inheritance.
Nothing else may widen: whatever the backend could do when it ran inside the agent sandbox is
still all it can do, with one exception. So the broker compiles the backend's profile from
two inputs:

- **The plugin profile**, exactly as §4.3 of the scope defines it: granted `fs`, `network`,
  `programs`, the unreadable trees, and the re-allow of the plugin's own `{{plugin_state}}`.
- **The calling run's resolved agent profile.**
  - Every plugin write root must also be writable under the agent profile; a root that is not
    is dropped with a diagnostic, the same way §4.1 admission already refuses one.
  - Every agent `denyRead` rule, and the default credential denies, is added to the backend's
    read denies.
  - `{{workspace}}` renders to the run's worktree, the same root the in-sandbox call would have
    had.
  - The backend gets the run's `proc.spawn` allowlist as its restricted caller allowlist.

The single intended widening is `{{plugin_state}}`. The backend can read it and, with an
`fs.write` grant, write it, even though the agent profile masks `state/plugins/`. The secret
store is not widened for anyone: secrets reach the backend only in the call envelope.

On Linux the backend still runs under Landlock with no Bubblewrap wrapper
([policy-sandbox 2_design.md §7.3](../../policy-sandbox/2_design.md#the-plugin-backend-boundary)),
so the write intersection is computed when the ruleset is compiled. On macOS the intersection
is compiled into one SBPL profile. The compiler stays `compile_macos_sandbox_profile`, fed the
intersected roots.

**A brokered backend's own calls go to its host, which is the broker's process.** The broker
serves the agent's nested `orbit`. It does not serve the backend it spawns: that backend's
environment carries no broker address, and its profile grants no Orbit store. A backend
holding `orbit_tools` reaches Orbit over its callback session's host route
([2_design.md](../2_design.md) §4.2, "The host runs a confined backend's calls"), and the
process at the other end is the one that spawned it, here the run's step runner. That
process decides the call under the plugin's session, whose ceiling is already the
intersection with the run's allowlist, runs it and writes its audit row.

**As implemented.** `PluginBackendSpec::brokered_sandbox_profile` takes a `BrokeredCaller`: the
run's worktree, the resolved profile the agent was sandboxed with (including the host cache
write root the host appends), and its `proc.spawn` allowlist.
It returns the plugin profile with these changes:

- A write root or write file is kept only if the caller's `modify` rules allow it, evaluated
  last-match-wins at that path. It is also dropped when an exact or subtree exclusion names a
  path beneath it, or a wildcard exclusion already matches one there. A kernel write grant
  cannot carve such a path out of a writable tree. Each drop is logged. Roots at or beneath
  `{{plugin_state}}` are exempt.
- A read root at or beneath a caller read exclusion or a default credential location is
  dropped. The credential locations join the host read denies. The caller's read exclusions
  are carried as absolute globs.
- A declared program that is not on the caller's allowlist refuses the call, as
  `enforce_programs` does for any restricted caller.
- A plugin profile that runs unsandboxed refuses the call (below).

Landlock carves each read exclusion out beneath every remaining read root and every host
runtime or tool-state grant (`$RUSTUP_HOME`, `$GH_CONFIG_DIR`). The directory that
holds an excluded path stays listable, as in the activity ruleset. An exact or subtree
exclusion holds even for a name created after spawn. A wildcard exclusion (`**/.env`) is held
only at the paths it matches when the ruleset is compiled. The same limit applies to a wildcard
`modify` exclusion inside a kept write root, and both gaps are logged at spawn. The Bubblewrap
agent has the same limit for a name created after spawn.

A write root is not dropped for a read exclusion or a credential read deny. When the root is
at or above one of those paths, Landlock carves it out of the write root's read rights, so the
subtree stays writable and is not readable. A write root or store file inside a read exclusion
or a credential deny is granted write rights only, so a name the agent may modify but not read
stays unreadable to the backend, including one created after spawn. The one write root that
keeps read inside a deny is one beneath a read root the host names there: `{{plugin_state}}`
under `state/plugins`. A wildcard read exclusion has the same spawn-time limit under a write
root as under a read root. [ORB-20350]

The seatbelt profile replays the caller's `modify` rules in their own order, after the
plugin's grants. Each exclusion is replayed as written. Each grant is clipped to the roots the
backend kept, so a root the agent re-allows beneath an exclusion stays writable and nothing
else is re-allowed. `{{plugin_state}}` is re-allowed last. Read exclusions follow the default
credential denies. Without a caller, both lists are empty and the profile is unchanged.

A backend that runs unsandboxed (`backend.sandbox: none`, `unsandboxed` grant) has no
confinement that could carry the agent profile, so a brokered call to it is refused before
spawn with `plugin_broker_refused`, for `exec` and `mcp` backends alike. The `unsandboxed`
grant waives the plugin's own sandbox, not the calling agent's.
`brokered_sandbox_profile` refuses it, and both backends build their brokered profile there.
A non-brokered call, from the operator or a deterministic step such as a clock tick, still
runs such a backend on the host without restrictions. The operator accepted that when
granting `unsandboxed`.

## 6. Denying the trees to the agent sandbox

### 6.1 What is denied

`<global_root>/state/plugins/` and `<global_root>/state/plugin-secrets/`, for reads and writes,
on both platforms. The same mask also hides core's decision-channel store
`<global_root>/state/decision-channels/`, which keeps every channel's token key, the broker's
GitHub run-log cache `<global_root>/state/github-run-logs/`, protected host state
`<global_root>/protected/`, and `clock.env`
([policy-sandbox design](../../policy-sandbox/2_design.md)). Other nested-`orbit` reads under the
global root are unchanged. That includes `plugins/`, `plugins/.grants/` (the loader verifies
witnesses when it builds the tool surface) and `state/plugin-callbacks/`.

### 6.2 Mechanics

- **Linux (Bubblewrap).** The host creates every masked directory if it is missing (mode `0700`)
  and a read-only sentinel directory `<global_root>/state/plugin-broker/masked/` that holds
  one file, `.orbit-brokered`. The Bubblewrap plan then adds `--ro-bind <sentinel> <tree>` for
  each tree. It does this after every policy mount, so no earlier grant can expose the real
  directory. The trees are masked for the agent and every descendant, including
  `proc.spawn` children. Mounts that Bubblewrap creates cannot be undone by a
  process that has no capabilities, and a nested user namespace receives them locked.
- **macOS (`sandbox-exec`).** The agent profile gets `(deny file-read* file-write*
  (subpath <tree>))` for every tree, compiled from their physical paths (the same
  `/private/var` rule the plugin profile uses) after every allow, so the deny is the last
  match.

**As implemented.** The engine host prepares the mask for every OS-sandboxed launch, a sandboxed
`local_shell` step included, and carries it on the resolved sandbox beside, not inside, the
agent's filesystem profile, so the §5 profile intersection is unchanged. Preparation creates
each directory component without following links and refuses a link, a non-directory or a
directory another user owns; the sentinel file is created once, never through a link. A host
that cannot prepare the mask refuses the launch. On Linux the sentinel mounts follow the
stable toolchain aliases too, and the audited argv is the same plan. The plan refuses to start
when a tree is reachable through a second path: one of its own alias binds (a tree under the
managed worktree would reappear under `/tmp/orbit-workspace`), or another host mount of the
tree's filesystem listed in `/proc/self/mountinfo` whose path is confirmed by device and inode.
It refuses as well when something mounted beneath a tree is reachable through a path outside it.
Sandbox `off` and a bare fallback carry no mask.

### 6.3 Nested `orbit` behaviour inside a masked sandbox

A broker-capable host masks every agent it sandboxes, and it launches a sandboxed provider only
when that run's broker actually bound (§7), exporting its address as `ORBIT_PLUGIN_BROKER`. A
broker that stops serving mid-run costs the run its Orbit calls, never the mask. A nested
`orbit` detects that it is in a masked sandbox from
the sentinel on Linux, or from a permission error on the tree on macOS, *before* it spawns
anything:

- With `ORBIT_PLUGIN_BROKER` set, plugin tool calls go to the broker. A plain command
  refuses to change state there: an agent changes Orbit records through `orbit tool run`
  or MCP (see "Plain commands beside a broker" below).
- Without it (the agent unset it, or a wrapper removed it), plugin tool calls are refused with
  `plugin_broker_unavailable`. The nested `orbit` never falls back to in-process execution:
  the mask hides the backend's state, and the secret store reads as empty. The
  `github.*` reads (§3) are refused the same way, as `capability_denied` naming the masked
  `~/.config/gh` and the missing broker, instead of running `gh` into its login prompt. A
  claimed worker's owner call with a remote owner fails as `owner_route_unavailable` naming
  the missing broker, and any other owner coordination call is refused as
  `claimed_owner_bridge_refused`, instead of attempting SSH.
- The secret store never treats a sentinel directory or a permission error as "no secrets
  set". Today `PluginSecretStore::read` maps only `NotFound` to an empty file. The masked
  directory must refuse, not read as an empty directory, because an empty `context.secrets`
  would send a backend into its "not configured" path.
- Operator commands that read the trees (`orbit plugin secret list`, `plugin show` secret
  state, `plugin doctor` state and secret checks, `plugin remove --purge-state`) report
  "not visible from an agent sandbox" and change nothing. These were never agent tasks:
  lifecycle verbs already need writes to `plugins/`, which the agent profile does not grant.
  As implemented, `plugin secret set` and `rm` refuse the same way (`set` before it prompts),
  and so does an ordinary `plugin remove`, because it deletes the plugin's secrets; only
  `--record-only` proceeds. `plugin show` adds a "State and secrets: not visible" line and
  `state_and_secrets_visible: false` in JSON. `plugin doctor` reports one informational row in
  place of its unset-secret checks.

**Plain commands beside a broker.** With `ORBIT_PLUGIN_BROKER` set, the CLI checks each
command before it resolves a workspace, pins a generation or opens a store. Each command leaf
declares what it may do there, and a leaf that declares nothing is refused:

- Reads run: list, show and status verbs, `gc` and `task recheck-blocked` without `--confirm`,
  `doctor` without a repair or compaction flag, `migrate` without `--confirm`, `plugin sync
  --dry-run` and the other plugin reads, `config` reads, `audit` list, show and stats, and
  help and version output.
  `run show`, `history`, `logs`, `events` and `settlements` run as with `--no-reconcile`, so
  they read stored run state and settle nothing.
- `orbit tool run`, its `orbit <ns> <verb>` spelling and `orbit mcp serve` run, because each
  call they make goes through the dispatch that forwards it to the broker.
- A registry-derived verb that writes and whose tool is active on the agent surface, such as
  `orbit task update` or `orbit friction add`, is refused naming the tool call that does the
  same, for example `orbit tool run orbit.friction --input '{"action":"add",…}'`.
  `orbit config set` is refused the same way, naming `orbit tool run orbit.config.set` [ORB-41716].
- A write verb whose tool is inactive on the agent surface (such as `orbit task locks list`,
  which notes that listing releases expired reservations, `orbit auto-task disable` or `orbit
  friction resolve`), and any other state-changing command except `orbit config set`, is
  refused saying no tool call does the same, so the operator runs it outside the run. The
  refusal spells nested commands as typed (for example `orbit task locks list`). Such a
  command still runs when `--root` or `ORBIT_ROOT` names an Orbit root that shares no
  directory with the run's roots: the host-global root, `~/.orbit`, and the workspace roots
  the checkout resolves to without an explicit root. Paths are compared resolved. A refused
  command whose explicit root shares one names both paths.
- A command that changes this host's installation (`init`, `workspace init`, `sync` and
  `rebind`, `host` changes, `clock` changes, routine `pause`, `resume`, `init` and
  `breaker`, `update`, `web`, `mcp init`, `remove` and `listen`, `skill link` and `unlink`,
  browser-kit changes) is refused whatever root it names.

The refusal is `policy_denied` and exits 1; it is reported to the host best effort (§4.3) and
writes no row of its own. This check steers a command to the route that works; what a confined
process may write is set by its sandbox profile, not by this check.

**Stores beside a broker.** Every command that is not refused opens its stores write-free:
the run's host owns them. Orbit decides this from the broker address in its own environment;
nothing falls back to a writable open, and an unreadable store is an error, never an empty
answer. Opening skips initialization, store and layout migration, the workspace catalog
refresh and the generation takeover; it joins the host's generation without recording itself.
The one exception is a command aimed at a root proven apart from the run's, above, which runs
as it would outside the run. `orbit mcp serve` beside a broker opens a fresh write-free view
for each call, so a long session reads what the host has committed since. The host keeps the
stores it serves open for the whole run: the host store and the task registry
open with its runtime, and the lexical index opens when the broker starts. SQLite keeps a WAL
database's wal-index beside it while a connection is open, so a caller that cannot create one
still reads the host's later commits, without a checkpoint.

### 6.4 Honest limits

- The mask works on paths. If the global root is also reachable through a second mount of
  the same filesystem, or through a bind mount outside the global root, that second path is
  not masked. The Linux implementation compares the device and inode of both trees against
  every other mount the plan exposes and refuses to start the agent with the mask incomplete;
  macOS matches `subpath` on the physical path.
- On macOS the guarantee also depends on the agent profile not granting another process's task
  port. The broker and the backend are not the agent's descendants, but they do run as the same
  user. A test that a process inside the agent profile cannot read the broker's or the
  backend's memory is still owed; the mask slice did not add one.
- An agent can still use a plugin however its allowlist lets it: post with the account, for
  example. Taking a credential and using a tool are separated. Tool authorization is not
  tightened here.
- `state/plugin-callbacks/` stays readable to agents, and that is not incidental. A nested
  `orbit` that cannot list it concludes it is inside a plugin sandbox and refuses itself
  (2_design.md §4.2, "A confined child with no credential is refused"). Code reading suggests
  that an agent could open a live callback record and present it on descriptor 3 as a
  backend's credential. That has not been tested. It is a separate question from state and
  secret confidentiality, and this design does not change it.

## 7. When the broker is unavailable

| Situation | Behaviour |
|---|---|
| The host cannot prepare the mask (a tree is a link or foreign-owned, or reachable through a second mount) | The agent is not started. The step fails permanently, naming the path. |
| The host cannot create the directory or bind the socket (path too long, `EACCES`, disk full) | The agent is not started. The step fails, naming the cause, and may be retried. The sandbox grants no Orbit store, so a provider without its broker could change no Orbit record. |
| The run has no worktree to confine a brokered backend to | The agent is not started. The step fails permanently. |
| The executor runs unsandboxed (`sandbox: off`, bare fallback) | No mask and no broker. Plugin calls run in-process as they do today; the §1 non-goal covers this. |
| The socket is gone or refuses the connection mid-run (step runner crashed or is shutting down) | `plugin_broker_unavailable`, `retryable: false`, for plugin and ordinary built-in calls alike; the nested `orbit` audits the failure and never runs the call itself. The agent is being torn down anyway (`--die-with-parent`). |
| The broker is at its concurrency limit | `plugin_broker_busy`, `retryable: true`. |
| Peer authentication fails | The connection is closed with no reply. The client reports `plugin_broker_unavailable` and the host logs the refusal. |
| The client disconnects mid-call | The backend's process group is killed. A reported rotation is still applied. |
| A claimed reviewer's artifact call arrives after its reviewer finished, or outside the reviewer activity | `plugin_broker_refused` with `review_attempt_stale` or `claimed_review_bridge_refused`; nothing reaches the owner. The reviewer reports `incomplete`, and the next run admits a fresh attempt. |
| A claimed worker's ordinary owner call writes to another task, names an unsupported relation or field, or reads a task outside the claimed workspace | `plugin_broker_refused` with `claimed_owner_bridge_refused`; nothing reaches the owner, except the read whose not-found tells the broker the task is outside the claimed workspace. A `regression_from` relation reaches the owner, which refuses it with `PolicyDenied` unless the claimed task is a finding-filing review or QA task (the `regression_from` rule in §3) and the target is a task in its workspace. |
| A claimed worker remotely reads another task's `review-*` artifact | `plugin_broker_refused` with `claimed_owner_bridge_refused` before any activity-dependent scope in §3; nothing reaches the owner. The claimed-task check runs first for every activity, so an ordinary `agent_implement` read of another task's `review-report.json` or `review-manifest.json` never reaches the reviewer activity check. Same-task reads keep the §3 scopes: an ordinary `agent_implement` read of its own task's `review-report.json` or `review-manifest.json` fails the reviewer activity check with `claimed_review_bridge_refused`, while an admitted reviewer, a live final recovery and the findings-read route serve their own named artifacts. |
| A claimed final recovery writes a `review-*` artifact, reads one outside the gate's named evidence, or reads after its recovery decided or its claim began settling; or any claimed worker asks for another run's delivery of its claimed task | `plugin_broker_refused` with `review_write_refused`, `review_read_refused`, `final_recovery_stale`, `claim_not_live` or `delivery_run_refused`; nothing reaches the owner. The final-recovery prompt treats a refused read as a gap in its evidence, not a reason to stop. |
| A claimed worker's owner call cannot reach the broker | `owner_route_unavailable`, `retryable: false`, naming this run's coordinator as stopped (or `ORBIT_PLUGIN_BROKER` as unset). The agent ends its step on that code and must not route around the sandbox. The run skips step and final recovery, and a pull drain preserves release evidence, the owner holds the task for an operator decision, and the drain suppresses its host for the window. |
| The host is an older Orbit that starts no broker | It applies no mask either, so nested calls keep today's in-process path. Rollout order (§8) keeps this pairing. |

A call the broker accepts but cannot run is answered with the codes in §4.4 ("As
implemented"): `plugin_broker_invalid_request`, `plugin_broker_refused`,
`plugin_broker_invalid_input` or `plugin_broker_call_failed`, none retryable, or with the
backend's own structured error.

Every refusal reaches the agent as an ordinary structured plugin error (2_design.md §4.2), and
`orbit tool run` exits non-zero with the JSON on stderr, as it does for any other plugin error.

## 8. Rollout and follow-up tasks

[ORB-13038] authored this design. The four implementation steps below have shipped;
[ORB-13238] was archived in favour of the three completed forwarding slices.
The mask landed last, after every call it would break had a broker to go to:

1. **Broker server and peer authentication.** The per-run listener in the CLI step runner, the
   wire protocol, Linux PID-namespace and macOS ancestry authentication, limits, teardown, and
   `ORBIT_PLUGIN_BROKER` export. It serves nothing until the client exists. Landed; see §4.2
   "As implemented". [ORB-13236]
2. **Brokered backend confinement.** Compile the plugin profile against the calling run's
   agent profile (§5) on both platforms, with `{{plugin_state}}` as the only widening. This is a
   pure profile-compilation change, testable without the broker. Landed [ORB-13237].
3. **Nested client forwarding.** `orbit tool run`, the `orbit <ns> <verb>` group and
   `orbit mcp serve` forward plugin calls when `ORBIT_PLUGIN_BROKER` is set. The broker runs
   them through the audited dispatch with the authoritative run context and the §5 profile.
   This slice also adds `brokered` audit fields and the §7 error codes, and updates
   2_design.md §4.2 "Call identity". The archived umbrella [ORB-13238] was replaced
   by three landed slices:
   - 3a. Broker-side execution: the audited dispatch, run-record authority, the `brokered`
     audit fields and the broker's error codes. Landed; see §4.4 "As implemented". [ORB-13358] delivered this slice.
   - 3b. [ORB-13359] implemented nested client forwarding for CLI and MCP plugin calls.
   - 3c. Implemented: MCP sessions owned by each dispatched invocation, process-group
     cleanup on disconnect and teardown, and CLI/MCP end-to-end coverage under real
     Bubblewrap in [ORB-13360]. See §4.4 "As implemented". Merge-commit CI is checked by delivery.
4. **Agent sandbox mask.** The §6 mask on Linux and macOS, applied to every sandboxed agent
   whether or not its broker bound, plus the §6.3 nested behaviour: the sentinel, no in-process fallback, the secret
   store refusing a masked directory, and operator commands degrading. This slice also updates
   2_design.md §3 and §4.3 to remove the "agent sandboxes can still read it" gap. Implemented;
   see §6.2 "As implemented". [ORB-13239]

The former explorer sibling-worker route introduced by [ORB-20566] was removed
with `orbit.agent.invoke` in [ORB-20383]. It is no longer a broker consumer.

## Task References

- [ORB-13038] — authored this broker design.
- [ORB-13008] — isolated plugins from each other's `state/plugins/<ns>`; its agent-side deny was
  split out to this design.
- [ORB-13009] — built the host secret store and per-call secret delivery.
- [ORB-13236] — built the broker server and peer authentication.
- [ORB-13237] — intersected brokered backend and calling-agent profiles.
- [ORB-13238] — scoped the forwarding umbrella, then was archived for its decomposition.
- [ORB-13358] — implemented broker-side audited dispatch.
- [ORB-13359] — forwarded nested CLI and MCP plugin calls.
- [ORB-13360] — completed MCP session lifecycle and disconnect cleanup.
- [ORB-13239] — masked plugin state and secrets in sandboxed agent runs.
- [ORB-14017] — brokered host-credentialed `github.*` reads (§3).
- [ORB-14194] — added the claimed-review artifact route (§3).
- [ORB-14260] — brokered claimed-owner calls and added `owner_route_unavailable` (§3, §6.3).
- [ORB-14661] — admitted a claimed leaf's final-recovery evidence reads and leaf delivery view (§3).
- [ORB-18667] — admitted a claimed leaf's reads of findings on its resumed candidate (§3).
- [ORB-14792] — admitted claimed review findings with `regression_from` and retained refused findings (§3).
- [ORB-19270] — widened claimed-worker reads to tasks and ordinary artifacts in the claimed workspace (§3).
- [ORB-20350] — prevented nested Landlock write grants from reopening the
  agent's read exclusions (§6.2).
- [ORB-20566] — moved managed explorer submissions outside the caller's sandbox.
- [ORB-20383] — removed `orbit.agent.invoke` and the explorer route.
- [ORB-25284] — carried the assigned action key on a failed or refused ledgered resident write.
- [ORB-34696] — gave a resident cycle brokered reads of tags, draft flags and required checks.
- [ORB-35584] — brokered live review-attention reads and kept resident due checks on the cached observation.
- [ORB-41716] — documented the refused `orbit config set` tool call name.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
