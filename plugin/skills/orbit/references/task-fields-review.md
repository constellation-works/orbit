# Task fields: review verdicts, severity and scorecard weights

## Contents

- [Review verdict](#review-verdict)
  - [Recorded verdict](#recorded-verdict)
  - [Hand-delivered completion](#hand-delivered-completion)
- [Severity rubric](#severity-rubric)
- [Scorecard weights](#scorecard-weights)

## Review verdict

`orbit.task.update` accepts `verdict` as an object. MCP advertises the object
without repeating its fields; the host still checks them.

- `decision` is `accept` or `changes_requested`.
- `rationale` is a string.
- `criteria` is an array of `{criterion, met, evidence}`. `criterion` is a
  string, `met` is a boolean, and `evidence` is an array of strings.
- `evidence` is an array of strings.
- `expected_run_id` and `expected_head` are a string or null.
- `security_review` is a boolean, false when left out. Set it only when you
  reviewed that head for security. An accepting security verdict releases a
  completion hold once someone merges that head by hand.

`decision`, `rationale`, `criteria` and `evidence` are required. A review write
also requires `request_id` and `expected_revision` from task show with
`snapshot` true. Snapshot reads accept `fields` or `field` over the snapshot,
including `revision`; a supplied `limit` is ignored and noted. Guarded review
writes also accept `fields` or `field` over a successful result.

A revision conflict, pre-mutation refusal, or accepted write whose refresh
failed returns the complete outcome receipt regardless of projection. Inspect
its `conflict`, `mutation_applied`/`refusal`, or `accepted`/`refresh_error`
fields before interpreting the result or retrying.

Each `evidence` entry, at the verdict level and in each criterion, must be one
of these exact forms:

- `execution_summary`, while the task's execution summary is non-empty;
- an artifact path exactly as `orbit task show` lists it, with no `artifact:`
  prefix;
- an external reference URL;
- the linked pull request URL;
- the task's current run ID.

Free text and `artifact:<name>` are refused. A refusal names the first rejected
entry, and the criterion that cites it, and repeats this list.

`expected_run_id` must be the task's last run ID, `job_run_id` in
`orbit task show`, or null when the task has no run. Any other value is refused
with `reviewed run binding changed`, and the refusal names the expected run.

### Recorded verdict

An accepted write on a task with a linked pull request also adds one
`review_verdict_recorded` history event. Its decision has kind
`review_verdict` and these fields:

- `decision`: `accept` or `changes_requested`;
- `head`: the exact head commit the verdict covers;
- `pull_request`: the pull request URL;
- `reviewer`: the reviewer's name as recorded;
- `security_review`: present, and true, only for a security review.

No extra input is needed. A refused verdict adds no event, and a comment that
looks like a verdict is not one. `pr.awaiting_approval_label` reads this event.

The event has limits. It needs a task in `review` with its pull request linked,
so link one opened by hand first, with `delivery_pr` and `delivery_head`. The
verdict must name that head in `expected_head` and cannot set `complete`. A task whose execution claim is open refuses a verdict, except a security review by
someone other than the author once the handed-off delivery's owner landing has
stopped. Reviewers report their own
name and session, so the event is no proof of an independent review and
approves nothing. One effect goes further: when a person merges a held pull
request by hand, the newest independent verdict on exactly the merged head
releases the completion hold if it accepts with `security_review` true and was
recorded before the merge.

### Hand-delivered completion

When a change was delivered by hand and no artifact holds its evidence:

1. If the task is `blocked` by a run whose uncommitted candidate may be
   stranded, move it `blocked` → `in_progress` → `review`. A move to `backlog`
   is refused while the candidate is stranded, and the refusal changes nothing.
2. Set the execution summary to the pull request URL and the merge commit SHA.
3. Set `expected_run_id` to the task's last run ID, as above, read from
   `orbit task show`.
4. Cite `execution_summary` as evidence. No access to the workspace host is
   needed.

Relation types and `regression_from` attribution are in
[Behavior-affecting optional fields](task-fields-relations.md#behavior-affecting-optional-fields).
Status transitions are in [Task lifecycle and listing](task-fields-projections.md#task-lifecycle-and-listing).
Context-file creation intent is in [Context selectors](task-fields-projections.md#context-selectors).

Granted tools, required tools, capability labels and OS tags are in
[Behavior-affecting optional fields: tools and grants](task-fields-tools.md#behavior-affecting-optional-fields-tools-and-grants)
and [Behavior-affecting optional fields: placement and provenance](task-fields-placement.md#behavior-affecting-optional-fields-placement-and-provenance).
Field projection is in [Task projections and delivery evidence](task-fields-delivery.md#task-projections-and-delivery-evidence).

## Severity rubric

Review findings and `regression_from` links rate on one scale. Rate by the
worst real impact the evidence shows, not by the size of the fix; when torn
between two levels, take the lower and say why.

- `critical` (weight 8): data loss or corruption, a security hole, every
  drain halted, or silently wrong results. Examples: a migration drops task
  history; a sandbox profile lets an agent write outside its worktree; a
  store lock deadlock stops every drain; a scorecard ranks rows from the
  wrong window without saying so.
- `high` (4): a core workflow broken with no workaround. Examples: every
  delivery of a task tagged `ui` fails at handoff; `orbit task update`
  refuses all relation writes; the dashboard task list never loads.
- `medium` (2): a feature broken or wrong in a real path, with a
  workaround. Examples: `--json` drops a field the plain output shows; a
  filter ignores one of its values; a retry needs a manual requeue.
- `low` (1): an edge case, a misleading message or a minor UX defect.
  Examples: an error names the wrong flag; a 375px layout wraps a label; an
  empty state reads as a failure.
- `nit` (0.25): wording or doc drift, cosmetic, no behavior impact.
  Examples: a stale sentence in a reference doc; a misspelled help string;
  an off-by-one-pixel border.

## Scorecard weights

The grade weights above feed the agent scorecards. The scorecards apply
coefficients to regression rates, not fixed score-point penalties. A held review
finding earns its severity weight.

For Implementers, escaped regressions have a
coefficient of -0.5 on the actual-minus-expected rate, compared with the expected
rate. The expected rate is the peer rows' escape rate, leaving the row itself
out of every pool (leave-one-row-out). Thirty or more peer tasks in the same
tier and expected-size bucket use their rate alone.

A thinner same-bucket pool fills the shortfall up to 30 peer tasks from broader
leave-one-row-out pools — first other rows in the tier, then other rows
overall — even when the bucket already has observations. A row with no peers
uses an expected rate of zero. Each escape is weighted by severity. For
Reviewers, missed regressions
have a coefficient of -2 on the actual rate; each missed link is weighted by
severity.
