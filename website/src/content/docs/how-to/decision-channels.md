---
title: Decision channels
description: "Answer the decision requests held work is waiting on, let agents raise them, and connect a plugin that delivers them to a human and returns authenticated answers."
reader: "an operator answering held decisions or connecting a decision transport plugin"
question: "how do I inspect, raise, answer, and deliver decision requests?"
---

A decision request is held work waiting on a human answer. You can answer one
from the terminal or the dashboard. An agent can raise a choice on a human task
or ask for approval to run acts on an option. A transport plugin can deliver
requests through a registered decision channel and return the human's reply.
Agents can read and raise requests, never answer them.

## Inspect requests or answer directly

```bash
orbit decision list
orbit decision show '<request-id>'
orbit decision answer '<request-id>' approve --note 'Reviewed the proposed scope.'
```

`list` shows open requests. Add `--all` for answered, superseded and expired
ones; a closed listing shows 50 per page, and `--limit` and `--offset` page through the
rest. You can also filter with `--state`, `--task`, `--gate`, `--topic` or `--q`
(every term must match), and `--projection summary` prints one row per request.
`show` prints the request's allowed answer IDs. A stale or expired request refuses the answer.

The dashboard offers the same answers. Answering directly needs no channel and
no token. Over MCP, `orbit.decision` has `list`, `show` and `raise`, and no
answering action.

## Decisions and acts an agent raises

