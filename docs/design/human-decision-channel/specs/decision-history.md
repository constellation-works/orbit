---
type: design
summary: "Spec (approved; read contract, Knowledge › Decisions view, and search kind built): closed decision requests listed under the dashboard's Knowledge tab, the bounded read contract that serves them, and a `decision` kind in `orbit.search`"
last_validated: 2026-11-29
title: Spec — Decision history
owner: claude
status: Accepted
feature: human-decision-channel
tags: [human-decision-channel, spec, dashboard, orbit-search]
related_features: [human-decision-channel, user-interface, orbit-search]
related_artifacts: [ORB-30021, ORB-30028, ORB-30029, ORB-30030]
created_date: 2026-11-28
---

# Spec: Decision history

Status: approved ([ORB-30021]). The read contract of §2 ([ORB-30028]), the Knowledge ›
Decisions view of §3 ([ORB-30029]), and the search kind of §4 ([ORB-30030]) are built.

Before ORB-30028, a closed decision request was readable by its id and in the closed listing,
but no dashboard view browsed closed requests across tasks, and no surface searched or paged
them. The bounded read contract of §2 is now built and serves the closed listing and one
request over HTTP. The dashboard lists closed requests under **Knowledge › Decisions**,
and `orbit.search` finds them with kind `decision`; both read through that
contract. Every surface here is read-only: it shows what was asked and what was answered, and
gives that answer no authority over a later request.

The counts in this spec are the 2026-11-28 baseline, measured before ORB-30028. They are
historical, not live figures.

## Why This Exists

