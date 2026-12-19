---
title: Resident Consensus — Design
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-19
status: Deprecated
feature: resident-consensus
doc_role: design
type: design
summary: "Consensus lists, held calls to the operator, the reader, the quorum panel, the leader lease with terms, dispute and election, blind seats, the code floor, new rights and the build order, all built"
tags: [resident-consensus, resident-orchestrator, standing-residents, human-decision-channel]
related_features: [resident-orchestrator, standing-residents, human-decision-channel, operations-as-data, operator-attention]
related_artifacts: [ORB-32037, ORB-32072, ORB-32073, ORB-32076]
---

# Resident Consensus — Design

This doc proposes how residents check each other: which calls are held, who releases them, and what stays the operator's. It builds on seats ([standing-residents](../../standing-residents/2_design.md)) and on decision requests ([human-decision-channel](../../human-decision-channel/2_design.md)). Slices 1 and 2 of §15 are built. Slice 3 has delivered the `jobs`, `config` and `auto_task` rights. The `auto_task` right covers definition add/update calls, subject to the cycle activity's tool policy; a right alone does not make a denied tool callable. Slice 4 has delivered blind seat views. Slices 5 and 6 add the leader lease and reader for held calls, with shadow on by default. Slice 7 adds the quorum panel and slice 8 disputes and elections, so every slice is built. The evidence behind hiding models, and the questions left open, are in [3_vision.md](./3_vision.md).

## 1. Three layers

Each layer answers one question. Only the middle one is new.

| Layer | Answers | Set by | Status |
|---|---|---|---|
| Rights | Can this resident reach this operation at all? | The operator, per mandate or as default rights | Exists. Gains four rights (§12) |
| Consensus lists | Of what it can reach, what needs a second reader? | The operator, in `[consensus]` | New |
| Requests | Who answered, and what did they check? | Seats, or the operator | Exists as decision requests. Gains two gates |

```
a resident calls an Orbit operation
        │
        ▼
  rights allow it? ──no──▶ refused, as today
        │yes
        ▼
  which list?  ─ no_approval ───────▶ runs, logged
        │      ─ leader_approval ───▶ held: a request to the leader
        │      ─ quorum_approval ───▶ held: a request to the panel
        │      ─ operator_only ─────▶ held: a request to the operator
        ▼
  approved ──▶ the requester repeats the identical call ──▶ runs once, logged
  declined, split or timed out ──▶ the operator's queue, with the verdicts so far
```

