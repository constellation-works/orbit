---
id: RB-36-distributed-drain-inspection
type: runbook
summary: Inspect every host of a distributed drain before changing it: versions, roles, review crews, validation commands, operating systems, browser kits and the owner holds that keep tasks off a follower.
reader: "an operator about to change the owner or a follower of a distributed drain"
question: "what must match on every host, and why does the owner keep a task off a follower?"
tags: [operations, distributed-drain, multi-host]
paths: ["crates/orbit-core/src/unit/distributed/**"]
related_features: [distributed-drain, host-registry]
related_artifacts: []
last_validated: 2026-11-29
---

# Inspect Hosts Before Changing a Distributed Drain

Use this runbook to check every host of a distributed drain before you change it, and to read why the owner keeps a task off a follower. Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety) first.

## Inspect before mutating

On **every** participating host:

```bash
orbit --version
orbit config get machine.id
orbit workspace show
orbit doctor
```

Confirm:

- binary versions and distributed-drain protocol revisions match;
- each host has a distinct task prefix;
- exactly one checkout of this repository reports role `owner`;
- when before-PR or before-landing review is on at the owner
  (`review.timing` is `before_pr` or `before_landing`), the owner sets a
  reviewer pool, the workspace ships through the PR route, and every follower
  can run that crew. Claims draw from `workflow.purpose_crews.pre_landing_review`,
  or from `workflow.purpose_crews.review` while it is unset, which keeps
  serving the owner's after-landing review tasks either way. When that pool
  is a pool (`["sol", "grok"]`), the owner resolves it to one member each time it offers
  a claim, and that crew is what the claim captures, so every follower must
  be able to run each member it may be offered.

```bash
orbit config get review.timing
orbit config get workflow.purpose_crews.pre_landing_review
orbit config get workflow.purpose_crews.review
orbit config show --all # the Review lines report the timing, the reviewer pool and their sources
```

