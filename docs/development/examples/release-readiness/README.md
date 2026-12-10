---
type: context
summary: "Disabled examples of proving release readiness through an auto-task completion contract, how to install them, and how the adapter grades evidence."
reader: "a workspace owner or contributor setting up or reviewing release-readiness automation"
question: "what are the release-readiness examples, how do I install them, and what makes each step pass?"
created_date: 2026-11-07
---

# Release-readiness examples

This folder holds disabled example definitions that prove a release is ready through an auto-task's generic `completion` contract; nothing runs until the workspace owner installs, grants and enables them.

Orbit does not seed these files, and they are not in either embedded registry. An auto-task is scheduled work Orbit creates from a template, and a routine triggers a job on a schedule or condition.

## Included files

| File | What it is |
|---|---|
| `auto_tasks/security-review.yaml` | Current security review, disabled, plus its evidence contract |
| `auto_tasks/release-prep.yaml` | Current report-first preparation probe, disabled, plus its evidence contract |
| `routines/release-readiness.yaml` | Condition-triggered routine, disabled, that triggers the release-readiness job |
| `docs/development/examples/release-readiness/scripts/release-readiness.yaml` | Script manifest that registers the adapter |
| [`scripts/release/release-readiness-adapter.py`](../../../../scripts/release/release-readiness-adapter.py) | Workspace QA, security and preparation policy; stays under `scripts/` |

There is deliberately no `full-qa-sweep.yaml`. Full QA is this workspace's existing `.orbit/auto_tasks/qa-full-sweep.yaml`, whose harness, inventory, supplemental forecast scenarios and platform requirements stay as they are.

Adding a second definition would split that sign-off, so the owner adds one `completion` block to the native file (step 4). The job that composes these steps is a separate example (ORB-20166), and `routines/release-readiness.yaml` triggers it.

<a id="installing-when-the-owner-decides-to"></a>

## Install the examples when ready

1. Copy `docs/development/examples/release-readiness/scripts/release-readiness.yaml` to `.orbit/resources/scripts/release-readiness.yaml` and grant it with `orbit script grant release-readiness`. The grant binds the manifest and adapter digests, so changing either makes the grant stale until granted again; Orbit never widens a grant itself.
2. Copy `auto_tasks/security-review.yaml` and `auto_tasks/release-prep.yaml` to `.orbit/auto_tasks/`. When either name already holds an owner copy, compare first and keep any owner edits.
3. Enable each auto-task deliberately with `orbit auto-task toggle`.
4. Add the `completion` block below to the native `.orbit/auto_tasks/qa-full-sweep.yaml`, leaving everything else unchanged. A definition's digest changes when its body does, so a running job keeps the frozen definition it started with.
5. Bind each step in a job with `require_result: release-readiness/v1`, such as `target: auto-task:qa-full-sweep`. The step ID (such as `full-qa-sweep`) is a display name and may differ from the definition name; the target must name the real definition.

Only `security-review` has a bundled default; `release-prep` is workspace-authored with no bundled default. In a fresh workspace, copying `security-review` replaces the seeded bundled definition while `release-prep` is a new file. `orbit auto-task show` then reports `security-review` as forked from the bundled default and `release-prep` as user-authored, which is expected.

### Completion block for `qa-full-sweep.yaml`

