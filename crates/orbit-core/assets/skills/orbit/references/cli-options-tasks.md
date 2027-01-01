# CLI option details: tasks

What an option does beyond its one line of help. Each entry names the subcommand, then the option. An option that is
not here has nothing to add to `orbit <command> --help`, which also lists the accepted values.

## Contents

- [`orbit decision`](#orbit-decision)
- [`orbit experiment`](#orbit-experiment)
- [`orbit friction`](#orbit-friction)
- [`orbit notice`](#orbit-notice)
- [`orbit search`](#orbit-search)
- [`orbit task`](#orbit-task)

## `orbit decision`

- `list --state <STATE>`: Only requests in this effective state, repeatable. Default: open, or every state with --all.
- `list --q <Q>`: Only requests whose question, topic, answers, note, request id or task id hold every term,
  case-insensitively.
- `list --projection <PROJECTION>`: full returns whole records; summary returns one row per request with its answer.
- `list --limit <LIMIT>`: Page size, 1 to 200. Default: 50 when closed requests are listed, else every open request.
- `raise --task <TASK_ID>`: The human-crew task the decision is for (omit when raising acts with no task).
- `raise --host <HOST>`: Host where the request lives and its acts run (registered host name or machine_id).
- `raise --options <OPTIONS>`: JSON options for the decision request (2-4, or 1 with acts). Full rules:
  [flag details](cli-flag-details.md).

## `orbit experiment`

- `add --population <POPULATION>`: Which tasks to enroll, as a JSON object (complexity, task_type, tags_include,
  tags_exclude, origin). Also on `orbit experiment update`.

## `orbit friction`

- `update --rehome-to <REHOME_TO>`: Optional registered workspace that owns a misfiled friction. Moves the record
  there unless --move false. An empty string clears a recorded disposition.
- `update --move <MOVE>`: With --rehome-to: false records the rehome-required disposition without moving. For a
  workspace that is not registered here. Defaults to true.

## `orbit notice`

- `list --include-global <INCLUDE_GLOBAL>`: Also list global notices homed elsewhere on this owner (default true).
- `post --evidence <TYPE=VALUE>`: Evidence reference (task, run, friction, pull_request, decision, url or commit),
  repeatable.

## `orbit search`

- `[query]`: Search terms: tasks match non-adjacent terms, frictions a substring. Tasks match all terms first, then
  partial matches by term count and BM25. Frictions match a case-insensitive substring.
- `--kind <KIND>`: Restrict results to one corpus kind.
- `--limit <LIMIT>`: Maximum total results returned; 0 uses the default: 10. Counted across all kinds when --kind all,
  round-robin per kind to ensure fair representation.
- `--tag <TAGS>`: Filter by tag (AND semantics). Applies to task and friction results; decision requests carry no
  tags.
- `--exclude-tag <TAGS>`: Drop results carrying any of these tags. An entry ending in :* drops every tag in that
  namespace, e.g. auto-task:*. Matching ignores case. Composes with --tag; a tag in both is refused. Applies to task
  and friction results; decision requests carry no tags.
- `--all`: Include every status for the queried kind. Task defaults to proposed/backlog/in-progress/review/blocked;
  --all adds done/rejected/archived/someday. Friction defaults to open; --all adds triaged/resolved. Decision defaults
  to answered; --all adds open/superseded/expired.
- `--status <STATUS>`: Explicit per-kind status override, e.g. task:open,friction:open. Also decision:superseded.
  task:open covers proposed/backlog/in-progress/review/blocked. Overrides --all for the named kind.
- `--workspaces <SELECTOR>`: Also search this registered workspace (repeat or comma-separate). Federates across
  several workspaces when repeated; every hit is labelled with the workspace it came from. Accepts a registered name,
  a `ws_*` ID, or an absolute checkout path. Distinct from the top-level `orbit --workspace`, which binds the whole
  invocation to one checkout.
- `--all-workspaces`: Search every active workspace registered on this machine. Overrides `--workspaces`.

## `orbit task`

- `add --tag <TAGS>`: Task tags; repeat or comma-separate for multiple tags. `os:linux`, `os:macos` or `os:windows`
  limits which host OS may run the task; any other `os:` value is rejected.
- `add --granted-tools <GRANTED_TOOLS>`: Exact canonical tool names an operator grants the implementing activity
  despite its deny list (operator only).
- `add --requires-labels <LABEL>`: Capability labels a host must carry to run the task; repeat or comma-separate. A
  host needs all of them, drawn from its `machine.labels` plus its OS.
- `add --not-before <TIME>`: Earliest dispatch start: an RFC 3339 instant (`2026-11-06T09:00:00Z`) or local
  `YYYY-MM-DDTHH:MM`. Also on `orbit task update`.
- `add --plan <PLAN>`: Optional task plan payload. Leave blank for the executing agent or planning activity to author
  later.
- `add --context <CONTEXT>`: Task context selectors (`file:`, `dir:`, `symbol:path#name:kind`); repeat or
  comma-separate.
- `add --complexity <low|medium|hard|xhard>`: Required. `xhard` is reserved: the top tier, for the most capable (and
  most expensive) crews.
- `add --crew <CREW>`: Named crew to use when running this task (default: drawn from the complexity pool, else the
  configured default crew).
- `add --orchestrator-model <ORCHESTRATOR_MODEL>`: Orchestrator's model when it differs from the orchestrator crew's
  configured model. Default: that crew's model, recorded at creation.
- `add --origin <ORIGIN>`: Provenance category, not free text; omitted, it stays unset. operator_request (a human
  asked), orchestrator_initiative (the orchestrator decided) or automation.
- `add --model <MODEL>`: Creator's agent family or full model id (e.g. claude-opus-5-5). created_by records the family
  and a full model id is also kept as created_by_model.
- `artifact --host <HOST>`: Host that `--workspace` names (`orbit host list` name or `machine_id`); without it a task
  id routes by its prefix. Also on every `orbit task` command that takes a task.
- `artifact put <SOURCE_PATH>`: Source file inside the workspace, up to 1 MiB. Full rules:
  [flag details](cli-flag-details.md). A put's warnings, unverified selectors and unresolved crew print on stderr,
  also when another host holds the task.
- `artifact put --path <ARTIFACT_PATH>`: Artifact path relative to the task artifacts directory. Defaults to the
  source file name.
- `eligible --status <STATUS>`: Candidate statuses (comma-separated). Default: backlog and proposed.
- `eligible --path <PATH>`: Keep only candidates whose `context_files` selectors apply to this path, matched as `orbit
  task list --path` matches.
- `eligible --limit <LIMIT>`: Maximum eligible tasks to list (default 50). Must be at least 1.
- `eligible --explain`: Also list the held-back candidates, each with the overlapping file and the in-progress or
  review task holding it.
- `export --task-workspace <TASK_WORKSPACE>`: Task-registry workspace id to export from (default: current workspace).
- `import --task-workspace <TASK_WORKSPACE>`: Target task-registry workspace id (default: the archive's source
  workspace, registering it locally if unknown).
- `import --on-conflict <ON_CONFLICT>`: How to resolve an incoming task id that already exists locally. Use owner-wins
  for a repeatable cross-host sync of task mirrors.
- `lint --status <STATUSES>`: Restrict the sweep to specific statuses (repeatable; sweep mode only).
- `list --scheduled`: List future-scheduled tasks soonest first, including proposed tasks labelled by status.
- `list --not-before-until <NOT_BEFORE_UNTIL>`: Inclusive upper schedule bound (RFC 3339 with an offset).
- `list --ops`: Output signal-tier JSON: one compact record per task, with only the keys the help line names.
- `list --origin <ORIGIN>`: Filter by task origin; tasks without a recorded origin never match. Origins:
  operator_request, orchestrator_initiative, automation.
- `list --runs-on <RUNS_ON>`: Filter by effective host OS; unrestricted tasks match. The effective OS is the tags
  intersected with the stored crew executor; unresolved crews and conflicts do not match.
- `locks reserve --task <TASK_ID>`: Task whose declared context surface to reserve. Repeat or comma-separate to claim
  a bundle's combined surface.
- `locks reserve --file <SELECTOR>`: Selector to reserve directly (`file:...`, `dir:...`). Repeat or comma-separate
  for several.
- `locks reserve --ttl <DURATION>`: How long the claim holds, e.g. `45m`, `2h`. Default 30m, maximum 24h.
- `publication inspect --branch <BRANCH>`: Ordinary publication branch (short name or refs/heads/*). Also on `orbit
  task publication restore`, `orbit workspace publication bind`, `orbit workspace publication rebind`.
- `publication publish --attachments <ATTACHMENTS>`: Attachment exposure policy. `fail` is the safe default.
- `publication publish --max-file-bytes <MAX_FILE_BYTES>`: Maximum bytes admitted for one included attachment.
- `publication publish --max-total-bytes <MAX_TOTAL_BYTES>`: Maximum total bytes admitted for included attachments.
- `reconcile-review accept-baseline --remediation <REMEDIATION>`: Commit on the landing branch, landed on top of the
  delivery's merge or squash commit, that remediates the failure.
- `reconcile-review submit --request <REQUEST>`: Operator-chosen request key; resubmitting it replays the same
  reconciliation.
- `reindex --task-workspace <TASK_WORKSPACE>`: Task-registry workspace id to reindex (default: current workspace).
- `requeue --discard-candidate`: Operator only: discard a stopped candidate and rerun from scratch. Applies to any
  open task (or a blocked task) and closes undelivered PRs.
- `retry-handoff --host <HOST>`: Host that `--owner-workspace` names (`orbit host list` name or `machine_id`); routes
  to that owner host through the federated registry without a task-id prefix.
- `retry-handoff --owner-workspace <WORKSPACE>`: Explicit owner workspace (`ws_*` ID, registered name, or absolute
  checkout path locally; host-listed name or `ws_*` ID with `--host`; or a host-qualified `<machine_id>/<ws_id>`
  selector). Must match global `--workspace` when both are supplied.
- `retry-handoff --state <STATE>`: Expected latest state: stopped or dispatched with uncertain intent.
- `settle-merged [TASK_ID]`: Settle only this task, reading each pull request Orbit recorded for it. Without it, every
  candidate task is matched against the recently merged pull requests.
- `settle-merged --recovered-claim <CLAIM_ID>`: Owner-recovered follower claim whose delivery was rescued by hand.
- `settle-merged --pull-request <NUMBER>`: Merged delivery pull request, even if its refused handoff recorded no PR.
- `show --fields <FIELDS>...`: Print only the named fields, e.g. `--fields title,status`. Repeat the flag or use a
  comma-separated list. Valid names and JSON output shapes: installed Orbit skill
  `references/task-fields-delivery.md`. No pagination with a projection on a claimed read: drop the projection to page
  the full task, or drop pagination for a projection.
- `update --tag <TAGS>`: Replacement task tags; repeat or comma-separate. `os:linux|macos|windows` limits the host OS.
- `update --requires-labels <LABEL>`: Replacement labels a host must all carry to run the task (empty string clears).
- `update --status <STATUS>`: New status (human-crew tasks accept any status, recorded as a bypass).
- `update --origin <ORIGIN>`: Replacement provenance category, not free text: operator_request,
  orchestrator_initiative, automation.
- `update --context <CONTEXT_FILES>`: Replace the whole context selector list; to extend, resend existing ones too
  (empty string clears). A newly granted missing `file:` selector with an existing parent directory records creation
  intent and warns when `--allow-missing-context` is absent; re-sending an existing grant does not repeat the
  automatic warning. An update's warnings, unverified selectors and unresolved crew print on stderr, also when another
  host holds the task.
- `update --approve`: Take the next approval step (proposed -> backlog, review -> done); no field edits or `--status`.
- `update --discard-candidate`: Operator only: discard the last failed run's preserved candidate; pair with
  `--status backlog` to requeue.
- `update --delivery-pr <NUMBER>`: Link the pull request opened by hand as this task's delivery (operator, or an agent session the host lets link); needs
  `--delivery-head`. The link records the task's description, acceptance criteria and run as they stand, so this
  update cannot also set those or attach artifacts. Change them in an update first, then link in a second one.
- `update --delivery-head <COMMIT>`: Full commit id of the delivered head; the task settles only from a merge of
  exactly this head.
- `update --delivery-reading <REFERENCE>`: With `--delivery-pr`: where the reading of that head stands, such as a
  comment or a report on the task. Recorded, not verified.
- `update --lands-nothing <REASON>`: Close a task in review as done although nothing landed for it, or the landing is
  not known; pair with `--status done` or `--approve`. Refused when a landing is found.
- `update --force`: Operator only: apply `--status` even when the lifecycle refuses it (recorded as `forced`).
