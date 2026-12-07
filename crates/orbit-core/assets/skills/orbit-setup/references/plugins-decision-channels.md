# Plugins: decision channels

## Contents

- [Decision channels](#decision-channels)

## Decision channels

A decision channel lets one plugin submit a human's answer to an open
decision request on held work. Registered per host, it binds a channel name,
the human it speaks for, and the plugin namespace allowed to submit.

When the plugin
presents the per-request single-use token minted under the channel's key,
core applies the answer as that human and records the channel and token
fingerprint as provenance.

For what a decision request
is and how held work raises one, see
[run-debugging-decisions.md](../../orbit-orchestrate/references/run-debugging-decisions.md#decision-requests-on-held-work);
this section covers registering, listing, revoking and rotating a channel,
and the plugin-only submit path.

`decision_channel.enabled` (boolean, default `false`) turns decision requests
on for held work in the workspace. While `false`, the digest raises and writes
nothing, and a submit from an allowed caller is refused
`decision_channel_disabled` before the channel is looked up. Enable it, then
register a channel:

```bash
orbit config set decision_channel.enabled true
```

`orbit config set` writes the workspace config unless `--global` is given; a
workspace value overrides a global one per key. Setting `false` turns it off
again. Enabling registers nothing: until `register` runs, a submit is refused
`channel_not_registered`.

Channel management is operator-only on this host. `orbit decision channel
register`, `list`, `revoke` and `rotate-key` are operator CLI commands; the
matching tools (`orbit.decision.channel_register`, `orbit.decision.channel_list`,
`orbit.decision.channel_revoke`, `orbit.decision.channel_rotate_key`) are
inactive with no MCP scope, so no tool call reaches them.

Agents cannot register channels or submit answers: registering is refused
from an agent envelope and any plugin callback, and submit is never callable
from an agent session.

```bash
orbit decision channel register <channel> --human <human> --plugin <plugin>
orbit decision channel register <channel> --human <human> --plugin <plugin> \
  --allow-sender <sender> --allow-sender <other-sender>
orbit decision channel register <channel> --human <human> --plugin <plugin> \
  --require-dkim-verification
orbit decision channel list
orbit decision channel revoke <channel>
orbit decision channel rotate-key <channel>
```

- `register` needs the channel name, `--human` (whom answers are written
  under) and `--plugin` (the namespace allowed to submit). `--allow-sender`
  is optional and repeatable; once any is registered, a submission must
  present one.

  Registration generates the channel key and mirrors it to the bound plugin's
  `channel_key` secret; a new name starts at key epoch 1. An active name
  cannot be re-registered: revoke it first (or `rotate-key`). Re-registering
  a revoked name uses the previous epoch + 1.
  `--require-dkim-verification`
  (off by default) requires core-side DKIM verification: every submission on
  the channel must forward the raw message and pass core's DKIM check, or is
  refused.
- `list` shows each channel's name, human, bound plugin, key epoch and
  fingerprint, allowed senders, whether DKIM verification is required, and
  whether it is revoked. Never key material.
- `revoke` is immediate: outstanding tokens stop verifying and every
  submission is refused `channel_revoked`.
- `rotate-key` generates a fresh key, mirrors it to `channel_key`, and bumps
  the epoch. Every outstanding token is invalidated, even for a still-open
  request; open requests wait to be re-presented under fresh tokens.

The plugin submits through the governed `orbit.decision.submit` path: only
the bound plugin through its callback session, or the operator testing a
channel. Core keeps channel keys in `~/.orbit/state/decision-channels/`,
which no plugin backend can read, even with `orbit_tools`, and agent
sandboxes hide.

The backend does not
need it: the Orbit process that started the backend answers its digest and
submit callbacks, so they work under the default plugin sandbox without
`backend.sandbox: none`. The CLI form:

```bash
orbit decision submit <request-id> <answer-id> --channel <channel> --token <token>
orbit decision submit <request-id> <answer-id> --channel <channel> --token <token> \
  --note "<evidence>" --sender <sender> --auth-results "<header-value>" \
  --raw-message "<raw reply message>"
```

`<request-id>` is the id `orbit decision list` prints; `<answer-id>` is one
of the request's allowed answers. `--note` is evidence kept with the answer
(a pilot-admission `evaluated` answer is refused without one). `--sender` is
the transport sender: a plugin submission must present one, on the channel's
allowlist if it has one; the operator's test submission may omit it.

`--auth-results` is the forwarded Authentication-Results header: a plugin
submission must forward one showing `dkim=pass` and `spf=pass`, and is
refused on `dmarc=fail`; the operator's test submission may omit it.
`--raw-message` is the raw reply for core-side DKIM verification, at most
262144 bytes (256 KiB).

When a raw
message is forwarded, core verifies its DKIM signature itself: it fetches the
selector's public key from DNS (5-second bounded lookup), checks body hash
and signed-header signature, and requires the signing domain to align with
the sender's domain. Core refuses when its result contradicts the forwarded
verdicts.

On a channel registered with
`--require-dkim-verification` the raw message is required; otherwise it is
optional. The tool form takes `id`, `channel`, `answer`, `token`, `note`,
`sender`, `auth_results` and `raw_message`. Never paste a real token or key
into an example, task record or shell history; the examples use placeholders.

Every refusal applies nothing. A parse-level refusal does not consume the
token. The refusal codes:

| Code | What it means |
|---|---|
| `decision_channel_disabled` | Decision channel not enabled in this workspace; nothing applied. |
| `channel_not_registered` | No channel by that name on this host. |
| `channel_revoked` | Channel revoked; its tokens no longer verify. |
| `caller_not_allowed` | Caller is neither the bound plugin through its callback session nor the operator testing the channel. |
| `sender_not_allowed` | Sender not on the channel's allowlist. |
| `authentication_failed` | Transport authentication evidence missing or failing. |
| `dkim_verification_failed` | Core's DKIM check of the raw message failed (unsigned, body hash or header signature mismatch, no key record, or signing domain not aligned with the sender's); forwarded verdicts do not override it. Token not consumed. |
| `dkim_verification_unavailable` | DKIM DNS lookup failed or timed out. Retryable: token not consumed, nothing applied; submit again. |
| `dkim_verification_required` | Channel registered with `--require-dkim-verification`, but no raw message forwarded. |
| `raw_message_too_large` | Raw message exceeds the 262144-byte (256 KiB) bound. |
| `token_invalid` | Token does not verify for this request, channel and key epoch. |
| `token_consumed` | Token already used (single-use), or minted under the previous epoch before rotate-key; a previous-epoch token is consumed when refused. |
| `request_expired` | Request expired while open. |
| `request_superseded` | The hold changed before the answer arrived. |
| `answer_not_allowed` | Answer id not among the request's allowed answers. |
| `request_not_found` | No decision request has that id. |

The digest routine raises what the plugin presents through the governed
`orbit.decision.digest` path, on submit's terms: only the bound plugin
through its callback session, or the operator, never an agent session
(`caller_not_allowed`). An unbound or unregistered channel is refused
`channel_not_registered`; a revoked one `channel_revoked`. The CLI form:

```bash
orbit decision digest --channel <channel>
```

One call returns the whole digest.

For every proposed task without an open `proposed_approval` request, and every
review task without an open `review_approval` request, it first raises one open
request (idempotent per task, gate and binding; answers `approve`/`reject`),
then returns `requests` (the digest), `raised` (raised by this call) and
`expiring` (every open request expiring within the 24-hour digest window, except
legacy `model_answer_review` requests and approval requests on a task with an
open plugin request).

A proposed or review task with an open plugin request gets no digest-raised
approval, and its approval requests are left out of `requests`, `raised` and
`expiring`.

A second call raises nothing and returns the same ids. A
`proposed_approval` request binds to the task's description, acceptance
criteria and proposed status; a `review_approval` request also to the
candidate under review. Either reads superseded once that changes, and the
next digest raises a fresh one. With the channel disabled, the digest raises
and writes nothing and returns no requests or notices.

When enabled, the result may include `notices`, oldest first, ties broken by
notice id. Each has `id`, `title`, `workspace` (home workspace `id` and `name`),
`linked_task` (or `null`) and `age_seconds` (whole seconds since opened).

Only readable, effective-open `warn` notices in this workspace or global
qualify, excluding operator-authored and resident status-line notices, and only
after open for `notice_after` (default 60 minutes), whether or not the transport
already notified the human. Omitted when none qualify, when `notice_after` is
`off`, or when the channel is disabled.

The tool form takes the same
`channel` field. Mail rendering, batching, quiet hours and parsing a
multi-item reply stay the plugin's.

Verify a channel without spending a real answer:

1. `orbit config get decision_channel.enabled` prints `true`. Check this
   first: while `false`, step 3's refusal is `decision_channel_disabled` for
   any channel. `orbit config show --all` lists the key with its source file
   or default.
2. `orbit decision channel list` shows the channel with the expected human,
   bound plugin, key epoch, fingerprint and (if set) allowed senders; a
   revoked channel reads revoked.
3. Submit something bad (an unregistered or revoked channel) and confirm the
   matching code above. Refusals apply nothing, so re-list the request to
   confirm it is still open before the real answer goes through the bound
   plugin.