```yaml
completion:
  contract: release-readiness/v1
  adapter: release-readiness
  form: qa-full-sweep
  evidence_artifact: readiness-evidence.json
  max_age_minutes: 1440
  evidence_instructions: |
    List these in the evidence manifest, with every file they cite:

    - `qa-full-sweep-report.json`: the harness report for the clean pinned candidate.
    - `forecast-history-qa.json`: `candidate_id`, `source_revision` and `scenarios`, each
      with `id`, `outcome` and `evidence`, covering `legacy-history`, `forecast-contract`,
      `rendered-behavior` and `historical-evidence`.
    - `capability-gap-evidence.json`: `candidate_id`, `source_revision` and `surfaces`,
      giving each required capability gap in the inventory an `outcome` and `evidence`.

    macOS evidence comes from the native macOS check of this revision. Each required
    macOS row retains its full `native_evidence` certificate: matching command and
    assertions, passing outcome, GitHub Actions producer, candidate source-file
    digests, and every required native command's completed passing execution record.
    The sweep records it as a `NOT_RUN` claim with the certificate's exact
    `native_certificate_sha256`. Only the owner can authenticate it: list the same
    certificate bytes as an artifact the operator attached outside any agent run (or
    Orbit wrote). The owner passes each listed artifact's trusted writer class to the
    adapter as `trusted.artifact_authority`; a certificate without one earns nothing,
    whatever its producer fields say. The adapter then uses the QA harness's native
    certificate validator. A required Linux row ran on the adapter's own Linux host,
    or was imported from a Linux QA report: its `evidence_sha256` must be the exact
    digest of an artifact the owner authenticated (as above), and that artifact must be
    a clean QA report of the `qa-full-sweep-report.json` form for this candidate and
    revision, run on Linux, whose rows for the scenario each pass with its required
    command, assertions and execution evidence. The report's own `environment` never decides it. No other
    authenticated artifact earns a Linux row, and Linux evidence never stands in for the
    macOS certificate. Record what is missing rather than filling it in: a gap leaves
    the step unavailable.
```

<a id="what-counts"></a>

## What counts as passing, blocked or unavailable

The owner, not the run, supplies the task, run, definition digest, source revision and completion time. A run's `readiness-evidence.json` must match them and may not state a time or status of its own. The adapter judges the evidence against this workspace's policy:

| Form | Passed | Blocked | Unavailable |
|---|---|---|---|
| `qa-full-sweep` | Every required scenario, forecast scenario and capability gap has passing evidence for this clean candidate | — | Anything missing, stale, dirty, failed or run against another inventory |
| `security-review` | All four areas have cited evidence, each spawned finding has its review link, and duplicates read back from existing tasks | An open high or critical finding, including a duplicate | Missing scope, omitted finding, new finding without its review link, or missing task reference |
| `release-prep` | Open canonical `Prepare v<X.Y.Z> release` task selected deterministically and matching the owner's pinned commit survey and derived version | A busy-board or nothing-to-release probe | Missing canonical task or trusted pinned survey, or a handoff disagreeing with the survey |

### Security-review rules

Security findings default to `disposition: "new"` and require a `spawned_from` relation to this review. When an existing task already covers a finding, use `disposition: "duplicate"` in `security-review-evidence.json` and list its ID in the manifest's `task_refs`. The owner reads back its status, priority and original relations; no provenance changes.

Tasks spawned from this review cannot be declared duplicates, and every spawned task must still be reported. An open high or critical finding holds readiness whether new or deduplicated.

### Release-prep rules

The canonical `Prepare v<X.Y.Z> release` task is read back with the commit survey. Its tag, commit range and breaking classification must equal the owner's independently verified pinned survey (Git at the pinned revision plus owner task records in the trusted input). The version must derive from that survey.

A probe that found a busy board or nothing to release is still a successful task, not accepted preparation. It holds the step and adds nothing to accepted-result history. It keeps its `auto-task:release-prep` exemption and single canonical task, and sets no version, tag or release.

<a id="when-a-step-stays-unavailable"></a>

## Why a step stays unavailable

A step holds, and times out at its expiry, until each requirement below is in place:

- The definition exists, is enabled and declares the contract the step requires.
- The adapter manifest is installed with a current grant.
- This host can start a script sandbox. A process already inside a sandbox cannot, so an agent run does not exercise the adapter launch.
- `python3` is available and every declared manifest input is in the checkout: the inventory, QA harness, its `check_npm_package.py` helper, the macOS check script and the macOS workflow.
- Each manifest input mounts directly under `$ORBIT_SCRIPT_IN` by its plain basename (such as `ci-macos.yml`). The adapter maps these flat mounts to repository paths recorded in native evidence to verify source digests and required execution commands.
- The required Mac, Linux, browser and other capability evidence exists for this revision.
- Accepted-result history is readable. Orbit reports a corrupt file rather than treating it as empty, and leaves it in place for inspection.

Check the state without changing it using `orbit automation explain job:<name> --json`.
