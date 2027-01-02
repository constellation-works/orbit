# Authoring a task: tags

Contents:

- [`no-drain` tag for orchestrator-owned work](#no-drain-tag-for-orchestrator-owned-work)
- [UI tag](#ui-tag)
- [Tags that carry instructions](#tags-that-carry-instructions)
- [Light delivery tags](#light-delivery-tags)
- [Approval-hold tags](#approval-hold-tags)

## `no-drain` tag for orchestrator-owned work

When you file a task for your own session to implement, pass
`hold: {"reason":"My session is implementing this","until":"My session closes"}`
to `orbit.task.add` or `orbit.task.update`. Each field takes 1 to 240 characters
of single-line text. Orbit adds `no-drain` and records the writer and time. On
`orbit.task.add`, any explicit `tags` are kept and `no-drain` is appended
automatically; on `orbit.task.update`, if you also pass `tags`, include
`no-drain` in that list. Tag-only writes still work.

No `orbit run auto` drain, pull-drain
follower or automatic admission pass admits it (readiness reports
`no_drain_tag`), and drain-window auto-approval never approves it — it implies
`no-auto-approve`, though task-pilot may still assess it.

An explicit `orbit run ship <id>` and an interactive claim still work. Release
with `orbit.task.update` and `hold: {}`, or send the full tag list without
`no-drain`. Both clear the hold and remove the tag. A release condition is
read by people. Use `not_before` for a date and a dependency for another task.

## UI tag

Tag every task whose change a user will see (a dashboard, web pages, a docs
site, a desktop app UI) `ui`. Topical tags such as `dashboard` or `website`
may stay alongside it, but `ui` is the one tooling reads; don't invent
variants (`web-ui`, `frontend`). The tag routes work to a verified browser kit
and selects the optional PR screenshots section. It does not make screenshots
a PR-opening prerequisite. Task artifact evidence follows the workspace guide
and actual diff, not the tag.

The tag also routes the task to a host with a verified headless browser kit
(the orbit-setup browser-checks reference). Admission reads the kit every
time it considers the task. A local drain, ship discovery and `orbit run ship`
start the task only on a host whose kit is verified, and an owner hands a
pull-drain claim only to a follower that reports one.

Elsewhere the task stays
in `backlog` as `browser_kit_missing`, with the wait named in readiness,
`orbit run show` and the dashboard Drain card (`waits for a host with the
browser kit (ui)`, naming `orbit config browser-kit install`), and `orbit doctor`
warns on a host whose own kit is what the task waits for. The requirement
combines with `os:` tags and the crew's executor OS: a host must satisfy all
of them, and the OS wait is named first. Only the exact `ui` tag routes,
ignoring case.

When task-pilot finds a task's criteria or context files are user-facing UI
and the task has no `ui` tag, it adds one; QA sweeps add it to the UI
findings they file. Neither ever removes a `ui` tag someone set. The workspace
guide's task-artifact evidence rule follows the diff, not the tag. The PR
screenshots section remains optional, including for `ui` tasks.

## Tags that carry instructions

Some tags add trusted instructions to the prompts of the activities that work
on the task. Orbit ships them for `no-diff-expected` (the read-only handoff
rule, for implementers), `skip-validation` (no local validation while the
change stays light, for implementers) and `ui` (browser-kit routing and the
optional PR screenshots section).

A workspace can map any tag to a repository file per role
(implement, review, recovery) under `[workflow.tag_instructions.<tag>]`,
replace a shipped default, or switch one off ([tag instructions in the published
configuration reference](https://github.com/constellation-works/orbit/blob/main/docs/config/04-workflow-tags.md#give-tagged-tasks-extra-instructions)).
QA sweeps are implement tasks tagged `qa-sweep`, so that tag's implement file
instructs QA.

The text comes only from those defaults and from the mapped file as committed
at the delivery's base revision. Nothing you write on the task supplies it:
put task-specific guidance in the description and criteria, not in a tag, and
don't invent a tag to smuggle instructions in.

Tags match ignoring case. The
instructions add to an activity's built-in rules and never override them. An
oversized or missing mapped file fails the activity by name rather than
running without it. `orbit run show` lists the tag instructions each dispatch
received.

## Light delivery tags

For a documentation or CI-only change, file the task with `skip-review`, `skip-validation`
or both:

- `skip-review`: no agent review before the PR, before landing or after
  landing, unless the delivered candidate includes a
  `security-state-review` task, which still requires review of its exact
  head before landing.
- `skip-validation`: the implementer runs no local validation, and delivery runs
  no required validation and attaches no validation logs.

Either way the PR is gated only by the required hosted checks.

Set them when you file the task, or as an operator. An agent's update, the
implementer's own included, cannot add either tag to an existing task.
A session crew (`ORBIT_AGENT_*` or the `--orchestrator` crew), CLI `--model`,
or an unadvertised tool `model` key counts as that agent, even when the
process has no agent environment.

A tag applies only while every path the final candidate changes matches
`workflow.light_delivery_paths`. By default that is documentation, CI
configuration and CI helper scripts (`orbit config show` lists the patterns).
Any other changed path makes delivery ignore
both tags and review and validate normally, and the task's history records
why.

A reviewer that does run keeps its own checks, so tag a task with both to
skip everything. Don't tag code changes in the hope they stay small: the
allow-list, not the tag, decides. For low-risk work outside those paths, a
workspace can map its own tag to a review-only skip — see
[review-skip tags](../../orbit-setup/references/configuration-tags.md#review-skip-tags).

## Approval-hold tags

A tag listed in `workflow.approval_hold_tags` holds a `proposed` task for a
person. By default the list is `security`, `security-review` and
`breaking-change`: no drain,
CI sweep, resident or act council approves a proposal carrying any of them,
however clean its assessment.

The hold has its own addition and removal rules. Adding and removing are
checked separately, and each route names its own refusal. Being listed in
`workflow.approval_hold_tags` grants no permission to add a tag: the list
only says that a proposed task carrying one is held for a person. Every
independent tag restriction still applies to a write that adds one.

Adding. Any writer may add an approval-hold tag to a task, because it only
holds the proposal further, subject to those independent restrictions. The
exception is a light-delivery tag (`skip-review`, `skip-validation`) or a
tag mapped to a review-skip: an agent cannot add one of those to an existing
task, even when the workspace also lists it in
`workflow.approval_hold_tags`.

The task-update route refuses it with `capability_denied`: "only an operator
can add `<tag>` to an existing task; filing
the task can set it too".

Two further restrictions apply however a tag is classified. A non-operator
cannot add `no-pilot` to a task a pilot has assessed or is preparing, and
adding the `readiness-waived` waiver to an existing task is an operator act.

Removing. A non-operator cannot remove an approval-hold tag from a `proposed`
task. The rule applies only while the task is `proposed`. It covers every write
that sets the tag list, including a list that drops the tag together with
another change.

Refusals by route:

- Task-update route (`orbit.task.update`, `orbit tool run`, MCP, or a non-operator
  `orbit task update`): `capability_denied`, with the message "only an operator
  can remove `<tag>` from proposed task `<id>`: the tag holds it for a person
  (`workflow.approval_hold_tags`). Ask a person to remove the tag or to approve
  the task".
- Council act route (an `orbit` act the council calls): the call is refused
  before it runs, with `caller_not_allowed` and the message "releasing a
  proposal tagged `<tag>` stays the operator's whatever the council's settings
  say, so the call was not made". The call is on the floor when it moves a held
  proposal out of `proposed` or takes its hold tag off. Approval of such an act
  is also reserved for an operator, whether or not the council is on.
- Setting route: an act that changes the `workflow.approval_hold_tags` list,
  adding a tag or removing one, is on the floor. A council call is refused
  with `caller_not_allowed` and the message "changing which proposals wait for
  a person stays the operator's whatever the council's settings say, so the
  call was not made".
- Machine approval (drain, CI sweep, resident, and act council auto-approval)
  never approves a proposal carrying a hold tag. These skip it and show no
  refusal message.

Only an operator may remove the tag or approve the proposal. To clear the
hold, an operator uses `orbit task update` or the dashboard to remove the
tag, or approves the proposal — the tag can stay once the task leaves
`proposed`.
