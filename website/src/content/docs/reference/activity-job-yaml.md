---
title: Activity and job YAML
description: "Choose between the activity YAML, job YAML, and job scripts reference pages."
reader: "an engineer choosing between activity, job, and script YAML files"
question: "which of these do I need?"
---

This reference is split across three pages by file format, for engineers writing or checking Orbit activities, jobs, or workspace scripts.

| Page | Use it for |
|---|---|
| [Activity YAML](/reference/activity-yaml/) | One `kind: Activity` file: an `agent_loop` run or `deterministic` action, including `local_shell`. |
| [Job YAML](/reference/job-yaml/) | One `kind: Job` workflow: steps, parallel branches, fan-out, loops, wiring, modifiers, and auto-task steps. |
| [Job scripts](/reference/job-scripts/) | One `kind: Script` manifest: host grants, sandboxing, and file inputs and outputs. |

## Moved sections

Every section from the previous combined page moved to one of the three pages above:

### Activity YAML

- <a id="activity-envelope"></a> [Activity envelope](/reference/activity-yaml/#activity-envelope)
- <a id="activity-types"></a> [Activity types](/reference/activity-yaml/#activity-types)
- <a id="agent-loop-fields"></a> [Agent loop fields](/reference/activity-yaml/#agent-loop-fields)
- <a id="agent-tool-lists"></a> [Agent tool lists](/reference/activity-yaml/#agent-tool-lists)
- <a id="agent-process-policy"></a> [Agent process policy](/reference/activity-yaml/#agent-process-policy)
- <a id="fleet-notice-instructions"></a> [Fleet notice instructions](/reference/activity-yaml/#fleet-notice-instructions)
- <a id="completion-contracts"></a> [Completion contracts](/reference/activity-yaml/#completion-contracts)
- <a id="bounded-continuation"></a> [Bounded continuation](/reference/activity-yaml/#bounded-continuation)
- <a id="response-correction"></a> [Response correction](/reference/activity-yaml/#response-correction)
- <a id="retired-agent-fields"></a> [Retired agent fields](/reference/activity-yaml/#retired-agent-fields)
- <a id="deterministic-local-shell"></a> [Deterministic local shell](/reference/activity-yaml/#deterministic-local-shell)

### Job YAML

- <a id="job-envelope"></a> [Job envelope](/reference/job-yaml/#job-envelope)
- <a id="custom-task-delivery-jobs"></a> [Custom task-delivery jobs](/reference/job-yaml/#custom-task-delivery-jobs)
- <a id="steering-gate"></a> [Steering gate](/reference/job-yaml/#steering-gate)
- <a id="step-bodies"></a> [Step bodies](/reference/job-yaml/#step-bodies)
- <a id="join-modes"></a> [Join modes](/reference/job-yaml/#join-modes)
- <a id="fan-out-and-fan-in"></a> [Fan-out and fan-in](/reference/job-yaml/#fan-out-and-fan-in)
- <a id="loops"></a> [Loops](/reference/job-yaml/#loops)
- <a id="input-and-output-wiring"></a> [Input and output wiring](/reference/job-yaml/#input-and-output-wiring)
- <a id="modifiers"></a> [Modifiers](/reference/job-yaml/#modifiers)
- <a id="when-conditional-steps"></a> [`when`: conditional steps](/reference/job-yaml/#when-conditional-steps)
- <a id="retry"></a> [`retry`](/reference/job-yaml/#retry)
- <a id="recovery-hooks"></a> [Recovery hooks](/reference/job-yaml/#recovery-hooks)
- <a id="auto-task-steps"></a> [Auto-task steps](/reference/job-yaml/#auto-task-steps)
- <a id="what-a-wait-expression-reads"></a> [What a wait expression reads](/reference/job-yaml/#what-a-wait-expression-reads)
- <a id="how-an-auto-task-job-runs"></a> [How an auto-task job runs](/reference/job-yaml/#how-an-auto-task-job-runs)

### Job scripts

- <a id="script-steps"></a> [Script manifest](/reference/job-scripts/#script-manifest)
- <a id="grant-a-script"></a> [Grant a script](/reference/job-scripts/#grant-a-script)
- <a id="how-a-script-runs"></a> [How a script runs](/reference/job-scripts/#how-a-script-runs)
- <a id="input-files"></a> [Input files](/reference/job-scripts/#input-files)
- <a id="output-files"></a> [Output files](/reference/job-scripts/#output-files)
- <a id="attach-output-files-to-a-task"></a> [Attach output files to a task](/reference/job-scripts/#attach-output-files-to-a-task)
