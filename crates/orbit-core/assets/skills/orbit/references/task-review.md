# Reviewing a delivered diff

## Contents

- [Load context](#load-context)
- [Marker-to-type migrations](#marker-to-type-migrations)
- [Prior completion markers in upgrades](#prior-completion-markers-in-upgrades)
- [Two stages, in order](#two-stages-in-order)
- [Record findings](#record-findings)
- [Meta-review](#meta-review)

Review someone else's delivered diff and surface issues in your review summary. Read-only: **never** use `orbit.task.update` to transition the reviewed task's lifecycle — approval requires the authorized operator or human decision, not the reviewing agent.

A review auto-task tagged `no-diff-expected` follows its own brief. In owner or
claimed mode, it runs no workspace gates or required validation commands and
attaches no `no-diff.json` or workspace validation logs. Run only commands the
brief requires, including reproducing a finding when requested; retain the
brief's evidence artifacts and execution summary. The build and test guidance
below applies to reviewing a delivered diff, not to these auto-tasks.

## Load context

`orbit.task.show` for `description`, `acceptance_criteria`, `plan`, and `execution_summary`. Inspect the diff and the changed files. Run the target repo's build and its relevant test commands, taken from that repo's own instructions and configuration. Search relevant title or description terms with `orbit.search` when prior task context is needed.

For each changed attention source, trace every task hydration and history call
through to its possible recovery effects. An observational metadata read does
not make a later history read observational. Check deterministic public-boundary
evidence that actually selects the source with its prerequisites: for CI, an
origin, authentication, a current-head failure and repair-task history.

With a
pending journal, check fresh and cached paths where caching exists, unchanged
journal, task and claim state, and explicit degradation when an association
cannot be read without recovery. Also check that ordinary reads outside
attention still recover. The existing attention provider and observation
fixtures illustrate these checks; do not fault live state or relax read-only
behavior to exercise them.

## Marker-to-type migrations

Replacing message-marker detection with a typed failure changes the contract for every consumer that still reads the error as text. A producer can be correct while a consumer flattens the type on the way to the terminal classifier. Direct-path tests can stay green through those transitions, so passing tests on the direct path are not evidence that the type survives.

Authors and reviewers of such a migration:

- Inventory every error-to-string adapter between the producer and the terminal classifier: `format!`, `to_string`, message or `Display` conversion, and `map_err` into a text-carrying variant. Include post-retry and recovery paths and each step of a compound flow that re-emits another step's error.
- For each adapter, confirm the typed value survives it, so the classifier still matches the variant rather than text. Check for a test that drives that transition, not only the direct producer call.
- Remove the marker only after every adapter passes. If one flattens the type, repair it first, or keep the marker and record the gap.

## Prior completion markers in upgrades

A versioned recovery or migration can pass with fresh state while an earlier completion marker skips the changed step for existing installs. A fix must reach existing installs through the upgrade path.

Authors and reviewers changing versioned recovery, migration, or other upgrade steps:

- When an earlier version records completion, require a fixture that starts with that previous completion marker and follows the ordinary upgrade or open path.
- Show that the changed step still runs for that fixture, or that the completion marker version moves so the step reruns.

## Two stages, in order

**Stage 1 — spec compliance.** Does the change satisfy every acceptance criterion? Is anything missing, or added beyond scope? Are there interpretation gaps? If stage 1 fails, report those findings and stop; stage 2 is wasted effort on a change that has to come back anyway.

For a diff that changes something a user sees (dashboard, web pages, docs site, desktop app UI), stage 1 includes the visual evidence required by the workspace guide.

List the task's artifacts with `orbit.task.show` (`field: "artifacts"`), fetch the screenshots with `orbit.task.artifact` action `get` and look at them against the criteria: each changed view, in every theme it supports, and at 375px when the layout is responsive ([task-execution-ui-checks.md](task-execution-ui-checks.md#screenshots-of-a-ui-change)).

That action returns bytes inline (text as `content`, other bytes including images as `content_base64`) and cannot write a file. Only over MCP does a supported raster (PNG, JPEG, GIF, WebP) matching its declared type also arrive as a viewable image block; BMP, mismatched, SVG, and HTML stay opaque base64, and shell `orbit tool run` JSON adds no image block. For a screenshot on disk, a CLI reviewer uses `orbit task artifact get <id> <path> --out .orbit/tmp/<file>`, then inspects that file.

When screenshots are attached and the task is tagged `ui`, check that the PR's `## Screenshots` table shows the Before/After shots Orbit published. An empty optional section with `No screenshots attached.` is not a required-section gap and must not itself be treated as missing evidence. Missing task-artifact screenshots where the workspace guide requires them remain a spec-compliance finding, whether or not the task is tagged `ui`.

**Exercise evidence.** For each acceptance criterion, record how it was
exercised: the command run, the test name, or the artifact that showed it. A
criterion with no such evidence is `not exercised`; report it as a
spec-compliance finding. A check that only asserts a phrase is present (a grep,
or a test that matches text in a file) shows that the wording exists, not that
the behavior runs.

An executable behavior criterion needs an executed check: a command, or a test
through a public boundary. Phrase presence can corroborate wording, but it never
satisfies such a criterion.

**Removed test identities.** List every test identity the diff removes: a test function or case name, or a named check in a script. Scan the diff's removed (`-`) lines for them. Include a test that stops running because its attribute was lost (`#[test]` or `#[tokio::test]` removed, or `#[ignore]` added). Match each one to the criterion it covered. A removal no criterion covers needs a decision recorded on the task; otherwise report it as a spec-compliance finding.

**Changed expected results.** List each existing golden or named test whose
expected result the diff changes: regenerated golden files, snapshot files,
expected values in assertions, and named expected outputs in scripts. Give each
one's criterion or the recorded decision that approves the new value; a change
with neither is a spec-compliance finding.

Check the list against the changed goldens the implementer recorded on the task
([task-execution-steps.md](task-execution-steps.md#step-5--summarize-and-hand-off)).
A golden the diff changed but the record omits is also a finding.

**Stage 2 — quality**, only once stage 1 passes: maintainability, patterns, performance, test-coverage gaps, risks, edge cases, security.

A diff that raises a unit-test identity baseline must show each new test exercises a public boundary under the repository's guide; check every baseline-admitted new unit test against the repository guide's test rules (regression checks at a public CLI/API boundary; no private-function tests), and report a private-seam test as a finding.

## Record findings

One finding per distinct issue, citing `path:line` when location-specific:

```text
**[Spec compliance | Code quality | Nit] — short headline.**
Why this matters / what's wrong.
Suggested fix.
```

Skip stylistic nits when a blocking issue already stops the change.

Summarize in chat: finding count, which are blockers, and the verdict (approve / request changes).

## Meta-review

After recording findings, check whether they reveal a gap in an Orbit-authored instruction asset — an activity definition or a `SKILL.md`. It fires when two or more findings map to the same instruction gap, or when one finding is clearly a recurring class. When it fires, file a friction ([friction.md](friction.md)) *in addition to* the individual findings, never as a replacement. Skip it for a single nit, a style preference, or a one-off mistake with no link to instruction text.

Exit: all findings recorded with a clear verdict; no status transitions on the reviewed task; chat summary names blocker count and verdict.