**Consensus only ever adds a hold.** It never lets a resident do what its rights do not cover. A mistake in the lists can make residents ask too often. It cannot make one act too far. This is what keeps the recorded decision "Narrowing is free, widening needs the human" ([resident-orchestrator/4_decisions.md](../../resident-orchestrator/4_decisions.md#narrowing-is-free-widening-needs-the-human)) intact.

## 2. Configuration

```toml
[consensus]
quorum = "majority"              # or "all"
leader = ["orbit"]               # optional: seats preferred as leader, in order
shadow = true                    # rollout: peers record a verdict, the operator decides

[consensus.tools]
no_approval     = []
leader_approval = ["orbit.pipeline.invoke job_name=store_gc_pipeline", "config.set key=workflow.base_branch"]
quorum_approval = []
operator_only   = ["orbit.workflow.auto action=start"]

[consensus.decisions]
no_approval     = ["routine"]
leader_approval = ["reversible", "design", "priority"]
quorum_approval = ["breaking", "irreversible", "spend"]
operator_only   = ["authority", "security", "release"]
```

- **An entry under `tools` is a selector:** an operation id, then optional `name=value` pairs matched against the call's named input. `*` matches any value the call sets; a call that does not set the input does not match it. As built, the operations are the governed-operations catalogue (`GOVERNED_OPERATIONS`, `crates/orbit-common/src/governance/authorization/catalog/operation.rs`) plus every builtin tool the operation registry declares, so the writes a resident makes today (`orbit.task.update`, `orbit.friction.add` and the rest), which the governed catalogue does not hold, can be listed too (`crates/orbit-common/src/governance/consensus_policy/catalog.rs`). An input name is one of the tool's declared parameters or aliases. A dashboard setting change is `config.set key=<key>`. A resident's is `orbit.config.set key=<key>`, the tool the `config` right reaches (§12). A selector naming an unknown operation, a read, or an input the operation does not take fails load with the entry, and so does a selector or tag listed twice.
- **An entry under `decisions` is a tag.** The operator defines the tags. The example includes tags for the five risk tiers.
- **Orbit ships a default list for each of its own operations.** A governed operation carries it as its `consensus` field. A registry tool outside that catalogue ships `no_approval`, except `orbit.auto_task.add` and `orbit.auto_task.update`, which ship `leader_approval`. The shipped `store_gc_pipeline` invocation selector is more specific than the `orbit.pipeline.invoke` default and uses `leader_approval`. The floor's whole operations ship `operator_only`. The configuration holds the operator's overrides. `orbit consensus show` prints the effective table and marks each line as a default or an override.
- **Timings are constants, not keys.** Starting values, none measured: a leader request goes to the operator after 1 hour, a quorum request after 2, and an approval is usable for 6 hours or until the requester's shift ends, whichever is first.
- **Only the operator edits `[consensus]`.** A change is on the floor (§11).

## 3. Classifying a call

1. **Reads pass.** Only writes are classified, as in the resident guard today.
2. **Rights first.** A call the mandate's rights do not cover is refused exactly as now, and is never held.
3. **The most specific selector wins.** A selector with more `name=value` pairs beats one with fewer, and at the same count more exact values beat more `*`. Order in the file does not matter. An override with the same selector as a shipped default replaces the default.
4. **A tie goes to the stricter list.** Selectors tie when they have as many pairs and as many exact values.
5. **No match needs leader approval.** With shipped defaults this happens only for an operation a plugin adds.
6. **The floor cannot be configured** (§11).

`orbit consensus explain <operation> [name=value…]` prints the list a call lands in and the selector that decided it, so a rule can be checked before a resident meets it. A read is not classified, as rule 1 says: `explain` reports it with `decided_by` `read` and no list (`list` is `null` in JSON).

**As built (slice 1).** The resident guard classifies each write after its rights check and records the list and the deciding rule on the call's action row (`consensus` in the `resident_action` history entry) and in the log. The checkpoint is classified and logged but writes no action row, as before. A decision answer is classified with its request's `gate`, which core reads from the request, so `orbit.decision.answer gate=…` is a valid selector. Nothing is held: the list changes no outcome.

Selectors name operations and inputs, not command lines, for two reasons. A resident issues no command line: it calls tools with structured input. And one act has many spellings as a command, so a pattern that gates one spelling misses the others.

## 4. Holds and requests

A held call is refused with `consensus_held` and a request id. The cycle goes on with other work, as escalation already does ([resident-orchestrator/2_design.md §8.3](../../resident-orchestrator/2_design.md#83-how-a-resident-escalates)).

The request is a decision request on a new gate, `consensus_call`. It carries:

| Field | Content |
|---|---|
| The call | The operation id and its exact input, with a digest |
| Reason | Why now, in the requester's words |
| Evidence | The record ids the reader should open: tasks, runs, pull requests |
| Undo | How to put it back, or that it cannot be undone. Required |
| Binding | What must still be true when it runs: the authority revision, and for a setting the old value |
| Route | The list it matched, the selector, and the leader's term when it opened |

| State | Meaning | Next |
|---|---|---|
| `open` | Waiting for its reader or its panel | `approved`, `declined`, `to_operator` |
| `approved` | The requester may repeat the identical call | `executed`, `lapsed`, `in_doubt` |
| `declined` | The reader said no, with a reason | `to_operator`, if the requester appeals |
| `to_operator` | In the operator's queue with every verdict so far | The operator answers |
| `executed` | The call ran once under the approval | End |
| `lapsed` | Not used in 6 hours, the requester's shift ended, a binding changed, or a binding's bound workspace can no longer be resolved or read | The seat asks again |
| `in_doubt` | The call started and did not report | The requester reads the state and reports. No retry without a new request |

- **Bound to the exact call.** The guard matches the repeated call's operation and input digest against one approved, unused request from the same mandate. Anything else is a new request.
- **Once.** The run is keyed on the action ledger, which already answers a retried, completed action with its recorded result.
- **A peer answer is never a human answer.** It is recorded with the answering seat and the gate, as `answer_triage` answers are today. The funnel through which an answer counts as the human's ([human-decision-channel/2_design.md §3](../../human-decision-channel/2_design.md#3-delegated-human-authority)) is untouched. `orbit decision reverse` re-opens a peer settlement. An election that closed without a winner and kept its incumbent has no settlement to re-open, so `orbit decision reverse` refuses it and writes nothing. Naming a leader replaces the incumbent.
- **Appeal goes up, never sideways.** A declined request may go to the operator. It cannot be reopened for a different reader.

**Hold mechanics.** A resident write classified into `leader_approval`, `quorum_approval` or `operator_only` (other than `orbit.resident.checkpoint`, which writes no action row) is held after rights checks (the consensus hold module of orbit-core's resident app, since removed). The caller passes `reason`, `evidence` (or `evidence_ids`) and required non-empty `undo` in a top-level `consensus` wrapper object (`TOOL_INPUT_TRANSPORT_WRAPPER_KEYS`), which is stripped before canonical digesting (`sha256:v2:` over `(operation, input)`) and handler dispatch; omitting or blanking `consensus.undo` when raising refuses with `consensus_undo_required`. A hold opens a `DecisionGate::ConsensusCall` request on the requesting mandate with `approve` and `decline` answers. It returns `consensus_held` with the request id. Operator-only and unseated calls go straight to the operator. Seated calls follow the leader or quorum rules below. The universal `DecisionRequestState` keeps its four queue states (`open`, `answered`, `superseded`, `expired`) while `ConsensusCallRequest.state` derives the seven consensus lifecycle states (`open`, `to_operator`, `approved`, `declined`, `executed`, `lapsed`, `in_doubt`) from task history, linked `resident_action` rows (`ResidentActionConsensus.request_id`), mandate status/control, authority revision, optional `config.set` setting binding, and the 6-hour approval window (`CONSENSUS_CALL_APPROVAL_TTL_HOURS`). Repeating an identical call after an approval executes once under the mandate task's write lock; a second identical call returns `already_done` with the recorded ledger key, reference, subject and request id without re-running; a lapsed approval refuses with `consensus_lapsed` (pass `consensus.re_request: true` with `consensus.undo` to open a fresh request); and an unclosed `started` action row leaves the request `in_doubt` and refuses retries with `consensus_in_doubt` without raising a new request.

## 5. The reader

| Situation | Who reads a leader-list request |
|---|---|
| Another seat holds the lease | The leader |
| The requester is the leader | Any other live seat, first to answer |
| No other seat is live | It waits for one |
| Nobody answers in 1 hour | The operator |

**What a reader must record.** An answer carries `checked`: the record ids it opened and what it confirmed. An answer without it is refused. Orbit cannot prove the reader read anything. The field makes a rubber stamp visible in the log.

**As built (slices 5 and 6).** A leader reader calls `orbit.decision.answer` through its active cycle, passing the `term` from the brief and `checked` as a list of `{id, confirmed}` records. A seated requester appeals a live peer decline with `answer = "appeal"`. An appeal or an operator reversal opens the operator route and retains the verdict. The shadow setting is captured on raise. In shadow, an operator can answer immediately. The reader can record one verdict before operator settlement or the one-hour deadline. A dispute that moves an unrun settlement onto the leader list starts a new one-hour window. Any dispute that moves an unrun settlement up a list extends the request's expiry to at least 72 hours after that dispute, leaving time for panel or operator review.

**A request is an addressed wake.** A request waiting on a seat is a wake item for that seat ([standing-residents/2_design.md §6](../../standing-residents/2_design.md#6-condition-wakes)), so its reader becomes due at the first due check after the cadence floor. The digest uses the addressed seat as its key, independently of the request list.

## 6. Quorum

- **Ballots.** Each voter picks one option and records `checked`. Ballots are sealed until the request closes: the brief and the read tools show a voter no other ballot.
- **The panel includes every configured seat in the group except the requesting seat.** Its membership and required count are fixed when it opens. A seat between shifts can vote when its next shift starts. A requesting mandate remains ineligible to answer on either list after a change of seat.
- **The group needs at least three seats.** With fewer seats the request goes straight to the operator.
- **Counted against the full panel.** Both thresholds require agreement from more than one voter.
- **Settles** when an option reaches `quorum`. A split that leaves every option short even if it takes all remaining votes, any differing ballot under `all`, or two hours without a result sends it to the operator with the tally.
- **Wakes and shadow.** The addressed-decision wake covers each eligible seat until it votes or the panel stops taking ballots. In shadow the operator can answer from the start. Ballots record each seat's choice until settlement or the two-hour deadline. The operator can see the tally during the request. Resident views expose ballots after settlement.
- **The leader votes like the others** and has no casting vote.

## 7. Decisions and tags

A decision is the same record as a held call, on the gate `consensus_decision`. Its answers are its options, not approve and decline.

- **The requester tags it.** A tag in no list is refused when the request is raised, with the known tags: a typo should fail, not route. A request with no tag takes leader approval.
- **The strictest list among its tags applies.**
- **A reader may add a tag and never remove one.** A decision can move toward the panel or the operator, never away. An election is the exception: it takes no tags. The same question, options and topic identify an open decision on the mandate. Repeating it returns the existing request and tags. If the repeat would add tags or require a stricter list, it names the open request for the addressed reader to retag.
- **No-approval decisions get a reader after the fact.** The recommended option records the requester's choice immediately. Core writes it to the cycle's checkpoint under `consensus_decisions` and shows it under `decisions_awaiting_veto` in the resident digest. The leader reads that list after the fact. Disputes follow in §9.
- **A decision is enforced only through its act.** Where a decision ends in a call, the list for that operation is the gate. The tag list says who should agree first, and the log shows when an act ran without that agreement.

**As built.** A seated resident calls `orbit.decision.raise` with `gate = "consensus_decision"`, its mandate task ID and optional `tags`. An addressed reader calls `orbit.decision.answer` with `answer = "add_tag"` and `add_tag` set to one configured tag. A leader reader includes the current term. Entering the quorum list starts the two-hour voting window.

**Checkpoint and digest size (STD-08 §R1).** The next cycle reads its predecessor's `consensus_decisions` to recover the recorded choice. Core also reads the rows to build the veto list. The checkpoint array is omitted when empty. Each row stores the decision ID, summary, tags, answer label and risk class. Each cycle admits up to 20 rows and 8 KiB of encoded JSON for this array, within the 64 KiB limit for the full checkpoint. Core checks both limits before persisting another immediate decision.

The leader reads `decisions_awaiting_veto` for decisions that merit a dispute. These rows add `tags`, `answer` and `list` to the existing digest fields. Managers and operators use `consensus_settlements` to audit results and the supporting evidence. Each quorum settlement includes the final tally and all ballots cast, including each voter's checked records and optional note. Both sections cover the requested `since` lookback, which defaults to 14 days. In a 24-cycle shift with one short no-approval decision per cycle, estimate about 300 bytes per checkpoint array and 9 KiB across the digest's 24 veto rows. Three short ballots per settlement (one checked record each, no notes) add about 1 KiB per settlement, or 24 KiB for one settlement per cycle. These are size estimates: veto rows scale with the decisions in the window, and settlement rows scale with panel size and the ballot evidence recorded.

## 8. The leader lease

One row in the owner host's store: the holding seat, a term number and an expiry.

| Event | Rule |
|---|---|
| No holder, or the lease expired | The next seat to start a cycle takes it by compare-and-set, and the term goes up by one. Of two that try at once, one wins |
| A seat named in `leader` starts a cycle while a seat later in that order holds the lease | The named seat takes it, unless the holder's term is elected. An elected holder keeps the lease to the end of its shift against a preferred seat; only the end of the shift or `orbit consensus lead` ends it. With no `leader` key nobody is preferred |
| The leader's cycle starts | It renews the lease to its next planned wake plus a five-minute grace period, capped at the shift deadline. Cycle start uses the heartbeat until a checkpoint supplies an earlier wake. For an ordinary term the expiry is reset to that value; for an elected term renewal never shortens the lease — the later of the current expiry and the computed expiry wins |
| The leader's cycle finishes and its checkpoint names an earlier wake | For an ordinary term the expiry moves forward to the planned wake plus the five-minute grace period, capped at the shift deadline. For an elected term the expiry is unchanged |
| The leader's shift ends | Finalize releases the lease. It does not pass to the next shift in the same seat |
| A leader comes back after losing the lease | Its write carries the old term and is refused. The request stays open for the new leader |
| An approval recorded before a handover | Stands. The term is checked when the approval is written, not when it is used |
| The operator names a leader | `orbit consensus lead <seat>` from a terminal. It takes the lease even from an elected holder and ends any election. It checks the shift under the lock of the shift's task and every open election's task, taken in task-id order, before it withdraws anything; a shift that is no longer active or is past its deadline refuses the naming and leaves the elections and lease as they were |

- **Requests wait on "the leader", not on a seat or a mandate,** so a handover moves nothing.
- **The lease rotates by itself.** With daily shifts and no `leader` key, the lease is released daily and goes to whichever seat cycles next. No seat leads past its shift.
- **The leader holds no other authority.** It is a resident doing its own workspace's work that also reads requests.

A lease with a term is enough because the group shares one store on one host. Nothing here needs a consensus protocol between machines.

## 9. Dispute and election

**Dispute.** Any seat may dispute a settlement, with a reason. If the call has not run, the request moves up one list: leader to panel, panel to operator. If it has run, the dispute is a mark in the operator's log. A dispute is about one request, so it carries its own evidence.

**Election.** An election is a quorum request with a built-in tag, whose options are the seats. It adds no ballot machinery.

- Any seat may call one, once in 6 hours, and must cite at least one disputed request.
- No seat votes for itself. A tie, or an election in which nobody else votes, keeps the incumbent.
- The winner starts a new term and holds it to the end of its shift, even against a seat named in `leader`.

The election exists for the case the rotation does not cover: a seat named in `leader` takes the lease back every day, and an election is what removes it for cause.

**As built (slice 8).** A seat disputes through `orbit.decision.answer` with `answer = "dispute"` and the reason as `note`. Only a peer settlement can be disputed. A dispute is recorded as a `consensus_dispute` history entry on the request (the dispute module of orbit-core's resident app, since removed). If the call has not run (an approved or declined call, or a decision), the entry carries the next list's route: no approval to leader, leader to panel, panel to operator. The fold then withdraws the settlement, so an approved call reads `open` again and a repeated call is held. A panel needs three seats as in §6, so a smaller group's dispute goes to the operator. If the call ran (`executed` or `in_doubt`), the entry is only a mark. Every dispute is listed under `consensus_disputes` in `orbit resident digest`.

A seat calls an election with `answer = "elect"` and a `note` on a request that has been disputed. That request is the citation. The election is a `consensus_decision` request on the caller's mandate, tagged `election`, which no configured list may use. Its options are the configured seats. Its panel is every other seat, and it is never shadowed, because the lease it decides is live. It needs three seats and takes no tags: a tag that required a stricter list would move it off the quorum panel it was called on. Only one election is open on a host at a time, and a seat calls at most one in 6 hours. A ballot for the voter's own seat is refused with `consensus_self_vote`. An option that reaches `quorum` wins. A split or the two-hour deadline settles the election on the incumbent with provenance `election: incumbent kept`, and the lease does not change. A winner without an active shift leaves the lease unchanged. The winning ballot installs the winner under a new term, to its shift's deadline, and records that term as `elected_term` on the lease row (store migration v107). The winning ballot also records the lease term it saw as `lease_term`, and the winner is installed only while the lease still holds that term. If the ballot commits but the lease does not change, the same seat's retry of its ballot finishes the installation instead of being refused, and any later retry leaves the term alone. While the term is elected, a renewal never shortens it and a seat named in `leader` does not displace it. Release at the end of the shift and `orbit consensus lead`, which also withdraws an open election, end it.

## 10. Blind seats

**A seat is known to the other seats by its seat name, and by nothing about the model behind it.**

Internal research on how orchestrating agents choose crews found that a model's name in front of the chooser moves the choice, that hiding the name removes the effect, and that the chooser's stated reasons do not show it ([3_vision.md §2](./3_vision.md#2-prior-work)). A reader that knows which model wrote a request has the same information in front of it. `checked` would not reveal the bias, because the stated reasons never did.

| Surface a resident reads | Rule |
|---|---|
| A request, an answer, a ballot once opened, the lease row, an election's options | Seats by name. No crew, model, provider or effort |
| The cycle brief | The same. It names the resident's own seat, and other seats by name |
| Another seat's mandate assignment, checkpoints and runs | The crew, model and provider fields read as `hidden` when the caller is a resident cycle |
| Text a seat writes into a request, an answer or a ballot | Refused with `seat_identity_in_text` when it contains a configured crew name, a model id or a provider name as a whole word. The writer rewords |

**As built (slice 4).** The run binding selects the resident view, including on reads from a cycle whose lease has ended. Held requests show the requesting mandate's seat in the filer field when it has a seat. A human settlement names the operator. Peer verdicts name their answering seat. Resident views seal ballots while the request is open. The brief lists configured seat names and retains the cycle's own crew for its checkpoint. Resident reads of cycle results through `orbit.pipeline.wait` mask the other mandate's identity fields. Operator reads use the original records.

The write check matches names case-insensitively in a held call's reason and undo text and in a resident decision answer's note and checked records. Letters, digits and underscores adjoining a name make it part of a larger word. Provider names include accepted aliases.

- **The operator sees everything.** The operator's views show each reader's model family beside the requester's and mark an approval `same_family` when they match. That mark is how independence is measured (§15), and it is never shown to a seat.
- **The provider is hidden too.** In the research a provider label alone carried a shared belief about which crews should get hard work. Showing the provider and hiding the model would keep that.
- **The text check is a leak check, not a filter of meaning.** It catches a name. It cannot catch a description.
- **Redaction by caller is new.** Orbit's operation specs already declare a redaction class per parameter ([operations-as-data/4_decisions.md](../../operations-as-data/4_decisions.md#declare-effect-aliases-and-redaction-in-the-spec-and-validate-input-once-at-the-tool-entry)). Choosing the redaction from the caller's run binding is an addition to it.

This is not a secrecy boundary. §16 lists how a seat can still learn or guess a model. The aim is narrower: to keep the name out of the place where the judgment is made, which is what the evidence supports.

## 11. The floor and the operator's view

**The floor is code** (`crates/orbit-common/src/governance/floor.rs`, the `FLOOR` table). As built, these calls are `operator_only` whatever the lists say:

- granting or widening rights, default rights included: `orbit.resident.grant` and the dashboard's `resident.write`;
- configuration changes to `consensus.*` or `acts.*`: `orbit.config.set` and the dashboard's `config.set`;
- granting a script: `orbit.script.grant`, `script grant` and the dashboard's `script.grant`;
- changing the plugin apply-tool allowlist: `orbit.decision.apply_tool_allow` and `orbit.decision.apply_tool_revoke`;
- registering a decision channel: `orbit.decision.channel_register`;
- enabling a plugin: the dashboard's `plugin.enable`;
- answering a `resident_authority` request: `orbit.decision.answer` or `decision answer` with that gate.

Without the floor, two residents could approve each other into anything. A configuration that lists a floor operation under a weaker list loads with a warning, and the floor still applies.

The resident configuration floor is a separate check, `resident_config_floor_reason`. A resident's `orbit.config.set` is refused for `consensus.*`, `acts.*`, `resident.seats`, `resident.default_rights`, `resident.keeper.*`, credential-like keys and `execution.env.login_auth`. An act's approval reads both lists (`act_floor_reason`): a call on either floor, and an `orbit.config.set` act on a `resident.*` key, stays the operator's under every `[acts]` table.

| Kept by | What |
|---|---|
| The floor | The items above |
| `operator_only`, the operator's list | Starting a drain; decisions tagged `authority`, `security` or `release` |
| Outside a resident's operations | Releases, tags, publishing and plugin installs. No resident operation performs them, so there is nothing to list |

| The operator wants | The operator reads |
|---|---|
| What waits | The decision queue: `to_operator` requests, each with the verdicts so far and one recommendation |
| What was settled without them | `orbit resident digest`, one line per settlement: the list, the tags, the requester, each reader with its model family and `checked`, the term. Disputes are listed apart, under `consensus_disputes`, with the seat, the reason, whether the call had run and the list it moved to |
| To overturn one | `orbit decision reverse`. Orbit undoes nothing already done. A new order does |
| Whether peers judge as the operator would | `orbit consensus stats`: the share of recorded shadow observations that match the operator's answer, grouped by model-family bucket |

**Shadow.** With `shadow = true`, every held request still goes to the operator, and available reader verdicts or quorum ballots are recorded beside it. For requests the operator answered, each recorded shadow leader verdict and each ballot on a shadow quorum route is one observation. Each observation is assigned to the same, different or unknown model-family bucket according to its `same_family` value: true, false or absent, respectively. The figures report matched observations over total observations in each bucket; a request with no recorded verdict or ballot contributes none. Nothing a peer says settles anything. The agreement figures are evidence for turning shadow off. The switch is one setting, `consensus.shadow`, for the leader and quorum lists together.

## 12. Reach: four new rights

Consensus adds holds. These rights add reach, and are separate slices that amend [mandate-and-authority](../../resident-orchestrator/specs/mandate-and-authority.md). The operator grants them as rights are granted now.

| Right | Operations | Starting list |
|---|---|---|
| `jobs` | Invoke a directly runnable catalog job with `orbit.pipeline.invoke` or cancel a run with `orbit.pipeline.cancel` in a covered workspace on the owner host | No approval, except `store_gc_pipeline` invocation needs leader approval |
| `auto_task` | Create or update an auto-task definition with `orbit.auto_task.add` or `orbit.auto_task.update` in a covered workspace; these calls do not mint a task | `leader_approval` |
| `config` | Set one key, with the old value as its binding | Leader. Keys on the floor: never |
| `drain` | Start, stop or resize a drain | `operator_only`. With the standing-drain keeper on, a resident has no need to start one |

- **As built for `jobs`.** The authenticated resident broker verifies the grant and routes both operations to the covered workspace. A resident cannot invoke or cancel a resident cycle or drain job. Drain controls stay with the operator. Auto-task definition writes are governed separately by the `auto_task` right below.
- **As built for `auto_task`.** The resident broker checks the grant and covered workspace for `orbit.auto_task.add` and `orbit.auto_task.update`; both ship on `leader_approval`. A live cycle holding the right lifts exactly the `orbit.auto_task:add` and `orbit.auto_task:update` entries from the shipped activity's disallow list, so its broker policy admits them and the cycle's tool list names them. `granted_tools` and `expected_enabled` stay operator-only on this route too. Other auto-task writes remain refused.
- **As built for `config`.** `orbit.config.set` takes `key` as a plain dotted string and `value` and `old_value` each as JSON text, and writes the key into the covered workspace's own `config.toml`. The cycle guard refuses a key on the floor (`consensus.*`, `acts.*`, `resident.seats`, `resident.default_rights`, `resident.keeper.*` and credentials) as `resident_config_floor` before any list is read, so it is never held. It then refuses a call whose `old_value` is not the key's effective value as `consensus_lapsed`. The governed operation ships `leader_approval`, and an approved request lapses when the key changes, as for the dashboard's `config.set`. The broker routes the call as it routes `jobs`.
- **Rescue and hand repair are unchanged.** The `recover` and `refresh` rights start a recovery leaf. A resident does not edit files.
- **Deploys are out of scope.** A resident cannot reach a host, and no Orbit operation updates a binary. Until a deploy job exists, a deploy is a decision request to the operator.

## 13. Recorded decisions this changes

| Record | Today | After |
|---|---|---|
| [Narrowing is free, widening needs the human](../../resident-orchestrator/4_decisions.md#narrowing-is-free-widening-needs-the-human) | Only the human widens | Unchanged. Consensus only holds |
| [resident-orchestrator/2_design.md §8.1](../../resident-orchestrator/2_design.md#81-classes-that-always-escalate) | `irreversible`, `authority` and `spend` always escalate to the human | They go where their tag's list says. With the starting lists `authority` stays the operator's, and `irreversible` and `spend` go to the panel |
| The manager is a relay, not a delegate (a consequence recorded under the same decision, and [mandate-and-authority, Widening](../../resident-orchestrator/specs/mandate-and-authority.md#widening)) | No agent answers for the human | A seat may approve another seat's held call or answer a listed decision, recorded as a peer answer. Never its own, and never one on the floor |

The design is approved. Each becomes a decision entry in the change that builds it ([4_decisions.md](./4_decisions.md)).

## 14. Placement

The gate could sit outside Orbit, in a session-coordination tool that keeps the lists and the ballots. Two forms were weighed.

| | In Orbit (this design) | An outside tool decides, Orbit enforces | A wrapper outside Orbit |
|---|---|---|---|
| Enforcement | The resident guard | The resident guard, after asking an external authorizer | None for a resident, which runs no commands |
| Requests and ballots | Decision requests | The outside tool's store | The outside tool's store |
| Wake for readers | An addressed wake item | A bridge into Orbit's triggers | None |
| Path to the operator | The decision queue | A second inbox, or a bridge | None |
| New to Orbit | Two gates, the lease, four rights, redaction by caller | A pre-call authorizer seam, sandbox access to the outside store, the four rights | Nothing, and no effect |
| Coupling | None | A resident's writes depend on the outside tool being up, and two stores must agree | None |

The subject, the guard, the store, the wake, the queue and the log are all Orbit's. Orbit Hooks is not the missing seam: it adds guidance to tool results and is not a pre-call check ([orbit-hook](../../orbit-hook/1_overview.md)).

## 15. Slices and verification

[Standing residents](../../standing-residents/2_design.md#12-slices-and-verification) comes first: the seat is this design's key, and a leader is only as fast as its wake.

| # | Slice | Shows |
|---|---|---|
| 1 | **Classify and log** ([ORB-32072], built). Default labels in the catalogue, `[consensus]`, `orbit consensus show` and `explain`. Every resident write is logged with its list. Nothing is held | How many calls a day each list would hold |
| 2 | **Hold, to the operator** ([ORB-32073], built). Held calls become requests in the operator's queue. The record, bindings, run-once, `in_doubt` | The lifecycle, with the reader the operator trusts |
| 3 | **Rights.** `jobs` ([ORB-32074], built), `auto_task` ([ORB-32075], built), `config` ([ORB-32076], built) | Residents reach the delegated acts |
| 4 | **Blind seats** ([ORB-32077], built). Seat names on consensus surfaces, redaction by caller, the text check | No peer crew, model or provider identity appears in a resident's consensus view |
| 5 | **Leader, in shadow** ([ORB-32078], built). The lease, terms, the addressed wake, `checked` | Agreement between leader and operator, split by `same_family` |
| 6 | **Live** ([ORB-32078], built). `shadow = false`, which takes the leader and quorum lists live together | Requests that no longer reach the operator |
| 7 | **Quorum,** shadow then live ([ORB-32079], built). The panel, sealed ballots, decision tags | Agreement on the decisions the operator would have made |
| 8 | **Dispute and election** ([ORB-32080], built) | Whether either is ever used |

| Result | Check |
|---|---|
| A rule lands where intended | `orbit consensus explain orbit.pipeline.invoke job_name=store_gc_pipeline` names the leader list and the selector; with `job_name=worktree_gc_pipeline` it names no approval |
| Rights still bound everything | A mandate without `jobs` is refused a job in the no-approval list with the rights refusal, not a hold |
| The floor holds | A `[consensus]` that lists `orbit.resident.grant` under no approval loads with a warning and keeps the call `operator_only`; `orbit.config.set` refuses a floor key before any list is read |
| An approval is for one call | After approval, the same operation with a different input is held again |
| An approval runs once | A second identical call returns the recorded result and runs nothing |
| An approval lapses | After a setting changes under an approved request, or the requester's shift ends, the call is refused as lapsed |
| Nobody approves its own | An answer from the requesting seat is refused, from the next shift in that seat too |
| A late leader settles nothing | An answer carrying an old term is refused, and the request stays open |
| A request is read within the floor | A leader-list request starts the leader's cycle within the cadence floor |
| Minimum group size for a panel | A quorum request in a group of two seats goes to the operator |
| A peer answer is not the human's | A settled request shows the answering seat and the gate, and nothing downstream treats it as an operator resolution |
| A seat is blind | A resident cycle reading another seat's request, answer, mandate and checkpoint sees no crew, model or provider |
| A name does not get through | An answer whose text contains a configured crew name is refused with `seat_identity_in_text` |
| Shadow changes nothing | With `shadow = true`, every held request reaches the operator and no peer verdict settles one |

## 16. Concerns & Honest Limitations

- **Correlated readers.** A reader on another model family reduces shared mistakes. It does not remove them, and a leader on the requester's model adds little. Which family each seat runs is the operator's choice of crew. The `same_family` mark and the shadow figures are how this is measured.
- **Blind seats leak.** A resident knows its own model. A model can often recognise another's writing. The seat definitions, crew included, are in a configuration file a cycle's sandbox can read. The run store names the model of every invocation. Hiding takes the name off the surfaces a reader is shown. It does not stop a reader that goes looking.
- **The research is about choosing crews, not about approving requests.** That a name moves an approval is an inference from it, not a measured result ([3_vision.md §1](./3_vision.md#1-open-questions)).
- **The text check has false positives.** A crew named after a common word makes ordinary sentences fail it. It also only knows the names in the configuration.
- **A reader's comprehension becomes a boundary** for held calls, which the "relay, not delegate" rule avoided. It is bounded by the floor, by rights and by short lists.
- **Sealing is a convention.** A cycle mounts the store read-only and could read another ballot from it.
- **A decision without an act is not enforced.** A resident can decide and not ask.
- **A seat can be empty.** Requests waiting on it wait, and then go to the operator.
- **One owner host.** A group is one host's seats. Workspaces owned elsewhere are another group.
- **Interactive sessions are outside all of it.** A session served operator access is not a resident, and nothing here gates it.
- **Every number here is a starting value.** None is measured.
- **Not read for this design:** the resident guard's code (its spec and the cycle activity file were), each operation's input names, each job's real effect, and the exact refusal a cycle gets for cancelling a run.

## Task References

- [ORB-32037] — wrote this design
- [ORB-32072] — built slice 1: the lists, `orbit consensus show` and `explain`, and the logged classification
- [ORB-32073] — built slice 2: holds listed resident calls as `consensus_call` decision requests to the operator
- [ORB-32074] — builds the jobs right
- [ORB-32075] — builds the auto-task right
- [ORB-32076] — built the config right
- [ORB-32077] — built blind seats
- [ORB-32078] — builds the leader and reader
- [ORB-32079] — built quorum and decision tags
- [ORB-32080] — built dispute and election

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
