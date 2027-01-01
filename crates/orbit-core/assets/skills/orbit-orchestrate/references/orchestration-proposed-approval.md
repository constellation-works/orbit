# Authorize a drain to approve proposed work

## Approval admission and pilot decisions

`orbit run auto --approve-proposed` (MCP `orbit_workflow` action `auto` `start` with
`approve_proposed: true`) explicitly authorizes one drain to approve `proposed`
work, independent of `--complete`. The manual flag is default-off. An enabled
standing-drain keeper can separately submit drains with
`workflow.standing_drain.approve_proposed` (default false). Enabling the keeper
does not authorize an operator action; follow the user's instructions.

- When none of its pilots is running, a pass selects up to ten qualifying
  proposed tasks, including ones filed mid-window. A task qualifies with
  non-empty `context_files` and an assessed complexity. A fresh assessment
  from an explicit request or a routine pilot is approved on that pass
  without another pilot.

  - A proposal carrying `no-diff-expected` may omit `context_files` and assessed
    complexity (`no-diff-needed` is treated as its alias for `task_pilot`
    routine exclusion only), and an `--approve-proposed` drain can still pilot
    and approve it via child runs unless it carries `no-pilot` (held as
    `no_pilot`), `no-auto-approve`, `no-drain`, or a `workflow.approval_hold_tags` tag.

  - An open plugin decision (`decision_pending`), assignment to a human crew
    (`human_crew`), the `no-auto-approve`/`no-drain` opt-outs, and a tag listed
    in `workflow.approval_hold_tags` are independent holds and still apply.

  - A stale assessment whose certified description/criteria or other material drifted is reselected for a fresh pilot like a new proposal when no live execution claim holds it; a holding warning keeps the task proposed and unselected. A task another pilot is assessing is held as
    `pilot_running` until it finishes. A new explicit request still starts one
    pilot; the drain's targeted task ids are not that request.
- The drain pilots them through a detached `task_pilot_pipeline` run, whose
  apply step approves a task only under the existing promotion rules: no
  duplicate, already-landed, blocked-by, conflict or warning finding, and
  selectors that resolve at the pinned revision. Authority is verified against
  the dispatching drain.
- Admission never waits for the pilot: eligible backlog tasks keep starting
  and freed slots refilling. Idle passes wait on the pilot, at most one poll
  interval, instead of sleeping. A task the running pilot carries is held as
  `pilot_running` and not piloted again.
- An approved task gets the ordinary approve transition with a history note
  naming the drain run, and the pass that sees the pilot finish admits it. A
  pilot still running at window close holds the drain open until it finishes;
  what it then approves waits in backlog for the next drain.
- `no-auto-approve` and `no-drain` each block every automatic promotion
  authority (this drain and the CI sweep). This drain does not pilot either:
  the task stays `proposed`, held with the tag's name as reason. Use
  `no-auto-approve` to stop only automatic approval, `no-drain` to also keep
  work out of drains.
- A tag listed in `workflow.approval_hold_tags` (default `security`,
  `security-review` and `breaking-change`) holds the same way, as `approval_hold_tag` unless another hold is reported first (such as `decision_pending`, `human_crew` or `no-drain`). A person's approval moves the task to `backlog` and releases it; keep the tag.
- An untagged task whose current pilot assessment is `verified_no_diff` is
  held as `pilot_verified_no_diff` with the pilot's evidence and cited
  commits. If Orbit automation filed it (`ci-failure-sweep`,
  `delivery-code-review` or `auto-task:*`), the pass archives it with a system
  comment only once every cited commit exists and at least one qualifying
  covering commit is on the base branch.

  - Human- and orchestrator-filed tasks are never closed this way; archive or
    re-scope them yourself. A task already tagged `no-diff-expected` does not
    regain this hold from a later `verified_no_diff` assessment.
- An eligible no-diff deliverable (such as a report or audit that files tasks)
  is tagged `no-diff-expected` atomically with its `verified_no_diff`
  assessment, and the drain judges it with that tag, so this pass can approve
  it when no other promotion hold applies.

  - The tag is added only when the assessment cites no commit, has none of the
    `already_landed`, `duplicate_of`, `release_action_required` or
    `finding_invalid` findings, and the task is untagged and not a review, QA,
    CI-sweep or host-computed comment-hygiene task. A comment-hygiene batch
    with no eligible candidates means no work, not a no-diff deliverable.

  Adding `no-auto-approve` stops automatic approval but keeps the
  `no-diff-expected` tag; removing that tag opts out of the no-diff
  disposition.
- Ordinary apply rejects a `selectors` assessment with empty
  `context_files_after` before writing anything. The separate exception, a
  host-computed held comment-hygiene batch, requires empty selectors and the
  `selectors` disposition; the host then attaches `evidence_gaps` and a
  holding `utility_warnings` finding that keeps it held. It is not an eligible
  no-diff report.
- Everything else stays `proposed`. `orbit run show` and `orbit run readiness`
  report approved, closed and held counts with each hold reason, and
  `awaiting_reuse` lists fresh assessments a later pass approves.
  - A pre-tagged no-diff proposal skipped above never enters `held` and so
    appears in none of the held counts.
  - A task this drain held can be selected again after it changes, when the
    drain repilots a stale assessment automatically, or when a typed warning
    hold clears as described below.
  - A fresh explicit or routine assessment is approved without another pilot.
  - A stale assessment held for a live claim or failed repilot stays proposed
    until that hold is resolved.
  - The drain rechecks a typed `warnings` hold on each pass. When no findings
    remain, for example because a named prerequisite has finished or is
    already enforced by a dependency, the drain selects the proposal for a
    fresh pilot without a task edit or operator action.
  - A warning that remains keeps the task proposed.
  - Legacy note-derived warning holds have no typed receipt to re-evaluate, so
    they stay held until the task changes or an operator acts.
- `--approve-proposed` with `--pull` is refused before anything is submitted:
  a follower does not approve another host's tasks.
