# Resume a preserved task candidate

## Contents

- [Re-running a task with a preserved candidate](#re-running-a-task-with-a-preserved-candidate)

## Re-running a task with a preserved candidate

A `task_pr_pipeline` run failing at or after implementation keeps the candidate
on the task's `orbit/<task>-…` branch (usually behind a `[BLOCKED]` PR) and
records it on the run. After a requeue, the next `task_pr_pipeline` or
`task_local_pipeline` run resumes it: `resume_candidate` squash-applies it onto
the new base as uncommitted changes, then:

| Outcome | When | Implementation step |
|---|---|---|
| `resumed_carried` | A completed owner-local candidate failed at `commit` or later and applies cleanly. | Skipped: commit, base synchronization where applicable, final validation, review, delivery. |
| `resumed_held` | The last run held on named external evidence, it arrived (`review_evidence_received` is the latest decision), and the held commit applies cleanly; includes a claimed leaf's hold the owner's run resumes from the published held candidate. | Skipped: commit, validation, then the fresh review that finds the evidence. A hold naming only host-evidence-rule evidence settles without a reviewer. |
| `resumed_repaired` | The implementation or a step before `commit` failed, the candidate conflicts with the new base, the before-PR review refused it, or the owner's evidence run reported CodeQL findings on the held candidate (`review_evidence_findings` is the latest decision). | Starts from the applied candidate: trigger `implementation` and the failed step for unfinished work, else the conflict paths or review findings. CodeQL findings carry trigger `review` with each result's rule, location and data flow from `review-evidence-findings.json`. |
| `fresh` | No candidate preserved, an operator discarded it, description or acceptance criteria changed since that run, the run is a bundle, or the commit is unreachable. | From scratch; records the reason and `reason_code`. |

Resume runs no required validation commands; the pipeline's `validate` step
runs them on the delivered committed, synchronized head, `resumed_carried`
included, and no old candidate evidence waives it. Whenever a candidate is
found, the outcome, source run, branch and SHA go to task history as a
`candidate_resume` event and to the step output.

Context selectors are preparation hints: a pilot or operator editing them keeps
the candidate, and the resumed review reads the current ones. A bound
source-repair admission instead freezes tags, plan, selectors and other
task-digest inputs, except three system-recorded changes that resume reconciles
in memory:

- The exact host selector widening.
- A source-preserving system crew redraw.
- This run's own admission crew write-back: the `crew_assigned` entry that
  admission recorded when it wrote the selected crew back after the reservation,
  because that crew differed from the reserved one. Resume accepts it only when:
  - it has no assignment cause and moves the crew source to `redraw:*`;
  - it names the crew in the run's `crew_selection`;
  - it falls no earlier than both the reservation and the run's creation, and no
    later than the run's one `source_repair_linked` entry.

A later change to that crew or source, an unreadable link or selection, or any
other digest difference refuses as `task meaning changed`.

Stop and review changed metadata; if scope materially changes, get a supported
fresh operator decision first. Generic resume does not reauthorize a bound
source repair.

A candidate held for a red base (including a before-PR review hold whose only
failed check also fails on the pinned base) resumes as `resumed_carried` once
the hold lifts. Final validation judges the committed, synchronized candidate
and invokes existing recovery for a candidate failure; infrastructure refusals
and baseline-red holds keep their own handling. A fresh review follows.

On the hold's own base a resumed held candidate has the held tree, so evidence
matches directly. On a moved base the review gate counts evidence only while the
candidate's whole patch over its base is unchanged (`git patch-id --stable`);
the review manifest and certificate record `evidence_carried` with both trees
and the patch id.

A conflict resolution or other change re-requests evidence, and the admission
output's `evidence_carry` names the reason (`patch_changed` or
`source_unavailable`). The same holds when completion rebases a reviewed head
for re-review.

To discard a candidate, run
`orbit task update <task-id> --discard-candidate --status backlog`: it records
`candidate_discarded` and the next run implements fresh. Refused while
`in-progress`.

Scope limits:

- Generic resume of a claimed leaf is refused. A new claim can carry the
  owner's preserved committed candidate: the leaf fetches its durable ref from
  `origin` if needed, applies it onto the new base, and always runs the
  implementer with `continuation`, `review` or `conflict` repair context. An
  unpublished candidate never carried to a durable ref resumes only on its
  original host.

  - A repair claim after a stopped owner landing supplies `landing` or
    `conflict` context instead; the handoff needs this attempt's
    implementation output, and validation judges the result. See
    [distributed-drain-setup.md](../../orbit/references/setup/distributed-drain-setup.md).
- A claim blocked after its push and `pr_open` (say, a before-landing review
  failure) keeps its candidate with that pull request when moved back to
  `backlog`; the next claim continues the branch and reuses it (`reused_branch`
  in `resume_candidate`'s output).

  - On `branch_reuse_refused` it publishes on its own branch and its `pr_open`
    closes the earlier pull request with a comment naming the new one;
    `superseded_pull_request.decision` `close_failed` leaves it for the
    operator.
- A claim whose before-landing review held for named evidence releases with its
  open pull request (`held_pull_request`), which the owner keeps with the held
  candidate; the run resuming it after the evidence arrives publishes on its
  own branch and closes the earlier pull request the same way.
- A claimed leaf cancelled or interrupted mid-review (a forced drain cancel
  included) keeps its candidate and the reviewer's uncommitted repair: the
  stopping host commits it as a marked partial-repair commit on the candidate
  head at `refs/orbit/candidates/<task>/<run>-review`, the release names that
  ref, and the owner adds the attempt's report findings.

  - The next claim applies the repair with the candidate and runs the
    implementer with trigger `review` and `repair.interrupted_review` (the
    findings, plus whether the repair applied), continuing an earlier pull
    request as above. An owner's own run stopped mid-review keeps the same
    commit and ref, named in a task comment; its next run does not apply it
    automatically. See [recovery-salvage-candidate.md](recovery-salvage-candidate.md#salvage-an-incomplete-candidate).
- A failure after the PR opened (completion, CI on the published PR) leaves the
  task in `review` with its PR, not a preserved candidate.
