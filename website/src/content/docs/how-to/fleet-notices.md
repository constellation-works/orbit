---
title: Post and retire fleet notices
description: "Tell agents and operators about an incident or maintenance window with a scoped, expiring notice, then close it."
reader: "an operator or agent sharing temporary operational news across a workspace"
question: "how do I post, inspect, and close fleet notices?"
---

A fleet notice tells agents and operators about a short-lived incident,
planned maintenance, or other operational news. It informs its readers; it
grants no authority and overrides no policy.

## Post, inspect and close

Run these from the workspace the notice concerns.

1. Post the notice. The command prints its ID.

   ```bash
   orbit notice post --kind incident --title "Build cache unavailable" \
     --body "Builds may take longer while the cache is restored." \
     --dedupe-key build-cache:unavailable \
     --evidence url=https://example.com/cache-incident --expires-in 12
   ```

2. Check what readers see.

   ```bash
   orbit notice list
   orbit notice show <notice-id>
   ```

3. Close it when it no longer applies.

   ```bash
   orbit notice close <notice-id> --reason "Build cache restored"
   ```

A notice also ends when it expires, or when its linked task is done. A
workspace `warn` with `pull_request` evidence is the exception: it ends once its
task is done, archived or rejected and the evidence matches the task's pull
request, even with `--keep-after-done`, unless it expires within two hours.
Closed and expired notices stay listable for 30 days:

```bash
orbit notice list --status all   # or closed, expired
```

## Post options

