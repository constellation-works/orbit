---
title: Task Pilot — Design
owner: orbit
created_date: 2026-11-09
updated_date: 2026-12-27
status: Draft
feature: task-pilot
doc_role: design
type: design
summary: "Design: pilot assessment artifacts, compact receipt comments, no-diff verdict tagging, and compatibility with inline audits."
tags: [task-pilot]
---

# Task Pilot — Design

This doc holds the mechanisms behind [1_overview.md](./1_overview.md), which states the problem and the goal.

## Shape

### Stable-tier breaking changes hold promotion

A workspace's guide may require owner sign-off for breaking changes to
stable-tier crates; Orbit's `ARCHITECTURE.md` ("Stability tiers") does. Where
the target workspace's guide defines such a rule, enforcement splits by whether
the task carries the machine-readable `stable-tier-breaking` tag:

- **Tagged (`stable-tier-breaking`) — deterministic hold at admission ([ORB-39475]).** A
  `proposed` task tagged `stable-tier-breaking` receives a typed
  `PilotAdmissionHold::StableTierBreaking` hold in code, independent of the
  pilot's assessment. The pilot can neither add nor remove this hold, and model
  judgement (such as treating a description as additive) cannot waive it. Every
  admission path that promotes `proposed` work enforces it: auto-drain
  selection, approval and explicit-assessment reuse, resident `promote_held`
  and `promote`, CI-sweep admission, `ProposedApproval` decision admission, and
  footprint warning approval. Resolving it requires one typed,
  operator-attributed sign-off through the resolvable pilot-admission clear or
  decision path (`task-pilot-admission: clear` or `approve-anyway` with
  evidence, recorded with a human actor — agent, system, pilot actors and
  free-text comments cannot satisfy it), or an operator removing the
  `stable-tier-breaking` tag. While the hold stands, shared field validation and
  the approval transition refuse any non-operator writer — including agents,
  system writers and the `orbit.task.update` tool surface — that removes the tag
  or moves the task to `backlog`, `in-progress`, `someday` or `blocked`.
  Rejecting and archiving stay open, and a task rejected from `proposed` without
  sign-off keeps both refusals, so reopening it needs an operator. Editing the
  task text does not release the hold. Tasks already in `backlog` or later states
  are not retroactively held.
- **Untagged prose-only declaration — pilot judgement ([ORB-31403], made workspace-neutral in [ORB-38920]).** For untagged tasks in
  a workspace whose guide defines the rule, the pilot enforces it before
  implementation by returning a `utility_warnings` finding with
  `holds_promotion: true` when the description explicitly declares a breaking
  change to the stable tier, even when its acceptance criteria omit sign-off.
  The finding cites the description and names the guide's stable-tier sign-off
  rule and its file. A guide without such a rule gets no hold from this
  section. For these untagged tasks, a clear additive change and a change to an
  experimental or internal crate do not trigger the hold; the word "stable"
  alone is insufficient. An existing operator-authored task comment that
  explicitly approves the specific change or grants its owner sign-off
  satisfies the prompt-judged check (the comment's `by` label must identify an
  operator or human author such as `operator`, `human` or `human:<name>`;
  agent, system and pilot comments do not count). This hold supplements the
  criterion-based owner sign-off rule and leaves operator promotion and the
  resident's `promote_held` guard unchanged.

### Assessment persistence

[ORB-23677] stores the assessment as a task artifact and leaves a one-line comment. A pilot still
decides selectors, crew, complexity and admission using the same assessment schema. Apply stores
the complete existing audit object, including `assessment`, applied material, holds, recheck basis and run identity, as the task
artifact `pilot/assessment-<operation-id>.json`. The operation id makes replays
reuse one artifact without colliding with a later assessment from the same run.