The owner's `review.timing` is captured on each claim with its review crew,
minutes, `workflow.required_validation_commands` and `review.baseline_commands`; the follower's own
setting does not define review requirements. With `before_pr` captured, each
claimed PR leaf runs the before-PR review between base synchronization and
push: one reviewer with the captured crew fixes what it finds as the
candidate's second commit and comments a summary on the owner's task. A
`reject` or `incomplete` verdict fails the leaf before anything is pushed, and
the owner blocks the task with the findings already on it. An evidence-only
`incomplete`, such as a macOS reviewer owing the Linux CodeQL run, holds
instead. An owner `[[review.host_evidence]]` rule makes that hold
deterministic: the leaf owes the rule's check whatever its reviewer reports. The leaf pushes the held candidate to `orbit-evidence/<branch>` on
`origin` and ends `held`. Its settlement releases the claim with the hold, and
the owner keeps the task `in-progress` under `review_awaiting_evidence`. A
held leaf is not a failure for the breaker, and the task is not pulled again
while held. A Linux owner then fulfils `codeql`-only holds itself
([owner fulfilment](RB-04-codeql-local.md#owner-fulfilment)). Receipt of the
evidence queues the task for a fresh review, which a later pull takes. A
passed verdict
travels in the handoff, and the owner checks the certificate against its own
copy before it accepts, including the captured owner check list. The owner also
verifies exact-run and exact-head validation logs using its own required
commands; a command-list mismatch fails closed. A same-OS log reporting known
red is accepted only after a comparable base run fails every test it names. The
owner's own run is comparable only when the follower was admitted on the same
host OS as this owner. That OS is the validation environment the drain
records, and a different OS is a different validation environment. The base
must also be in the history of the base branch this owner captured at
admission, for both same-OS and cross-OS settlements. An off-branch base
refuses settlement without running a validation command. Settlement gives all
owner base comparisons one ten-minute deadline within the routed call's
fifteen minutes.
A cut or other inconclusive attempted run is retained separately from conclusive
base results; retries reuse its refusal and partial failures never confirm the
report. A later conclusive base result can replace that refusal; a moved base
or different replay selection gets its own check. When that same-OS base run
contradicts the report (passes the reported tests or fails without one), the
owner releases the claim with a `known_red_contradicted` reason and the
follower closes its settlement obsolete; no revoke is needed. When the follower
was admitted on a different OS, after checking that same base-branch
membership the owner does not read a cached result or
start a base run for the report, and it does not release the claim as
`known_red_contradicted` or return the task to the backlog. It accepts the
follower's base evidence for that OS, records the known-red tests, and accepts
the handoff. The pull request the leaf opened stays that delivery for review
and landing, rather than sitting open while a later attempt starts without it.
A follower that cannot resolve
or run the captured crew stops pulling with `before_pr_reviewer_unavailable`
rather than claiming work it cannot review. A local-only ship workspace with
before-PR review on is refused (`before_pr_unsupported`).

With the owner's `review.timing` at `before_landing` instead, the follower's
own value is still ignored. A claimed PR leaf then pushes and opens its
PR first and runs the same contract on the published head after `pr_open`,
while hosted CI runs. A reviewer fix is revalidated on the leaf and pushed onto
the PR under a lease (`push_lease_lost` if the branch moved to a commit that
is not the merged pull request). When the pull request was merged at that
published head, including a squash, and the repair is still local, the push
fails as `review_repair_after_merge` instead, whether or not the head branch
survives on origin: the repair commits are pushed to
`refs/heads/orbit-evidence/<branch>`
(or the durable candidate ref if that push fails) and the task is blocked
with the commands to land them as a follow-up pull request. The handoff
carries before-landing evidence for the settled head, and the owner refuses a
handoff without it, with before-PR evidence instead, or for any other head, so
an unreviewed head never reaches `review` or a merge. A leaf whose review does
not approve fails with its PR open and unmerged. An evidence-only `incomplete`
holds as before PR, and its release also names the open PR
(`held_pull_request`): the owner keeps it with the held candidate, and the run
that resumes that candidate after the evidence arrives publishes on its own
branch, then its `pr_open` closes the earlier PR as superseded. The claim's ship contract carries the field, so owner and
followers need matching builds. Readiness, refusals and the reviewer-crew
requirement are the same as for before-PR review, with the reason codes
unchanged.
After-landing review (the `delivery-code-review` auto-task) never affects
admission: the owner reviews landed deliveries whatever host implemented them.

A follower's landed PR reaches the owner's review batch under the claimed
task's id, which the owner reads from the handoff it accepted.

Match toolchains and required validation commands the same way you would for
a second owner-local executor. Crews may differ: a follower only receives
tasks whose crew it can run. A follower runs a pulled task on the crew the
owner's task names, and uses its own `workflow.default_crew` only when the
task names no crew. Each drain declares the crews its host can run (see step
8), and the owner skips a task whose crew is not among them, leaving it in
the backlog for the owner or another follower. Use the same crew names on
both sides: crews are matched by name.

Hosts may run different operating systems. A task tagged `os:linux`,
`os:macos` or `os:windows` runs only on a host of a named OS (several tags mean
any one of them; no tag means any host). Each pull request declares the
follower's OS, and the owner admits a tagged task only to a follower whose OS
it names; the owner's own drain applies the same rule to itself. A task no
current host can run stays in the backlog, never claimed, with the wait named
(`waits for a macos host (os:macos)`) in the owner's readiness, `orbit run
show`, the Drain card, and the follower's idle receipt (`os_unavailable`). So
an `os:macos` repair filed on a Linux owner waits for a macOS follower instead
of blocking the owner's worker. The owner's readiness (`tasks[].host_fleet`)
and the `orbit run show` waiting line of its local drain also name each
registered host of that OS and whether it is pulling, meaning it holds a claim
in this workspace from the last seven days (`registered macos host(s): mac-mini
pulling (claimed here within 7 days)`), or say `no registered host runs macos`.
A readable claim store with no recent claim reports that host as `not pulling
(no claim here within 7 days)`. If claim inspection fails, the fleet note lists
the registered hosts with `claim records unreadable`; it cannot determine
whether those hosts have pulled recently. Unreadable evidence also leaves only
the owner's own OS serving creation-time crew draws.
Workspace readiness scopes an owner's OS refusal with `host_scope: "local"`
and `host_os_wait`. The executor census, recorded on each follower pull, supplies
separate `executor_evidence`: OS, crew, browser-kit and label compatibility,
report time and drain run. When a compatible report is recent, held selectors
take precedence as `context_lock_conflict`, with holder task/run IDs and both
selector sides. Without a held footprint it reports `follower_admission_pending`,
never global eligibility. Local admission still rejects the OS mismatch.
Registration and seven-day claim history alone cannot select this precedence.

A report expires after 600 seconds without a new pull. It is an observation,
not a live heartbeat: a remote stop may remain unknown until that expiry, and
capacity, protocol and final admission are not verified by the census. A locally
visible stopped run overrides a recent report. Missing, stale, ineligible or
unreadable evidence retains the host wait and explains the uncertainty. The
Tasks row and detail share this answer. Task/lock change notices and executor
capability/freshness changes invalidate it automatically; executor changes are
scanned at least every 15 seconds, with polling as a fallback.

A task whose dependency is still open also shows that OS wait in readiness
(`tasks[].host_os_wait`), after its dependency. Retag with `orbit.task.update` to reroute a
backlog task; running or claimed work is not moved.

A task tagged `ui` needs a host whose headless browser kit is verified
(`orbit config browser-kit status`). Each pull request declares whether the
follower's kit is verified (`browser_kit`, read for every request), and the
owner hands a `ui` task only to a follower that declares one; the owner's own
drain checks its own kit. The task otherwise stays in the backlog as
`browser_kit_missing`, with a wait that names `orbit config browser-kit install`, in
the owner's readiness, `orbit run show`, the Drain card and the follower's idle
receipt (`browser_kit_unavailable`). It combines with `os:` tags: a host must
satisfy both. Owner and followers must
deploy the same protocol revision (currently 10, as defined by
`DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA`; OS matching arrived in revision 4). Empty
`workflow.required_validation_commands` means no required check, as on an
owner's own delivery: a claimed leaf runs nothing and records that, and the
owner accepts its handoff without validation logs. Every other handoff check
(footprint, protected paths, candidate and base integrity) still applies.
`orbit doctor` reports the empty list, and `orbit run auto` notes it.

Within a dispatch band, the owner orders each admission against its live
executor census: every follower that pulled in the last ten minutes or still
holds a claim, plus the owner while its local drain runs. Work only the
requesting executor can run leads, ahead of priority: its `os:` tags or its
crew's executor `host_os`, its crew, or a `ui` tag only that host's browser
kit serves. Among the rest, work fewer live executors can run comes first
within a priority. A Mac that alone runs the `opus` crew therefore takes an
opus task before a higher-priority task the Linux hosts can take. Critical and
corrective work still leads, and the owner's local drain orders the same way.
This reach is fixed at the band. A pull receipt's `affinity` names
the admitted task's class and the census it was ordered against.

The latest applied task-pilot disposition `host_operational` identifies work
that requires an operator-side action no managed lane can perform. Human
approval to backlog does not clear that finding: local drain and ship
selection report `host_operational_handoff`, workflow admission refuses it,
and owner pull admission defers it without a claim. The pilot's audit and
`host_operational_held` history event retain the disposition and its evidence.
Admission backfills older receipts once. The hold is scoped to the assessed
material; status, priority and unrelated comments do not clear it. Older
receipts without a snapshot hold conservatively until admission or a trusted
operator decision records one; a generic update event cannot prove a re-scope.

An operator can release the hold through the trusted human task-update path
with `task-pilot-admission: evaluated`, `clear`, or `approve-anyway` as the
comment's first line and evidence below it (`evaluated` must reference a
non-empty attached evaluation artifact). This records a `host_operational_resolved`
history event that carries the decision as a typed field. Admission reads only
that field: the same header in any other comment, an agent's included, decides
nothing. A newer assessment supersedes the decision; a `selectors` or
`verified_no_diff` assessment without another hold admits as before.
`no-diff-expected` does not exempt host-operational work, even if an auto-task
lane grants relevant tools. An operator decision releases admission only; task
prose never grants tools.

The same trusted path releases a `pilot_duplicate`, `pilot_already_landed` or
`pilot_footprint_unresolved` hold with `clear` or `approve-anyway`, recorded as
a typed decision on a `pilot_admission_decided` history event. Only typed decisions count: an
operator comment carrying that header alone, or a
`[drain-approval-held:<classification>]` marker in a pilot's history note,
decides nothing, including text an older binary wrote before typed decisions.
A task whose only record of such a decision is that older text reads as
undecided and may be held again; re-record the decision through the trusted
path. A leftover typed-decisions boundary file (`.since`) beside the task registry is no
longer read or written and can stay.

An `--approve-proposed` drain and the CI sweep share the pilot promotion
rule. Each `blocked_by`, `adr_conflicts`, `contract_conflicts`,
`start_prerequisites`, or deterministic `validation_tool_warnings` finding holds
promotion. `start_prerequisites` entries retain evidence of explicit unresolved
start conditions and clear on a fresh pilot assessment after authoritative
rescope or satisfaction. These entries and `contract_conflicts` carry no
`holds_promotion` field and cannot opt out. A criterion that contradicts
the pinned code or contract is reported there, never as a surface or utility
finding. Surface and utility findings use
`{"text":"finding and evidence","holds_promotion":true}` for a defect or validation
gap that prevents admitting the task as written.
Use `holds_promotion: false` for advisory observations such as adjacent work
outside the task's scope. These remain in the pilot assessment comment returned
by `orbit task show` and in the implementing worker's brief, but do not withhold
promotion, mark the assessment unready, or appear in held findings. An
undecided consequential decision in the description — an ownership or policy
choice left open, or a surface difference a stop rule reaches that the spec
says is omitted and does not resolve — is a holding utility finding. A
resolved choice, a stop-and-report that is the specified handling, and an
ordinary implementation choice do not hold. Existing
plain-string surface and utility warnings continue to hold unless they name only
recorded dependencies or done tasks, as below. Missing severity or
malformed structured findings are rejected rather than silently approved.

Applied task-pilot `blocked_by` findings that name an unfinished task in the
same workspace add a dependency in the assessment's atomic write. Proposed,
backlog, in-progress, blocked and review targets qualify; done, archived,
rejected, missing and other-workspace targets do not. Existing dependencies
are preserved and repeated findings add no duplicate edge. Apply drops a
task's own ID from prerequisite findings before graph validation, recording a
warning in the run's assessment and the task's atomic application history;
other prerequisites and metadata still apply. A self-only finding is removed,
while a mixed finding retains the other IDs and evidence. Dependency cycles
between different tasks still refuse the assessment. Human approval cannot release an unfinished
dependency: readiness reports `unmet_dependency` until the prerequisite is done.

A `blocked_by`, utility or surface finding whose named tasks are all recorded
dependencies of the task (or already `done` in any workspace registered on
this machine, resolved through its registered owner) is not a promotion
warning: the dependency edge already gates admission, so the task promotes to backlog
normally and readiness reports `unmet_dependency` until the prerequisite is
done. It does not appear in `pilot_warnings` or the dashboard's pilot-warning
readouts or warning-triage candidates. Both `dependencies` and `blocked_by`
relations record the same dependency edges. Pilots should report waiting for
another task's delivery only in `blocked_by`, and omit holding findings for
prerequisites already recorded on the task. Utility and surface warnings never
create dependency edges. Prerequisite prose that names no task, a missing
task, or an unfinished task (in this or a registered workspace) that is not a
recorded dependency remains a promotion warning, because no edge enforces
it. When a registered foreign prerequisite later reaches `done`, the typed
warning hold is re-evaluated registry-aware: drain selection releases the
task for a fresh pilot, and the `pilot_warnings`, dashboard and
warning-triage projections clear with it, without an operator edit. The dashboard shows holding
prerequisites in the pilot comment's **Blocked by** list, and
`orbit task update --approve` prints the latest assessment's blocker warnings
to stderr and includes them in JSON `warnings`. A newer clean assessment clears
the warning text; ordinary comments do not.

**Pilot warning holds.** A holding warning finding waits in `proposed` until
an operator decides it. The dashboard's Triage action on a held task runs
`escalation_triage_pipeline` on the owner (the scheduled
`pilot-warning-triage` routine and its `pilot_warnings_held` trigger were
removed [ORB-22844]). It reads the held assessment with a crew from
`workflow.purpose_crews.pilot_warning_triage`, else the hard tier, other than
the one that wrote it, and records either a decision
proposal (two or three options and a recommendation) or the human action that
settles the hold. Each is one system comment headed `pilot_warning_triage`,
quoting the holding findings, plus a `pilot_warning_triaged` history marker
naming the assessment's operation id. Nothing else changes: the lane never
approves, promotes, clears the hold or edits the task, and an agent's
`task-pilot-admission:` comment decides nothing. Inspect before acting:

```bash
orbit tool run orbit.task.block_triage \
  --input '{"action":"candidates","subject":"pilot_warning"}'
orbit task show <task-id>                # latest assessment and the triage comment
```

`candidates` lists the qualifying holds with their findings and pilot run, and
names why each other held task is excluded: `operator_decided` (a trusted
admission decision answers that assessment) or `triaged` (it already has a
marker). To accept a disputed finding after reading the proposal, approve
through the trusted path: `orbit task update <task-id> --approve --note
"<evidence>"`. Otherwise edit the task as the chosen option says; the next
pilot pass writes a new assessment, which is triaged afresh only if it still
holds. A run that ends without a marker for a member records it failed
(`no_triage_marker`) and retries within the routine's budget. A triage marker
is not a drain-approval decision, so it does not make an `--approve-proposed`
drain re-pilot the task.

Task-pilot checks acceptance criteria for native host evidence requirements.
It records each one as a typed finding, committed with the applied assessment
as `native_os_hold`: `required_os` (the one-based criterion and the OS) for an
OS requirement, `required_machine` (the criterion and the owner machine) for
evidence only the owner's own store, services or data can produce. A
requirement stated only in warning prose routes nothing. Apply rejects
a `required_os` entry whose criterion text names no OS or native facility
(mac, macos, darwin, seatbelt, sandbox-exec, linux, bwrap, bubblewrap,
windows, launchd, systemd, keychain, cgroup), unless its evidence cites one
`#[cfg(target_os = "<os>")]` gate at a repository-relative `path:line` that
apply confirms in the pinned source, on an item the criterion names, and the
entry's `os` is that OS. A portable criterion, a gate on an unnamed item, an
`os` that differs from the gate, an unconfirmed path or line, and a
`cfg(unix)` or `cfg(not(windows))` gate that does not determine one OS are
still rejected. The rejection tells the pilot to leave `required_os` empty,
and the repair pilot re-answers. A tag-triggered repository validation is
the other admitted citation: when the workspace guide ties a tag the task
carries to a required CodeQL run (the tag is backtick-quoted after `tagged`;
other words on the line name no trigger) and states only Linux can produce
it, the pilot cites both guide lines and apply confirms them in the pinned source
before admitting `os: linux`; an explicit owner/external-evidence route
for that check, and any mere platform mention, admit no such finding. When every
`required_os` entry names one OS and the task carries no `os:` tag, the pilot's
atomic apply adds that tag, so tag routing sends the task to a host of that OS
and a follower of another OS sees it as `host_os_mismatch`. An `os:` tag the
task already carries is never removed or replaced; a conflicting one is
reported in `utility_warnings`. Platform mentions, cross-compilation, mocked
checks, negative admission tests and measurements any host could repeat do not
require a native host. If evidence is required on every named OS, use separate
host-scoped validation tasks: multiple tags allow any one OS, so the pilot adds
none.

A `required_machine` finding has no tag. The owner refuses a pull claim from
every other machine (`deferred_conflicts`, shown as an `owner_hold` whose
reason begins `Machine requirement:` and names the machine), while its own
local drain may start the task. A pilot may name only the owner (by its
registered machine name or id); a requirement on another machine stays a
`utility_warnings` finding for an operator. A re-scope, a newer assessment without
the finding, or an evidenced operator decision clears it.

This also covers a scan whose brief requires the authoritative owner-workspace
audit and a completed predecessor's cursor artifact or execution summary, even
if its criterion names no host. Preparation supplies `owner_machine`; the pilot
reads the evidence contract alongside the criteria and records the affected
criterion in `required_machine`. Supported tool names are insufficient evidence
of portability: owner listing, search, `task.show` and `task.artifact.get` are
bridged within the claimed workspace, but a follower's audit is a
different host's data. Preserve the selected predecessor and window; an
unreadable cursor is never permission to guess one or begin a new baseline.

The initial pull selection and its transactional candidate recheck both honor
the typed hold, before any claim, leaf or worktree exists. Local backlog
selection, explicit ship selection, drain classification and readiness allow
the owning machine. Routing grants no audit/run capability: those surfaces
retain their operator restrictions. Portable scans whose reads fit the bridge
remain eligible on followers. Independent operator or re-home/re-authoring
holds still apply; a scan title or tag releases none of them.

For a workspace-authored definition such as `tool-failure-patterns`, an operator
can adopt the following evidence contract on the owner after deploying the
updated pilot guidance. This is an adoption procedure, not a bundled asset or
an instruction to change a live definition during a repair task. Coordinate a
window without concurrent definition edits or scheduled admission; use the
registered owner workspace selector, never a replica or linked-worktree path.
The tool's `template` replaces the whole template, so copy the current one
and modify only its description and criteria. Do not send a partial template.

```bash
OWNER_WORKSPACE='<registered owner workspace>'
mkdir -p .orbit/tmp
orbit --workspace "$OWNER_WORKSPACE" auto-task show tool-failure-patterns --json > .orbit/tmp/scan-before.json
python3 - "$OWNER_WORKSPACE" <<'PY'
import json, pathlib, sys
scratch = pathlib.Path('.orbit/tmp')
before = json.loads((scratch / 'scan-before.json').read_text())
template = before['template']
contract = ('Execute on the owning machine using the authoritative owner-workspace '
            'audit and the selected completed predecessor cursor artifact, with '
            'its execution summary as the existing fallback. A follower audit '
            'or guessed cursor/window is not evidence. Preparation must record '
            'required_machine for this owner evidence contract before admission; '
            'routing grants no additional tool scope or operator capability.')
if contract not in template['description']:
    template['description'] += '\n\n## Owner evidence requirement\n\n' + contract + '\n'
if contract not in template['acceptance_criteria']:
    template['acceptance_criteria'].append(contract)
payload = {'action': 'update', 'workspace': sys.argv[1], 'name': before['name'], 'template': template}
(scratch / 'scan-owner-evidence-update.json').write_text(json.dumps(payload, indent=2) + '\n')
PY
# Review the payload against scan-before.json before applying it.
ORBIT_OPERATOR=1 orbit tool run orbit.auto_task --input-file .orbit/tmp/scan-owner-evidence-update.json
orbit --workspace "$OWNER_WORKSPACE" auto-task show tool-failure-patterns --json > .orbit/tmp/scan-after.json
```

Compare the snapshots: only the template description, appended criterion and
update provenance may change. In particular retain all existing criteria,
required tools, tags, crew, status, schedule, dedupe, enabled/effective-enabled
state, settings and cursor. The payload omits every settings field. Re-read and
rebuild it if the definition changes before application. Do not mint, dispatch,
advance a cursor or change existing task lifecycle state as part of adoption.
Have the owner run normal preparation/apply for pending scans before their next
admission, verify the persisted `native_os_hold.machine` names the owner and
that followers report `Machine requirement:`. An already-minted task does not
inherit template edits; assess its existing owner-evidence contract separately.

The shipped `qa-full-sweep` roll-up already carries this kind of contract in
the brief the coordinator copies onto the roll-up task: area-task status and
`qa-progress.json` reads are owner-task-store evidence, so preparation records
`required_machine` for that criterion before admission. Area tasks stay
portable. The coordinator sets the roll-up's dependencies with owner-local
`orbit.task.update` and, when that write is unavailable, returns a
`qa_rollup_dependencies_unwired` blocker instead of treating a comment as the
wiring. Do not re-apply the manual adoption above to the bundled default, and
do not edit a live workspace definition to copy it.

Admission honours an OS finding while the task's `os:` tags do not name the
required OS. A local drain, ship discovery or `orbit run ship` on a host of
another OS leaves the task in `backlog` as `native_os_required`, and the owner
defers a pull from a follower of another OS (`deferred_conflicts`, shown as an
`owner_hold`). Readiness, `orbit run show` and the Drain card name the criterion
and the tag to add. A host or follower of the required OS may still take the
task, and a task whose own `os:` tags exclude a host keeps `host_os_mismatch`.
The wait clears when the tag is added, the acceptance criteria are re-scoped, a
newer assessment carries no finding, or an operator records an evidenced
`task-pilot-admission: clear` or `approve-anyway` decision through
`orbit.task.update` (history event `native_os_requirement_resolved`, carrying
the typed decision).

A trusted native-host decision remains valid across later pilot passes with the
same acceptance-criteria digest, OS requirement set and machine requirement;
requirement order does not matter. A pass with changed criteria or requirements
supersedes it. Operator-validation and host-operational decisions still apply
only to the assessment they answered; a new assessment supersedes them.

Per-host compiler capacity is independent. Keep the shared build-budget
defaults (two heavy slots, four Cargo jobs) unless you deliberately raise them;
see [build-budget.md](./RB-02-build-budget.md).