| Option | Effect |
| --- | --- |
| `--kind` | Required. `warn`, `incident`, `maintenance` or `info`. |
| `--title` | Required. One line, at most 120 characters. |
| `--body`, `--body-file` | Plain text, at most 4096 UTF-8 bytes, inline or read from a file. |
| `--scope` | `workspace` (default) reaches the workspace you post from. `global` reaches every workspace whose readers can reach the same owner, not every independent owner. |
| `--expires-in`, `--expires-at` | Hours from now, or an RFC 3339 instant at least five minutes ahead. Give one, not both. Defaults: 72 hours for a warn or incident, 12 for maintenance, 168 for info. A request over [your cap](#who-can-post-and-close) is refused. |
| `--link <task-id>` | The task the notice is about, usually its fix. The task must belong to the same owner. The notice closes when the task is done, unless you pass `--keep-after-done`. A workspace `warn` with matching `pull_request` evidence instead closes when the task is done, archived or rejected, even with `--keep-after-done`, unless it expires within two hours. |
| `--evidence TYPE=VALUE` | A reference of type `task`, `run`, `friction`, `pull_request`, `decision`, `url` or `commit`. Repeatable. References are stored and shown, never fetched. A `pull_request` reference is compared with the linked task's recorded pull request. |
| `--host` | Machine ID that a maintenance notice concerns. Repeatable. |
| `--dedupe-key` | Names the subject: 1–128 characters of lowercase letters, digits, `.`, `_`, `:`, `/` and `-`. Defaults to `task:<linked_task>` when linked, else a slug of the kind and title. |

## Report the same subject again

The dedupe key identifies a subject within its workspace. If an open notice
already holds the key, your post does not create a second notice. It updates
the notice when you are allowed to edit it. Otherwise it corroborates it: the
content stays and the report count goes up. The post reports its outcome as
`created`, `updated` or `corroborated`, and is safe to retry after a lost
reply.

## Who can post and close

Orbit takes the poster class from the session, not from a field in the post.

| Poster | Can post | Can close | Longest expiry |
| --- | --- | --- | --- |
| Operator | Any notice | Any notice | 720 hours |
| Orchestrator | Any notice | Its own crew's notices, and notices that orchestrators or agents posted | 168 hours; 72 for maintenance |
| Managed agent | `incident` or `info`, in its own workspace, with a linked task or evidence | Its own task's notices | 24 hours, also its default |
| Resident mandate | `warn`, `incident` or `info`, in its own workspace. Needs no linked task or evidence: its mandate is the evidence. | Its own task's notices | 168 hours for `warn` (72 default); 24 hours for others; status lines expire at twice the heartbeat (168 hours after pause or takeover; stop lines close immediately) |

A managed task can hold at most 2 open notices and make 5 posts in 24 hours. The workspace-wide
limit is 20 open notices. A resident mandate may hold up to 10 distinct open non-status asks in
addition to its mandatory status line. A standing warn and its matching escalation name the same
ask, so the pair shares one slot. The status line is exempt from the per-mandate count but
still counts toward the workspace limit. Each mandate may make 30 posts per hour.

## Where a notice is listed

The workspace you post from is the notice's home, and that workspace's owner
holds the record.

- `orbit notice list` shows the workspace's open notices and the global
  notices homed elsewhere on the same owner, ordered by kind (`warn`,
  `incident`, `maintenance`, `info`), then newest update time. It returns up to
  50 notices by default (`--limit <n>` changes the cap) and warns when more match.
- A federated list with no workspace merges every reachable owner. Check its
  `degraded` result for owners that could not be read.
- `orbit notice show` prints the full body in any state, and the history for
  operators.

## Notices for agents

### MCP

The `notice` toolset exposes `orbit_notice_post`, `orbit_notice_list`,
`orbit_notice_show` and `orbit_notice_close`, the names clients see in
`tools/list`. `orbit tool run` takes the canonical dotted names instead:
`orbit.notice.post`, `orbit.notice.list`, `orbit.notice.show` and
`orbit.notice.close`. A server without a role does not include it: start it
with `orbit mcp serve --toolset notice`, or choose a
[role or toolset](/how-to/mcp-integration/#toolsets) that does.
`orbit tool run` and activities reach the tools under their own permissions.

### Activity briefs

An `agent_loop` activity gets a `fleet_notices` block in its prompt only when
its YAML asks, with `fleet_notices: read` or `post` or a non-empty
`notice_instruction`. That block holds up to 5 open notices, marked as untrusted
data: open notices homed in the run's workspace, and open global notices from
the same owner.

`warn` notices and residents' status lines are excluded: an operator ask and a
resident's own status report give a working agent nothing to act on, and would
crowd incidents out of the block. Posting guidance, from `fleet_notices: post`
or `notice_posting_instruction`, applies whenever the activity may call
`orbit.notice.post`, even when no block is delivered. None of these grants
authority. See the
[fleet notice instructions](/reference/activity-yaml/#fleet-notice-instructions)
reference for each level and its built-in text.

### Resident cycles

A resident cycle is an `agent_loop` activity with neither opt-in field, so it
gets no `fleet_notices` block. Its brief quotes its own notices instead: up to
20 notices in the mandate's scope, in every state. Open notices come first, then
the retained closed and expired ones, and every kind is included, status lines
too.

Each body is cut to 600 characters, and each entry shows its `status`. Notices
not quoted are counted in `notices_omitted`, but the brief gives no ID for any
of them. A list runs against one workspace only — that workspace's notices plus
same-owner globals — so a resident based in workspace A still misses a
workspace-local notice homed in covered workspace B. Repeat the targeted list in
each covered workspace:

```bash
orbit --workspace <name|ws_*|checkout-path> notice list --status all   # or closed, expired
```

Use `--status all`, `--status closed` or `--status expired`, because the
default `open` leaves out ended notices. The selector is a registered name, a
`ws_*` ID or a checkout path; running the same list from that workspace's
checkout works too. Then read its full body with the returned ID in the
notice's actual home workspace, even when someone else posted it:

```bash
orbit --workspace <home> notice show <notice-id>
```

Over MCP, the same steps pass `workspace` to `orbit_notice_list` and
`orbit_notice_show`. `orbit tool run` takes the canonical dotted names,
`orbit.notice.list` and `orbit.notice.show`.