An open request is drawn as a card on its task
(`crates/orbit-web/assets/dashboard/js/task-decision.js`), and `orbit attention` counts it.
Once it is answered, the task panel shows a block of that task's answered requests, newest
answer first. The block reads them with `GET /api/decisions?task_id=<id>&state=answered` in
bounded pages: the default page size of 50 (§2), with `offset` advanced by the rows already
received. When a page reports `truncated`, the block offers **Load older decisions**, which
appends the next page; a failed read keeps an unavailable note and a **Retry** control. The
panel does not use `include_closed`. A mixed-state listing can fill a page with newer superseded
rows and hide an older answer, whereas paging the answered state reaches every answer of the
task. The API still accepts `include_closed` for other consumers (§2). The request also stays
readable by id: `orbit.decision` action `show` (CLI `orbit decision show <id>`) and `GET /api/decisions/{id}`
return the whole record, with its options, binding, effective state and resolution. The task history records it too,
as `decision_requested` and `decision_answered` entries
([2_design.md §2.3](../2_design.md#23-storage)).

Measured on ws_orbit on 2026-11-28, before ORB-30028, from `orbit.decision` action `list` with
`include_closed`:

| Gate | Requests | Answered |
|---|---|---|
| `block_triage` | 206 | 61 |
| `agent_request` | 26 | 22 |
| `resident_authority` | 9 | 8 |
| `proposed_approval` | 3 | 2 |
| Total | 244 | 93 |

- The other 151 requests are superseded. None is open or expired.
- Seven answers chose an option other than the recommended one: three agent requests and
  four block triages. At the baseline nothing listed them.
- At the baseline that listing was 531 KB, of which block triage was 465 KB. It was larger
  than an MCP result may be, so an agent that asked for closed requests received a file path,
  not the list.
- At the baseline `orbit.search` accepted the kinds `task` and `friction`
  (`crates/orbit-common/src/governance/search.rs`), so it had no decision kind. §4 proposes one.
- At the baseline `orbit.decision` action `list` (CLI `orbit decision list`) took `gate`, one
  gate name; `task_id`; an exact `topic`; and `include_closed` (CLI `--all`). Without
  `include_closed` it listed open requests only. With it, it added answered, superseded and
  expired requests together, so no listing isolated answered requests. It returned each whole
  record, oldest first, with no limit, offset or text match. §2 changes these parameters.
- At the baseline `GET /api/decisions`, the dashboard's route, took `gate`, `task_id` and
  `include_closed`, and no `topic`, and no HTTP route read one request. Both have changed: the
  route now also accepts `topic`, `state`, `q`, `projection`, `limit` and `offset`, and
  `GET /api/decisions/{id}` reads one request (§2.3).
- The read contract (§2) adds what those routes lacked: a text match (`q`), a `state` filter
  that picks answered, superseded or expired requests, a `summary` projection in place of the
  whole record, and `limit` and `offset` on any listing with a closed state, so that listing
  is bounded (§2). §4 proposes the `decision` kind for `orbit.search`.
- The reviewed decision corpus does not fill the gap. `docs/agents/corpus/decisions/0002-orbit-requests.md`
  held no entry at the baseline.

## 1. What "decision" means here

A decision is a `DecisionRequest` ([2_design.md §2](../2_design.md#2-the-decision-request-record)):
a question Orbit or an agent put to a human on a task, with its offered answers and its
resolution. Three neighbours share the word and are not shown:

- A design decision is a titled entry in a feature's `4_decisions.md`. Its store, dashboard
  view and search index were retired by [ORB-10726].
- A curated decision rule lives in the reviewed corpus and is the only thing that may be
  cited as precedent or answer a request. See [the decision channel design](../2_design.md).
- A direction the operator gives in a chat session is not a request and is recorded
  outside Orbit.

## 2. The read contract

The shared `decision.list` operation
(`crates/orbit-core/src/app/task/decision/listing/projected.rs::list_decision_requests_projected`)
gains the parameters below. The CLI, the MCP tool and `GET /api/decisions` all take them.
A call that passes none of them returns exactly what it returns today.

| Parameter | Values | Meaning |
|---|---|---|
| `state` | `open`, `answered`, `superseded`, `expired`; repeatable | Only requests in these effective states. Absent: `open`, or every state with `include_closed` |
| `gate` | A gate name; repeatable | Only these gates. One value is today's behaviour |
| `q` | Text | Every whitespace-separated term must appear, case-insensitively, in the request's searchable text (§2.2) |
| `projection` | `full` (default), `summary` | `summary` returns the row in §2.1 in place of the whole record |
| `limit`, `offset` | `limit` 1 to 200 | A page of the matching requests. The envelope reports the count of all matches and `truncated` when more remain |

A paged listing (one that includes a closed state, or passes `limit` or `offset`) adds
`truncated` to the envelope. The tool envelope keeps `count` as the number of requests
returned and adds `total`, the count of all matches; the dashboard envelope's `total` is
the count of all matches.

Invariants:

- **A listing that includes a closed state is bounded.** With `include_closed`, or any
  `state` other than `open`, an absent `limit` is 50. An open-only listing stays unbounded,
  as it is today, because the waiting count and the digest read all of it.
- **Order.** An open-only listing is oldest first, as today. Any other listing is newest
  first by `answered_at`, and by `raised_at` for a request with no answer. Supersession and
  expiry are derived when read and write no closing time.
- **States are effective states.** `state` filters on the state derived at read time
  ([2_design.md §2.2](../2_design.md#22-states)), never on a stored field.
- **No bundle read for an unchanged closed task, where the proof applies.** An unscoped
  listing (no `task_id`) is served from the closed-request projections the registry keeps
  per bundle stamp ([2_design.md §2.3](../2_design.md#23-storage)). A task whose bundle
  stamp and projection context still hold, whose requests are all closed, none of which
  is a `plugin_request` and none of which is an `act_request` with an act still `pending`,
  is not read again. These reads always read the bundle: a
  task-scoped read (`task_id`); a claimed worker, whose task records the drain owner holds
  and which has no local stamp; a task with an open record; a task with any
  `plugin_request` record, even a closed one; and a task with a pending act, which reads
  `unknown` once its writer or script run is gone without a bundle write. A corrupt bundle
  never yields a projection. This pending-act exception was added in [ORB-35477].
  The summary row and the searchable text are part of the projection. Adding them changes
  the projection key, so the first listing after an upgrade reads each bundle once.
- **Partial results say so.** Corrupt bundles are omitted and reported in `warnings`, as
  the listing does today. `limit` applies to the readable matches.
- **Refusals.** An unknown `state`, `gate` or `projection`, or a `limit` outside 1 to 200,
  is refused as invalid input before any bundle is read.

### 2.1 The summary row

| Field | Meaning |
|---|---|
| `id`, `task_id`, `gate`, `state` | As on the record |
| `summary` | The question |
| `topic`, `filer` | Present on agent-raised requests |
| `risk_tier` | As on the record |
| `raised_at`, `raised_by` | As on the record |
| `recommended` | The recommended answer id, when the request marked one |
| `answer` | On `answered`: the chosen answer's `id` and `label` |
| `answered_by`, `provenance`, `answered_at` | On `answered`: from the resolution |
| `has_note` | Whether the resolution carries note text |
| `off_recommendation` | `true` when `recommended` is present and the chosen answer differs |

A row carries no option list, consequence text, binding or note. Those are read with the
single-request read (§2.3).

### 2.2 Searchable text

The text `q` and search (§4) match against is: the question, the topic, each offered
answer's label and consequence, the resolution's note, the request id and the task id. It
holds no text the record's own read does not return.

### 2.3 Reading one request

`GET /api/decisions/{id}` is built ([ORB-30028]). It serves what `orbit.decision` action `show`
already serves on the CLI and MCP: the whole record, its effective state and its resolution. It
resolves the id through the request-owner index and falls back to discovery. An unknown id
is refused as `request_not_found`. The route is read-only and takes no operator session.

## 3. Knowledge › Decisions

The Knowledge tab gets its sub-tab bar back with two entries, **Frictions** and
**Decisions**. The route is `#knowledge/decisions` and `#knowledge/decisions/<request id>`.
The rail count on Knowledge stays the friction count: a closed request needs nobody's
attention, and an open one is already counted on Tasks.

The view lists closed requests of one workspace. Open requests are not listed: they are
answered on their task, and showing them here would put the same card in two places.

**Filters**

| Filter | Values | Default |
|---|---|---|
| State | Answered; Superseded or expired; All closed | Answered |
| Kind | Questions and grants; Task handling; All | Questions and grants |
| Text | Free text, sent as `q` | Empty |

- *Questions and grants* is the default group: `agent_request` (Question),
  `plugin_request` (Plugin request), `resident_authority` (Resident grant), `script_grant`
  (Script grant), `act_request` (Act request), and the retired historical gates
  `consensus_call` (Consensus call) and `consensus_decision` (Consensus decision). It groups
  agent questions and requests for a grant, an act, or a former consensus call or decision
  (still readable read-only; nothing raises or answers them).
- *Task handling* is `block_triage`, `pilot_admission`, `proposed_approval`,
  `review_approval` and `model_answer_review`: what to do with one held task.
- *All* includes every gate.
- On the 2026-11-28 baseline the default showed 30 requests on ws_orbit. Task handling held
  the other 63 answered requests.

**Row.** The question as the title, the chosen answer's label, the topic when present, the
gate's label, the task id and the answer date. A row whose `off_recommendation` is true
says "Not the suggested option". The list uses the Frictions list's card, page size and
pager.

**Detail pane.** Laid out as the friction detail is, with no control other than links and
copy buttons:

- Head: the copyable request id, the question, the state, the gate, the topic and the risk
  tier.
- Metadata: the task as a link, who raised it and when, who answered, through which
  surface (`dashboard`, `cli`, or the channel's name) and when.
- Options: every offered answer with its label and consequence. Mark the chosen answer.
  Closed requests retain the suggestion but omit its check status. Label the suggestion
  “Agent pick” for `raised_by: agent_request` and “Suggested” otherwise.
- Note: the resolution's note text, when there is one.
- Same topic: when the request has a topic, the other closed requests with exactly that
  topic, newest first, each with its chosen answer. The read follows `offset` until no
  page remains. When it stops while more remain, the section says so. This is the only
  aid for seeing that a later answer went another way.

**Behaviour**

- A linked id that the current filters exclude widens the filters to that request's state
  and kind, as a friction link does.
- A linked id of an open request shows the detail with a line "Open: answer it on its
  task" and the task link. The pane has no answer buttons.
- An id that is not in the workspace shows "No decision `<id>` in this workspace".
- Previous and Next walk the loaded rows eight at a time. The list reads pages of at
  most 200. Next fetches the next page when more matches remain, so a match past the
  first page stays reachable. A linked closed request on a later page is brought onto
  its page.
- A partial listing shows the `warnings` count above the list.
- In **All workspaces** the sub-tab behaves as Frictions does there.
- The view never reads the corpus and never shows a rule.

## 4. Search

`orbit.search` gains the kind `decision`; `all` includes it.

- **Match.** The `q` match of §2 over the searchable text of §2.2. It is not ranked by
  relevance: hits are newest first.
- **Statuses.** A query matches `answered` requests by default. `all` adds `open`,
  `superseded` and `expired`, and a `decision:<state>` status token names one, as the
  per-kind tokens of the other kinds do.
- **Hit.** `kind: decision`, `id` the request id, `title` the question, `status` the
  effective state, `summary` the task id, the chosen answer's label and the answer date,
  and `snippet` the matched text.
- **No index.** The kind scans the projections of §2, as the friction kind scans its
  store. It adds no FTS rows, and `orbit search reindex` does not touch it.
- **Federation.** Workspace fan-out and its per-workspace report apply to this kind as to
  the others.
- **Dashboard.** A decision hit in global search opens `#knowledge/decisions/<id>` in the
  hit's workspace.

The Orbit skill's search reference gains one instruction: before raising a question, an
agent searches decisions for the subject, and when it finds an earlier answer it cites the
request id in the new question and recommends the same option. It still raises the
question.

## 5. Authority

- The view, the read route and the search kind are read-only. None of them can answer,
  reverse or re-open a request.
- An earlier answer serves as evidence. Automatic answers require a current corpus rule
  explicitly approved by the operator.
- The surfaces read task history. They do not read or write the corpus, and they write no
  history entry.

## 6. Implementation slices

Each is a ws_orbit task. Slices 1, 2 and 3 are built ([ORB-30028], [ORB-30029], [ORB-30030]).

1. **Read contract.** The `decision.list` parameters and invariants of §2, the summary
   row, the searchable text in the closed projection, and `GET /api/decisions/{id}`. CLI
   help and MCP text change, so the goldens are regenerated.
2. **Knowledge › Decisions.** The sub-tab bar, the route, the list and the detail pane of
   §3. Depends on slice 1. UI review and screenshots under STD-07.
3. **Search kind.** The `decision` kind of §4, the global-search link and the skill
   reference line. Depends on slice 1.

## 7. Concerns & Honest Limitations

- **Chat decisions are not here.** A direction the operator gives in a session never
  becomes a request. F2026-11-581 carries one in its body ("Let it race; fix forward") and
  its curation note leaves the rest as an operator decision nobody raised. This view will
  not show either.
- **Nothing marks an answer as current.** A later answer that goes the other way does not
  change the earlier row. The Same topic list is the only aid, and only 26 of the 244
  baseline requests carried a topic.
- **Most rows cannot say who answered.** Of the 93 baseline answers, 57 were labelled
  `human`, 33 `operator` and 3 `human:<name>`. The view shows the label it has.
- **The view and the corpus can disagree.** The view shows every human answer; the corpus
  shows what a reviewed batch published, which on ws_orbit is nothing so far. This spec
  does not repair that.
- **Block triage is hidden by default, not removed.** It was 84% of the baseline requests and
  held four of the seven answers that left the recommendation.
- **Search is a scan.** It is adequate at hundreds of requests. A workspace with tens of
  thousands needs an index, which this spec does not design.
- **Superseded and expired requests have no closing time.** They sort by when they were
  raised.
- **The name collides.** "Decisions" also names design decisions and the retired decision
  store ([ORB-10726]). The sub-tab's empty state and this spec's §1 say which is meant.
- **Knowledge has lost views before.** The learning panels ([ORB-10736]) and the crew
  memory sub-tab (2026-11-21) were removed. This view adds no store and no write surface,
  so removing it later costs one view and three parameters.

## Task References

- [ORB-30021] — proposes the decision history view, its read contract and the search kind.
- [ORB-30028] — builds the read contract (slice 1).
- [ORB-30029] — builds Knowledge › Decisions (slice 2).
- [ORB-30030] — builds the search kind (slice 3).
- [ORB-35477] — excludes pending act applies from cached closed-history projections.
- [ORB-10726] — retired the design-decision store and its dashboard and search surfaces.
- [ORB-10736] — removed the native learning curation surface.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
