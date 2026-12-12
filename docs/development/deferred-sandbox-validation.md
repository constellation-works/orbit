---
type: context
summary: "How an implementer hands off an affected-test gate that passed only because sandbox tests deferred, and how Orbit checks and replays that handoff."
created_date: 2026-12-10
reader: "an implementer or operator whose affected-test gate passed with DEFERRED or SKIP notices"
question: "can I hand off a gate that deferred sandbox tests, and how does Orbit check it?"
---

# Hand off a gate that deferred sandbox tests

You may hand off a deferrable gate that exited 0 with only sandbox `DEFERRED:` or `SKIP:` notices, if you name the gate's validation summary and nothing else. Orbit then checks the summary, runs its own probes in your lane, and replays the gate outside the agent sandbox before delivery.

An implementer is the agent run that makes a task's change. Its lane is the sandbox that run executes in. A deferrable gate is any required gate listed in the owner's `workflow.required_validation_commands` or `review.baseline_commands`: in practice the required affected-test gate (`make ci-test-affected`) and a required `orbit plugin test` gate inside a macOS worker.

## When a gate defers

A deferred fixture prints a notice and passes, so the gate can exit 0 without having run that test. Inside the agent sandbox that is expected, and you hand the gap off instead of failing [ORB-15287] [ORB-15409] [ORB-15587]. The fixtures are described in [Test process environment](testing.md#test-process-environment).

Before you attempt or claim the handoff, follow the full [Sanctioned sandbox deferral contract](../../crates/orbit-core/assets/skills/orbit/references/task-execution-handoff-cases.md#sanctioned-sandbox-deferral). It sets eligibility, output, probes, replay and exclusions. This page explains how the engine checks the handoff.

## Hand it off

1. Run the gate with a [validation summary](validation-evidence.md#report-a-selection-the-validation-summary) in your scratch directory and the base pinned. For the affected-test gate:

   ```sh
   ORBIT_VALIDATION_SUMMARY="$PWD/.orbit/tmp/gate-summary.json" make ci-test-affected CI_TEST_BASE=<base_sha>
   ```

   For a required `orbit plugin test` gate inside a macOS worker whose backend needs a Seatbelt profile, when the lane's Seatbelt apply probe reports a nested refusal, set all three validation variables, with `ORBIT_VALIDATION_GATE` spelled exactly as configured and `ORBIT_VALIDATION_BASE` set to the delivery base:

   ```sh
   ORBIT_VALIDATION_SUMMARY="$PWD/.orbit/tmp/plugin-summary.json" ORBIT_VALIDATION_GATE='<the gate exactly as configured>' ORBIT_VALIDATION_BASE=<base_sha> orbit plugin test <plugin-dir>
   ```

   Only in that nested-refusal case does a missing `ORBIT_VALIDATION_SUMMARY`, a missing
   `ORBIT_VALIDATION_GATE`, or a missing `ORBIT_VALIDATION_BASE` value refuse with
   `[validation_route_unavailable]` and run no case; `ORBIT_REQUIRE_SANDBOX_EXEC=1` also
   refuses there instead of deferring. An unsandboxed (`sandbox: none`) backend, or a lane
   where the probe applies or the host is not macOS, runs its normal conformance execution
   instead, and missing validation variables cause no refusal there. A lane where the probe
   reports an absent or broken wrapper (`BinaryAbsent` or `Failed`) is not a nested refusal
   either: it falls through to normal fail-closed conformance, so the confined backend spawn
   refuses an absent or non-executable trusted wrapper, any other spawn or profile failure
   stays a conformance failure, and neither can qualify for nested-sandbox deferral.

2. Name only that summary in your handoff:

   ```json
   {"deferred_sandbox_validation": {"summary": ".orbit/tmp/gate-summary.json"}}
   ```

Orbit builds the record itself [ORB-15516]. Do not write its fields by hand.

## What Orbit checks before it commits

The implement step reads the summary, which must be a file under the checkout's `.orbit/tmp/`. It takes the gate's `command`, `exit_code`, `tests_run`, `base` and `notices` from it. It refuses before any commit and before any probe unless all of these hold:

- The command is one of the owner's `workflow.required_validation_commands` or `review.baseline_commands`.
- The run finished with exit 0 and executed tests.
- The run compared against the step's `base_sha`.
- Every notice is a deferral of a sandbox your lane may defer, from the table below.

A gate's notices may be of several kinds. A macOS claimed leaf's broad gate prints Seatbelt and ps-denied ones together [ORB-15692]. A claimed leaf is a task that a follower machine has claimed from the owner in a distributed drain; the owner is the machine that holds the backlog.

Orbit then runs one probe per kind in your lane. The probe runs under the sandbox your provider resolves for the step, in the checkout. Orbit refuses unless the lane refused every probe.

## Which sandboxes you may defer

| Sandbox | Notice that starts the line | Probe Orbit runs | The probe must |
|---|---|---|---|
| Linux, Bubblewrap | `DEFERRED: agent lane sandbox cannot nest Bubblewrap:` | `bwrap --unshare-user --ro-bind / / -- /bin/true` | Execute, exit with a positive status, and print one of the namespace refusals listed below. |
| macOS, Seatbelt | `SKIP: sandbox-exec cannot apply a profile:` | `/usr/bin/sandbox-exec -p '(version 1) (allow default)' /usr/bin/true` | Exit 71 with `sandbox_apply: Operation not permitted`. |
| macOS, claimed leaf only (`ps` denied) | `DEFERRED: ps denied:` | `/bin/ps -o pid= -p 1` | Exit nonzero with `Operation not permitted`, and without `sandbox_apply: Operation not permitted`. |

The Bubblewrap namespace refusals are:

- `No permissions to create a new namespace` (Bubblewrap 0.11)
- `No permissions to create new namespace` (Bubblewrap 0.9)
- `Creating new namespace failed: Operation not permitted`
- `Creating new namespace failed: Permission denied`

A Bubblewrap probe that could not run (recorded as exit `-1`) and any other permission error justify no deferral.

Only a claimed implement step (`claimed: true`) on a macOS host may defer `DEFERRED: ps denied:` notices. An owner-run or non-macOS implementer that prints them is refused.

Only an executed probe's exit status can justify a deferral. These failures are recorded as `-1` and refused, even when their diagnostic contains the sandbox-refusal text:

- failing to resolve or prepare the lane
- a spawn failure
- a timeout
- a missing exit status

## The record Orbit derives

The derived record has these fields:

- `command`, `exit_code`, `tests_run`, `base` and `notices`, from the gate's summary.
- `probe`, with `command`, `exit_code` and `output`, from Orbit's own run.
- `other_probes`, only when the notices are of several kinds. `probe` is then the first kind's, in the order Bubblewrap, Seatbelt, ps-denied, and `other_probes` lists the rest.

The record replaces your handoff in the implement step's output, so a claimed leaf's validation reads it from there. A field you write beside `summary` is accepted only when it equals the derivation. Any other key, and a hand-written record that names no summary, fail the step.

An owner run keeps the accepted record on the task as `deferred-sandbox-validation.json`, so a resumed candidate still carries it. A later implementation that defers nothing clears it.

## How Orbit replays the gate

After the required commands, Orbit runs the gate again outside any agent sandbox. There Bubblewrap creates its namespaces, Seatbelt applies and `ps` runs. The owner's `candidate_validate` step does this. For a claimed leaf, `claim_validate` does it on the claim host, before publication, from your handoff. It also does so on a clean-base no-diff handoff.

A record of several kinds replays exactly like a single kind's. The replay is judged like this:

- A failure is judged like any required command's. A red base is `baseline_red`.
- A pass that still prints a `DEFERRED:` line (including `DEFERRED: ps denied:`) or a `SKIP: sandbox-exec cannot apply a profile:` line is a `validation_environment` failure. It holds the candidate.
- A run that reports no executed tests through `ORBIT_VALIDATION_SUMMARY` is refused before any known-red continuation.
- A passing replay is pinned with the required commands as the gate's evidence.

## What to write in the execution summary

Name the gate, the summary and its notices, and mark the coverage `not_run`. `not_run` belongs only in the execution summary, never as a handoff key. Review reads a deferred pass as `not_run` ([review gate](../runbooks/RB-16-review-gate.md#host-sandbox-tests)).

## What you may never defer

Nothing else is deferrable. These keep their own handling:

- a nonzero exit
- any other `SKIP:` or `skipping` notice
- a gate that ran no tests or selected nothing
- notices of a kind whose probe the lane does not refuse
- `DEFERRED: ps denied:` notices outside a macOS claimed leaf
- a host-required criterion, and a `baseline_red` command

`make ci-fast`, `make ci-lint`, `make goldens` and CodeQL extraction each stay individually required.
