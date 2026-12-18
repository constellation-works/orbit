---
title: "Human decision channel — Design"
owner: claude
created_date: 2026-10-24
updated_date: 2026-12-17
last_validated: 2026-12-17
status: Draft
feature: human-decision-channel
doc_role: design
type: design
summary: "Design: decision-request record, delegated-human authority, email reply authentication, stale guard, triggers and digest for deciding held Orbit work by email; generic plugin-raised requests with an apply callback for distributions and Orbit-plane plugins"
tags: [human-decision-channel, plugins, distributions, routines, blocked-recovery, task-pilot]
paths: ["crates/orbit-core/**", "crates/orbit-types/**", "crates/orbit-common/**", "crates/orbit-tools/**", "crates/orbit-web/src/api/decisions.rs"]
related_features: [plugins, distributions, operator-attention, automation-triggers, routines, state-compatibility, fleet-notices, resident-orchestrator, condition-triggers]
related_artifacts: [ORB-17979, ORB-21089, ORB-22824]
---

# Human decision channel — Design

[ORB-17979] authored this design. This doc specifies the mechanisms behind [1_overview.md](./1_overview.md): the
decision-request record, the delegated-human channel that lets a transport submit a
human's answer without becoming the human, reply authentication, the stale guard,
the reply grammar, triggers, the digest, noise control, and compatibility. §10
lists the ordered implementation slices, all done. §11 records the request
fields, model-answer provenance and veto path for precedent-answered decisions,
with their own slices (the first two implemented). §12 ([ORB-22824]) specifies
plugin-raised requests whose effect is the plugin's own apply tool: request raising,
operator allowlisting, two-phase apply and request-identity notifications are implemented;
`decision-mail` rendering and first downstream adoption remain in §12.11. §12 code
anchors were re-checked at `1d5d716ead` (2026-11-28); symbols are the anchor, and line
numbers that no longer sit on the symbol were dropped. §13 ([ORB-29992]) sends
standing `warn` notices through the channel: the `NoticeStanding` trigger and
`notice_after` are built ([ORB-29998]), as is the digest listing ([ORB-29999]); the
resident wording is built ([ORB-30000]); the transport is not. §9 (Concerns &
Honest Limitations) precedes §10 only because the slice list must close the doc;
CONVENTIONS.md §3 otherwise puts Concerns last.

## Shape

### Decision requests (core)

Core gains one record, `DecisionRequest`: the task, the gate kind
(`block_triage`, `pilot_admission`, `proposed_approval`, `review_approval`), the
allowed answers as stable ids taken from the source of truth that raised the hold
(decision option ids, `PilotAdmissionVerdict` spellings, `approve`/`reject`), a
stale-guard binding (block episode key, pilot `operation_id`, or task revision), an
expiry, and a state (`open`, `answered`, `superseded`, `expired`). Requests are
stored beside the task's own history rather than in a new store, listed through new
read tools, and rendered by the dashboard so the email is never the only place a
hold is visible. §2 specifies fields, states, storage,
and listing.

### Delegated-human channel (core)

The operator registers a named channel once (`email → daniel`). A channel may answer
an *open* request with one of its *allowed* answers and nothing else: no arbitrary
task edits, no status changes outside what the answer itself means, no `--force`.
The apply step runs in core and writes through the existing human path, so the
recorded writer is the human (`is_automation_actor` stays false) while the history
entry and audit row carry the channel provenance (`via email`, request id, token
fingerprint). The plugin never writes the task; it submits a *decision submission*
to one governed core tool, and core either applies it as the human or refuses it.
§3 shows the fit with `CallerProvenance`
(`crates/orbit-common/src/governance/authorization/caller.rs`) and
`GOVERNED_OPERATIONS` (`crates/orbit-common/src/governance/authorization/catalog/operation.rs`).

### Email transport (plugin)

A plugin (working name `decision-mail`) sends over SMTP and polls a dedicated
mailbox over IMAP from a cron routine; credentials and the token-signing key are
plugin secrets. Each outbound mail carries a per-request, single-use, expiring HMAC
token bound to the request id; a reply counts only from an allowlisted sender with
DKIM/SPF `pass` in `Authentication-Results` and a live token. The reply grammar is
deliberately tiny (`1`, `approve`, `reject 2,5`, plus free text kept as the note).
§4–§6 specify authentication, the stale guard with its
refusal table, and the grammar.

### Triggers and digest

A new state-trigger kind fires when a triage records a human decision, so the mail
goes out once per block episode instead of whenever a poll next notices a marker;
pilot holds ride the same kind. A cron routine sends the proposed-task digest and
reminds about still-open requests. §7 gives the choice
and its reasons, and §8 the noise controls (once per episode, batching, quiet hours,
confirmation mail, transport-down behaviour).

### Configuration

| Key | Default | Meaning |
|---|---|---|
| `[decision_channel] enabled` | `false` | Master opt-in, per workspace; nothing is raised or sent while off |
| `[decision_channel] channel` | unset | Registered channel name → human identity mapping (operator-set, host config) |
| `[decision_channel] request_ttl_hours` | `72` | Request (and token) expiry |
| `[decision_channel] digest` | `daily` | Digest cadence for proposed tasks and open-request reminders |
| `[decision_channel] quiet_hours` | unset | Local-time window in which non-urgent mail waits |
| `[plugins.decision-mail] …` | — | SMTP/IMAP endpoints, mailbox, sender allowlist (plugin config schema; secrets via `orbit plugin secret set`) |

### Surfaces

- **CLI/MCP (core):** `orbit decision list|show`, `orbit decision answer` (the local
  equivalent of replying), `orbit decision channel register|revoke`; tools
  `orbit.decision` action `list`, `orbit.decision` action `show`, and the governed
  `orbit.decision.submit` the plugin calls. `orbit.task.show` gains the task's open
  requests.
- **Dashboard:** an open-requests list with the same answer buttons the email offers,
  so email is an accelerator, never the only path.
- **Email:** one message per decision request (or one digest), a confirmation after
  apply, and a refusal reply naming why a decision was not applied.

## Concerns and honest limitations

- **Email authentication is probabilistic at the edges.** DKIM/SPF plus a token is a
  strong combination, but a compromised operator mailbox is a compromised channel;
  the design bounds the blast radius (closed answers, single-use tokens, expiry,
  stale guard) rather than eliminating it. Revoking the channel registration is the
  kill switch and must be one command.
- **Latency is poll-bound.** IMAP polling on a cron routine means decisions apply on
  the poll interval, not instantly. That is acceptable for holds measured in hours
  and is the price of no listener.
- **The `evaluated` pilot verdict does not fit a bare reply.** It needs attached
  evidence; v1 either excludes it from email or treats the reply body as the
  evidence note (§6 decides: body-as-note, artifact
  reference excluded).
- **A new persisted record is a compatibility surface.** The request store rides the
  task history to avoid a new database schema, but the new `StateTriggerKind`
  variant is persisted member state and must follow the enum's
  retain-don't-remove rule ([state-compatibility](../state-compatibility/)).
- **Plugin callback provenance is only partly traced.** At the surveyed revision the
  callback session carries no human writer label, which is what forces the
  core-side apply step; if implementation finds an existing labelled path, slice 2
  shrinks but the governed submit tool stays.

## Phasing

Phases mirror the slice list in §10. Each phase below
is done; the channel stays default-off.

1. **Decision requests in core — done** ([ORB-18175], [ORB-18176]). Record, raising
   from block triage and pilot holds, CLI/MCP/dashboard listing and local answering.
2. **Delegated-human channel — done** ([ORB-18177]). Registration, the governed
   submission tool, and the core apply step with provenance — exercisable from the
   CLI with a test channel.
3. **Trigger and digest plumbing — done** ([ORB-18178], core digest [ORB-18305]).
   The `DecisionRequested` state-trigger kind and the digest query.
4. **Email plugin — done** ([ORB-18304]). SMTP out, IMAP poll in, token
   authentication, reply grammar, confirmation and refusal mail, in the
   `orbit-decision-mail` plugin.
5. **Approvals by email — done** ([ORB-18305], [ORB-18307]). Proposed-task digest
   answers (pilot-gated) and review approve join the allowed scope; the plugin
   sends the digest and accepts batched replies.

Slice 7 hardening is done in core ([ORB-18308]) and in the plugin ([ORB-18309]).
Later extensions of the same record, also done: final-recovery `decide`
([ORB-20629]) and agent-raised questions on human-crew tasks ([ORB-20736]).

Retired: model-answered decisions ([ORB-21089]) were removed with decision assistance in
[ORB-22808] (which removed the model service, model answers and `orbit decision assist`). Requests keep the per-answer risk tier and stored category that work
added; nothing records `answered_by: model` or consults a model before notifying any more,
and model answers already in task history still read. §11
holds the channel changes; the archived
[consumer spec](../_archived/decision-assistance/specs/precedent-decisions.md) holds the
rest.

Implemented in §12.11 slices 1–4, with slices 5–6 remaining: plugin-raised decision
requests (initially sketched in [ORB-22824], re-anchored on [distributions](../distributions/1_overview.md)
and Orbit-plane plugins). Any distribution or Orbit-plane plugin raises a closed question on
a workspace task (or per-plugin holder task) and names an operator-allowlisted apply tool
from its own manifest; the request flows automatically through `orbit attention`, the
dashboard, CLI and the request-identity `DecisionRequested` trigger; a human answers and core runs that tool once with the
answer, never through precedent, and only on the host that owns the task. `decision-mail`
rendering and first downstream adoption remain (§12.11 slices 5–6). §12 holds the
contract, slices and compatibility notes; [4_decisions.md](./4_decisions.md) records the
standing rules.