The `task-pilot` comment is one line of JSON: `summary` names the selector counts,
crew, complexity change and short reason; `assessment_artifact` names the artifact;
`assessment_sha256` binds its bytes; and `operation_id` repeats the comment's
existing typed receipt. The history summary and receipt remain unchanged.
The full assessment no longer consumes the task's comment budget. To read it,
list the task's comments with `orbit.task.show` and fetch the named artifact with
`orbit.task.artifact` action `get`, passing `id` and `path`.

Apply publishes the artifact under the task write lock before committing the
receipt and task mutation. Failure can leave an unreferenced artifact, but cannot
publish a receipt before its evidence. Existing operation receipts still make
replay idempotent. Artifact bytes pass through the shared redactor before the
digest is sealed. Readers verify that digest, and shared artifact admission reserves
`pilot/assessment-` for the pilot's system writer, including claimed-worker
attachments. Ordinary attachments cannot replace sealed evidence. Pipeline
replays remain idempotent. Thus a later attachment cannot change the trusted
assessment or make its receipt unreadable. Missing or altered referenced evidence
fails resolution; it never selects an older ready verdict as a substitute. Read
projections (task list, task show and the dashboard list) degrade that one task's
readout to a `pilot_assessment_unavailable` finding and keep serving every other
task. Drain admission, re-pilot and attention still fail closed on the same
resolution. The dashboard warnings path, which had aborted the whole list on one
missing artifact, was corrected to degrade per task by [ORB-23707].
[ORB-23750] and [ORB-23760] extended task-show degradation to unreadable,
dangling and corrupt assessment blobs while keeping admission fail-closed.

All assessment consumers resolve the reference, including attention, warning
holds and admission, preparation and drain reuse, requirement edit tracking,
legacy targetless markers, rechecks, post-deploy obligations, no-diff closure,
codebase grading, pilot scorecards and task hands. Raw task/comment projections
keep the compact message; readers that need inline audits use a resolved view.
[ORB-25120] adds a structured pilot projection so the CLI and dashboard show the
summary while retaining the raw receipt.
Historical malformed inline records retain each reader's existing failure policy.

The dashboard list, warning filter and detail (including triage eligibility)
read the assessment and the local prerequisite closure from settled bundles ([ORB-29598]).
The same transitive dependency and completion exemptions apply as in promotion.
Warning projections report unreadable prerequisite evidence on the affected
task. Promotion and explicit triage submission use coordinated reads.

## A no-diff verdict tags the task

[ORB-26836] A `verified_no_diff` assessment that says the task expects no repository diff adds
the `no-diff-expected` tag in the same atomic write as the assessment, next to the `ui` and `os:`
routing tags. The pilot clears the task's selectors in that write, so without the tag the
`missing_context_files` readiness gap blocks a task the pilot has just assessed.

Until then the drain held every `verified_no_diff` task of a person's or an auto-task's making as
`pilot_verified_no_diff`. That hold was deliberate and stays for its original case: the disposition
also carries "the work is already on the base branch", which approving would run an implementer
over for nothing. A person decided on such a task, and only a task Orbit automation filed, once a
cited commit passed the proof, was archived. The hold could not tell that case from a no-diff
deliverable (a parity audit, a report, filed tasks), so the pilot had to be corrected by hand.

What replaces the hold for a deliverable is the typed shape of the verdict. The tag is added only
when every one of these holds:

- the disposition is `verified_no_diff` and apply keeps no selectors (an operator's creation grant
  turns the verdict into an `already_landed` hold with its selectors, so it never tags);
- the assessment carries no `already_landed`, `duplicate_of`, `release_action_required` or
  `finding_invalid` finding, and its `evidence` and rationale cite no commit (known non-commit Git
  objects such as blob or tree checksums do not block tagging; commits and unknown IDs still do,
  and finding-proof closure keeps its fail-closed rules [ORB-26851]);
- the task is not a review, QA or CI-sweep finding (`code-review`, `delivery-code-review`,
  `qa-full-sweep`, `qa-sweep`, `security-review` or `ci-failure-sweep`, also as `auto-task:<name>`),
  where `verified_no_diff` means the finding no longer holds;
