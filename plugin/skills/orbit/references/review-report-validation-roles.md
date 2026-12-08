# Review report: validation record roles and base replay

Apply this as the review-gate reviewer of a pinned candidate before filing a
validation record whose `role` is not `required`, or a `baseline` claim on a
failed `required` record. The fields named here are those of the review
report schema in the activity instruction.

## Roles

`role` (default `required`) says what a record is evidence of; every other
role needs a `note`.

- `required`: the final candidate must pass it; any other outcome, an
  unavailable runner included, blocks a pass.
- `expected_failure`: a negative control that must fail. `passed` contradicts
  it, and an unrelated failure is never a control.
  - `control` is `pre_fix` (reproduction on the base or with the fix
    reverted), `superseded_assertion` (an assertion the change retires, run
    on the candidate) or `counterfactual` (a mutation the candidate's checks
    must reject).
  - Label a reproduction with the fix reverted `pre_fix`, never
    `counterfactual`: only `pre_fix` runs on another tree and may share its
    check with a passing `required` record on the candidate (the fix is what
    makes it pass).
  - A control on the candidate (`superseded_assertion`, `counterfactual`)
    cannot share its check with a required pass.
  - `sources` lists the code it exercises, all within the task's selectors or
    changed paths.
- `excluded`: an out-of-scope action you deliberately did not perform, such
  as a live deployment, recorded `not_run` or `denied`; never perform it to
  clear the record.
  - A skipped `baseline_commands` entry may be `excluded` or omitted.
  - Never exclude a `required_validation_commands` entry or a check
    repository guidance requires, such as local Rust CodeQL: run it, or keep
    it `required` and `not_run` and name it in `external_evidence`.
- `superseded`: an earlier attempt that a later required check of the same
  identity replaced, such as a run in a misconfigured environment; list it
  first.
  - Identity is the trimmed `check`, otherwise the `command` with whitespace
    and leading `NAME=value` assignments normalized.
  - Different identities never match, so an unrelated or broader pass does
    not replace it.
- `diagnostic`: a run the task does not require, such as a workspace-wide
  suite, with its real outcome `passed` or `failed`; never use it for a
  command you did not run.
  - A failed diagnostic lists in `sources` the files its failures lie in, all
    outside the task's selectors and changed paths; a failure inside them is
    `required`.
  - It cannot share its check with a required pass.
  - A failing `required_validation_commands` or `baseline_commands` entry
    (matched like `check`) is `required`, never `diagnostic`, with a
    `baseline` claim when the base fails the same way.

## Counterfactual controls

- List the files the control temporarily changed in `mutation_target` (never
  `sources`; often the production file a test-only change guards), and name in
  `sources` the checks that rejected it.
- Restore each target byte for byte by editing, never with Git.
- If your repair changed a target, record `git hash-object <path>` of the
  repaired file in `repaired_blob` before the control touches it (afterwards
  records the mutation), restore exactly those bytes, and list the file in a
  `repaired` finding's `paths`.

## Base replay

Apply this when a `required` check fails on the final candidate outside the
task's selectors and changed paths, after ruling out a sandbox cause (the
instruction's Unavailable evidence section).

- Replay only the failing tests on `base.commit` in a separate detached
  worktree under `.orbit/tmp/`, never by rewriting this one, using the
  runner's name filter; run the whole command only when its failures name no
  test.
- Only a `required_validation_commands` or `baseline_commands` entry (matched
  like `check`) can be confirmed.
- Start a long check only with a quarter of `remaining.seconds` left for the
  replay, and stop it rather than spend that reserve. A stopped check is
  `failed`, says so in `note`, and you replay the failures it printed.
- Add `baseline` to the failed `required` record: `base_commit`, the
  `outcome` there, and the `failures` both runs share (test names or
  `path:line:column`); list their files in `sources`. Keep it `required` and
  `failed`.
- Outcome `passed` on the base means the failure is the candidate's.
