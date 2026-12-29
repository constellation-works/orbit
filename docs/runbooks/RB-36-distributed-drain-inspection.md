---
id: RB-36-distributed-drain-inspection
type: runbook
summary: "Inspect every host of a distributed drain before changing it: versions, roles, review crews, validation commands, operating systems, browser kits and the owner holds that keep tasks off a follower."
reader: "an operator about to change the owner or a follower of a distributed drain"
question: "what must match on every host, and why does the owner keep a task off a follower?"
tags: [operations, distributed-drain, multi-host]
paths: ["crates/orbit-core/src/unit/distributed/**"]
related_features: [distributed-drain, host-registry]
related_artifacts: []
last_validated: 2026-11-29
created_date: 2026-12-10
---

# Inspect Hosts Before Changing a Distributed Drain

Read [Prerequisites and safety](./RB-07-distributed-drain.md#prerequisites-and-safety), then check every host before changing the owner or any follower. Hosts must match Orbit version, protocol revision, review crew, toolchains and validation commands; each keeps a distinct task prefix, exactly one checkout reports role `owner`, and the owner holds tasks off a follower when OS tags, browser kits, crew capability or pilot findings do not match.

```bash
orbit --version
orbit config get machine.id
orbit workspace show
orbit doctor
```

**On this page**

- [Confirm versions, roles and review crews on every host](#confirm-versions-roles-and-review-crews-on-every-host)
- [Check review timing and settlement rules](#check-review-timing-and-settlement-rules)
- [Match toolchains, crews, validation commands and build budgets](#match-toolchains-crews-validation-commands-and-build-budgets)
- [See why the owner keeps a task off a follower](#see-why-the-owner-keeps-a-task-off-a-follower)
- [Understand task-pilot holds on the owner](#understand-task-pilot-holds-on-the-owner)
- [Adopt the owner-evidence contract on a workspace scan](#adopt-the-owner-evidence-contract-on-a-workspace-scan)

<a id="inspect-before-mutating"></a>

## Confirm versions, roles and review crews on every host

In a distributed drain, one **owner** host holds the task store and lands changes, while **follower** hosts (**replicas**) take task **claims** and run single-task **leaves**. Confirm these four conditions from the host commands above:

- binary versions and distributed-drain protocol revisions match;
- each host has a distinct task prefix;
- exactly one checkout of this repository reports role `owner`;
- when before-PR or before-landing review is on at the owner, the owner sets a reviewer pool, ships through the PR route, and every follower can run that crew.

A **crew** is a named provider and model, and a **pool** is a weighted list of crews ([Crews and crew selection](../config/06-crews.md)). Review timing uses `review.timing` (`before_pr`, which is deprecated, or `before_landing`).

Claims draw reviewers from `workflow.purpose_crews.pre_landing_review`, or from `workflow.purpose_crews.review` while unset, which keeps serving after-landing review tasks either way. When that pool is a list (`["sol", "grok"]`), the owner resolves one member per claim offer, so every follower must run each member.

Run these commands on each host to inspect review timing and pools:

```bash
orbit config get review.timing
orbit config get workflow.purpose_crews.pre_landing_review
orbit config get workflow.purpose_crews.review
orbit config show --all # the Review lines report the timing, the reviewer pool and their sources
```

## Check review timing and settlement rules

The owner's `review.timing` is captured on each claim with its review crew, minutes, `workflow.required_validation_commands` and `review.baseline_commands`. The follower's own setting does not define review requirements.

After-landing review (the `delivery-code-review` auto-task) never affects admission: the owner reviews landed deliveries whatever host implemented them. A follower's landed PR reaches the owner's review batch under the claimed task's id, read from the accepted handoff.

| Review failure or hold | When it happens | Outcome on owner and follower |
|---|---|---|
| `before_pr_reviewer_unavailable` | Follower cannot resolve or run the captured review crew | Follower stops pulling rather than claiming unreviewable work |
| `before_pr_unsupported` | Local-only ship workspace with before-PR review on | Admission refuses the local route |
| `held` (`review_awaiting_evidence`) | Evidence-only `incomplete` or owner `[[review.host_evidence]]` rule | Leaf pushes to `orbit-evidence/<branch>` on `origin`; task stays `in-progress`, not pulled or counted as breaker failure |
| `held_pull_request` | Evidence-only `incomplete` under `before_landing` | Release names the open PR; after evidence arrives, resumed run pushes a new branch and `pr_open` closes the superseded PR |
| `known_red_contradicted` | Same-OS owner base run contradicts leaf's known-red report | Owner releases claim; follower closes settlement obsolete without a revoke |
| `push_lease_lost` | `before_landing` branch moved to a commit not in the merged PR | Push of reviewer fix fails |
| `review_repair_after_merge` | PR merged at published head while repair is still local | Repair commits push to `refs/heads/orbit-evidence/<branch>` (or durable candidate ref if that fails); task blocks with follow-up PR commands |

### Before-PR review (`review.timing = before_pr`)

With `before_pr` captured, each claimed PR leaf runs review between base synchronization and push. One reviewer with the captured crew fixes findings as the candidate's second commit and comments a summary on the owner's task.

A `reject` or non-evidence `incomplete` verdict fails the leaf before push, and the owner blocks the task with the findings. An evidence-only `incomplete`, such as a macOS reviewer owing the Linux CodeQL run, holds instead.

An owner `[[review.host_evidence]]` rule makes that hold deterministic: the leaf owes the check whatever its reviewer reports. A Linux owner fulfils `codeql`-only holds itself ([owner fulfilment](RB-04-codeql-local.md#owner-fulfilment)), and receipt of the evidence returns the task to the backlog. The next run resumes the kept candidate by one of two routes:

- **Owner-local run.** Candidate resume recognizes the evidence receipt and reports `resumed_held`: the kept candidate is reapplied onto the current base and, when it applies cleanly, the implementer is skipped.
- **Follower claim.** The claim carries a reference to the kept candidate that is never marked held, so a clean replay is `resumed_repaired` with a `continuation` repair. The leaf reapplies the candidate and still runs `implement_bundle` in continuation mode against it, so the implementer can report validation deferrals again. The claim does not carry the earlier deferral record. It never reports `resumed_held`.

Neither route decides whether the reviewer runs. The review gate does, from the committed candidate:

- **Reviewer skipped.** Admission decides `evidence_received`, the `review` step is skipped, and settlement reuses the held certificate. That needs every condition:
  - the task has one evidence hold, and its held certificate is the same attempt, with the same task-meaning digest as the task now;
  - every held requirement was owed by that certificate, and the hold is evidence-only;
  - the certificate has no repair commits;
  - the candidate tree equals the held tree, and the base tree equals the certificate's base tree;
  - the passing evidence has arrived for the held tree.
- **Reviewer runs.** If any condition fails, a fresh `admitted` or `resumed` decision starts the reviewer.

A rebase that changes the base tree never skips the reviewer, because bypass needs both the candidate tree and the base tree to match the held certificate. When the candidate tree also changed but its whole-change patch is unchanged (`git patch-id --stable`), the gate carries the evidence onto the new tree, so the fresh review counts it and the check is not re-run. When the candidate tree is unchanged, no carry is needed: passing evidence still matches directly by candidate tree, even when partial base absorption leaves a reduced patch with a different patch ID. A changed patch re-requests the check only when the candidate tree changed. Carrying evidence and bypassing review are separate decisions.

A passed verdict travels in the handoff, and the owner verifies the certificate against its own copy and captured check list. It also verifies exact-run and exact-head validation logs using its own required commands; a command-list mismatch fails closed.

### Known-red verification during settlement

A same-OS log reporting known red is accepted only after a comparable base run fails every test it names. The owner's run is comparable only when the follower was admitted on the same host OS, which is the validation environment the drain records.

The base must be in the history of the base branch this owner captured at admission for both same-OS and cross-OS settlements. An off-branch base refuses settlement without running a validation command.

Settlement gives all owner base comparisons one ten-minute deadline within the routed call's fifteen minutes. An inconclusive or cut run is kept separately: retries reuse its refusal, partial failures never confirm, a later conclusive run replaces it, and a moved base or replay selection gets its own check.

When a follower was admitted on a different OS, after checking base-branch membership, the owner skips cached reads and base runs. It does not release the claim as `known_red_contradicted` or return the task to the backlog.

Instead, it accepts the follower's base evidence for that OS, records the known-red tests, and accepts the handoff. The pull request the leaf opened stays that delivery for review and landing, rather than sitting open while a later attempt starts without it.

### Before-landing review (`review.timing = before_landing`)

With `before_landing` set on the owner, the follower's own value is still ignored. A claimed PR leaf pushes and opens its PR first, then runs the same review contract on the published head after `pr_open` while hosted CI runs.

A reviewer fix is revalidated on the leaf and pushed onto the PR under a lease. `review_repair_after_merge` triggers when the PR was merged at that head, including a squash, whether or not the head branch survives on origin.

The handoff carries before-landing evidence for the settled head, and the owner refuses a handoff without it, with before-PR evidence, or for another head. A leaf whose review does not approve fails with its PR open and unmerged.

The claim's ship contract carries the `before_landing` review timing, so owner and followers need matching builds. The held PR rides the release settlement instead: `evidence_hold_release` puts `held_pull_request` on the settlement `ClaimEvidence` alongside `evidence_hold`, and the owner keeps it on the held candidate, so the run that resumes that candidate closes it once its own PR is open. Once that evidence arrives, a landing admission of `evidence_received` skips `landing_review` and settlement reuses the held certificate, under the same conditions as `before_pr` (see Before-PR review above): same candidate and base trees, evidence-only hold, no repair commits. Otherwise a fresh `admitted` or `resumed` decision starts the reviewer. The same two resume routes apply: an owner-local run resumes held, and a follower claim runs the implementer in continuation mode. Readiness, refusals and the reviewer-crew requirement match `before_pr`, with the same reason codes.

## Match toolchains, crews, validation commands and build budgets

Match toolchains and required validation commands the same way you would for a second owner-local executor. Empty `workflow.required_validation_commands` means no required check: a claimed leaf runs nothing, and the owner accepts its handoff without validation logs.

Every other handoff check (footprint, protected paths, candidate and base integrity) still applies when validation commands are empty. `orbit doctor` reports the empty list, and `orbit run auto` notes it.

Crews may differ across hosts, and crews are matched by name. A follower runs a pulled task on the task's named crew, using its own `workflow.default_crew` only when the task names none.

Each pull drain declares the crews its host can run ([step 8](./RB-37-follower-drain.md#8-start-the-followers-pull-drain)). The owner skips any task whose crew is missing there, leaving it in the **backlog** (approved tasks waiting to run) for the owner or another follower.

Per-host compiler capacity is independent. Keep the shared build-budget defaults (two heavy slots, four Cargo jobs) unless you deliberately raise them; see [Run Builds Within the Build Budget](./RB-02-build-budget.md).

## See why the owner keeps a task off a follower

When a backlog task is not claimed, inspect **readiness** (the owner's admission snapshot), `orbit run show`, the dashboard's Drain card, or the follower's idle receipt.

| Wait or refusal code | Why the owner holds or skips the task | Where you see it |
|---|---|---|
| `host_os_mismatch` / `os_unavailable` | Task `os:` tag does not match host OS | Readiness, `orbit run show`, Drain card, follower idle receipt |
| `browser_kit_missing` / `browser_kit_unavailable` | Task tagged `ui` needs a verified browser kit | Readiness, `orbit run show`, Drain card, follower idle receipt |
| `context_lock_conflict` | Compatible recent executor exists, and selectors are held | Readiness (`executor_evidence`) with holder IDs and selector sides |
| `follower_admission_pending` | Compatible recent executor exists, with no held footprint | Readiness (`executor_evidence`), never global eligibility |
| `crew_unavailable` | Follower cannot run the task's required crew | Follower idle receipt, readiness |
| `owner_hold` | Owner pilot hold, `required_machine`, or deferred conflict | Readiness, `orbit run show`, `deferred_conflicts` |

### Match operating systems (`os:` tags) and fleet status

Hosts may run different operating systems. A task tagged `os:linux`, `os:macos` or `os:windows` runs only on a host of a named OS (several tags mean any one; no tag means any host).

Each pull request declares the follower's OS, and the owner's own drain applies the same rule. An unmatched task stays in the backlog, never claimed, naming the wait (such as `waits for a macos host (os:macos)`), so an `os:macos` task waits on a Linux owner instead of blocking.

The owner's readiness (`tasks[].host_fleet`) and `orbit run show` report each registered host of that OS using claims in this workspace from the last seven days:

| Fleet note in readiness or `orbit run show` | Meaning |
|---|---|
| `registered macos host(s): mac-mini pulling (claimed here within 7 days)` | Host registered with that OS and claimed here within 7 days |
| `<machine-id> not pulling (no claim here within 7 days)` | Readable claim store shows no claim from that host in 7 days |
| `no registered host runs macos` | No registered host matches the required OS |
| `<machine-id> (claim records unreadable)` | Claim inspection failed; pulling status unknown, and creation-time crew draws use only the owner's OS |

A task whose dependency is still open also shows its OS wait in readiness (`tasks[].host_os_wait`) after its dependency. Retag with `orbit.task.update` to reroute a backlog task; running or claimed work is not moved.

### Read executor census and local host scope

Workspace readiness scopes an owner's OS refusal with `host_scope: "local"` and `host_os_wait`. The **executor census**, recorded on each follower pull, supplies separate `executor_evidence`: OS, crew, browser-kit and label compatibility, report time and drain run.

Local admission still rejects an OS mismatch, and registration plus seven-day claim history alone cannot select `context_lock_conflict` or `follower_admission_pending`. A census report expires after 600 seconds without a new pull.

That report is an observation, not a live heartbeat: a remote stop may remain unknown until expiry, and capacity, protocol and final admission are not verified by the census. A locally visible stopped run overrides a recent report.

Missing, stale, ineligible or unreadable evidence retains the host wait and explains the uncertainty. The Tasks row and detail share this answer, invalidated automatically on task, lock, capability or freshness changes, with executor scans at least every 15 seconds and polling as fallback.

### Check browser kits (`ui` tags) and protocol revision

A task tagged `ui` needs a host whose headless browser kit is verified with `orbit config browser-kit status`. Each pull request declares whether the follower's kit is verified (`browser_kit`, read on every request), and the owner's own drain checks its own kit.

Without a verified kit, the task stays in the backlog as `browser_kit_missing`, with a wait naming `orbit config browser-kit install`, in readiness, `orbit run show`, the Drain card and the follower's idle receipt (`browser_kit_unavailable`). This combines with `os:` tags: a host must satisfy both.

Owner and followers must deploy the same protocol revision (currently 10, as defined by `DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA`; OS matching arrived in revision 4).

### How the owner orders claims within a dispatch band

Within a dispatch band, the owner orders each admission against its live executor census: every follower that pulled in the last ten minutes or still holds a claim, plus the owner while its local drain runs.

Work only the requesting executor can run leads ahead of priority: its `os:` tags, its crew's executor `host_os`, its crew, or a `ui` tag only its browser kit serves. Among the rest, work fewer live executors can run comes first within a priority.

For example, a Mac that alone runs `opus` takes an `opus` task before a higher-priority task that Linux hosts can take. Critical and corrective work still leads, the owner's local drain orders the same way, reach is fixed at `band`, and the pull receipt's `affinity` names the class and census.

## Understand task-pilot holds on the owner

The **task pilot** is the agent run that assesses new tasks before work starts. Its findings can hold a task on the owner even when followers are healthy.

### Operator-only (`host_operational`) and finding holds

The latest applied task-pilot disposition `host_operational` identifies work needing an operator-side action no managed lane can perform. A `sandboxed_git_metadata` or `claimed_decision_route` finding in `utility_warnings` also creates a `host_operational_handoff`, even when the disposition is `selectors`. That warning keeps the hold across plan or `context_files` edits while it remains unresolved. Human approval to backlog does not clear either hold: local drain and ship selection report `host_operational_handoff`, workflow admission refuses it, and owner pull admission defers it.

The pilot's audit and `host_operational_held` history event retain the disposition and evidence, and admission backfills older receipts once. The hold is scoped to the assessed material: status, priority and unrelated comments do not clear it.

Older receipts without a snapshot hold conservatively until admission or a trusted operator decision records one; a generic update event cannot prove a re-scope. A task tagged `no-diff-expected` or `no-diff-needed` carries no pilot hold, `host_operational` included, while `no-pilot` leaves a current `host_operational` hold in place.

An operator releases a `host_operational` hold through the trusted human task-update path with `task-pilot-admission: evaluated`, `clear`, or `approve-anyway` as the comment's first line and evidence below it (`evaluated` must reference a non-empty attached evaluation artifact). This records a typed `host_operational_resolved` history event.

Admission reads only that typed field: the same header in any other comment, an agent's included, decides nothing. A newer assessment supersedes the decision, and a `selectors` or `verified_no_diff` assessment without another hold admits as before.

An operator decision releases admission only; task prose never grants tools. The same trusted path releases `pilot_duplicate`, `pilot_already_landed` or `pilot_footprint_unresolved` holds with `clear` or `approve-anyway`, recorded as a typed decision on a `pilot_admission_decided` history event.

Only typed decisions count: a plain header comment or legacy `[drain-approval-held:<classification>]` marker decides nothing, even when written by an older binary. Re-record such a decision through the trusted path; a leftover `.since` file beside the task registry is no longer read or written and can stay.

### Promotion warnings under `--approve-proposed` and CI sweep

An `--approve-proposed` drain and the CI sweep share the pilot promotion rule across these finding fields:

| Finding field | Supports `holds_promotion`? | Effect on promotion |
|---|---|---|
| `blocked_by` | Yes | Holds unless named tasks are recorded dependencies or `done` in a registered workspace |
| `adr_conflicts` | Yes | Holds promotion when `holds_promotion` is true |
| `contract_conflicts` | No (cannot opt out) | Reports criteria contradicting pinned code or contract; never put these in surface or utility findings |
| `start_prerequisites` | No (cannot opt out) | Retains explicit unresolved start conditions; clears on a fresh assessment after rescope or satisfaction |
| `validation_tool_warnings` | Deterministic hold | Holds promotion when the task fails deterministic validation-tool checks |
| `surface_warnings` / `utility_warnings` | Yes (`true` or `false`) | `{"text":"finding and evidence","holds_promotion":true}` holds; `holds_promotion: false` is advisory |

Surface and utility findings use `{"text":"finding and evidence","holds_promotion":true}` for a defect or validation gap that prevents admitting the task as written. Use `holds_promotion: false` for advisory observations such as adjacent work outside the task's scope.

Advisory findings remain in the pilot assessment comment returned by `orbit task show` and in the implementing worker's brief. They do not withhold promotion, mark the assessment unready, or appear in held findings.

An undecided consequential decision in the description (an open ownership or policy choice, or an unresolved spec-omitted surface difference reached by a stop rule) is a holding utility finding. A resolved choice, specified stop-and-report handling, and ordinary implementation choices do not hold.

Existing plain-string surface and utility warnings hold unless they name only recorded dependencies or done tasks. Missing severity or malformed structured findings are rejected rather than silently approved.

Applied `blocked_by` findings naming an unfinished same-workspace task (`proposed`, `backlog`, `in-progress`, `blocked`, `review`) add a dependency in the atomic write; `done`, `archived`, `rejected`, missing and other-workspace targets do not. Existing dependencies are preserved without duplicate edges.

Before graph validation, apply drops the task's own ID from prerequisite findings with a warning in the assessment and history: a self-only finding is removed, and a mixed finding keeps the other IDs. Cycles between different tasks still refuse the assessment.

Human approval cannot release an unfinished dependency: readiness reports `unmet_dependency` until the prerequisite is `done`. Both `dependencies` and `blocked_by` relations record the same dependency edges.

A `blocked_by`, utility or surface finding whose named tasks are all recorded dependencies or already `done` in any registered workspace (resolved through its registered owner) is not a promotion warning. It promotes normally, shows `unmet_dependency`, and stays out of `pilot_warnings`, dashboard warning readouts and triage candidates.

Pilots should report waiting for another task only in `blocked_by`, omitting holding findings for already-recorded prerequisites; utility and surface warnings never create edges. Prerequisite prose naming no task, a missing task, or an unrecorded unfinished task stays a promotion warning because no edge enforces it.

When a registered foreign prerequisite reaches `done`, the typed hold re-evaluates registry-aware: drain selection releases the task for a fresh pilot, and `pilot_warnings`, dashboard and triage projections clear without an operator edit. The dashboard shows holding prerequisites in **Blocked by**, `orbit task update --approve` prints blocker warnings to stderr and JSON `warnings`, and a newer clean assessment (not ordinary comments) clears the warning text.

### Triage pilot warning holds

A holding warning finding waits in `proposed` until an operator decides it. The dashboard's **Triage** action runs `escalation_triage_pipeline` on the owner (the scheduled `pilot-warning-triage` routine and its `pilot_warnings_held` trigger were removed [ORB-22844]).

It reads the held assessment with an inspection-capable crew from
`workflow.purpose_crews.pilot_warning_triage`. An unset pool, or one with no
inspection-capable member, falls back to the hard tier, or the first higher tier
with one. The crew that wrote the assessment (its pilot run's draw) is passed
over while another inspection-capable crew remains in that pool or tier, so that
alternative displaces the author. The author is drawn only when it is the sole
inspection-capable member of the pool or tier the draw comes from. The triage
then reads its own assessment, which is a valid selection, not a breach of the
rule. The inspection-capable default crew takes the triage only when no pool or
tier offers one, and it does not pass over the author. It writes one concise
system comment headed
`pilot_warning_triage` (a `disposition`, `outcome`, `by`, and `summary:` line
plus a `decision: <id>` line, or a notice that no pilot decision request was
opened because a plugin decision is already open on the task) and a
`pilot_warning_triaged` history marker naming the assessment's operation id.
The comment does not quote the holding findings or restate proposal options
or recommendation: findings stay on the assessment, while proposal options
and recommendation are carried by the `DecisionRequest` when one is opened.

`report` takes a required `reason` for the human action and an optional,
separate `summary`. When pilot triage opens a `DecisionRequest`, it stores the
trimmed, redacted reason in that request's `human_action` field. The request
and comment summary use the supplied, trimmed and redacted summary; when it is
omitted, they use the trimmed, redacted reason as a fallback. If any plugin
decision is already open, triage opens no new pilot `DecisionRequest` for
either action, but still writes the comment and marker. In that branch, the
reason is not saved as a pilot request's `human_action`: a separate summary
leaves the report's action out of the pilot-triage record, while an omitted
summary makes it visible in the comment through the fallback. Both actions
refuse a task that no longer qualifies.

Nothing else changes: the lane never approves, promotes, clears the hold or edits the task, and an agent's `task-pilot-admission:` comment decides nothing. Inspect before acting:

```bash
orbit tool run orbit.task.block_triage \
  --input '{"action":"candidates","subject":"pilot_warning"}'
orbit task show <task-id>                # latest assessment and the triage comment
```

`candidates` lists qualifying holds with their findings and pilot run, and names why others are excluded: `operator_decided` (a trusted admission decision answers that assessment) or `triaged` (it already has a marker).

To accept a disputed finding after reading the proposal, approve through the trusted path: `orbit task update <task-id> --approve --note "<evidence>"`. Otherwise edit the task as the chosen option says; the next pilot writes a fresh assessment, triaged afresh only if it still holds.

A dashboard Triage run is one manual job with no routine member, so a run that ends without a marker records no outcome on the task and nothing retries it automatically; the hold stays unmarked until an operator starts another Triage run. (`no_triage_marker` belongs to the retired routine's member settlement: a stopped member whose assessment still qualifies with the same fingerprint.) A triage marker is not a drain-approval decision, so it does not make an `--approve-proposed` drain re-pilot the task.

### Native OS (`required_os`) and owner-machine (`required_machine`) holds

Task-pilot checks acceptance criteria for native host evidence requirements and commits them as `native_os_hold`: `required_os` (1-based criterion and OS) or `required_machine` (criterion and owner machine). Warning prose alone routes nothing.

Apply rejects a `required_os` entry whose criterion names no OS or native facility (`mac`, `macos`, `darwin`, `seatbelt`, `sandbox-exec`, `linux`, `bwrap`, `bubblewrap`, `windows`, `launchd`, `systemd`, `keychain`, `cgroup`), unless its evidence cites one of two pinned proofs:

- one `#[cfg(target_os = "<os>")]` gate at a repository-relative `path:line` confirmed in pinned source on an item the criterion names, matching `os` (portable criteria, unnamed items, mismatched `os`, unconfirmed paths or lines, and `cfg(unix)` or `cfg(not(windows))` are rejected);
- a tag-triggered repository validation where the workspace guide ties a tag on the task (backtick-quoted after `tagged`; other words name no trigger) to a required CodeQL run that only Linux can produce, citing both guide lines before admitting `os: linux` (an explicit owner/external-evidence route or mere platform mention admits no finding).

Rejected assessments tell the pilot to leave `required_os` empty for the repair pilot to answer. When every `required_os` entry names one OS and the task carries no `os:` tag, atomic apply adds that tag, routing the task there and showing `host_os_mismatch` on other OS followers.

An existing `os:` tag is never removed or replaced; a conflicting tag is reported in `utility_warnings`. Platform mentions, cross-compilation, mocked checks, negative admission tests and repeatable measurements do not require a native host; if evidence is needed on every named OS, use separate host-scoped tasks because multiple tags allow any one OS and the pilot adds none.

Admission honors a `required_os` finding while `os:` tags miss the required OS: local drains, ship discovery and `orbit run ship` on another OS leave it in `backlog` as `native_os_required`, and the owner defers pulls (`deferred_conflicts`, shown as `owner_hold`).

Readiness, `orbit run show` and the Drain card name the criterion and tag to add, while a host of the required OS may still take the task and an excluding `os:` tag keeps `host_os_mismatch`. The wait clears when the tag is added, criteria are re-scoped, a newer clean assessment arrives, or an operator records an evidenced `task-pilot-admission: clear` or `approve-anyway` via `orbit.task.update` (recording `native_os_requirement_resolved`).

A `required_machine` finding adds no tag: the owner refuses pull claims from every other machine (`deferred_conflicts`, shown as an `owner_hold` starting with `Machine requirement:` and naming the machine), while its own local drain may start it. A pilot may name only the owner by registered machine name or id; another machine stays a `utility_warnings` finding for an operator.

A re-scope, a newer clean assessment, or an evidenced operator decision clears `required_machine`. A trusted native-host decision stays valid across later pilot passes with the same acceptance-criteria digest, OS requirement set and machine requirement regardless of order; changed criteria or requirements supersede it, whereas operator-validation and host-operational decisions answer only their assessment.

`required_machine` also covers scans whose brief requires the authoritative owner-workspace audit and a completed predecessor's cursor artifact or execution summary, even if no criterion names a host. Preparation supplies `owner_machine`, and the pilot records the affected criterion in `required_machine`.

Supported tool names do not prove portability: owner listing, search, `task.show` and `task.artifact.get` bridge within the claimed workspace, but a follower's audit is another host's data. Preserve the selected predecessor and window; an unreadable cursor is never permission to guess one or begin a new baseline.

Initial pull selection and its transactional candidate recheck both honor `required_machine` before any claim, leaf or worktree exists, while local backlog selection, explicit ship selection, drain classification and readiness allow the owning machine. Routing grants no audit or run capability, portable scans still run on followers, and independent operator or re-home holds still apply regardless of scan title or tag.

## Adopt the owner-evidence contract on a workspace scan

For a workspace-authored definition such as `tool-failure-patterns`, an operator can adopt the owner-evidence contract on the owner after deploying the updated pilot guidance. This is an adoption procedure, not a bundled asset or an instruction to change a live definition during a repair task.

Before you run the export and build the update payload, follow these rules:

- coordinate a window without concurrent definition edits or scheduled admission;
- use the registered owner workspace selector, never a replica or linked-worktree path;
- copy the full current `template` and modify only its description and criteria, because `template` replaces the whole template.

Review `.orbit/tmp/scan-owner-evidence-update.json` against `.orbit/tmp/scan-before.json` before applying it in the third command below:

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

Compare `scan-before.json` and `scan-after.json`: only the template description, appended criterion and update provenance may change. Retain all existing criteria, required tools, tags, crew, status, schedule, dedupe, enabled/effective-enabled state, settings and cursor (the payload omits every settings field).

Re-read and rebuild the payload if the definition changes before application, and do not mint, dispatch, advance a cursor or change existing task lifecycle state during adoption. Have the owner run normal preparation for pending scans before their next admission, verify `native_os_hold.machine` names the owner, and confirm followers report `Machine requirement:`; an already-minted task does not inherit template edits and must be assessed separately.

The shipped `qa-full-sweep` roll-up already carries this contract in the brief the coordinator copies onto the roll-up task: area-task status and `qa-progress.json` reads are owner-task-store evidence, so preparation records `required_machine` while area tasks stay portable. The coordinator sets dependencies with owner-local `orbit.task.update` and returns `qa_rollup_dependencies_unwired` if unavailable instead of treating a comment as wiring; do not re-apply the manual adoption above to the bundled default or edit a live workspace definition to copy it.