- the task has no host-computed `comment-hygiene` batch, where an empty batch means no work;
- the task is not already tagged.

For an untagged task, any other `verified_no_diff` verdict leaves it untagged and keeps the
`pilot_verified_no_diff` hold, its commit proof and its archival rule unchanged. A task already
tagged `no-diff-expected` is different: a later `verified_no_diff` does not reinstate that finding
hold, and the drain may approve it if every other promotion rule passes. The tag remains in place.

A `selectors` verdict with no selectors is not a verdict that no diff is expected. Ordinary apply
rejects empty `context_files_after` with the `selectors` disposition before writing anything; it
does not add the tag, and the task keeps its readiness gap. The host-computed comment-hygiene hold
is a separate case: apply accepts its empty selectors with the `selectors` disposition, then the
host attaches `evidence_gaps` and a holding `utility_warnings` finding that keeps the task held.
An empty comment-hygiene batch means there is no work, not a no-diff deliverable. The tag turns on
the applied disposition and the footprint apply leaves, not on the selectors the task started with.
An eligible `verified_no_diff` verdict clears the ordinary selectors the task already held and tags
it. An ordinary `selectors` verdict keeps its selectors and gets no tag, whatever the task held
before. A creation grant that `verified_no_diff` meets keeps its scope as an `already_landed` hold
once its covering commits prove the work landed (otherwise apply refuses it), and never tags.

A drain judges the task as the tagged task it becomes, so the pass that applies an eligible
deliverable verdict also approves it when no other hold applies. Tagging is never removed by a
later pilot. Adding `no-auto-approve` stops drain approval and keeps the `no-diff-expected`
tag in place. A person can remove the tag to opt out of the no-diff disposition. A separate resident grant can approve eligible held proposals with a current clean pilot ([ORB-27598]).
[Mandate and authority](../resident-orchestrator/specs/mandate-and-authority.md#rights--tools)

## Compatibility

No persisted type, task bundle layout, tool schema, receipt identity or assessment
schema changes. Artifacts use the existing task artifact manifest and blob store.
The inline audit reader remains for tasks piloted by older writers. The owner's
internal `comments` callback expands artifact-backed audits for older follower
binaries, which still expect inline JSON. New followers send the optional
`pilot_artifacts` hint for their own claimed task, keeping implementation prompt
comments compact; older owners ignore the hint and return their inline audits.
Other tasks' audits remain expanded because their artifacts are outside the
worker's claim. Public task reads also keep the compact comment. This bridge and the inline reader are
compatibility paths from 2026-11-09: retain them for at least 30 days, then apply
the release, consumer and remaining-record retirement checks in
[state compatibility](../state-compatibility/4_decisions.md#compatibility-paths-expire-on-a-30-day-release-gated-window).

## Task References

- [ORB-23677] — move pilot assessments into task artifacts and retain compact receipts.
- [ORB-26836] — a no-diff deliverable verdict tags the task `no-diff-expected`.
- [ORB-26851] — known non-commit Git object IDs do not block `no-diff-expected` tagging.
- [ORB-23707] — makes the dashboard pilot-warnings readout degrade per task when an artifact is missing.
- [ORB-25120] — projects a readable summary while preserving the raw receipt.
- [ORB-23750] — degrades task show when pilot evidence is unreadable or invalid.
- [ORB-23760] — degrades task show for dangling or corrupt pilot blobs.
- [ORB-27598] — added the resident grant to promote eligible held proposals with a current clean pilot.
- [ORB-29598] — kept pilot dependency traversal observational in dashboard task displays.
- [ORB-31403] — added the pilot hold for prose-declared stable-tier breaking changes.
- [ORB-38920] — made the pilot's stable-tier rule workspace-neutral.
- [ORB-39475] — added the deterministic `PilotAdmissionHold::StableTierBreaking` admission hold for tagged tasks.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
