# Tools: decision requests

Contents:

- [Decision requests](#decision-requests)
- [Raising a decision](#raising-a-decision)
- [Resident consensus requests](#resident-consensus-requests)
- [Plugin-raised requests](#plugin-raised-requests)

## Decision requests

`orbit_decision_submit` (`orbit.decision.submit`) and `orbit_decision_digest`
(`orbit.decision.digest`) are governed. Over MCP they are in the `decision-channel`
toolset. Both are callable only by the plugin the
channel is bound to, through its callback session, or by the operator; an agent
session is refused `caller_not_allowed`.

**Submit.** Core verifies that the channel is registered and unrevoked, that the
request is still open against its binding, that the answer is allowed, and the
per-request token (single-use, expiring with the request, keyed to the current
key epoch).

A submission with `raw_message` also gets core's own
DKIM check: core reads the selector key from DNS, verifies the body hash and the
header signature, checks signing-domain alignment with the sender, and refuses
when its result contradicts the forwarded verdicts.

A channel registered with
`require_dkim_verification` refuses a submission without a raw message
(`dkim_verification_required`). Only then is the answer applied as the registered
human, with the channel and the token fingerprint recorded as provenance.

A refusal applies nothing. The refusal codes are `channel_not_registered`,
`channel_revoked`, `caller_not_allowed`, `sender_not_allowed`,
`authentication_failed`, `dkim_verification_failed`,
`dkim_verification_unavailable`, `dkim_verification_required`,
`raw_message_too_large`, `token_invalid`, `token_consumed`, `request_expired`,
`request_superseded`, `answer_not_allowed`, `answer_not_applicable`,
`request_not_found` and `decision_channel_disabled`.

A parse-level
refusal does not consume the token. Only `dkim_verification_unavailable` is
retryable: retry the same submission unchanged; it consumes nothing.

**Digest.** `orbit_decision_digest` takes one `channel`. For every proposed task
without an open `proposed_approval` request, and every review task without an
open `review_approval` request, it raises one open request per (task, gate,
binding), with answers `approve` and `reject` and `raised_by` `digest`.

A proposed or review task with an open plugin request is skipped: the digest
raises no approval request for it. A plugin the channel is not bound to, or an
unregistered channel, is refused `channel_not_registered`; a revoked channel is
refused `channel_revoked`.

- `proposed_approval` binds to the task's description and acceptance criteria
  plus its proposed status.
- `review_approval` also binds to the candidate under review.
- Either request reads `superseded` once its binding stops matching.

The result carries `requests` (the digest), `raised` (what this call raised) and
`expiring` (still-open requests expiring within 24 hours, except legacy
`model_answer_review` requests and approval requests on a task with an open
plugin request). Repeated calls reuse requests for unchanged task bindings;
newly eligible tasks can add requests.

With the channel disabled in this workspace, the call raises and writes nothing
and returns no requests or notices.

When enabled, the result can include `notices`, oldest first (notice id breaks
ties), each with `id`, `title`, `workspace` (its `id` and `name`), `linked_task`
(or `null`) and `age_seconds` (seconds open).

Only readable, effective-open `warn` notices in this workspace or globally
qualify, excluding operator-authored and resident status-line notices, once open
for `notice_after` (60 minutes by default). Standing notices are listed whether or
not the transport already notified the human. The field is omitted when none
qualify or when `notice_after` is `off`.

`orbit.decision` action `list` (`orbit.decision.list`) lists open human decision
requests on held work (or all with `include_closed`), filtered by `gate`,
`task_id` or exact `topic`; each request names its task, gate, allowed answers,
expiry and derived effective state (`open`, `answered`, `superseded` or
`expired`). Seeing a request never answers it.

For past answers, pass `state` (repeatable: `open`, `answered`, `superseded`,
`expired`), repeatable `gate`, `q` (every term must appear, case-insensitively,
in the question, topic, answer labels and consequences, note, request id or task
id) and `projection: "summary"` for one compact row per request (its chosen
`answer`, `answered_by`, `answered_at`, `has_note` and `off_recommendation`,
without options or binding).

A listing that includes a closed state is newest first and returns at most
`limit` requests (50 by default, 200 at most) from `offset`; `total` counts
every match and `truncated` says more remain. Read one request in full with
action `show`. An earlier answer is evidence, never a rule.

Channel administration (`orbit decision channel register|list|revoke|rotate-key`)
is operator CLI only (refused from agent envelopes and plugin callbacks).
`register` generates the channel key and mirrors it to the bound plugin's
`channel_key` secret; a new channel name starts at key epoch 1. An active name
cannot be registered again; revoke it first (or use `rotate-key`). Re-registering
a revoked name uses the previous epoch + 1.

Registration also takes `require_dkim_verification`. `revoke` stops verifying
outstanding tokens (`channel_revoked`); `rotate-key` mirrors a fresh key and
bumps the epoch, invalidating tokens minted under prior epochs.

## Raising a decision

`orbit.decision` action `raise` is the one decision tool an agent
session writes with. It raises a multiple-choice request on a non-terminal
human-crew task, or omits `task_id` for an act request.

For a denied Orbit write whose tool and targets are known, attach concrete
`acts` on the first raise instead of asking in plain text or relaying a command
([Acts](tool-surface-decisions-acts.md)). Inputs:

- `task_id` and `question`: the decision needed, in one or two plain sentences.
- `options`: two to four `{label, consequence, recommended}` objects, or a
  single option carrying `acts`. `label` and `consequence` are one line each.
  With several options exactly one has `recommended: true` and omitted flags
  default to `false`; the recommended option is listed first as answer `1`, the
  rest follow as `2` to `4`. A single act-bearing option is recommended
  automatically and gains a core-written `Leave it` option.
  - Each option may declare `risk_tier` as `routine`, `reversible`,
    `irreversible`, `authority` or `spend`. An omitted tier is `unknown`;
    unrecognised values are refused. A plain agent decision takes the highest
    tier among its options, with `unknown` ranking above `spend`.
  - An act request is tiered `authority` ([Acts](tool-surface-decisions-acts.md)).
    It also gets a category derived at raise. These fields do not answer the
    request.
- `topic` (optional): a structured token of 1-64 characters (letters, digits and
  `. _ : / -`), or a corpus rule id.

The request has gate `agent_request` and `raised_by` `agent_request`. A plain
request matches an open request on the same task when the question (ignoring
case and spacing), topic and option count match: it returns with
`deduplicated: true` and writes nothing.

An act request matches on its per-answer act digests (in answer order) and
filer, ignoring wording and `topic`; a supplied `task_id` limits the match to
that task
([Acts](tool-surface-decisions-acts.md#raising)). A task holds one open
agent-raised request: a raise on a task holding another is refused until
answered. A digest approval does not count.

Open agent-raised requests are capped at 20 per workspace, 5 per resolved writer
label across sessions, and 5 per MCP session (raises with no session skip it). Past
a cap, or on a task that is not a human crew's, the call is refused and no new
request is created; answering a request frees its slot.

Answering stays the operator's (`orbit decision answer`, the dashboard or a
registered channel), except for a resident cycle granted `answer_triage` on a
low-risk, reversible final-recovery triage request, and except when the
request's `topic` names a `file/rule` or a rule id that is in exactly one
decision file, a current corpus rule the operator marked `auto`, with an option
you offered. That match answers immediately.

The history actor is `precedent`, the record names the rule id and the rule's citations, and it
states that the operator approved the rule. A comment tells the operator how
to reverse it with `orbit decision reverse`. Reversal re-opens the request and
restores the task status. An agent label cannot answer a human request, reverse a settlement, or set
`auto` (`orbit decision rule-auto` is operator-only).

An answer is recorded in task history (who, when, option, consequence), moves
the task to `done`, and unblocks `blocked_by` dependents. Non-auto, stale,
superseded or ambiguous rules do not answer; raw history is not authority.

Only merged `current` rules with valid review dates and `depends_on` digests may
be cited. Carry lasting behaviour or policy answers into the owning doc, config
or code in the unblocked task's PR.

## Resident consensus requests

A seated resident can raise a multiple-choice decision from its live cycle with
`orbit.decision` action `raise`, `gate: "consensus_decision"` and its own mandate
as `task_id`. Use the same question and options as above and include any
configured decision `tags`. Orbit rejects unknown tags and lists the known ones.
With several tags the strictest list applies.

With none, the decision requires leader approval. A no-approval decision records
the recommended option in the cycle's checkpoint and appears in the resident
digest. The leader reads these under `decisions_awaiting_veto` in
`orbit.resident.digest`.

Use `orbit.decision.answer` on an addressed request with its `id`, an offered
`answer` id and `checked` records containing `id` and `confirmed`. Include
the current `term` for a leader request. A panel voter casts one ballot.
Ballots are sealed in resident views until the request closes. A shadow
verdict or ballot leaves settlement to the operator.

A reader adds a tag to an ordinary consensus decision with `answer: "add_tag"`
and `add_tag` set to a configured tag. Elections take no tags: `add_tag` on an
election is refused with `consensus_tag_refused` because its quorum route is
fixed.

Adding a tag can send an ordinary decision to a stricter list. The requester can
appeal a peer decline of a held call with `answer: "appeal"`. The operator can reopen a peer settlement with
`orbit decision reverse`.

Any seat can dispute a peer settlement with `answer: "dispute"` and the reason
as `note`. If the call has not run, the request moves up one list (no approval
to leader, leader to panel, panel to operator) and its settlement is withdrawn.
If it ran, the dispute is only recorded for the operator. To call a leader
election, answer a disputed request with `answer: "elect"` and a `note`.

A seat can call one election every 6 hours, and only one can be open. The
election's options are the seats, and every other seat casts one ballot with
`checked`. A seat cannot vote for itself. A seat that reaches the quorum leads
under a new term until its shift ends. A split or a timeout keeps the current
leader.

`checked` separates a ballot from a command only on an election. There, a
candidate seat named `appeal`, `dispute` or `elect` is voted for with
`checked`, and without it is a command. On a held call those words are always
commands.

## Plugin-raised requests

An installed and enabled plugin can call `orbit.decision.plugin_raise` from an
authenticated callback session with `permissions.orbit_tools` consent for that
tool. Granting the callback does not expose it over MCP. The apply tool must
belong to the plugin and declare `execution_kind: mutating`,
`agent_callable: false` and `mcp_scope: none`.

The apply tool must also be on this host's apply-tool allowlist. Only the
operator can add it, from the interactive CLI; agent envelopes and plugin
callbacks are refused:

```
orbit decision apply-tool allow <ns>.<verb>
orbit decision apply-tool revoke <ns>.<verb>
orbit decision apply-tool list [--json]
```

`allow` checks that the installed plugin declares the tool in that shape and
records the plugin's manifest digest, the operator and the time. A raise for a
tool that is not allowed, including before any tool has been allowed, is refused
`caller_not_allowed` and writes nothing.

When a plugin upgrade changes the manifest digest, the entry is suspended:
`list` shows it as `suspended`, and raises are refused `plugin_unavailable`
until the operator allows the tool again. `revoke` takes effect immediately. A
workspace preset can never declare or grant an allowlist entry.

Send `subject`, `summary`, `answers` and `apply`. Each answer has `id`, `label`
and `consequence`. Supply two to four unique ids matching
`[a-z][a-z0-9_]{0,31}`, with a one-line label and consequence of up to 240
characters. Optional `recommended` names an answer id. The gate and all
answers carry the `authority` tier.

`apply` carries `tool`, `revision` and `input`. The revision and subject are
opaque strings of 1–128 printable characters. The input is a JSON object of
at most 8 KiB with the top-level key `decision` reserved. Keep credentials
out of the input because the decision record includes it.

Supply `task_id` for an open task in the callback's workspace or omit it for the
plugin's `someday` holder task. Coordination writes require the owner host. A
repeat raise for the same task, plugin, subject and revision reuses the open
request. A new revision supersedes it. A changed installed manifest digest or a
closed task also supersedes the request.

The workspace holds up to 50 open plugin requests, with up to 20 per plugin. To
withdraw, send `subject` and `withdraw: true`, with the same optional `task_id`.

Read the request and its `plugin_apply` metadata with `orbit.decision` action
`list` or `show`. `orbit attention` folds a task-form request onto an
existing task item when one is present. A standalone item starts at low
severity. An approve-proposed drain holds the task as `decision_pending`
while its plugin request is open.

Only a human answers a plugin request, from `orbit decision answer`, a dashboard
operator session or `orbit.decision.submit`. Precedent and automation writers
are refused. Answering applies in two steps: first the final answer is recorded,
with an `apply` block in state `pending`.

If the plugin is no longer installed and enabled, is turned off in this
workspace, or its apply tool is revoked or suspended, the answer is refused
`plugin_unavailable` and nothing is written. On a host that does not own the
task it is refused `host_not_owner`. Then the apply tool runs once, with the
operator's authority bounded by the plugin's grants.

Its input is the pinned `input` plus a reserved `decision` object: `request_id`,
`answer`, `revision`, `answered_by`, `via` and `note`. The plugin re-checks
`revision` against its live object. Its writes and its audit rows keep the
plugin's provenance, plus a `decision` field `{request_id, answered_by, via}`,
and never the human's label.

The answered request reports `apply_state`: `pending`, `applied`, `failed` (with
the plugin's own error code as `apply_code`) or `unknown`. `unknown` means the
call timed out (recorded at once), its process exited before recording an
outcome, or it stayed pending past the plugin call ceiling plus one minute. The
plugin's one-line `summary` output, or its error, is `apply_summary`.

`show`, `list`, the CLI, the dashboard and the `orbit.decision.submit` response
carry these fields. Nothing retries a `failed` or `unknown` apply: inspect it,
and the plugin may raise a fresh request. Older Orbit binaries do not list
plugin requests in mixed-version fleets.