Resident orchestrators use this channel as their human path
([resident-orchestrator](../resident-orchestrator/2_design.md#3-authority)). A new
`resident_authority` gate carries a manager-relayed authority grant, quoted verbatim, and the
grant applies only when the human answers it. Resident escalations compose the existing
agent-raised requests on human-crew tasks. Slice [ORB-21242] is done.

## Open questions

1. **Token placement: subject, body, or reply-to address?** A `Reply-To` of
   `orbit+<token>@` survives most clients untouched but needs plus-addressing on the
   mailbox; a first-line body token is visible and quotable. [2_design.md](./2_design.md)
   §4 recommends reply-to with a body fallback; the plugin slice confirms against the
   real mailbox provider.
2. **One mailbox for every workspace on dk-server-2, or one per workspace?** One
   mailbox with the workspace named in the token payload is simpler to operate; the
   request id already disambiguates. Per-workspace mailboxes isolate a leak.
3. **Should a digest `approve` batch dozens of proposed tasks at once?** The grammar
   allows `approve 1,3,7`; whether an unqualified `approve` means "all listed" is a
   foot-gun the digest slice must decide explicitly (design says: never).

## 1. Settled decisions, kept

The operator settled four points before this design was written; each one holds, and
the mechanisms below are built inside them.

1. **Core/plugin split.** Core gets a generic decision-request record and a
   delegated-human channel; email is a plugin transport. No SMTP, IMAP, MIME, or
   mailbox vocabulary enters core crates — Orbit stays generic, and a second
   transport later is a second plugin against the same core contract.
2. **Dedicated mailbox, SMTP out, IMAP polled in.** No inbound listener, no public
   webhook; the Orbit server stays loopback-only. Inbound work happens in a cron
   routine the plugin seeds (`job:` → deterministic `plugin.tool_call`), the same
   execution shape every plugin routine already uses
   ([plugins](../plugins/2_design.md) §1).
3. **Closed decision scope.** Blocked `propose`/`report` choices, pilot-hold
   verdicts, proposed approve/reject (digest), review approve. A proposed approval
   from a decision request is screened by the task-pilot preparation and
   admission checks before promotion
   (`crates/orbit-core/src/app/task/decision/answering/option.rs::ensure_proposal_admissible`):
   while a pilot admission hold or an untagged `verified_no_diff` finding
   stands, or the task has no prepared footprint or complexity (empty
   `context_files` or an unassessed complexity; a task tagged `no-diff-expected`
   has neither gap), the answer is refused, nothing is written and the request
   stays open — it never lands in `backlog` with an empty footprint. An eligible
   no-diff deliverable is tagged in the same pilot write as its assessment; that
   tag clears the finding hold, permits its intentionally empty footprint and
   satisfies the complexity check, subject to the other admission checks. A later
   `verified_no_diff` assessment does not reinstate that hold while the task remains
   tagged. The direct operator approval beside
   its warnings stays advisory. No `--force`, no free-form task edits, no
   requeue by email.
4. **Host: dk-server-2**, owner of the workspaces the channel serves. The channel
   registration, plugin install, and secrets all live on that host; a claimed or
   remote run never submits a decision.

No settled decision had to be revisited: the authority gap (§3) is closable inside
the split, because the apply step can live in core behind one governed tool while
the plugin stays a pure transport.

## 2. The decision-request record

### 2.1 Fields

`DecisionRequest` (new, `crates/orbit-types/src/task/decision/request/model.rs`):

| Field | Meaning |
|---|---|
| `id` | Opaque request id (`dr-<random>`); the token binds to it, mail subjects carry it |
| `task_id` | The held task |
| `gate` | `block_triage` \| `pilot_admission` \| `proposed_approval` \| `review_approval` \| `agent_request`; proposed: `model_answer_review` (§11.3) |
| `answers[]` | Allowed answers (the request's options): stable `id`, short `label`, one-line `consequence` (rendered in mail and dashboard); per-answer `risk_tier` (§11.1) |
| `risk_tier`, `category` | The most severe answer tier (§11.1), `unknown` when undeclared; the stored category the request is measured under |
| `binding` | Stale-guard binding (§5): per gate, the episode/operation/revision the request was raised against |
| `raised_by`, `raised_at` | The mechanism that raised it (`block_triage`, `task_pilot`, `digest`, `agent_request`) and when |
| `topic`, `filer` | Agent-raised requests only: an exact-match structured topic (or corpus rule id) and the raising agent's writer label (the per-filer cap counts by it) |
| `expires_at` | `raised_at + request_ttl_hours` (default 72h); the token expires with it |
| `state` | `open` → `answered` \| `superseded` \| `expired` (§2.2) |
| `resolution` | On `answered`: chosen answer id, `answered_by` (a human label, the `precedent` actor, or the `model` actor, §11.2), channel provenance, note text, applied-at, and the precedent or model citation when not human |

Answer ids come from the source that already owns the vocabulary, never invented
per request:

- **Final-recovery `decide`** ([ORB-20629]): the request is self-contained. It carries the
  option ids final recovery's `decide` decision proposes (each with a summary, a
  consequence, an optional field rewrite and an optional action from `requeue`, `re_pilot`,
  `change_crew`, `split`, `reject`, `archive`), the recommended one marked, and `dismiss`
  (leave blocked, stop asking for this episode). Answering an option is one human-attributed
  operation: a comment naming the option and note, the rewrite applied as the field's complete
  new value, the action run, the task moved out of `blocked`, and the request closed. An
  option with neither a rewrite nor an action, an unknown action, or a rewrite equal to the
  current field is refused (`answer_not_applicable`) before anything is written, so the task
  stays blocked and the request open. The same card shape serves `proposed_approval` for
  pilot-warning triage, where an option approves or re-pilots the held proposed task.
  A plain `requeue` option may explicitly accept a single `footprint_unresolved`
  finding. The system triage marker binds the request and eligible answers to the
  operation, audit digest and finding. A human answer rechecks the assessment,
  readiness and remaining holds under the task lock. The admission verdict, comment,
  approval and answer commit together. A generic approval has no such authority.
  `re_pilot` explicitly submits one pilot even without a field rewrite. While a pilot is
  pending or running, that explicit answer is refused (`answer_not_applicable`) and the
  request stays open until the pilot settles. When another answer rewrites the description
  or criteria and leaves a proposed or backlog task with a stale assessment, Orbit requests
  a fresh pilot after recording the answer. Delivery waits for the new assessment. If
  automatic submission fails, the answer stands and the task receives a comment with the
  reason and the operator command to request a pilot. A held warning retains one decision
  across routine windows until answered or explicitly reassessed.
- **Accept a failure handoff:** a block request with a plain requeue option also offers
  **Approve and land** (`land`). This is derived when read, so a request raised just before
  publication and requests stored by older builds gain it without rewriting history.
  It carries the requeue option's sign-off text. Only a human operator can apply it;
  agent sessions and automatic corpus rules cannot. Agents cannot propose `land` in an
  option set. If either current workspace policy
  or the run's captured admission requires review before landing, the answer is hidden
  until an authenticated, passed review certificate covers the exact candidate and task.
  At answer time Orbit requires a stopped run, a failure-handoff receipt for the unchanged
  task, an open non-draft delivery PR into its target branch at exactly the receipt head,
  passed required checks and a clean merge. A refusal names the condition, changes nothing
  and leaves the request open. The local conditions are judged under the task's write lock;
  the forge reads and the merge then run with no lock held, so other task writes and host
  admission never wait on the forge. The merge uses an exact-head lease and normal forge
  protection. Under the task lock again, Orbit re-reads the request and task and saves
  completion, merge evidence, the answering human's sign-off and `decision_answered`
  together, only while the request is open and the task still `blocked`. If a task change
  lands between the merge and that write, the task settles from the merge through
  external-merge settlement instead, the request stays unanswered, and the answer reports
  the merge rather than claiming nothing was applied. A matching `completion.hold` rule is
  recorded and the human approval satisfies it. Requeue keeps its existing behavior. The closed `DecisionAction` enum
  still refuses unknown tags: a build predating `land` cannot deserialize a stored option
  carrying it and cannot silently interpret it as requeue. Existing stored options retain
  their original shape and behavior.
- **Accept open findings and resume the reviewed candidate:** derived when a block
  request is read, for a failure-handoff receipt and for a pipeline-published
  escalation whose failure handoff kept the pull request. It is offered only
  while that candidate still implements the current description and acceptance
  criteria, the latest review leaves at least one finding open, the run has
  stopped, and the candidate can return to the backlog (a pipeline publication
  also needs its required checks green). The answer id is `accept-findings`.
  It requeues with no field rewrite. The acceptance is a `finding_acceptance`
  history event and the answer comment; the description and acceptance criteria
  are unchanged, so the same candidate stays resumable. The next run carries it
  through validation, then landing; any fresh independent review follows that
  run's selected review policy, which may be off. Agents cannot propose this
  answer, and automatic corpus rules cannot choose it.
- **A rewrite that strands a preserved candidate:** when a block option's rewrite
  changes the description or acceptance criteria a preserved candidate implements,
  the offer's label and consequence say the candidate is discarded, on every
  publication path and whether or not required checks are green. Answering
  discards the candidate and closes its pull request instead of refusing because
  of that rewrite. A live run is not discarded; the answer is refused because the
  run has not stopped, and that refusal is judged on the unchanged task. The
  dashboard shows a refused answer on that decision's card and keeps it when
  the task detail is rebuilt, until the operator dismisses it or it expires.
  An option that does not change the specification keeps the existing refusal
  when the candidate cannot be resumed.
- **Block triage `report` / final-recovery escalation:** answers are `done` (the
  `human_action:` the readout carries,
  `crates/orbit-core/src/app/task/blocked_recovery/readout.rs`, has been
  performed; requeue through the normal final-recovery path) and `dismiss`.
- **Pilot admission:** the `PilotAdmissionVerdict` spellings
  (`approve_anyway`, `clear`, `evaluated`; `rescope` is excluded — it edits
  criteria, which is a free-form edit). A duplicate or already-landed hold
  offers and accepts only `approve_anyway` and `clear`: `evaluated` does not
  override those findings, and an answer that cannot resolve the hold is
  refused before the request is consumed. A stale assessment raises no
  request: only a new pilot resolves it, so it is surfaced for a repilot
  instead, and an older request still open for it refuses every answer. The answer records the same
  `TaskDecision::PilotAdmission` history entry a verdict comment records, against
  the hold's `operation_id`, so `operator_resolution`
  (`crates/orbit-core/src/app/task/pilot/admission/backlog/handoff.rs`) accepts it
  unchanged.
- **Agent request** ([ORB-20736], `orbit.decision` action `raise`): an agent puts a multiple-choice question
  on a task assigned to a human crew. It carries two to four plain answers `1`..`4` (one-line
  label and consequence), the one the agent recommends first as `1`, and no rewrite or action.
  It is task-scoped: no store, table or precedent lookup; the record is the task's history.
  Raising is bounded: the same open question (case- and spacing-insensitive, same topic)
  returns the existing request, a task holds one open request, and all open agent-raised
  requests—plain requests and act requests—are capped independently at 20 per workspace and
  5 per resolved filer label. For raises with an MCP origin session, that session is separately
  limited to 5 open requests across those request types. A cap refusal creates no new decision
  request. Orbit retires ended auto-filed act holders before checking the caps, so a refusal may
  coincide with cleanup that archives an existing holder whose request expired or was superseded.
  Only the operator answers (an agent label is refused `caller_not_allowed`): the answer
  records who, when and which option, comments the option's consequence, moves the human-crew
  task to `done` as the operator (the human-crew bypass) and so satisfies its `blocked_by`
  dependents. An answer that changes lasting behaviour is carried by the task it unblocks into
  the owning doc, config or code.
- **Proposed / review approval:** `approve` / `reject`, applied through the
  screened approval / the existing reject path. A proposed `approve` first
  passes the pilot preparation and admission screening above; a review
  `approve` keeps its current guards.

### 2.2 States

- `open` — raised, unanswered, binding still current.
- `answered` — an allowed answer was applied; terminal. `resolution` records what
  was applied, by whom, through which channel.
- `superseded` — the binding stopped matching before an answer arrived (new block
  episode, newer pilot assessment, task moved, a human answered on another
  surface). Terminal; a late reply is refused under §5.
- `expired` — `expires_at` passed while open. Terminal; the digest may re-raise a
  fresh request for a still-held task (§7), which is a new request with a new
  token, never a revival.

Transitions are computed, not just stored: any read of an `open` request re-checks
its binding against the task, so a request whose hold evaporated reads as
`superseded` even if no sweeper ran. This mirrors how `PilotAdmissionHold`
(`admission.rs:30`) is derived from the latest assessment rather than stored as a
flag.

### 2.3 Storage

Requests are task-history entries, not a new store. Raising appends a
`decision_requested` history entry carrying the full record as its structured note
(the `operation_id` field holds the request id); answering appends
`decision_answered` referencing it, beside the history entry the answer itself
produces (the pilot verdict, the triage application, the approval). Supersession
and expiry need no write — they are derived on read (§2.2). This gives three
properties for free: the request travels with the task record everywhere the task
goes, publication and sync need no new table, and the audit trail a reviewer reads
is the same history they read today.

Workspace listings read each unproven task once through the lightweight
bundle snapshot (task, comments and history together). Artifact payloads are
verified against that manifest without reopening the bundle, preserving corruption
warnings. The registry keeps derived, whole-bundle-stamp-bound projections,
including summaries for tasks whose requests
are all closed. Fresh processes reuse those projections; tasks with an open
request are read live, regardless of task status. Changed stamps, a different
projection context (tool registry, typed-decision boundary or native OS), or a
clock earlier than the observation invalidate the proof. Corrupt bundles never
produce a proof, so warning-tolerant listings keep reporting them.

A derived request-owner index resolves an observed opaque request id to its task;
showing or answering it reads that task and rechecks its effective state. A
missing or stale owner entry falls back to discovery, including legacy requests
that predate the index. Cache writes are opportunistic and never authority: a
read-only registry, a busy writer or lost cache rows merely costs another scan.
The registry cache schema is an additive migration;
the request record remains compatible with older readers
([state-compatibility](../state-compatibility/)).

The token's single-use marker is the `decision_answered` entry itself plus a
`decision_token_consumed` entry written on any *refused-after-authentication*
submission (§4), so replay detection is a history lookup keyed by request id and
token fingerprint.

### 2.4 Listing and surfaces

The bounded history view follows [ORB-30021], which proposed listing closed requests under
Knowledge and searching their projections. Pending act applies stay out of the closed-history
cache as recorded in [ORB-35477].

- `orbit.decision` action `list` (CLI `orbit decision list`): open requests, filterable by
  gate and task; `orbit.decision` action `show` renders one request with its answers and
  binding. Both read-only, agent-callable — an agent may *see* that a human is
  being asked; it may not answer.
- `orbit.task.show` gains `open_decisions[]` (id, gate, answer ids, expiry) so any
  surface already showing the task shows the hold. Its compact entries include the
  binding, and dashboard summary rows carry open requests as well. The dashboard
  presents a current revision-bound decision in place of task approval; its approval
  endpoint refuses until that decision is answered. Other status changes retain
  their normal supersession behavior.
- Dashboard: the task view renders the request with one button per answer; a
  workspace-level open-requests list aggregates them. Answering there is the
  existing human path and supersedes the email token.
- Built ([ORB-30028]): the bounded read contract of
  [specs/decision-history.md §2](./specs/decision-history.md#2-the-read-contract).
  `list` takes repeatable `state` and `gate`, `q`, `projection` (`full` or `summary`; the dashboard also takes `board`, §14),
  `limit` and `offset` on the CLI, the MCP tool and `GET /api/decisions`; a listing that
  includes a closed state is newest first and pages at 50 by default, reporting `total`
  and `truncated`. The closed projection carries each request's summary row and
  searchable text. An unscoped listing (no `task_id`) serves a task from that projection,
  without reading its bundle, only while the bundle's stamp and projection context hold, every
  request on it is closed, none is a `plugin_request` and none is an `act_request` with an act
  still `pending`. A task-scoped read, a claimed worker (whose task records the drain owner
  holds, with no local stamp), and a task with an open, `plugin_request` or pending-act record
  read the bundle each time; a corrupt bundle never yields a projection.
  `GET /api/decisions/{id}` serves the `show` form read-only. Built ([ORB-30029]): the
  dashboard's Knowledge › Decisions view on top of it, read-only. Built ([ORB-30030]):
  `orbit.search` kind `decision`, a read-only scan of those projections.

Workspace decision listings and digests omit corrupt task bundles and return
per-task `warnings` when the results are partial. The CLI displays those warnings;
`GET /api/decisions` includes them beside `items` and `total`. A task listing that
projects `open_decisions` retains a damaged task's row with that field set to
`null` (unknown), plus a warning; `[]` still means no open decisions. Task-list
CLI warnings go to stderr, preserving its JSON record array. Explicit single-task
reads, request lookup and answering stay strict. I/O and authorization failures
still fail the operation.

The persisted freshness proof uses the stamps of the bundle directory, its
`task.yaml` envelope, its `artifacts` and `artifacts/files` directories, and its
`events.jsonl` and
`comments.jsonl` logs, taken without reading them before a clean bundle read.
Later scans reuse a closed projection while that stamp and its projection
context hold. Any store write to the bundle (a raised, answered or
reopened request, a status move, a comment, an artifact) moves the stamp, so the
next scan reads it again. A bundle the store cannot stamp is read every time.
Corruption the store writes, such as a removed artifact blob, also moves the
stamp and still warns. An out-of-band in-place edit to the `task.yaml` envelope
changes its size, modification time, device or inode, so the next scan reads
the bundle. An out-of-band in-place edit to a document, the manifest or a blob,
or a change inside a legacy nested artifact directory, stays unseen until the
bundle's next store write. Starting a fresh process retains unchanged proofs;
only a missing or invalid proof, or an open request, requires a bundle read.
[ORB-21835] introduced the stamp proof for the Tasks waiting count.

## 3. Delegated-human authority

### 3.1 The gap, precisely

A decision counts as human today through one funnel: `update_task_as_human`
(`crates/orbit-core/src/app/task/update/entry.rs`) sets
`operator_decision_authority: true` and an explicit human `actor_label`; the bare
CLI and the dashboard are its only callers. Everything downstream keys off the
persisted writer label: `operator_resolution` drops a resolution whose writer
`is_automation_actor` (`crates/orbit-types/src/identity/actor.rs:308` — `system`,
`task-pilot`, machine ids, agent families). A plugin backend's callbacks are
confined to `permissions.orbit_tools` ∩ grant
([plugins](../plugins/2_design.md) §4) and, at the surveyed revision, the callback
session (`crates/orbit-tools/src/plugin/callback/session.rs`) asserts no human
writer label — a plugin calling `orbit.task.update` writes as automation and its
"decision" is correctly ignored. The design therefore does **not** teach the plugin
to write as the human. It adds one core tool whose whole job is to receive an
authenticated submission and apply it *in core*, through the human funnel, when —
and only when — every check in §3.3 passes.

### 3.2 Channel registration

The operator registers a channel once, on the host, from the interactive CLI:

```
orbit decision channel register email --human daniel --plugin decision-mail
orbit decision channel revoke email
```

The registration is host config (not workspace config a task could carry): channel
name, the human identity it speaks for, and the plugin namespace allowed to submit
through it. Registration is the consent moment, like `orbit plugin enable --grant`;
revocation is immediate and also invalidates outstanding tokens (§4 keys tokens to
a registration epoch). `orbit decision channel list` shows registrations.
Registering requires the operator surface — it is refused from an agent envelope
and from any plugin callback, so no running code can mint itself a human.

The store is one file, `<global_root>/state/decision-channels/channels.json`,
written through a staged file in the same directory, and every registration in it
carries its channel's token key (§4). The directory is therefore a host secret
like the plugin secret store: every plugin child is denied reading it, whatever it
was granted (`orbit_tools` grants read access to the global root), and every
sandboxed agent launch masks it for reads and writes, created before launch so a
later registration stays hidden ([plugins](../plugins/2_design.md) §4.3,
[policy sandbox](../policy-sandbox/2_design.md)). Core refuses a hidden store as
not visible rather than reading it as "no channel registered". On Unix an
existing store is also validated before any key is parsed: a linked or non-directory
store directory, a linked or non-regular state file, a foreign owner, or a mode open to
group or world is refused (`STD-05@1 §R9`) with a reason that names the path and the
fault, never contents; an absent store still reads as empty. Every channel
read and write, the digest and submission included, runs where the store is
visible: the operator CLI, or the host process that spawned the calling backend.
A backend reaches its `orbit.decision.digest` and `orbit.decision.submit`
callbacks through a host route, sandboxed or not: when the call's ceiling
admits either tool, the host passes the child one end of a socket pair beside its
callback credential, and the child's nested `orbit` hands the call back over it
instead of opening the store. The host answers only those two tools for the
session it minted, through the same dispatch, ceiling, governed row and audit as
any identified callback, so the §3.3 caller and channel binding checks run
unchanged; a confined child itself still cannot read the store.

### 3.3 The submission tool and the apply step

One new governed operation, `orbit.decision.submit`, joins `GOVERNED_OPERATIONS`
(`crates/orbit-common/src/governance/authorization/catalog/operation.rs`) with a narrow
row: callable by the registered plugin's callback session and by the operator CLI
(for testing a channel), never by an agent session. Authorization alone grants
nothing decision-shaped; the tool then checks, in order:

1. The named channel is registered, unrevoked, and bound to the calling plugin.
2. The request exists, is `open`, and its binding still matches (§5).
3. The submitted answer id is in the request's `answers[]`.
4. The transport evidence the plugin attaches (sender, `Authentication-Results`
   verdicts, token) verifies under §4. Core verifies the token HMAC itself —
   the plugin presents evidence, core judges it.

Only then does core apply the answer through the same code the human surface uses
(`update_task_as_human` for triage/pilot answers; `approve_task` for approvals),
with the registered human's label as writer and a provenance suffix the history
entry and audit row both carry: `via decision-channel email (request dr-…, token
sha256:…)`. The writer label stays a human label — `is_automation_actor` is false
for it, which is the point — while provenance keeps the channel distinguishable
from a dashboard click forever. `CallerProvenance`
(`crates/orbit-common/src/governance/authorization/caller.rs`) gains no variant:
the *caller* is still a plugin callback session (`Session` provenance, plugin
capabilities); what is new is that this one operation, after its own checks,
performs a human-attributed write. Keeping provenance untouched avoids re-opening
every `authorize` call site, and the audit record states both facts (plugin caller,
human writer, channel) instead of collapsing them into one misleading label.

What this deliberately does not do: the channel cannot edit fields, move statuses
beyond the answer's own meaning, answer a request that was never raised, or widen
an answer set. `orbit.task.update` and `force_update_task_with_identity` stay
exactly as closed to plugins and agents as they are today. The guard test the
implementation must carry: an agent-envelope caller and an unregistered plugin
caller submitting a well-formed answer to an open request are both refused, and a
pilot hold so "answered" remains held.

## 4. Reply authentication

An approval admits agent code execution, so the reply is authenticated as a
credential, in layers; every layer must pass.

1. **Per-request token.** When a request is raised, core mints
   `token = base32(HMAC-SHA256(channel_key, request_id ‖ task_id ‖ epoch ‖ expires_at))`
   truncated to 26 chars, rendered into the mail (§6). The key is generated at
   channel registration and held as a plugin secret
   (`orbit plugin secret set decision-mail channel_key`, delivered per call in
   `context.secrets`, never in argv, env, logs, or the manifest —
   [plugins](../plugins/2_design.md) §3) *and* mirrored to core's channel store at
   registration, because core verifies (§3.3 step 4) and must not take the
   plugin's word for it. The bound plugin's only copy is `context.secrets`; the
   store is denied to every plugin child and masked from agents (§3.2), so the
   mirror never reaches another plugin. Rotation: `orbit decision channel rotate-key email`
   bumps `epoch`, invalidating every outstanding token; open requests are
   re-mailed by the next digest under fresh tokens. Routine rotation is an
   operator habit the runbook sets (suggested: on any suspicion, and at least
   yearly); revocation (§3.2) is the stronger form.
2. **Single use.** A token that has produced an apply — or a post-authentication
   refusal — is consumed (§2.3). Reuse is refused and alerted (§5), never applied
   twice; this also makes a forwarded mail inert after the real reply lands.
3. **Expiry.** The token dies at the request's `expires_at` (default 72h). No
   grace period: an expired reply gets a refusal mail naming the dashboard path.
4. **Sender allowlist.** The envelope-and-`From` sender must be on the channel's
   allowlist (plugin config, e.g. the operator's addresses). Anything else is
   dropped by the plugin before it ever calls core — cheap, and keeps core's
   refusal log signal-only.
5. **DKIM/SPF.** The plugin reads `Authentication-Results` as stamped by the
   mailbox provider and requires `dkim=pass` *and* `spf=pass` with alignment to
   the allowlisted domain; it forwards the raw header in the submission and core
   re-checks the verdict strings. A provider that does not stamp
   `Authentication-Results` cannot serve as the channel mailbox — stated plainly
   in the plugin's install docs, because silently skipping this layer would
   reduce authentication to "knows a token from a possibly-forwarded mail".
6. **Binding.** The token names one request; the reply's answer is interpreted
   against that request only. A token pasted into a reply about another task
   answers the token's request or nothing — there is no free-floating "approve".

Header hygiene: the plugin uses the topmost `Authentication-Results` whose
authserv-id matches the configured provider, ignores any below it (attacker-added
headers sit below the provider's stamp), and rejects on `dmarc=fail` even if DKIM
or SPF alone passed.

## 5. Stale guard and refusals

The binding (§2.1) is what makes a slow reply safe. Per gate, the request binds to:

| Gate | Binding | Superseded when |
|---|---|---|
| `block_triage` | Block episode key (the latest transition into `blocked`; older requests also carry the `episode=` a retired `blocked_task_triaged` marker recorded) | Task left `blocked`, a new episode began, or a human touched the task after the block (the same exclusion triage candidacy uses) |
| `pilot_admission` | Pilot `operation_id` of the holding assessment | A newer assessment landed, or an operator verdict already resolved that `operation_id` |
| `proposed_approval` | Task revision + `proposed` status | Status moved, or description/criteria changed since the digest rendered |
| `review_approval` | Task revision + `review` status + candidate identity | Status moved, or a new candidate replaced the reviewed one |
| `agent_request` | Task revision + the task's status at raise | Status moved, or description/criteria changed since the raise |

Core judges the binding, state, expiry and allowed answer on a fresh read of
the task under its write lock, and applies the gate's effect and records
`decision_answered` under that same lock. An edit that lands after an answer
looked its request up, but before the answer applied, therefore refuses the
answer as `request_superseded` with nothing applied; the token it carried is
not consumed by that refusal, and presenting it again is refused the same way.
A review approval's effects on other records (resolved frictions and tasks)
run only after the lock is released.

Every refusal writes nothing to the task beyond, where noted, a history marker, and
produces a refusal reply mail (rate-limited per §8) so the human learns the answer
did not land — silence after a decision mail is the failure mode this design most
avoids. The named refusal cases:

Decision refusals expose their named kind in CLI `--json`'s `code` and MCP
`structuredContent.code`, including `request_not_found` for a missing request in
show, answer and submit. Clients match that code rather than parsing the message.
`dkim_verification_unavailable` means the same submission can be retried after the
verifier recovers; it consumes no token. Other codes require a corrected answer,
channel, credential or fresh request as described below.

| Case | Expected behaviour |
|---|---|
| **Forged or unknown sender** (not allowlisted, or DKIM/SPF/DMARC not `pass`) | Plugin drops the message, logs sender + verdicts, no core call, no reply mail (never confirm to a forged sender that the mailbox is live). A digest of drops surfaces in the plugin's status panel. |
| **Reused token** | Core refuses `token_consumed`; refusal mail to the *allowlisted* address (not the sender of the replay) warning that a consumed token was presented again; the original answer stands. |
| **Expired token** | Core refuses `request_expired`; refusal mail explains the request lapsed and links the dashboard list; if the task is still held, the next digest re-raises with a fresh token. |
| **Task moved off the episode/revision** (superseded) | Core refuses `request_superseded`, naming what changed in the refusal mail ("task was re-triaged", "newer pilot assessment", "already answered on the dashboard by …"). Nothing applied; the human decides on the *current* hold via its own request. |
| **Answer not in the allowed set** (bad number, unknown word, `rescope` by email) | Core refuses `answer_not_allowed`; the token is *not* consumed (a typo must not burn the credential); refusal mail re-lists the allowed answers and invites a corrected reply until expiry. |
| **Unparseable reply** (no answer token found) | Treated as `answer_not_allowed` with the grammar shown; token not consumed. After three unparseable replies to one request, stop replying about it (loop guard) and note it in the next digest. |
| **Channel revoked / key rotated since mailing** | Core refuses `channel_revoked` / `token_consumed`-class refusal; no apply. Open requests wait for re-mailing under the new epoch. |
| **Unknown request id / malformed token** | Dropped like a forged sender: no reply mail. A structurally valid token for a *deleted* task gets `request_superseded`. |

Two refusals consume the token (successful apply, and any authenticated submission
whose binding or channel check fails), because in those cases the legitimate reply
has demonstrably arrived and been judged; parse-level refusals do not, because no
decision was expressed yet.

## 6. Reply grammar and message shape

Outbound mail (plugin-rendered from the request record):

- Subject: `[orbit] decision needed: <task title> (<task id>) [dr-…]`.
- `Reply-To: orbit+<token>@<mailbox domain>` where plus-addressing is available;
  the token is repeated as a first body line (`orbit-token: <token>`) as the
  fallback for clients or providers that strip it. The plugin accepts either,
  requiring exactly one token total.
- Body: what is held and why (the triage blocker quote, the holding pilot
  findings, or the approval summary), then the numbered answers with
  consequences, then "reply with just the number (or word); anything after the
  first line is kept as your note." A dashboard link closes the mail.

Inbound grammar, applied to the first non-quoted line of the reply body (quoted
history and signatures below `-- ` are ignored):

```
reply     := answer ("," answer)*        # digest mail only may carry several
answer    := <n> | <word>                # the printed number, or the answer word
word      := approve | reject | approve-anyway | clear | evaluated | done | dismiss
```

- `1`, `approve`, `reject 2,5` are all valid. Numbers index the answers as
  printed *in that mail*; words map to answer ids case-insensitively,
  `-`/`_`/space-insensitively (`approve anyway` ≡ `approve-anyway`).
- Everything after the first line is the **note**: stored in `resolution` and the
  history entry as the human's evidence text. For the pilot `evaluated` verdict,
  which today needs evidence after the header line
  (`stated_verdict`, `admission.rs`), the note *is* that evidence and an empty
  note is refused as `answer_not_allowed` with a re-listing. An `evaluated`
  answer whose evidence must be an *artifact reference* is out of scope for
  email v1: the mail for such a hold offers `approve-anyway`/`clear` and directs
  `evaluated` to the dashboard, rather than inventing an attachment contract.
- In a digest mail (§7), answers are per-item (`approve 1,3`, `reject 2`); an
  unqualified `approve` in a digest reply is refused as ambiguous — "all listed"
  is never inferred. In a single-request mail, bare `approve` is unambiguous and
  accepted.
- Attachments are ignored entirely. HTML-only replies are read through their
  `text/plain` alternative; a reply with no readable text part is unparseable.

## 7. Triggers and the digest routine

**Decision: add a new state-trigger kind.** `StateTriggerKind`
(`crates/orbit-types/src/workflow/automation/members.rs`) gains
`DecisionRequested`. Each open decision request is one member. A plugin-seeded
state routine on this kind runs the mail job. That member settles when its own
request leaves `open`, or when the notification for that request's fingerprint
is assessed. A second open request on the same task is a second member (§7.1).
It is not folded into the first, and the digest does not stand in for it.

Why not poll the existing markers (`pilot_warning_triaged`, and the retired
`blocked_task_triaged`)?

- The markers record that *triage* happened, not that a *decision is owed*:
  `propose` and `report` owe one, a `mechanical` requeue does not, and the marker
  alone forces every consumer to re-derive that from comment text.
- Polling has no exactly-once story. The state-trigger machinery already owns
  debounce, per-member settlement, retries, and the batching the noise rules need
  (§8); a plugin poll would rebuild them worse, per transport.
- The trigger keys off the request record (§2), so pilot holds, approvals, and
  future gates ride the same kind instead of one marker per source.

Costs, accepted: `StateTriggerKind` is a closed, persisted enum whose existing
comment shows the discipline — variants are retained for persisted-state
compatibility even after retirement (`ExecutionFailed`). Adding `DecisionRequested`
is the compatible direction (new definitions name it; old member state never
contains it), but it is forever: the variant, its observation query (§2.4's open
list), and its settlement rule become core maintenance. That is the right trade —
the alternative smears the same logic across every transport plugin.

### 7.1 Request-level notification identity

The member key is the request id, not the task id. The fingerprint is that same
request id. `task_ids` carries the one task the request sits on, and the
evidence keeps `task_id`, `request_id`, `gate` and `binding`. The observation
fold stores pending, assessed and failed members by that key (`absorb` in
`crates/orbit-automation/src/members/observe.rs`). Two open requests therefore
stay two entries. The fold stays one entry per key. A shared task key is what
overwrites the earlier pending entry in one pass, and what lets an already
assessed sibling remove the other pending entry on a later pass, because
`pending.remove` names that shared key.

**Both stay pending.** One pass over two open requests on one task emits two
members. Each remains pending under its own key until that request settles or
is assessed. A batch may carry both. Assessment, release and retry stay per
member: `decision_outcome` already walks `attempt.members()`.

**Settlement does not mask a sibling.** A request that leaves `open`
(answered, superseded, expired or withdrawn) releases its own member. The
release is not an assessment, so a later reopen of that same request id can
notify once. An attempt that is still running stays in flight. When it stops,
`decision_outcome` classifies each member on its own: a request that has left
`open` is released, and a request that is still open is assessed only when the
run completed. A sibling is not released or assessed because the other member
was. A later observation of an assessed open request does not enter pending
and does not start another attempt. The assessed-fingerprint match removes
only that key. It does not remove a sibling's pending entry, and it does not
notify the sibling again.

**Reopen.** `orbit decision reverse`, and a veto that re-opens the same request
id, find no assessment left from the closed episode, so that request notifies
once. A sibling already assessed at its own fingerprint is not notified again.
A sibling still pending stays pending. A re-raise that returns the same open
request (`deduplicated: true`, same revision) is the same key and the same
fingerprint. If it was already assessed it stays assessed. If it was pending it
stays that pending member.

**Supersession.** A new revision, a withdrawal, a manifest change or a task
close makes that request leave `open`, so only its member is released. The
replacement request has a new id, becomes pending once and notifies once.
Other open subjects on the same task keep their pending or assessed state.
Closing the task releases every open request on it because each left `open`,
not because one sibling cleared the others. Retiring a generic approval
releases only that approval's member (§12.3).

**The digest is not the immediate route.** `orbit.decision.digest` still
returns raised approvals and requests inside the 24-hour expiry window. A
second live subject, including both subjects on a `someday` holder, is
observable as soon as it is open, through its own `DecisionRequested` member.
The digest may remind about one of them later. It never creates the other's
notification.

**Which tasks are observed.** The kind continues to observe every open request
on a task in `blocked`, `backlog`, `proposed` or `review`. It also observes a
`someday` holder tagged `plugin-request:<ns>`, and any other open task that
has an open `plugin_request` (a task-form subject on `in-progress`, for
example). Non-plugin requests outside those four statuses stay unobserved.
With the channel disabled the kind emits nothing and retains no member.

**Retirement across pages.** `observable` for this kind reports a key only
when the channel is enabled and that request id still reads `open`, resolved
through the request-owner index (§2.3) and a live recheck. A task id is not a
decision-member key, so it is not observable. Absence from one observation
page does not settle a request the host still reports as open.

**Migrating state from a task key.** Persisted member state may still
hold a pending or assessed record under the task id, which is what the trigger
emitted before this rule. The observed-key set also keeps every `task_ids`
entry, so that leftover is not dropped merely because the new members name the
task. Before the fold, a decision-specific preparation on the member host
rewrites those records according to their state. `absorb` itself does not
change. If a legacy pending member's fingerprint equals an open request id on
that task, preparation rekeys it to that request id using the newly observed
member's current task, evidence and fingerprint, while preserving the legacy
member's `first_seen` and unchanged-fingerprint `changed_at`. It remains
pending and eligible for notification; migration does not count as a send or
assessment, and the normal debounce clock decides when it can fire. If a legacy
assessment's `resulting_fingerprint` equals an open request id, preparation
rekeys that assessment to the request id and preserves its assessment, so the
request does not notify again. Both matching cases remove the task-id record.
Every other open request on the task is a new member and notifies once. A
task-id record whose pending fingerprint or assessed resulting fingerprint
matches no open request is removed and suppresses nothing.

**Raising.** Requests are raised by the mechanisms that create the hold, in the
same write. Final recovery's `decide` and ordinary `escalate` decisions publish
the request, typed outcome and comment together. The request binds to the
current block episode or the transition created by that commit, regardless of
digest settings. Replaying the run's recorded outcome skips another raise.
Pilot admission raises when a hold is first derived for an `operation_id`.
The digest routine raises for `proposed` tasks while `[decision_channel] enabled`,
idempotently per task, gate and binding.

**Digest.** A cron routine (plugin-seeded, default daily 08:00 host-local,
`enabled: false` until the operator turns it on) calls a plugin tool that lists
`proposed` tasks without an open request plus every still-open request nearing
expiry, raises what's missing, and sends one digest mail: proposed tasks first
(title, one-line summary, pilot state), then open-request reminders. Digest
answers follow §6. The digest is also the re-mail path after key rotation or
expiry — there is no separate reminder machinery.

Core's half of that call is one governed operation, `orbit.decision.digest`
(CLI `orbit decision digest --channel <channel>`), implemented in slice 6. One
call raises what's missing and returns the whole digest: for every `proposed`
task without an open `proposed_approval` request — and every `review` task
without an open `review_approval` request — it raises one open request,
idempotently per (task, gate, binding), with answers `approve`/`reject` and
`raised_by: digest`; then it returns those requests beside every still-open
request expiring within **24 hours** (the digest window), split into
`requests` (the digest), `raised` (what this call raised) and `expiring`.
`expiring` leaves out a legacy `model_answer_review` request and any
`proposed_approval` or `review_approval` request on a task with an open
`plugin_request`; the digest skips such a task for approval requests too. A
second call raises nothing new and returns the same request ids. The approval
binding's revision is the task's spec digest — its description and acceptance
criteria hashed — not `updated_at`: appending the raise itself moves
`updated_at`, which would supersede every approval request as it was raised,
while the spec digest changes exactly when what the digest rendered changed.
`review_approval` additionally binds the candidate identity the task history
currently names (the latest held candidate or review-gate note candidate), so
a replacement candidate supersedes it. The operation is governed like
`orbit.decision.submit`: callable only by the named channel's bound plugin
through its callback session or by the operator, never by an agent session
(`caller_not_allowed`); a plugin the channel is not bound to, and an
unregistered or revoked channel, are refused (`channel_not_registered`,
`channel_revoked`) and nothing is raised. With `[decision_channel]` disabled
the digest raises nothing, writes nothing and returns no requests. The optional
`notices` list follows the standing-notice selection in §13.2: readable,
effective-open `warn` notices from non-operators, excluding resident
status-line notices, ordered oldest first, with their `id`, `title`,
`workspace`, optional `linked_task` and elapsed `age_seconds`; ties use notice
id. The field is omitted when no notice qualifies, `notice_after` is `off`, or
the decision channel is disabled (§13.5). Rendering, batching, quiet hours and
multi-answer parsing stay the plugin's (§6, §8).

## 8. Noise control and transport failure

- **Once per episode.** One notification per open request. For the original
  gates that is still one open request per (task, gate, binding). A second open
  subject on the same task is a second request and gets its own notification
  (§7.1). The member settles on notify. A task that blocks three times gets at
  most one mail per episode, and only the digest ever repeats a still-open
  request. Assessing or releasing one request does not notify or clear a
  sibling.
- **Batching mode.** `[decision_channel] digest = immediate | daily | off`:
  `immediate` mails each request as raised; `daily` (default) holds non-blocked
  gates for the digest and sends blocked-task requests immediately (a blocked
  task is stopped work; a proposed task is unstarted work). `off` means requests
  exist on the dashboard only.
- **Quiet hours.** `[decision_channel] quiet_hours = "22:00-07:00"` defers sends
  to the window's end; expiry is computed from send time so a deferred mail never
  arrives pre-expired.
- **Confirmation.** Every apply sends a short confirmation (task, answer, new
  state) — batched into the next digest when several digest answers land at
  once. Refusals reply per §5, rate-limited to one mail per request per hour.
- **SMTP down.** Send failures retry with the routine's normal backoff; the
  request stays `open` and un-notified, visible on the dashboard, and the plugin
  status panel shows the transport error. No request is ever marked answered or
  dropped because mail failed.
- **IMAP down / auth failure.** The poll tool fails its run visibly (routine
  history + status panel) and retries next tick; messages accumulate in the
  mailbox and are processed in arrival order on recovery, stale-guarded as
  usual. A prolonged outage therefore degrades to "decisions apply late or
  expire", never to "decisions apply wrongly".
- **Mailbox hygiene.** The plugin processes only messages to its own address(es),
  marks handled messages seen and files them to a processed folder, and never
  deletes mail it did not understand — an unparseable human mail stays for
  eyeballs.

## 9. Concerns & Honest Limitations

- **The mailbox is part of the trusted computing base.** DKIM/SPF verdicts are
  the provider's assertion; a provider that stamps them dishonestly or a
  compromised operator mailbox defeats layers 4–5 of §4, leaving the token and
  the closed answer set as the remaining bounds. That is still a materially
  smaller surface than "any mail can move a task", but it is not equivalent to
  sitting at the dashboard, and the design does not pretend otherwise.
- **Core judges evidence the plugin gathered.** Core re-checks token and verdict
  strings, but without the raw message it cannot independently verify DKIM — it
  trusts the plugin to forward the provider's header faithfully. The containment
  is structural: the plugin is operator-installed and grant-bound, the answers
  are closed, and a lying plugin could already do damage within its other
  grants. Slice 7 narrows this: a submission may carry `raw_message` (at most
  262144 bytes, 256 KiB), and when it does core verifies the DKIM signature
  itself — selector key from DNS, body hash, signed-header signature, and
  relaxed alignment of the signing domain with the sender's domain — refusing
  `dkim_verification_failed` when its own result contradicts the forwarded
  verdicts. A channel registered with `--require-dkim-verification`
  (`require_dkim_verification`, off by default) refuses a submission without a
  raw message as `dkim_verification_required`; with the switch off and no raw
  message, submission is exactly as before. A DNS lookup failure refuses as
  retryable `dkim_verification_unavailable` and consumes nothing; an oversized
  raw message refuses as `raw_message_too_large`. The verification runs before
  any answer is applied or its token consumed. Both tool ingress and CLI
  `--raw-message` forwarding preserve the message exactly, including trailing
  spaces and CRLF significant to DKIM simple body canonicalization. DNS runs before
  the channel store lock is taken, with a 5-second per-nameserver timeout, so
  it never blocks revoke or rotate. Dependency choice: RSA-SHA256 verification
  reuses the `rsa` crate already in the workspace for release-signature
  verification (public-key verification only — see the RUSTSEC-2023-0071 note in
  `deny.toml`), and TXT lookups use a minimal UDP client over the standard
  library against the host's `/etc/resolv.conf` nameservers, behind an
  injectable resolver trait for tests. No new DNS crate was taken: a single TXT
  query shape needs no general resolver, and keeping the supply chain unchanged
  (licenses and advisories already reviewed in `deny.toml`) outweighs a
  dependency's broader resolver machinery. Only `rsa-sha256` signatures are
  verified; `ed25519-sha256` and ARC remain out of scope.
- **History-scanned listing is a deliberate simplicity tax.** Listing open
  requests scans task histories until volume proves otherwise; on a workspace
  with very long histories the trigger observation inherits that cost.
  Batch/debounce defaults must be set with the scan in mind.
- **Email is a lossy, quotable medium.** Tokens sit in inboxes and quoted
  threads. Single use, expiry, binding, and epoch rotation bound a leaked
  token's value to one answer on one already-held task, but the operator's mail
  retention is outside Orbit's control.
- **Two humans, one channel.** The registration maps a channel to one human.
  Shared-mailbox teams would need per-sender identity mapping, which v1 refuses
  rather than half-supports: an allowlisted sender who is not the registered
  human is refused `answer_not_allowed`-class with an explanation.
- **Compatibility.** Additive surfaces only: new history events, new tools, a new
  enum variant, new optional fields on `orbit.task.show`. The 30-day compat
  window for internal/CLI/MCP surfaces is honoured by keeping every existing
  shape byte-stable and gating all new behaviour behind
  `[decision_channel] enabled = false`. Plugin protocol impact: none in slices
  1–3; the email plugin (slice 5) uses existing secrets, routines, and callback
  machinery — if it turns out to need a host-API addition, that is called out as
  its own slice with its own compat note, not folded in silently. The persisted
  `DecisionRequested` variant follows the retain-don't-remove rule from its
  first release.

## 10. Implementation slices

Ordered; each slice is independently deliverable and leaves the tree shippable.
"Owner" names the crate(s) or plugin that change. Every slice below is done.

1. **Decision-request record and raising — done** ([ORB-18175]). Owner: `orbit-types`
   (`DecisionRequest`), `orbit-core` (raise from final recovery and pilot
   admission, derived state, `[decision_channel] enabled`). Depends on: nothing.
   Acceptance sketch: with the channel enabled, a final-recovery `decide` and a pilot
   hold each raise exactly one open request with the right answers and binding;
   disabled, nothing is written.
2. **Listing and local answering surfaces — done** ([ORB-18176]). Owner: `orbit-tools`
   (`orbit.decision action list/show`), `orbit-core` (`orbit.task.show` open decisions,
   the core apply step reused by §3), `orbit-web` (dashboard request list and
   answer buttons), CLI (`orbit decision …`). Depends on: 1. Acceptance sketch:
   an operator answers a raised request from CLI and dashboard; the answer lands
   through `update_task_as_human`/`approve_task` and the request reads
   `answered`; goldens updated via `make goldens`.
3. **Delegated-human channel and governed submission — done** ([ORB-18177]). Owner: `orbit-common`
   (`GOVERNED_OPERATIONS` row), `orbit-core` (registration store,
   `orbit.decision.submit`, token mint/verify, §3.3 checks, §5 refusals).
   Depends on: 1, 2. Acceptance sketch: a registered test channel applies an
   allowed answer as the human with provenance; agent-envelope and unregistered
   callers are refused and the pilot hold stays held (the §3.3 guard test).
4. **`DecisionRequested` state trigger — done** ([ORB-18178]). Owner: `orbit-types`
   (`StateTriggerKind`), `orbit-core` (observation over slice 2's listing,
   settlement on notify/answer). Depends on: 1. Acceptance sketch: a state
   routine fires once per open request per binding, settles on answer or
   supersession, and persisted member state from before the variant still loads.
   Concurrent open requests, including two plugin subjects on one holder, are
   request-keyed as §7.1 specifies. That identity is §12.11 slice 4, not a
   change to this slice.
5. **Email transport plugin (`decision-mail`) — done** ([ORB-18304]). Owner: new plugin (SMTP send,
   IMAP poll job + cron routine, §6 rendering/parsing, §4 layers 4–5, secrets).
   Depends on: 3, 4. Acceptance sketch: end-to-end on dk-server-2 against the
   real mailbox — raise → mail → reply `2` → applied + confirmed; each §5
   refusal case demonstrated once; plugin conformance tests for the grammar.
6. **Digest and approval gates by email — done** ([ORB-18305] core, [ORB-18307] plugin). Owner: `orbit-core` (proposed/review
   request raising, digest query), `decision-mail` plugin (digest routine,
   batched answers, quiet hours, batching mode). Depends on: 5. Acceptance
   sketch: daily digest lists proposed tasks and expiring requests; `approve
   1,3` promotes through task-pilot only; unqualified digest `approve` refused.
7. **Hardening and operations — done** ([ORB-18308] core, [ORB-18309] plugin).
   Owner: `orbit-core`/`decision-mail` (core-side DKIM verification of the raw
   message, drop/refusal metrics on the status panel, runbook for registration,
   rotation, and revocation). Depends on: 5. Acceptance sketch: a forged-header
   fixture that fools forwarded verdicts is refused by core-side verification;
   the runbook walks register → rotate → revoke against the live mailbox.

## 11. Precedent-answered decisions

[ORB-21089] designs a decision-assistance consumer that predicts a request's
answer from recorded human precedent and, only in enabled low-risk categories,
answers on its own ([precedent-decisions](../_archived/decision-assistance/specs/precedent-decisions.md)).
This section records what that consumer needs from the channel.

Retired in [ORB-22808] (2026-11-08): decision assistance was removed, so §11.2–§11.5
no longer describe running code. §11.1 (options, risk tier and category) stays. Nothing
raises a `model_answer_review` request or applies a `model` answer any more; model-answer
records already in task history still read, `orbit decision reverse` still re-opens one,
and answering a recorded `model_answer_review` request is refused `answer_not_applicable`.
The digest no longer returns `model_answered` or `assist_demoted`.

### 11.1 Request options, risk tier and category

- **Options.** A request's `answers[]` are already its closed options. The
  consumer's choice question is built from exactly those ids plus an
  `insufficient_precedent` abstention, and core re-checks a model's chosen id
  against the live request before applying it.
- **Risk tier.** Each answer gains `risk_tier`: `routine`, `reversible`,
  `irreversible`, `authority` or `spend`. The request's tier is the most severe
  answer tier. A missing or unrecognised value, and every request recorded before
  the field, reads as `unknown`. Core gates fix their tiers at raise:
  `review_approval` is `irreversible`; `proposed_approval` and `pilot_admission`
  are `authority`; final-recovery options take their tier from their action
  (`reject` is `irreversible`, `dismiss` is `routine`, the others `reversible`).
  `orbit.decision` action `raise` accepts an optional per-answer `risk_tier`; when it is
  omitted the answer is `unknown`. Only `routine` and `reversible` requests can
  ever be answered by the model. `irreversible`, `authority`, `spend` and
  `unknown` always go to the human.
- **Category.** Derived and stored at raise: `<workspace_id>/<gate>`, or
  `<workspace_id>/agent_request/<topic file>` (`untopiced` without a topic).
  Measurement, enablement and demotion are per category.
- `orbit.decision` action `list`/`show` and `open_decisions` show tier and category.

### 11.2 `answered_by: model` provenance

Retired in [ORB-22808].

The consumer answers through the same apply step as curated-rule auto-answer
(binding, state, expiry and answer re-checked under the task write lock), as the
`model` actor. Like `precedent`, `model` is an automation actor: no guard that
requires a human resolution accepts it. The resolution carries a `model`
citation: assessment ids, category, policy version and digest, model identity and
revision, probability and threshold, cited precedents with their sources, the
operator enablement it ran under, and the task status to restore on veto. The
writer label is never a human label, and the channel's delegated-human authority
(§3) is not used. Decision listings show a model answer as distinct from a human
or precedent answer.

As implemented ([ORB-21092]), the apply step is an internal entry point
(`apply_model_decision_answer` in `decision/model.rs`) whose only caller is the
self-answer step of an enabled category (§11.4). It
refuses, writing nothing, a request that is not open, an answer it does not
allow, a tier other than `routine` or `reversible`, a `model_answer_review`
request, a citation whose category differs from the request's, and a probability
outside [0, 1]. It applies `agent_request` requests only: their effect (the
human-crew task completes) is exactly what a veto restores. Other gates are
refused `answer_not_applicable` until a later slice applies their effects as the
`model` actor. The answer's status move carries the precedent bookkeeping note,
so restoring the status re-opens the request instead of superseding it.

### 11.3 Veto digest and path

Retired in [ORB-22808].

A model answer raises, in the same write, a `model_answer_review` request on the
same task, with answers `confirm` (`routine`) and `veto` (`reversible`), bound to
the original request id and its resolution time. The model never answers this
gate. It rides the existing machinery: the `DecisionRequested` trigger, tokens,
the stale guard, and the digest. `orbit.decision.digest` returns model answers
awaiting review in a `model_answered` section, and the daily mail lists them
for `veto <n>` / `confirm <n>` replies under the §6 grammar. The dashboard and
`orbit decision answer` answer it like any request.

`veto` reuses the reversal step precedent answers already have
(`orbit decision reverse`), generalised to model answers: it re-opens the original
request, restores the recorded task status, comments the veto, and notifies the
human. It does not undo downstream work that already started, which is why only
`routine` and `reversible` requests qualify. `confirm` records the human's
confirmation; a confirmed model answer becomes a precedent only through a
curated rule. An expired review leaves the answer standing and unconfirmed.

As implemented: the review binds as `{kind: model_answer, request_id,
answered_at}` and stays current while that model answer stands, so a veto, an
`orbit decision reverse` or a later answer supersedes it. It neither supersedes
nor is superseded by other requests on the task, so it can be open beside them.
`model_answered` lists every open review with the request it reviews (each pair
until a human answers or the review expires), and the review is left out of
`expiring`. `confirm` writes a `decision_model_confirmed` event (the human, the
request and the model's `answered_at`), which the built-in precedent provider
reads as `human_confirmed`, and reads back as the resolution's derived
`confirmation`. No answer appends a corpus entry.

### 11.4 Consulting the consumer before notifying

Retired in [ORB-22808].

Agents raise requests as today. After raise (and after curated-rule auto-answer
leaves the request open), the channel enqueues the consumer's assessment. In
shadow mode it notifies the human immediately and never shows the prediction. In
an enabled category it waits up to the consumer's `assist_wait_seconds` before
notifying, and notifies as usual unless the model answered. No agent-side call,
answer authority or channel registration changes. Shadow enqueue is implemented
and default-off: the raise path records the request before it builds a packet,
does not wait for a model, and does not show the prediction.

In an enabled category ([ORB-21097]), the `DecisionRequested` trigger withholds
the notification (`precedent_decision_wait`) while a `routine` or `reversible`,
non-holdback request is inside `assist_wait_seconds` and not yet routed. The
owner tick then applies a qualifying answer through the §11.2 apply step or
routes the request to the human. A demoted category is listed in the digest's
`assist_demoted`. The consumer spec's "As implemented" section has the rules.

### 11.5 Slices

Retired in [ORB-22808].

Filed as `ws_orbit` tasks; the consumer spec's Phasing lists all seven.
The channel-side ones are:

1. **Risk tier and category on requests** ([ORB-21091]) — §11.1.
2. **Model-answer provenance, review gate and veto** ([ORB-21092]) — §11.2–§11.3.
   Implemented; the self-answer step is the apply step's caller.
3. **Enablement and self-answer, including the notification wait**
   ([ORB-21097]) — §11.4. Implemented, default-off.

## 12. Plugin-raised decision requests with an apply callback

Initially drafted in [ORB-22824] and re-anchored on [distributions](../distributions/1_overview.md)
and Orbit-plane plugins, this section specifies the generic `plugin_request` gate. Its
raise, attention, operator-allowlist, one-time apply and request-identity notification
paths are implemented (§12.11 slices 1–4). `decision-mail` support and a first downstream
adopter remain (§12.11 slices 5–6). A plugin can put a closed question on a
workspace task (or a core-managed per-plugin holder task); after a human answers, core
runs the plugin's operator-allowlisted apply tool once.

### 12.1 What is missing today

Core now has a generic `plugin_request` branch in the apply step
(`apply_decision_answer`, `crates/orbit-core/src/app/task/decision/answering/record.rs`).
A plugin can raise a closed request, core records and surfaces it, and a human answer
invokes the plugin's operator-allowlisted apply tool once. Core still does not interpret
the domain effect.

The remaining gap is delivery around that core path: `decision-mail` does not yet
render `plugin_request` items or their apply outcomes, and no distribution or Orbit-plane
plugin has adopted the contract as an end-to-end example. Until those slices land,
requests are available through `orbit attention`, the dashboard, CLI and the
request-keyed `DecisionRequested` routine trigger, but do not receive per-request mail
from `decision-mail`. These are §12.11 slices 5–6.

**Plane boundary.** This gate serves Orbit-plane plugins and distributions whose objects
live in an Orbit workspace. Interactive, live-session memory tools (such as Scribe, which
operates inside live chat sessions on a separate plane) are deliberately *not* consumers
of Orbit decisions or `orbit attention`.

### 12.2 Shape

There is one new generic gate, `plugin_request`, and one new binding kind. The plugin
raises; core records, routes and guards; a human answers; core runs the plugin's own
apply tool once with the answer; the plugin applies or refuses. Core never reads the
plugin's object and knows nothing about what the answer does.

| Step | Owner | What happens |
|---|---|---|
| Raise | Plugin, through a callback | `orbit.decision.plugin_raise` puts a request on a task (its own, or a core-filed holder) with plugin-declared answers, an apply tool and an opaque revision (§12.3) |
| Route | Core, then transport | `orbit attention` (`decision_open`, or folded onto its subject task; §12.8), `orbit decision list/show`, `open_decisions`, the dashboard and the request-identity `DecisionRequested` trigger (§7.1, §12.11 slice 4) surface and track each request now. `decision-mail` rendering, including digest items, remains slice 5. The digest is not how a second open subject is first seen |
| Answer | Human | The dashboard (operator-authorized; §12.4) and `orbit decision answer` work now. Channel and `decision-mail` support for this gate remain slice 5. Never precedent or automation (§12.6) |
| Apply | Core calls the plugin | The operator-allowlisted apply tool runs once with the pinned input and the answer; the plugin re-checks its revision (§12.4) |
| Record | Core | The human's answer and the apply outcome, both on the task history (§12.4) |

### 12.3 The raise contract

`orbit.decision.plugin_raise` is a new governed write with the same row shape as
`orbit.decision.submit` and `orbit.decision.digest`
(`crates/orbit-common/src/governance/authorization/catalog/operation.rs`). For every
capability-resolved caller it is operator only. An *identified* plugin callback session
is admitted past the row, and the handler binds it. An agent session is refused
`caller_not_allowed`. The plugin is the raiser of record.

Example input (task form, e.g. `orbit-research` result acceptance while its task is open in review):

```json
{
  "task_id": "<task-id>",
  "subject": "R-042",
  "summary": "Accept delivered research result R-042 (hypothesis H-019 rev 2)?",
  "answers": [
    {"id": "accept", "label": "Accept", "consequence": "Re-validates R-042 at the published commit and writes research-acceptance.json."},
    {"id": "reject", "label": "Reject", "consequence": "Leaves R-042 unaccepted and records the rejection note."}
  ],
  "recommended": "accept",
  "apply": {
    "tool": "research.accept-apply",
    "input": {"task": "<task-id>", "result": "R-042"},
    "revision": "sha256:5b1e…"
  }
}
```

`subject` is the plugin's stable id for its object. `task_id` is optional:

- **Task form (`task_id` present):** the request sits on that task, for a plugin or
  distribution whose object is backed by an Orbit task. Raise before that task closes;
  publication of an artifact alone does not imply the task is closed.
- **Holder form (`task_id` omitted):** core files or reuses one `someday` holder task per
  plugin in the caller's workspace (title `Decisions raised by plugin <ns>`, tag
  `plugin-request:<ns>`, `system_created`), the same pattern as script grants' per-script
  holder (`script_grant_holder`,
  `crates/orbit-core/src/app/run/script_step/grant_request.rs`). No agent dispatch
  picks it up, and every decision and attention surface shows its requests unchanged.
  Each open subject on that holder is its own `DecisionRequested` member (§7.1).
  The holder is `someday`, outside the original four observed statuses, so the
  notification slice observes it. The digest does not list those subjects until
  they enter the expiry window.

The handler checks, in order, and writes nothing on any refusal:

1. **Caller.** The callback session's plugin (`PluginCallbackIdentity::provenance.name`,
   `crates/orbit-tools/src/plugin/callback/session.rs`) owns the namespace of
   `apply.tool`. A plugin can name only its own tools.
2. **Apply tool.** `apply.tool` is in the plugin's installed, enabled manifest. It is
   `execution_kind: mutating`, `agent_callable: false`, and `mcp_scope: none`, so no
   agent can call the effect directly and bypass the decision. It is also on the host's
   apply-tool allowlist (§12.5). The manifest digest is recorded on the request.
3. **Answers.** Two to four, ids matching `[a-z][a-z0-9_]{0,31}`, one-line label and
   consequence, the same bounds as `orbit.decision` action `raise`. `recommended` names
   one of them or is absent. Any `risk_tier` the plugin supplies is ignored (§12.6).
4. **Input, subject and revision.** `apply.input` is a JSON object of at most 8 KiB
   with no top-level `decision` key, which core reserves (§12.4). `subject` and
   `apply.revision` are each 1–128 printable characters, opaque to core.
5. **Task and host.** The task (named or holder) is in the session's workspace, open,
   and owned by this host. The raise is a coordination write, and
   `ensure_coordination_task_write_permitted` refuses a replica checkout or a claimed
   worker. The plugin is enabled for that workspace on this host (§12.7).
6. **Bounds.** One open request per `(task, plugin, subject)`. A re-raise with the same
   revision returns the open request (`deduplicated: true`). A re-raise with a new
   revision supersedes the old one, as a new script-grant request does. Open plugin
   requests are capped per workspace (50) and per plugin (20). Past either cap the raise
   is refused and nothing is written, so the plugin keeps the overflow in its own store.

The record is a `DecisionRequest` with `gate: plugin_request`, `raised_by: plugin:<ns>`,
the `summary`, `recommended` and `answers`, and one new optional field:

```rust
pub struct PluginApply {
    pub plugin: String,               // namespace
    pub subject: String,              // plugin's object id
    pub tool: String,                 // <ns>.<verb>
    pub manifest_digest: String,      // at raise
    pub input: serde_json::Value,     // pinned, ≤ 8 KiB
    pub revision: String,             // opaque; the plugin's stale guard
    pub requested_by: Option<String>, // writer label of the caller that spawned the backend
}
```

The binding is a new `DecisionBinding::PluginObject { plugin, subject, revision,
manifest_digest }`. The request reads `superseded` when its task closes, when a newer
request for the same subject carries another revision, or when the installed manifest
digest differs from the recorded one, because an upgraded plugin may give the same tool a
different meaning. `requested_by` needs the host to stamp the spawning caller's writer
label into the callback session record when it mints the session (slice 1). It is
provenance only and grants nothing.

A plugin that settles its object outside Orbit (for example through a direct CLI verb or
its own distribution UI) must tell core, or the request stays open until it expires. The
handler therefore also accepts a withdrawal using the original target and subject:
`{task_id, subject, withdraw: true}` for task form, or `{subject, withdraw: true}`
with `task_id` omitted for holder form. Core resolves only that `(task, plugin, subject)`
identity; it must not fall back to the holder for a task-form withdrawal or affect a
same-subject request on another task. Withdrawal supersedes that open request with nothing
applied. Even if withdraw is skipped or fails, the apply tool's revision check still
refuses a stale answer (§12.4).

When a task-form raise names a task in `proposed` or `review`, it replaces that task's
competing generic `proposed_approval` or `review_approval`. Under the same task write
lock used by the digest and answer paths, a successful raise retires any already-open
matching generic approval as superseded before exposing the plugin request. A later
answer to the retired request, including an issued mail token, is refused as
`request_superseded` with no effect. An approval already answered before the raise is
not undone; recheck the task status and binding under the lock and refuse the raise if
the task is no longer eligible. While any task-form plugin request remains open, no path
raises that generic approval on the task: the digest skips it, and pilot-warning triage
(`crates/orbit-core/src/app/task/escalation_triage_step/recording.rs`), which
raises a `proposed_approval` under the same lock, records its disposition comment and
raises no approval. An `--approve-proposed` drain holds the task as `decision_pending`.
Once none remains open, a subsequent digest may raise a fresh generic approval if the
task is still eligible; it never revives the retired one.

History folding must give `plugin_request` independent identities by `(task, plugin,
subject)`: a later revision or withdrawal retires only that identity, not other plugin
subjects or unrelated independent gates. Conversely, generic approval retirement is
explicit and must not rely on the existing ordinary-request-per-task fold accidentally
superseding every plugin request. The reverse holds too: a generic approval raised while a
plugin request is open never supersedes that request. All open plugin subjects remain
individually answerable, and individually notifiable under §7.1: a deduped re-raise does
not notify again, a new revision notifies only the new request, and neither masks a
sibling.

### 12.4 The apply step

Answering a `plugin_request` uses the existing entry points and their checks unchanged:

- **CLI (`orbit decision answer`):** `answer_decision_request_as_human`
  (`crates/orbit-core/src/app/task/decision/answering/record.rs`) refuses
  automation and `precedent` writers.
- **Dashboard (`POST /api/decisions/:id/answer`):** `answer_decision`
  (`crates/orbit-web/src/api/decisions.rs`) must authorize `DecisionGate::PluginRequest`
  through an operator session — matching `DecisionGate::ScriptGrant` and
  `DecisionGate::ResidentAuthority` — because answering triggers an operator-ceiling
  plugin tool call.
- **Channel submission (`orbit.decision.submit`):** the §3.3 checks and §4 token checks
  run first. The channel store lock keeps registration and token checks valid
  until the answer is durable; it is released before post-commit effects run.
  A subsequent revoke or rotation cannot undo an already recorded answer.

The gate's own step then runs in two phases. An out-of-process plugin call whose
callbacks may write the same task cannot run under that task's write lock.

**Phase 1, under the task write lock.** Core takes a fresh read and checks state,
binding, expiry and the allowed answer (§5). It checks that the plugin is installed and
enabled on this host and in the workspace, and that the apply tool is still on the
allowlist with the digest the request recorded (§12.5). Then it appends
`decision_answered` with the human as writer and the channel provenance, as every gate
does, plus a new `apply` block `{tool, input_sha256, revision, state: "pending"}`. The
human's decision is now final and the token is consumed. A second answer is refused
`request_superseded` ("already answered by …"), which is the existing answered-state
refusal (`ensure_request_answerable`,
`crates/orbit-core/src/app/task/decision/answering/admission.rs`).

**Phase 2, lock released.** Core calls `apply.tool` once through the ordinary audited
tool dispatch, the same path a deterministic `plugin.tool_call` step takes
(`plugin_tool_call`, `crates/orbit-core/src/adapter/engine_host/actions/dispatch.rs`).
The input is the pinned `apply.input` with one reserved key added:

```json
{
  "task": "<task-id>",
  "result": "R-042",
  "decision": {
    "request_id": "dr-…",
    "answer": "accept",
    "revision": "sha256:5b1e…",
    "answered_by": "daniel",
    "via": "dashboard",
    "note": "…"
  }
}
```

The plugin re-checks `decision.revision` against its live object and refuses with its own
code when they differ. Core then appends `decision_applied {request_id, outcome, code,
summary, finished_at}`. `outcome` is `applied` when the tool returned success, and
`failed` otherwise, with the plugin's error code kept verbatim. Core does not interpret
plugin codes: it stays generic, and the plugin's code says whether anything changed.

**Authority.** The human's authority is recorded once, on `decision_answered`, by core.
The apply call runs with the authority the operator has when running the same tool from
the CLI. The callback session the host mints for it carries the operator's ceiling
∩ `permissions.orbit_tools` ∩ the plugin's grant
([plugins](../plugins/2_design.md) §4). The plugin's own writes, whether to its store or
through callbacks, keep their plugin provenance. They are never written under the human's
label
([4_decisions.md](./4_decisions.md#a-plugins-effect-is-never-written-under-the-humans-label)).
The session record and every audit row of the call and its callbacks carry a new
`decision` provenance field `{request_id, answered_by, via}`. The audit trail then
reads: human answered through the channel, then plugin applied under that answer.

**Derived apply state** (on read, like §2.2): `pending` (no `decision_applied` yet),
`applied`, `failed`, and `unknown` when the call timed out (recorded as outcome `unknown`), when the `pending`
entry is older than the backend's `timeout_ms` plus one minute, or when the process that
wrote it is gone. Nothing retries a
`failed` or `unknown` apply automatically. The operator inspects it, and the plugin may
raise a fresh request. `orbit.decision` action `show`, `open_decisions` and the dashboard
render `apply_state` (with `apply_code` and `apply_summary`) beside the answer. The
submit response returns it, so `decision-mail`'s confirmation or refusal mail states what
actually happened, not only that the answer was recorded.

**As implemented.** No backend's own timeout is visible to core, so the `pending`
block records the plugin call ceiling (`PLUGIN_TIMEOUT_CEILING_MS`, 300 s) as
`timeout_ms`, plus the writer's process id as `writer_pid`. A pending apply whose writer
process is gone reads `unknown` only on the host that wrote it. A plugin call that times
out records a `decision_applied` with outcome `unknown`, so the answer response and every
later read, in any process, report `unknown` at once. Exec and MCP
backends report a timeout as a typed timeout error, so core can tell it from a failure.
The apply call's audit row, and the rows of the callbacks it makes, store the `decision`
provenance in a new `audit_events.decision_json` column (store migration v98). The
answered request's JSON adds top-level `apply_state`, `apply_code` and `apply_summary`
beside the `apply` block in its resolution. The dashboard authorizes a `plugin_request`
answer with the same operator-only operation as a plugin page action (`plugin.page_action`).

### 12.5 Operator consent: the apply-tool allowlist

A human answer is consent to one effect. It is not consent for a plugin to run tools at
operator ceiling whenever its own request is answered. That consent is the operator's. It
is given once per tool from the interactive CLI, and refused from agent envelopes and
plugin callbacks, like channel registration:

```
orbit decision apply-tool allow <ns>.<verb>
orbit decision apply-tool revoke <ns>.<verb>
orbit decision apply-tool list
```

Each entry records the tool, the manifest digest at allow time and the operator, in
`<global_root>/state/decision-channels/apply-tools.json`, beside the channel store and
masked the same way. A plugin upgrade that changes the digest suspends the entry until it
is allowed again. Revoking an entry is immediate: open requests naming that tool stay
open, and answering them is refused `plugin_unavailable` until the tool is re-allowed or
the requests expire. The allowlist is a host-local store, not a manifest field, so the
plugin protocol (`host_api`) does not change.

**Distribution presets.** Just as [workspace presets](../distributions/2_design.md#workspace-presets)
refuse plugin permissions and plugin enablement, a preset MUST NOT declare or grant
`apply-tool` allowlist entries. A distribution's installer asks the operator to run
`orbit decision apply-tool allow <ns>.<verb>` explicitly alongside `orbit plugin enable`.

**As implemented ([ORB-29938], slice 2).** `allow` refuses a tool that no installed
plugin declares in the §12.3 apply shape. At raise, a tool absent from the allowlist
(including when `apply-tools.json` does not exist yet) is refused `caller_not_allowed`,
per §12.9's "not allowlisted" row. An entry whose recorded digest differs from the
installed manifest's is refused `plugin_unavailable`, the revoked-or-suspended code. A
preset is refused when any key at any depth names `apply_tool` or `apply-tool`, in
singular or plural.

### 12.6 Auto-answer policy: human-only (`authority` tier)

A `plugin_request` is answered only by a human. This is structural, not a configurable
default in v1
([4_decisions.md](./4_decisions.md#plugin-raised-requests-are-human-only-by-construction)):

- `DecisionRequest::new` fixes every answer of `DecisionGate::PluginRequest` at
  `authority` tier, whatever the plugin declared, alongside `resident_authority` and
  `script_grant`.
- Curated-rule precedent auto-answer (`auto_answer_from_precedent`,
  `crates/orbit-core/src/app/task/decision/precedent.rs`) runs only for
  `agent_request`.
- `answer_decision_request_as_human` already refuses `precedent` and every automation
  actor. A channel submission writes as the registered human only after §3.3 and §4.

**Why.** Core does not interpret what a plugin's apply tool mutates, and a plugin's
declared risk tier is self-reported by the raiser. Allowing automation or precedent rules
to self-answer arbitrary operator-ceiling plugin effects creates a self-approval loop
(especially for distributions touching external systems, published artifacts, or standing
automation). Lowering a specific future gate out of human-only requires its own design
and explicit operator opt-in.

Dream PRs that edit skills (`crates/orbit-core/assets/skills/`) or runbooks
(`docs/runbooks/`) continue to use `review_approval`, which is already `irreversible` and
human-only; they need no `plugin_request`.

### 12.7 Cross-host apply: the request lives where the effect lives

Decision requests are task history, so they live on the host that owns the task's
workspace. Answering is a coordination write, which replicas and claimed workers refuse.
A replica refuses every answer with `host_not_owner`, for any gate and any request id,
known or unknown, because it cannot read the authoritative request to tell them apart.
A claimed worker first looks up the request through its owner route, and refuses with
`host_not_owner` only when that lookup identifies a plugin request. When the lookup fails
or finds no plugin request (an unknown id included), it refuses with the ordinary write
refusal (`PolicyDenied`) instead. So a plugin request whose lookup fails gets
`PolicyDenied`, not `host_not_owner`. Every other answer on a claimed worker gets
`PolicyDenied` too. Neither refusal applies an effect. The apply tool must run where the
plugin and its workspace data live.

**Rule: a plugin request is raised only on a task its plugin can apply on the same host,
and core never forwards an apply to another host**
([4_decisions.md](./4_decisions.md#a-decision-effect-runs-on-the-host-that-owns-its-request)).
Enforcement:

- *Raise* (§12.3 step 5): the task, named or holder, is owned by this host, and the
  plugin is installed and enabled here for that workspace. Otherwise the raise is refused
  `host_not_owner` or `plugin_unavailable` and nothing is written.
- *Answer* (§12.4 phase 1): an answer to a plugin request arriving through a runtime that
  does not own the task is refused `host_not_owner`. A replica refuses every answer that
  way. A claimed worker does so only when its owner lookup identifies the request as a
  plugin request (§12.9). A plugin that has since become unavailable on the owner host
  refuses `plugin_unavailable`. Neither writes anything, and the request stays open.

**Fit with distributions.** A distribution's workspace, installed plugins, secrets,
`apply-tools.json` consent and optional `decision-mail` channel all live on that
workspace's owner host. Raise, `orbit attention` (including cross-host federated reads),
dashboard answer, email reply and apply therefore happen on one host with no cross-host
forwarding required.

### 12.8 `orbit attention` integration

`orbit attention` already derives `decision_open` from `decision_requests_from_history`
(`crates/orbit-core/src/app/attention/source/read.rs`), so `plugin_request` gives
distributions and Orbit-plane plugins unified operator attention without adding external
plugin subprocess calls to `orbit attention`'s recompute loop:

- **Task form (`task_id` present):** if the task already has a subject attention item
  (`review_waiting`, `blocked`, `pilot_hold`), `orbit attention`'s fold pass folds the
  open `plugin_request` into that subject item (carrying `refs.decision_id`, `expires_at`
  and the plugin's answers in `next`). If several plugin subjects are open, each must
  remain individually visible and answerable: fold at most one into the subject item and
  surface the others as separate `decision_open` items. When the task has no other
  subject item, each request surfaces as `decision_open`.
- **Holder form (`task_id` omitted):** each open request on the `someday` holder task
  surfaces as one `decision_open` item carrying `refs.decision_id`, `detail.plugin`,
  `detail.subject` and `detail.apply_tool`, with `next` pointing to `orbit decision
  answer`.
- **Severity:** a `plugin_request` surfaced as `decision_open` starts at `low`, so bulk
  holder-task questions from one distribution do not crowd out `high`-severity `blocked`
  or `pilot_hold` items in federated fleet reads. The fixed `authority` tier (§12.6) does
  not raise it, because every plugin request carries that tier and it distinguishes
  nothing. Precedence: base `low`, then the fixed age thresholds (one level at 24 and 72
  hours), then one level when `expires_at` is within 6 hours, capped at `high`. The
  owning rule is the `decision_open` row and the `plugin_request` precedence note in
  [attention-item](../operator-attention/specs/attention-item.md#severity). Ordinary
  `authority` requests of other gates stay `high` from age zero. A request folded into a
  subject item leaves that item's severity unchanged.
- **Read-only plugin attention kinds remain deferred:** [operator-attention 3_vision.md](../operator-attention/3_vision.md)
  Q5 (`plugin:<ns>/<kind>`) is separate and not needed here. Any plugin condition that
  waits on a human answer rides `plugin_request` → `decision_open` with zero per-poll
  plugin execution cost.

### 12.9 Refusals

All are `DecisionRefusalCode`s (`crates/orbit-common/src/error/kind/refusal.rs`) exposed as
`code` on the CLI and MCP (§5). The new codes are `plugin_unavailable` and
`host_not_owner`. An apply failure is an outcome, not a refusal.

| Case | When | Code / outcome | Written | Request after |
|---|---|---|---|---|
| Stale revision | The plugin's object changed after raise (for example, settled out-of-band via the distribution UI or CLI, or artifact digest moved) | Plugin's own code, outcome `failed` | `decision_answered` + `decision_applied` | Answered, apply `failed`; the plugin re-raises if its object is still open |
| Stale task | Holder or named task closed, a newer revision for the subject was raised, the plugin withdrew it, or the manifest digest changed | `request_superseded` | Nothing (token rules as §5) | Superseded |
| Plugin disabled | Plugin removed, disabled on the host or in the workspace, or apply tool revoked or suspended (§12.5) | `plugin_unavailable` | Nothing; token not consumed | Open until expiry |
| Apply failure | The tool errors, times out, or its outcome is unknown | outcome `failed` / `unknown` | `decision_answered` + `decision_applied` (a timeout records outcome `unknown`) | Answered; never retried; operator inspects |
| Host mismatch | Raise on a runtime that does not own the task, or a claimed worker. Answer on a replica, for any gate and any id. Answer on a claimed worker whose owner lookup identifies a plugin request | `host_not_owner` | Nothing | Unchanged |
| Claimed-worker lookup not a plugin | Answer on a claimed worker when the owner lookup finds no plugin request: another gate, an unknown id, or a lookup that fails | `PolicyDenied` (the ordinary write refusal) | Nothing | Unchanged |
| Not a plugin's tool | `apply.tool` outside the caller's namespace, `agent_callable: true`, read-only, `mcp_scope != none`, or not allowlisted | `caller_not_allowed` / `answer_not_applicable` at raise | Nothing | Not raised |
| Agent or automation answer | Any non-human answerer, including `precedent` | `caller_not_allowed` | Nothing | Open |

### 12.10 Distribution and plugin adoption contract

Any distribution component or Orbit-plane plugin adopting `plugin_request` follows five
rules (all within `host_api: 1`, with no core knowledge of the plugin's schema):

1. **Apply tool shape.** Declare the apply tool in `plugin.yaml` as
   `execution_kind: mutating`, `agent_callable: false`, `mcp_scope: none`. Accept the
   pinned input plus the reserved `decision` object (`request_id`, `answer`, `revision`,
   `answered_by`, `via`, optional `note`).
2. **Raise permission.** Add `orbit.decision.plugin_raise` to `permissions.orbit_tools`
   in `plugin.yaml`, and document `orbit decision apply-tool allow <ns>.<verb>` in the
   distribution's install consent flow (§12.5).
3. **Deterministic revision check.** Compute `revision` as a digest over the exact
   object state the decision commits to. Recompute it under the plugin's own write lock
   when the apply tool runs and refuse before writing if it changed.
4. **Out-of-band settlement races safely.** When the object is settled through the
   plugin's own CLI or UI instead of Orbit, call
   `orbit.decision.plugin_raise` with the original target and subject (best effort):
   `{task_id, subject, withdraw: true}` for a task-form raise, or
   `{subject, withdraw: true}` with `task_id` omitted for a holder-form raise. This
   retires only that request, and notification releases only that request's member
   (§7.1). The revision check guarantees the first writer wins even if withdraw
   is missed.
5. **Provenance.** Record `decision.{request_id, answered_by, via}` in the plugin's own
   audit/evidence record so the effect traces back to the Orbit decision entry.

**First Orbit-plane example (`orbit-research`).** A delivered research investigation
publishes a result README tied to an Orbit task and waits for `research.accept` to persist
`research-acceptance.json`. Today that wait is visible only in a dashboard panel
(`awaiting-acceptance`). For this task-form example, publication occurs while the
investigation task remains open in `review`; before it closes, `orbit-research` raises
`plugin_request` on that task (`subject: R-<n>`, `revision`: README blob SHA + run id,
answers `accept` / `reject`). An internal `research.accept-apply` (`mcp_scope: none`,
`agent_callable: false`) applies an answer. Core retires any already-open generic
`review_approval` and suppresses another while the plugin request is open (§12.3); the
request appears in `orbit attention` (§12.8), and an answer from the dashboard, CLI or
`decision-mail` runs the apply tool on the workspace owner host. Closing the task
supersedes an unanswered request. If the task closes before acceptance, whether
publication closes it or another path does, the request is superseded and the plugin
must raise in holder form after closure, omitting `task_id`; it cannot raise on the
closed investigation task.

### 12.11 Implementation slices

Slices 1–4 are implemented: plugins can raise and surface requests, operators can
allowlist apply tools, a human answer runs the apply tool once, and the
`DecisionRequested` trigger tracks and migrates each open request by request id.
Remaining work is `decision-mail` support and first downstream adoption (slices 5–6).

1. **Implemented — record, binding, raise and attention folding.** `orbit-types`:
   `DecisionGate::PluginRequest`, `DecisionBinding::PluginObject`, `PluginApply`, the
   `authority` tier arm. `orbit-common`: the governed row and `plugin_request` operation
   spec. `orbit-tools`: stamp the spawning caller's writer label into the callback
   session record. `orbit-core`: `orbit.decision.plugin_raise` (§12.3 checks, holder
   task, bounds, supersession, withdraw), digest and `--approve-proposed` drain
   exclusion, `orbit attention` folding and the `plugin_request` severity rule for
   unfolded items (§12.8), and listing/show of the new fields. Acceptance: a
   fixture plugin raises in both task form and holder form; an agent session, another
   plugin's namespace, an `agent_callable: true` or `mcp_scope != none` tool are refused;
   re-raise dedupes or supersedes by revision; withdrawal targets the original form;
   an existing generic approval is superseded and its answer refused, while distinct
   plugin subjects stay open and answerable; the digest and pilot-warning triage raise no
   generic approval while one is open; digest and answer races honor the task lock; `orbit attention` folds task-form items and surfaces remaining requests and
   holder-form items with these observable severities (fixture clock at the request's
   `raised_at` plus the age shown; the folded subject item's severity is unchanged):
   fresh with distant expiry `low`; age 24 hours `medium`; age 72 hours `high`; fresh with
   `expires_at` within 6 hours `medium`; age 24 hours with expiry within 6 hours `high`; and, as the
   contrast, a fresh `resident_authority` request with distant expiry `high`. Extend the existing decision-channel and raise
   fixtures to cover these cases and the post-closure holder lifecycle.
2. **Implemented — apply-tool allowlist.** `orbit-core` and `orbit-cli`: the host-local store
   (`apply-tools.json`), `orbit decision apply-tool allow|revoke|list`, sandbox mask
   beside the channel store, manifest-digest suspension on upgrade, and verification that
   workspace presets reject any apply-tool consent keys (§12.5). Depends on: 1.
3. **Implemented — two-phase apply and dashboard authorization.** `orbit-core`: the `plugin_request`
   arm of `apply_decision_answer`, `decision_applied`, derived apply state, operator
   ceiling callback session with `decision` provenance, precedent exclusion, and
   `plugin_unavailable` / `host_not_owner` refusal codes. `orbit-web`: add the
   `DecisionGate::PluginRequest` operator-session authorization arm in
   `crates/orbit-web/src/api/decisions.rs` and render `apply_state` / `apply_code` /
   `apply_summary` on the dashboard (§12.4). Depends on: 1, 2. Acceptance: CLI and
   dashboard answers run the apply tool once with the reserved `decision` key; a non-
   operator dashboard session is refused; plugin refusal and timeout record `failed` and
   `unknown`; a revoked or digest-suspended tool refuses `plugin_unavailable` and writes
   nothing; precedent and automation actors are refused.
4. **Implemented — notification identity ([ORB-38274]).** Owner: `orbit-core`, preparing `DecisionRequested`
   member state before the fold. The fold in `orbit-automation` stays one entry
   per key. Emission follows §7.1: the member key and the fingerprint are the
   request id, `task_ids` is the single task, and evidence keeps `task_id`,
   `request_id`, `gate` and `binding`. `observable` for this kind reports a key
   only while the channel is enabled and that request id still reads `open`.
   Observation covers `blocked`, `backlog`, `proposed` and `review` for every
   open request, plus a `someday` holder tagged `plugin-request:<ns>`, plus any
   other open task that has an open `plugin_request`. Non-plugin requests
   outside those four statuses stay unobserved. A legacy task-id pending or
   assessed record is migrated by state as §7.1 describes, then removed.
   Depends on: 1.
   Acceptance: one deterministic fixture in
   `crates/orbit-core/tests/runtime/decision_requested.rs`, on one holder and
   two open subjects, using the routine's debounce clock and store transitions
   rather than a wall-clock race. After one pass both request ids are pending,
   neither key is the holder id, and each member's `task_ids` is the holder.
   Assessing only the first leaves it assessed at its fingerprint and leaves
   the second pending, with no second attempt for the first. Superseding or
   withdrawing only the second releases the second without assessing it, and
   does not re-queue the first. A new revision of the second becomes pending
   once under the new request id. A deduped re-raise of the still-open first
   does not enter pending. Add deterministic upgrade fixtures seeded separately
   with a legacy task-id pending member and a legacy task-id assessment, each
   matching an open request id. With a fixed routine clock, the pending case
   rekeys to pending under the request id, keeps its debounce timestamps,
   remains eligible, and fires only when due; it is not assessed by migration.
   The assessed case rekeys the assessment under the request id and starts no
   duplicate attempt. Both cases remove the task-id entry. A stale task-id
   record with no matching open request suppresses no new member. The existing
   single-request cases still hold, with the member key equal to the request
   id: fire once, no refire at the same fingerprint, release on answer, and
   release on supersession both before fire and while active.
5. **Remaining — channel and mail (`orbit-decision-mail`).** `orbit.decision.submit` returns the
   derived apply outcome, and `orbit-decision-mail` renders `plugin_request` items
   (summary and answers, both single and digest) and reports the actual apply outcome in
   confirmation and refusal mail (never saying "done" on `failed` or `unknown`). Depends
   on: 3, 4. Distinct subjects are already distinct members before mail renders them.
6. **Remaining — first distribution / plugin adoption (downstream repo, e.g. `orbit-research`).**
   Adopt §12.10 in an Orbit-plane plugin (`mcp_scope: none` apply tool, revision check,
   raise/withdraw, provenance) as end-to-end proof outside core. Depends on: 3.

### 12.12 Compatibility

- **Decision member keys.** `DecisionRequested` members persisted before §7.1
  are keyed by task id. §12.11 slice 4 preserves the state when rekeying a
  matching legacy record: pending stays pending with its debounce timestamps,
  so an unsent request remains eligible; an assessment whose resulting
  fingerprint matches an open request id moves to that request id and still
  suppresses a duplicate. Both remove the task-id entry. A record matching no
  open request suppresses nothing, and a sibling that was never that
  fingerprint notifies once. Hosts predating slice 4 collapsed two open subjects
  on one task to one member until upgraded.
- **Persisted enums.** `DecisionGate::PluginRequest` and
  `DecisionBinding::PluginObject` are new variants of closed, persisted serde enums, so
  they follow retain-don't-remove from their first release, like `ExecutionFailed` in
  `StateTriggerKind`. A binary older than slice 1 that reads a `plugin_request` entry
  fails to parse it, and `DecisionRequest::from_entry` returns `None`. The request is
  then invisible to that binary and cannot be answered there. That fails closed, but it
  is silent, so the release notes for slice 1 must say that mixed-version hosts do not
  list plugin requests.
- **Persisted apply outcome.** `DecisionApplyOutcome::Unknown`, written as
  `outcome: "unknown"` in a `decision_applied` entry, is a new variant of the closed,
  persisted `DecisionApplyOutcome` enum. It follows retain-don't-remove: the variant is
  kept and never removed. A binary older than it cannot parse that entry. The reader
  takes `decision_applied` with `from_str(...).ok()`, so it skips the entry silently, and
  the request's apply block reads `pending` until the tool's timeout and
  `DECISION_APPLY_UNKNOWN_GRACE_SECS` have passed. Nothing else breaks.
- **History events.** `decision_applied` and the `apply` block on `decision_answered`
  are additive. Old readers ignore an unknown event, and `DecisionResolution` gains an
  optional field (`#[serde(default)]`).
- **`DecisionRequestState`** gains no variant. The apply state is a separate derived
  field, so existing consumers of `state` keep their four values.
- **Holder tasks** are ordinary `someday` tasks with a new tag (`plugin-request:<ns>`).
  No task schema changes.
- **Refusal codes.** `plugin_unavailable` and `host_not_owner` are new codes on an
  existing contract. A client that matches codes treats an unknown one as a refusal.
- **Surfaces.** New tool, new CLI verbs and new optional output fields only; existing
  shapes stay byte-stable, within the 30-day window
  ([state-compatibility](../state-compatibility/4_decisions.md#compatibility-paths-expire-on-a-30-day-release-gated-window)).
  Plugin protocol (`host_api`): unchanged. The apply input's reserved key is a per-tool
  contract the plugin opts into by raising.
- **Stores.** `apply-tools.json` is new, host-local and created on first allow. Its
  absence means no tool is allowed, so every plugin request refuses
  `plugin_unavailable` until an operator allows one.

### 12.13 Concerns & honest limitations

- **Core trusts the plugin's report of what it did.** `applied` means the tool returned
  success. A buggy or lying plugin could claim success without effect, or act beyond its
  answer within its grant. The containment is the same as §9's: an operator-installed,
  grant-bound plugin, an operator-allowed tool, pinned input, and a full audit trail.
- **Operator ceiling is broad.** The apply runs at the authority an operator CLI run has,
  bounded only by the plugin's grant (`permissions.orbit_tools` ∩ grant). A per-tool
  constraint profile, reusing application-approvals' constrained scopes, is deferred
  until a distribution with wide callbacks needs narrower per-tool ceilings.
- **The answer is final before the effect.** Recording the human's answer first is what
  makes a crashed apply visible (`unknown`) and not silently re-runnable. It also means
  an answered request can carry a failed effect, which is the normal result when an
  out-of-band CLI/UI settle won the race. Surfaces must show `apply_state`, and an email
  confirmation must not say "done" for `failed` or `unknown`.
- **Email reach is per owner host.** A request is emailed only when its workspace's owner
  host has a registered channel and `decision-mail` install (§12.7). Federated
  `orbit attention` and the dashboard remain available across hosts regardless.
- **The plugin writes the question.** The summary and consequences the human reads are
  supplied by the plugin. The operator's `apply-tool` allowlist is the consent that
  bounds which plugins may ask at all.

## 13. Standing notices: a message that owes no answer

Status: slices 1 and 2 built ([ORB-29998], [ORB-29999]): the trigger, `notice_after`,
and digest listing. The resident wording is built ([ORB-30000]). Transport is not built, so
no channel sends a warn yet. The resident wording names the reads that are live today and
marks automatic delivery as not yet live. The selection rule was approved with [ORB-29992].

### 13.1 What is missing today

The channel sends decision requests and the digest. A fleet notice of kind `warn` is an
operator ask ([notice-delivery](../fleet-notices/specs/notice-delivery.md)). Today it is read
on the dashboard, in `orbit attention`, and in the digest's `notices` list (§7, §13.2), which
an operator reads with `orbit decision digest --channel <name>` while the channel is enabled.
Those reads are pulls: none sends the notice, so it is read only when a person or a session
opens one of them. On 2026-11-28 a resident posted eight `warn` notices. Four closed
within 40 minutes, when their linked tasks finished. Four stood for 7.5 to 9.5 hours until
an interactive session started and read attention. One of the four named an open decision
request; three asked for an act that needed a right the resident lacked. No channel was
registered on that host, so the decision request was not sent either.

Condition triggers wait on the same piece: their `notify` action needs a message with no
answer and a transport for it ([condition-triggers](../condition-triggers/2_design.md), use
case C).

### 13.2 Which notices

The channel delivers a notice when all of these hold:

- it is effective-open and its kind is `warn`;
- its author class is not `operator`, since the channel's human is the operator and wrote
  those;
- it has been open for `notice_after` (default 60 minutes), counted from
  `opened_at`. A re-post or a corroboration does not restart the count.

The 60-minute `notice_after` default is elapsed wall-clock time, not a resident
cycle. The dashboard's resident form currently prefills `heartbeat_minutes` with 60; that
form default is separate from the `heartbeat_minutes` each saved mandate configures. The
mandate's value makes it due for a heartbeat check after that interval. When heartbeat is
the only due reason and the watched baseline is unchanged, the resident can record an
unchanged checkpoint without starting a model cycle. The heartbeat is therefore not a
maximum interval without a model cycle. `notice_after` stays independent of resident
cadence: if it elapses between heartbeat checks, the notice can be delivered before the
next check, without adding a resident cycle.

`incident`, `maintenance` and `info` notices inform agents and ask nothing of the human, so
they are not delivered. A resident's status line is an `info` notice and is never delivered.
Only the owner of the notice's home workspace derives the set, as for the `notice_open`
attention kind, and a `global` notice is one member whichever workspace reads it.

The wait is what "standing" means. The effective-open read excludes a notice whose linked
task is done when `close_on_linked_done` is true (the default for a linked task). When it is
false, task completion alone does not close the notice, so it remains eligible by age until
it is explicitly closed or expires. The linked-task rule is the notice store's effective
state ([notice record](../fleet-notices/specs/notice-record.md#effective-state)).

### 13.3 The trigger

`StateTriggerKind` gains `NoticeStanding`. Each standing notice is one member.

| | |
|---|---|
| Member key and fingerprint | the notice id |
| Observation | the notice store's effective-open read, filtered as §13.2 says |
| `task_ids` | the linked task, when the notice has one |
| Evidence | `notice_id`, `revision`, home workspace, linked task and its status |
| Settles | when the notice leaves open, or when its notification is assessed |

The fingerprint leaves out the revision on purpose: a resident re-posts an open warn every
cycle, and a member keyed by revision would mail the human once an hour. A notice is mailed
once. The digest is what repeats it (§13.5).

### 13.4 The message

A plugin-seeded state routine on `NoticeStanding` runs the mail job, as §7's routine does for
decision requests. Members that are ready in the same pass go in one message, at most ten,
with a count of the rest.

For each notice the message gives the title, the body as plain text cut to the 600 characters
the agent brief uses, the author (class, crew, and the mandate's task for a resident), the
linked task and its status, how long the notice has stood, the ids of any open decision
requests on the linked task, and a dashboard link. It says that an agent wrote the text and
Orbit has not verified it.

- **No token.** The message can apply nothing. A choice the human must make is a decision
  request with its own message (§6); the notice names it and does not replace it.
- **A reply is not an answer.** The plugin files a reply to a notice message as it files
  mail it does not understand (§8, mailbox hygiene) and sends no refusal.
- **The plugin reads the notice with `orbit.notice.show`.** Its `orbit_tools` gain that one
  read tool, and the upgrade asks the operator for the grant.

### 13.5 Noise rules

- **Once per notice.** The member settles on notify. Closing a notice sends nothing.
- **Batching mode.** A standing notice is stopped work, like a blocked-task request (§8), so
  `immediate` and `daily` both send it when it becomes standing. `off` sends none.
- **Quiet hours** defer the send to the window's end. A notice that closes before the send is
  dropped from the batch.
- **The digest lists what still stands.** It gains a section of every open notice that §13.2
  selects, mailed or not, with its age. With none open the section is left out.
- **The bound is the poster's.** A mandate can hold ten open non-status asks, a warn and its
  escalated incident counting as one ([notice-authority](../fleet-notices/specs/notice-authority.md#resident-mandates)),
  so one resident can put at most ten asks in front of the human between closes.

### 13.6 Configuration

| Key | Default | Meaning |
|---|---|---|
| `[decision_channel] notice_after` | `"60m"` | Elapsed time from `opened_at` before an eligible `warn` notice produces a member; independent of resident cadence. `"off"` selects no members |

With no channel registered nothing is sent, as for decision requests.

### 13.7 Condition triggers' `notify`

A fleet notice is already a durable message that owes no answer: it has a dedupe key, an
expiry, a close, a dashboard view and an attention kind. `notify` therefore posts a `warn`
notice and this route delivers it. Condition triggers need no second record and no second
transport ([The channel's notice is the fleet notice](./4_decisions.md#the-channels-notice-is-the-fleet-notice)).
That phase still owns two things this section does not settle: a system author for a notice
no agent or operator posted ([notice-authority](../fleet-notices/specs/notice-authority.md)),
and whether such a notice waits `notice_after` or is sent at once.

### 13.8 Implementation slices

1. **Core trigger — done** ([ORB-29998]). `NoticeStanding`, its observation over the
   effective-open notice read, its settlement rule, and `[decision_channel] notice_after`.
   A routine targets `job:notice_standing_pipeline`; that job is not shipped in this slice.
2. **Digest — done** ([ORB-29999]). The digest query lists standing notices (`orbit.decision.digest`).
3. **Transport — not built.** In `orbit-decision-mail`: the seeded routine, the notice message,
   reply filing and the `orbit.notice.show` grant.
4. **Resident wording — built ([ORB-30000]).** The resident cycle's prompt names the live reads of a
   `warn` (the dashboard, `orbit attention` and the digest's `notices` list), says automatic delivery to
   the human waits for slice 3 and then comes only after the notice has stood, and says that a choice
   between options goes as a decision request, which
   [notice-authority](../fleet-notices/specs/notice-authority.md#resident-mandates) already
   requires.

### 13.9 Concerns & honest limitations

- **Delivery does not shorten a wait the human sleeps through.** The message is there when
  they next read mail. What it removes is the need to open the dashboard or start a session
  to learn that something stands.
- **Most of what stood on 2026-11-28 needed a right, not a reader.** Three of the four
  notices asked for an operator act. Widening what a resident may do removes more waiting
  than this section does; the two are separate changes.
- **The 60-minute default rests on one night.** Four of eight notices closed inside 40
  minutes. Nobody has measured how often a notice clears between 40 and 60 minutes.
- **Agent-written text reaches an inbox.** The message cannot apply anything, but it can
  advise the human badly. The line that marks it unverified is the only guard.
- **A decision request and a notice about one task are two messages.** The notice names the
  request; nothing merges them.
- **Email reach is per owner host,** as §12.13 says for requests. A notice whose home
  workspace's owner has no channel is not sent.
- **`NoticeStanding` is permanent.** `StateTriggerKind` is a closed, persisted enum (§7), so
  the variant, its query and its settlement rule become core maintenance.

## 14. Board decision summaries and live eligibility

ORB-32134 specifies the approved [decision read and apply contract](./specs/board-decision-eligibility.md) for the task board. Board reads derive pending requests from local records. Opening a decision resolves its eligible answers. Submission checks the selected answer on the owner before applying it. The spec records the baseline and the dependencies among remote reads.

Built ([ORB-32136]): board reads fold each request from local records only. Task list rows, grouped and paginated pages, selected-task detail embedded in a list, the panel refresh and the aggregate list carry each open request as a summary (`id`, `gate`, `binding`, `category`, `expires_at`, `summary`, `human_action`, `topic`) with `options_state: "deferred"` and no `answers` or `options`. `GET /api/decisions?projection=board` serves the "Waiting on you" chip from the same local scan and records no closed-history projection. `GET /api/decisions/{id}?task_id=<owner>` resolves one request at its owner, including closed and older records, and derives its eligible answers there; a misdirected `task_id` falls back to the request index. When the owner's evidence cannot be read, the dashboard, `orbit decision show` and `orbit.decision` action `show` return the request with its stored answers and `derived_answers: {"state": "unavailable", "reason": …}`; answering an answer that needs that evidence is still refused. Every answer surface evaluates a chosen answer that is not stored (`accept-findings`, `land`) from fresh owner evidence before taking the task's write lock; under the lock the request is folded again from local records and the answer is admitted only while a digest of the task, its history and its artifact manifest is unchanged, otherwise it is refused as not applicable and nothing is written. A handoff landing applies the same check at its pre-merge fence. The admitted answer's effect keeps its existing candidate, review, protection and identity checks.

## Task References

- [ORB-38274] — implements request-level `DecisionRequested` notification identity and legacy task-keyed state migration (§7.1, §12.11 slice 4).
- ORB-32134 — specifies local board decision summaries and fresh detail and apply eligibility.
- ORB-32136 — builds local board decision summaries, owner-resolved detail and the apply-time recheck.

- [ORB-30028] — builds the decision-history read contract: list filters, paging, the summary projection and `GET /api/decisions/{id}`.
- [ORB-30030] — builds the `decision` kind of `orbit.search`.
- [ORB-29999] — builds the standing-notice digest listing.
- [ORB-30000] — builds resident wording for standing notices.
- [ORB-30021] — proposes the decision history view, its bounded listing and the `decision` search kind ([spec](./specs/decision-history.md)).
- [ORB-30029] — builds the Knowledge › Decisions dashboard view.
- [ORB-29998] — implements `NoticeStanding` and `[decision_channel] notice_after` (§13.2, §13.3, §13.8 slice 1).
- [ORB-29992] — proposes delivering standing `warn` notices through the channel (§13).
- [ORB-29946] — specifies request-level `DecisionRequested` identity (§7.1) and assigns it to §12.11 slice 4.
- [ORB-35477] — skips cached decision projections while an act apply remains pending.
- [ORB-29938] — implements the apply-tool allowlist and its CLI (§12.5, slice 2).
- [ORB-22824] — initially designed plugin-raised decision requests with an apply callback (§12).
- [ORB-21835] — bounds decision-list scanning for the Tasks waiting count.
- [ORB-21097] — implements category enablement, self-answer and the notification wait for precedent decisions.
- [ORB-21092] — proposes model-answer provenance, the `model_answer_review` gate and veto.
- [ORB-21091] — proposes per-answer risk tier and a stored category on decision requests.
- [ORB-21089] — designs precedent-answered decisions and the channel changes in §11.
- [ORB-20736] — adds agent-raised multiple-choice questions on human-crew tasks.
- [ORB-20629] — makes final recovery the one decider for a blocked task, with a self-contained `decide` request.
- [ORB-18309] — shows decision-mail drops and refusals and writes the channel runbook.
- [ORB-18308] — verifies DKIM in core for email submissions.
- [ORB-18307] — sends the daily digest and accepts batched email answers.
- [ORB-18305] — raises proposed and review approval requests for the digest.
- [ORB-18304] — mails decision requests and applies authenticated email replies.
- [ORB-18178] — adds the `DecisionRequested` state trigger.
- [ORB-18177] — registers delegated-human channels and governs `orbit.decision.submit`.
- [ORB-18176] — lists and answers decision requests from CLI, MCP and the dashboard.
- [ORB-18175] — records decision requests and raises them from holds.
- [ORB-17979] — designed the email channel for human decisions on held Orbit work (this folder).
- [ORB-22808] — removed decision assistance, and with it model-answered decisions, in a config-surface reduction.
- [ORB-21242] — resident-orchestrator slice 1: implements the `resident_authority` decision gate.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
