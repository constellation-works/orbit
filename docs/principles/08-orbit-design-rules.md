---
type: context
summary: "Cross-feature rules for Orbit's core, upgrades, and activity outcomes"
last_validated: 2026-12-07
tags: [principle, orbit, compatibility, activities]
related_features: [plugins, activity-job, state-compatibility, task-pilot]
---

# Orbit Design Rules

These cross-feature rules guide decisions at Orbit's core, upgrade, and activity boundaries.

## Keep Orbit's core generic

Orbit's core stays free of narrow, single-use-case or toolchain-specific behavior, such as
Cargo build-output handling. Put that behavior in workspace configuration or the plugin that
owns it.

## Preserve running-client compatibility across upgrades

An upgrade preserves or restores compatibility for running clients, including long-lived MCP
processes, or refuses safely before changing live state. Replacing the binary and migrating the
store is not enough: configured clients must still perform audited operations without bypassing
schema or authority safeguards.

## Make durable artifacts authoritative over agent output

An activity must not depend on an agent's final response for its outcome. An agent-loop step's
system of record is the durable artifact it leaves, such as task state, review threads, Git state,
and the gates that read them. Response envelopes are advisory. The exception is an activity that
explicitly sets `require_response_envelope: true` because a downstream step consumes the fields of
its structured response. The
[activity/job design §7.6a](../design/activity-job/2_design.md#76a-step-completion-protocol-vs-response-content)
defines the flag. An envelope-consuming step needs a recorded reason why no artifact exists.

## Why

Hard-coded special cases spread tool-specific assumptions into every caller and make shared
behavior harder to evolve. During an upgrade, replacing a binary or migrating storage alone can
leave an already-running client unable to carry out its audited work; unsafe compatibility
shortcuts would weaken schema or authority checks. An activity that treats a final response as
its record has no durable evidence for recovery or review when that response is missing.

## In practice

- Toolchain extensions use workspace configuration or the
  [plugin design](../design/plugins/2_design.md).
- The [state compatibility design](../design/state-compatibility/1_overview.md) and
  [safe upgrade procedure](../runbooks/RB-20-upgrades.md#upgrade-admission-compatibility-generations)
  describe checks and refusal points for live clients.
- The [activity/job design](../design/activity-job/2_design.md) documents activity outputs and
  durable job records; [task-pilot](../design/task-pilot/1_overview.md) is one structured-data
  activity.

## What it costs

Keeping the core generic gives up the convenience of a one-off built-in shortcut; the workspace
configuration or plugin owner must carry that behavior. Protecting running clients can delay an
upgrade or require the operator to stop or resume a client after a safe refusal. Requiring durable
artifacts makes activity authors define and maintain those records, rather than treating a concise
agent response as sufficient evidence.

## Applying it

Before a change, ask which feature owns the behavior, what durable record the next step reads, and
which configured clients remain active during the upgrade. The response-envelope exception covers
only activities whose structured response a downstream step consumes; read-only access alone
does not qualify an activity.
