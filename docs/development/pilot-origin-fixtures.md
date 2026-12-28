---
type: context
summary: "How to run the task-pilot origin suite, attach a baseline, and compare two pilot instructions before changing the pilot."
created_date: 2026-12-10
reader: "someone changing the task-pilot instruction"
question: "does my pilot instruction change break a historical case?"
---

# Pilot origin fixtures

To find out whether a pilot instruction change breaks a historical case, run the origin suite against the old and new instruction and compare: a case the old one passed and the new one fails is a regression. The task pilot is the agent run that reviews new tasks before work starts.

The [task-pilot origin suite](../../scripts/pilot-fixtures/cases.yaml) gives each historical rule a small pinned Git tree, a task record and field assertions.

## What runs in CI, and what needs a live host

The offline checks need Python 3.11 or later, PyYAML and Git. `make ci-guards` runs them before handoff. A change to the suite, the pilot activity or the origin-case spec also selects them in pull-request CI.

Live runs need the matching Orbit build and the configured pilot providers on the operator host.

## Attach a baseline

From the workspace root, check the plan, then attach a baseline to the task that triggered it. The runner uses the checkout's shipped pilot instruction by default.

```bash
python3 -B scripts/pilot-fixtures/run.py --dry-run
python3 -B scripts/pilot-fixtures/run.py --task "$TASK_ID"
```

The dry run needs no Orbit installation. It shows the attempts per crew across the selected instructions. The current 46 cases take 414 pilot runs for a baseline with three crews.

## Compare two instructions

Save the baseline and candidate instruction texts as UTF-8 files, outside the source fixture trees. Omit `--instruction` to use the checkout's instruction as the baseline.

```bash
python3 -B scripts/pilot-fixtures/run.py --task "$TASK_ID" \
  --instruction "$OLD_INSTRUCTION" --compare "$NEW_INSTRUCTION"
```

## Which crews it measures

A crew is a named provider and model. The runner visits each enabled reference in the effective task-pilot pool. If that pool is unset, it uses the low-complexity pool or the default crew. The pool weights do not affect coverage.

Use repeatable `--crew` flags to measure selected crews, such as a newly configured pilot.

## How a case passes, and what the exit code means

The runner makes three attempts per case and crew for each instruction. Two matching verdicts pass a case.

A comparison reports every case and crew the baseline passed and the candidate failed. It also lists the baseline's existing failures.

| Exit | Meaning |
|---|---|
| `1` | A measured regression |
| `2` | Missing verdicts, crew mismatches or incomplete measurements. Rerun them as a new report |

## The report it attaches

The runner attaches a versioned `pilot/origin-suite-*.json` artifact to `--task`. It records:

- the instruction SHA-256 digests;
- the pinned commits and trees;
- votes and failed field assertions;
- attempt-level measurements.

Prompt bytes are the size of Orbit's audited prompt after redaction. Prompt tokens sum the provider's input and cache counters, including any provider correction calls. The report keeps missing measurements explicitly.