An agent that needs a person to choose can raise a multiple-choice decision on
an open task assigned to a [human crew](/reference/config/#human-crews), instead
of filing a free-text task. Raising needs no transport plugin or decision
channel. The request shows in `orbit decision list` and on the task's dashboard
detail.

```bash
orbit decision raise --task '<task-id>' \
  --question 'Cut over billing before or after the schema migration?' \
  --options '[
    {"label": "Before", "consequence": "Billing reads the new column from day one.", "recommended": true},
    {"label": "After", "consequence": "Billing stays on the old column until the migration lands.", "recommended": false}
  ]'
```

An option can also carry one to eight acts, which Orbit runs in order after an
approver chooses that option. If an act fails, Orbit stops and leaves later
acts unrun. An `orbit` act calls a registered write tool with its input; a
`script` act runs a workspace script with its manifest input as its own run; a
`free_form` act runs one command line in an absolute checkout directory as its
own run. A line the operator approves runs unsandboxed; a line a council
approves runs under the script sandbox at the host's
`[acts.council_ceiling]` — its directory read-only unless a ceiling write root
holds it, the ceiling's write roots, the ceiling's network, and only the `env`
names the ceiling passes — unless the host sets `acts.council_runs = "host"`,
which runs it on the host like an operator press. A `script` or `free_form` act
must be last in its option. With acts, `--options` may contain one option;
Orbit adds a “Leave it” choice. You may omit `--task` only for an act request
with no task. Orbit files a human-crew holder for that request in the routed
workspace. Explicit targets win: a `--task` value (or a task ID named inside
an `orbit` act) routes to the host that owns that task, and the holder is
filed in the task owner's workspace; an explicit or bound workspace, or a
checkout this machine owns, keeps the holder in that workspace. A taskless
raise with no owned workspace — a host-level call, or one raised from a
replica checkout or through a replica-bound client — files the holder in the
host's global `acts.host_workspace`
(`orbit config set --global acts.host_workspace <workspace>`), which must name
a workspace this machine owns.

An act request has the `act_request` gate; find it with
`orbit decision list --gate act_request`. `orbit attention` shows a waiting
request as `act_open`. A failed or unknown run of a pre-approved command line
can appear as `act_failed`.

For example, this one-option request adds a task comment only after approval:

```bash
orbit decision raise --task '<task-id>' --host '<host-name-or-machine-id>' \
  --question 'Add a reminder to check the billing migration?' \
  --options '[
    {"label": "Add reminder", "consequence": "Adds a comment asking the team to check billing after migration.", "recommended": true,
     "acts": [{"kind": "orbit", "tool": "orbit.task.update",
       "input": {"id": "<task-id>", "comment": "Check billing after the migration."},
       "reason": "Record the reminder on the task."}]}
  ]'
```

Over MCP the same call is `orbit.decision` action `raise`.

| Input | Rules |
|---|---|
| `--task` | An open task assigned to a human crew. Omit it only when raising acts with no task; Orbit creates a human-crew holder for that request. A done, rejected or archived task refuses the raise. |
| `--host` (optional) | Registered host name or machine ID where the request lives and its acts run. |
| `--question` | One or two sentences, at most 600 characters. |
| `--options` | A JSON array of two to four objects, or one object when it carries acts. Each has a one-line `label`, a one-line `consequence` and a `recommended` boolean; exactly one option is recommended. An option may carry one to eight acts. When `--options` contains one act-bearing option and no others, Orbit recommends it automatically and adds a non-recommended `Leave it` choice. With multiple options, mark exactly one `recommended: true`; omitted flags default to `false`. |
| `risk_tier` (per option, optional) | `routine`, `reversible`, `irreversible`, `authority` or `spend`. Omitted means `unknown`. Any other value refuses the raise. A plain agent decision takes the highest tier among its options, and `unknown` ranks above `spend`. For an act request, Orbit assigns `authority` to each act-bearing option and the request itself, even if a non-act option declares a higher tier. |
| `--topic` (optional) | A structured topic or corpus rule ID. See [Precedent for repeated decisions](#precedent-for-repeated-decisions) for the auto-answer conditions. |

Open requests have different reuse keys. Plain requests reuse by holder,
normalized question (case- and whitespace-insensitive), topic, and equal
option count: each plain answer carries an empty act digest, and digests are
compared per answer in order, so `[[], []]` does not match `[[], [], []]`.
Retrying the same question and topic with a different number of options on the
occupied holder is refused until the open request is answered.

An act request is reused only when the filer, the ordered act digests (compared
per answer, in order) and the target bindings all match. The bindings record, at
the raise:

- for a call to `orbit.task.update`, `orbit.task.repilot`, `orbit.task.reject`,
  `orbit.task.delete`, `orbit.task.artifact.put`, `orbit.task.review_reset`,
  `orbit.task.reconcile_review`, `orbit.task.requeue` or
  `orbit.task.resume_delivery`, the task it targets: its revision (a digest of
  its description and acceptance criteria) and its status, which Orbit compares
  as well. The task is the call's `id` input, or `task_id` when `id` is absent;
  a call with both `id` and `task_id` is refused.
  `orbit.task.block_triage`, `orbit.workflow.land` and `orbit.workflow.refresh`
  take a task ID but record no task binding;
- for an `orbit.config.set` call, the setting's `key` and the value it holds
  before the write (`unset` when none).

Other task IDs in an act's input, such as a `dependencies` entry on
`orbit.task.add`, are not bound. Changing one makes a different act, but a
change to the state of the task that ID names does not supersede the request.

Question wording is ignored, and `--task` limits the match to that holder. The
same filer can therefore retry unchanged acts with a revised question and get
the existing request.

If the filer and act digests match but the bindings have moved, the open request
is stale:

- Without `--task`, Orbit first returns any current exact match. A stale request
  with the same filer and ordered act digests remains open when that current
  request is reused.
- With `--task` naming its holder, the new request replaces it on that holder,
  only when every open agent-raised request there is a stale act request from
  the same filer with the same ordered act digests.
- Without `--task`, Orbit supersedes the stale requests on holders it filed
  itself, archives each of those holders whose requests have all been superseded
  or have expired, then checks admission for a new holder. The request caps and
  configured-human-crew requirement can refuse it after the stale requests have
  been superseded, leaving no new holder. A stale request on any other task
  stays open.

Otherwise, if the holder already has a different open agent or act request — for
example, the same question with changed acts — the raise is refused until it is
answered. An approval request that the
[digest](#request-an-approval-digest) raised on that holder does not block it.

Agent-raised requests have three independent caps, each checked before a new
request is written. A workspace holds at most 20 open agent-raised requests. One
filer—the resolved writer label for the raise—holds at most 5 open requests
across all sessions in the workspace. An explicit `agent` or `model` supplies
that label; otherwise Orbit resolves it from the caller. For an MCP raise,
session provenance can supply the label even when the raise omits both fields.
If the MCP session does not identify a filer, Orbit refuses the raise rather
than falling back to the process actor. Separately, one MCP session holds at
most 5 open requests, regardless of filer; a raise without an MCP session, such
as one from the local CLI, skips that per-session cap. Past any cap the raise is
refused and no new request is created.

By default, only the operator approves an act request, from `orbit decision
answer` or the dashboard. A configured act council can approve when host
configuration enables machine approval and the `act-council` routine is enabled
in the workspace holding the request. Of `orbit` acts it can approve only an
auto-task's `add` or `update`. The host sets the approval threshold separately
for `orbit`, `script` and `free_form` acts; the operator can always approve
directly. A council-approved `free_form` line runs under the sandbox
described above, not on the host, unless the host sets
`acts.council_runs = "host"`.

A single recommended `free_form` act can also settle automatically under the
operator's [`acts.allow` rules](/reference/config/#task-ids-decisions-seeding-and-housekeeping)
when no other option carries acts and all pre-approval conditions hold.
A matching command alone is insufficient.

### Compare the council with your own answers

Before you set `acts.machine_approval` to `"on"`, run the council in
`shadow` — ballots are recorded while you still decide every request — and
read how often the council reached your answer:

```bash
orbit decision council-report
orbit decision council-report --json
```

The report is read-only: it approves nothing, runs no act and changes no
setting. Run it as the operator, in the workspace whose requests you want
to compare. It is refused from an agent envelope: the ballots it shows
must stay hidden from a council member while a request is open, and there
is no MCP action for it.

Only some requests enter the figures. The report scans this workspace's
`act_request`s, including closed ones, and counts a request only when a
council sat on it and you answered it yourself:

- a request with no council record, or with no recorded answer yet, is
  skipped;
- a request the council itself answered (`act:council`) is counted only
  in `council_answered`, never in an agreement denominator below, because
  there is no operator answer to compare it with;
- a request another automation answer settled — for example a precedent,
  a model answer or a pre-approved `act:allow` line — is skipped entirely.

For each counted request, the council *approved* when it reached its
threshold on the option it judged, normally the recommended one. A
council that was still open when you pressed, that passed the request up
to you, or that could no longer reach its threshold counts as not
approving. You approved that judged option when your answer chose it; any
other answer counts as not approving it. The two sides *agree* when both
approved it or neither did.

Each row reports `agreed` out of `total` observations, with `share` as
their fraction (`AGREEMENT` in the table, a percentage to one decimal;
`null`, rendered `—`, when `total` is 0):

| Row | Observations |
|---|---|
| `Requests` | Every request a council sat on that you answered yourself, as defined above. |
| `Requests in shadow` | The subset of `Requests` whose council sat while `machine_approval` was `shadow`. Use this row as the pre-`"on"` evidence: in shadow the council cannot answer, so every seated request you settle is comparable. |
| `Requests with a <kind> act` | One row per act kind (`orbit`, `script` or `free_form`) on the option the council judged, counted once per request per kind. A judged option carrying two kinds counts in both rows, so these totals can sum to more than `Requests`; a kind with no counted request has no row. |
| `Ballots, raiser's model family` / `another model family` / `family unknown` | Individual ballots on counted requests, split by whether the member's model family matched the raiser's when both were known. One request contributes one observation per ballot cast, so ballot totals are not request totals. A ballot agrees when its `approve` verdict matches your approval of the judged option as defined above: `decline` and `pass_up` ballots agree exactly when you did not approve that option. |

The summary line under the table splits the same `Requests` observations
into four outcomes — both approved, council only, operator only, and
neither approved — which sum to the `Requests` total. `answered by the
council` adds the separate `council_answered` count described above.
Read the split, not just the agreement share: agreement includes
*neither approved*, so a high share can rest mostly on refusals to
approve. The disagreement that matters most before turning machine
approval on is `council only`, where the council would have released acts
you refused; `operator only` is the opposite miss, and under `"on"` those
requests still come to you. Check `total` beside every share — a share
over a handful of observations moves with a single answer, and a `—`
means nothing was counted there yet. After you set `"on"`, expect
`council_answered` to grow and the agreement rows to cover only the
requests you still settle yourself.

In `--json`, the same figures are `requests`, `shadow_requests`,
`by_kind`, `ballots` (`same_family`, `different_family`, `unknown_family`),
`outcomes` (`both_approved`, `council_approved_operator_did_not`,
`operator_approved_council_did_not`, `neither_approved`) and
`council_answered`.

### Answer a raised decision

`orbit decision show '<request-id>'` lists each option with its answer ID. The
raiser's recommended option is always `1`. While the request is open, the JSON
output also says:

- `undo` on each answer: `state` is `yes`, `no` or `not_stated`, with one
  `sentence`. Treat `not_stated` as final.
- `recommendation`: the recommended answer and its `source`. `orbit_checked` means
  Orbit recommends the answer and has just checked it, with a `reason` and
  `checked_at`. `agent_opinion` is the pick of the agent that asked.
  `not_checked` means Orbit could not check it, or has not: a list never checks
  advice to keep a task blocked, but `show` does. Answering with that advised option
  checks again: once another answer can go through, Orbit refuses it, says why and
  keeps the request open.


```bash
orbit decision answer '<request-id>' 1 --note 'Confirmed with billing.'
```

You can also press the matching button on the task's dashboard detail.
Answering records the selected option. If it has no acts, the holder completes
immediately and unblocks any task waiting on it. If one of its acts can no longer
run as approved, Orbit refuses the answer, says why and keeps the request open.
Otherwise, if it carries acts, the request is recorded as answered while Orbit runs them, but the holder completes
and unblocks dependents only after every selected act succeeds. If an act
fails, the holder task stays incomplete and dependent tasks stay blocked. Use
`orbit decision show` to inspect the recorded result of each act. If the task
has left its human crew since the request was raised, Orbit refuses the answer
and keeps the request open.

### Precedent for repeated decisions

A corpus rule lets the operator answer a kind of decision once. A precedent
answers an eligible newly raised request only when its topic matches the exact
qualified rule (`topic/rule`) or a unique bare rule ID, the rule is current and
operator-approved for auto-answer (`auto`), and its answer chooses one of the
request's offered options. Precedent matching does not change the reuse rules
above. These commands are CLI only:

| Command | Effect |
|---|---|
| `orbit decision rule-auto <rule> <on\|off>` | Turns auto on or off for one current rule in the workspace's decision corpus. `<rule>` is `topic/rule` or a unique rule ID. The command rewrites that rule's file. Commit the change. |
| `orbit decision reverse <id>` | Re-opens a request that a precedent or model answered, and restores the task status that answer recorded. Operator only. |

## Existing plugin requests

Use `orbit decision raise` or `orbit.decision` action `raise` to ask an ordinary
multiple-choice question on a human-crew task. It requires a question and options
and creates a task decision. It does not create a `plugin_request`, invoke a
plugin callback, or run a plugin apply tool. The guidance below applies only to
`plugin_request` records already persisted by an earlier plugin implementation.

For existing `plugin_request` entries, the operator manages host-local consent
for the plugin's apply tool outside an agent run or plugin callback:

```bash
orbit decision apply-tool allow inventory.apply_decision
orbit decision apply-tool list
```

Use the installed tool's `<namespace>.<verb>` name. It must belong to the
plugin and be declared mutating, `agent_callable: false`, and
`mcp_scope: none`. Allowing it is host-local consent to run it when a human
answers, and is pinned to the installed plugin's manifest digest. A changed
manifest suspends the consent; inspect the upgrade and allow the tool again to
consent to the new digest. That suspension is the allowlist entry's state. For
an existing request, a manifest change can instead supersede the request at
answer time, as described below.

To prevent future answers from admitting an apply with this tool, revoke
consent on the host:

```bash
orbit decision apply-tool revoke inventory.apply_decision
```

When an existing plugin request is answered and its apply tool runs, Orbit adds
a top-level `decision` key carrying the request ID, answer, revision, human,
answer surface and note. The plugin should check the revision before changing
its object.

The current task decision raise route has no operation for creating or
withdrawing a plugin request. Do not use it as a plugin-object callback.

When a human answers, Orbit first re-folds the request under the task lock. If
the installed manifest digest no longer matches the digest recorded in the
request's plugin binding, the request reads as superseded and the answer is
refused `request_superseded`; re-allowing the tool at the new digest does not
revive it. Only a request still open after that fold reaches apply admission,
where Orbit checks that the plugin and tool are still available and allowed at
the manifest digest recorded in the request's apply metadata (`plugin_apply`).
If that admission check fails — the plugin or tool is unavailable, or consent
is missing, revoked or suspended at the recorded digest — the answer is refused
`plugin_unavailable`, nothing is written, and the otherwise open request stays
open until it expires or consent is restored at the recorded digest.

Otherwise Orbit records the answer and a pending apply under the task lock, then
releases the lock and calls the plugin tool once. The apply outcome is recorded
separately. Revoking consent after the answer is admitted does not guarantee
that its apply will stop; it may still complete.

After answering, run `orbit decision show '<request-id>'` to check the apply
outcome before taking further action. The answer remains final if the apply
fails or times out; a timeout has an unknown outcome, and Orbit does not retry
it. Inspect the plugin object before deciding what to do next. An upgrade can
supersede an existing request, so re-allowing a new digest does not authorize
an old request at its previous digest.

## Enable requests in a workspace

The rest of this page sets up a decision channel. You need a plugin that
implements the exchange: registering a channel does not install a mail plugin,
send a digest or poll for replies.

Run from the registered workspace:

```bash
orbit config set decision_channel.enabled true
```

The setting defaults to `false`. When it is on:

- blocked-task final recovery and resolvable task-pilot admission holds raise
  decision requests (a stale assessment raises no request because decision
  answers cannot resolve it; resolve a stale assessment by requesting a fresh
  pilot with `orbit task repilot <id>`);
- the [digest](#request-an-approval-digest) raises approval requests for
  proposed and review tasks.

`orbit task show` lists a task's open requests in `open_decisions`.

The setting is per workspace. Channel registrations belong to the host and can
be used by its workspaces. While the setting is off, a digest call returns no
requests and writes nothing, and channel submissions are refused with
`decision_channel_disabled`.

## Prepare the transport plugin

[Install and grant](/how-to/plugins/) your transport plugin on the same host. It
must implement delivery and reply parsing, and call two Orbit tools. An
illustrative manifest excerpt, with `approvals` as an example namespace:

```yaml
metadata:
  name: approvals
spec:
  permissions:
    orbit_tools:
      - orbit.decision.digest
      - orbit.decision.submit
  secrets:
    - name: channel_key
      description: Decision-channel token key managed by Orbit.
      rotatable: true
```

- Grant `orbit_tools`, plus whatever network or other permissions the transport
  needs.
- Declare `channel_key` so the backend receives the channel's key. Registration
  supplies the value. Keep transport credentials in other declared secrets.
- Use a dedicated namespace per channel. Registering or rotating another channel
  for the same namespace replaces its `channel_key`.
- The default plugin sandbox is enough. The backend needs no
  `backend.sandbox: none`.

Orbit identifies the plugin by the callback session it issued to the backend,
not by a name in tool input or an environment variable. See the
[callback and secret contract](/reference/plugin-manifest/#permission-and-callback-boundaries).

## Register as the operator

Run these yourself on the host, outside an agent run or plugin callback. Replace
the example human, plugin namespace and sender with yours:

```bash
orbit decision channel register human-approvals \
  --human 'Alex Rivera' --plugin approvals \
  --allow-sender alex@example.com \
  --require-dkim-verification
orbit decision channel list
```

Registration creates a key and mirrors it to the plugin's `channel_key` secret;
a new channel name starts at key epoch 1. An active name cannot be registered
again; revoke it first (or use `rotate-key` to replace its key). Re-registering
a revoked name uses the previous epoch + 1. `list` shows each registration with
its epoch and revocation state, never key material.

| Argument | Rules |
|---|---|
| `<CHANNEL>` | Starts with a lowercase letter. Lowercase letters, digits, `-` or `_`. |
| `--human` | Must identify a human, not an automation actor. |
| `--plugin` | The plugin namespace allowed to submit through this channel. |
| `--allow-sender` | Repeat for several senders. Matching trims whitespace and ignores case. Without it core sets no sender restriction, but plugin submissions still need a sender and authentication evidence. |
| `--require-dkim-verification` | Off by default. When on, every submission must forward the raw reply and pass core-side DKIM verification. When off, core checks the forwarded authentication verdicts, and still verifies DKIM whenever a raw message is supplied. |

Registering, revoking and rotating keys are operator CLI operations. They have
no MCP tools and are refused from agent runs and plugin callbacks.

## Request an approval digest

As the operator, inspect the digest with:

```bash
orbit decision digest --channel human-approvals --json
```

The bound plugin calls the same tool through its callback session:

```bash
orbit tool run orbit.decision.digest --input '{"channel":"human-approvals"}'
```

This is a write. It raises missing `proposed_approval` and `review_approval`
requests, each with `approve` and `reject` answers. A proposed or review task
with an open plugin request is skipped, so this call raises no approval request
for it. Calling again does not raise a duplicate while the request is open.

The JSON includes these lists:

| Field | Contents |
|---|---|
| `requests` | The digest: approval requests, plus requests nearing expiry. |
| `raised` | Requests this call created. |
| `expiring` | Open requests that expire within 24 hours. Legacy `model_answer_review` requests (nothing raises that gate now) and approval requests on a task with an open plugin request are left out. |
| `notices` | Optional standing notices; omitted when none qualify or notices are disabled. |

Each `notices` entry has five fields: `id`, `title`, `workspace` (the notice's
home workspace `id` and `name`), `linked_task` (the linked task, or `null`) and
`age_seconds` (whole seconds since it was opened). The list is ordered oldest
first, with notice ID breaking ties.

Only readable, effective-open `warn` notices from this workspace or the global
scope qualify. Operator-authored notices and resident status-line notices are
excluded, and a notice must have been open for at least
`[decision_channel] notice_after` (60 minutes by default). Standing notices stay
in the list whether or not the transport has already notified the human. Setting
`notice_after = "off"` or disabling the decision channel omits `notices`.

The digest sends no message and approves nothing. The plugin renders and
delivers it. For every open request, use `orbit decision list`. Agents are
refused with `caller_not_allowed`, and a plugin bound to another channel with
`channel_not_registered`.

## Return an authenticated reply

The transport mints a token for each request from its `channel_key` secret and
the current channel epoch. No Orbit tool returns or mints tokens. The token is
the first 26 characters of unpadded RFC 4648 Base32 of:

```text
HMAC-SHA256(hex_decode(channel_key), UTF8(request_id|task_id|epoch|expires_at_unix_seconds))
```

The separators are literal `|` characters. The epoch and expiry are decimal
integers. Present the request, its allowed answers and the token to the human,
then parse the reply. From the bound plugin's callback session, call
`orbit.decision.submit` with input shaped like this:

```json
{
  "channel": "human-approvals",
  "id": "<request-id>",
  "answer": "approve",
  "token": "<per-request-token>",
  "note": "Reviewed the proposed scope.",
  "sender": "alex@example.com",
  "auth_results": "<actual Authentication-Results header from the transport>",
  "raw_message": "<complete original raw reply, preserving headers and body>"
}
```

Forward the actual evidence from the reply:

- Plugin submissions require `sender` and `auth_results`. Core requires
  `dkim=pass` and `spf=pass`, and refuses `dmarc=fail`.
- A sender outside the channel's allowlist is refused.
- With `raw_message`, core verifies the DKIM signature itself and checks that
  the signing domain aligns with the sender. The limit is 262144 bytes
  (256 KiB). The registration above requires a raw message.

A successful submission writes as the registered human and records the channel
and token fingerprint. The gate's own rules still apply: for example, a
proposed approval cannot bypass an admission hold.

To test a channel as the operator, use the same path:

```bash
orbit decision submit '<request-id>' approve \
  --channel human-approvals --token '<per-request-token>' \
  --sender alex@example.com --auth-results "$AUTH_RESULTS" \
  --raw-message "$RAW_MESSAGE" --note 'Reviewed the proposed scope.'
```

An operator test may omit the sender and forwarded verdicts. A channel that
requires raw-message verification still requires the message.

## Handle expiry, replay and key changes

Requests live 72 hours by default. Read each request's `expires_at`. An
approval request is bound to the task's description, acceptance criteria and
status, and a review approval also to the candidate under review. A change to
a request's binding supersedes it. Tokens are single-use and expire with their
request. A refusal never applies the answer.

| Refusal | What to do |
|---|---|
| `caller_not_allowed`, `channel_not_registered`, `channel_revoked` | Check the callback identity and the host registration. Agents cannot submit. |
| `sender_not_allowed`, `authentication_failed` | Fix the sender or the forwarded evidence. No token is consumed. |
| `dkim_verification_required`, `raw_message_too_large`, `dkim_verification_failed` | Supply an intact raw reply within the size limit that passes verification. No token is consumed. |
| `dkim_verification_unavailable` | Retry when the DNS lookup is available. Nothing was consumed or applied. |
| `token_invalid` | Check the request, channel, key and epoch. Nothing is consumed. |
| `answer_not_allowed` | Use a listed answer and any required note. No token is consumed. |
| `request_expired`, `request_superseded` | Fetch current requests and present the current decision again. An authenticated stale attempt consumes the token. |
| `token_consumed` | Do not replay the reply. The token was already judged, or a key rotation invalidated it. Inspect the current request. |

To replace a key as the operator:

```bash
orbit decision channel rotate-key human-approvals
```

Rotation increments the epoch and mirrors a fresh key to the bound plugin. Every
outstanding token becomes invalid. Open requests keep waiting: have the plugin
present them again with fresh tokens.

To stop a channel immediately:

```bash
orbit decision channel revoke human-approvals
```

Further submissions are refused with `channel_revoked`, and a revoked channel
cannot be rotated. To restore it, register it again. Its epoch advances, so
tokens from the revoked registration cannot verify.
