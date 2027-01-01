# Resolve task-pilot readiness holds

## Contents

- [Task-pilot readiness holds](#task-pilot-readiness-holds)
  - [`start_prerequisites`](#start_prerequisites)
  - [Owner/operator-only acceptance evidence](#owneroperator-only-acceptance-evidence)

## Task-pilot readiness holds

Task-pilot can find a condition that makes implementation premature, or an
acceptance check the implementation lane cannot reach. These are readiness holds,
not work for a leaf to bypass.

### `start_prerequisites`

When the task contract names an explicit, unresolved condition forbidding work
to start, task-pilot reports it in the typed `start_prerequisites` assessment
field, an array of evidence objects. For example:

```json
{
  "start_prerequisites": [
    {"evidence": "Work starts after the package owner provides its signed compatibility statement; source: the release record."}
  ]
}
```

Each entry always holds promotion; there is no `holds_promotion` opt-out. A prior
leaf's refusal is a failure to handle, not a start prerequisite. Use `not_before`
for a known earliest start time, or a real dependency edge when another task must
finish — never free-text evidence or an invented task ID. Other explicit start
conditions stay in the typed finding.

An authorized task owner or operator updates the contract or records the real
prerequisite. Clear a finding only when authoritative evidence shows it satisfied,
or an authorized rescope removes the condition. Then, if the change did not
trigger one, request a fresh assessment (from an agent session, raise
`orbit.task.recover` action `repilot` as an `orbit` act via `orbit.decision`
action `raise` instead of relaying the CLI command; from an operator shell):

```bash
orbit task repilot <task-id>
# Wait for the requested pilot run to finish before reading the new assessment.
orbit task show <task-id>
orbit run readiness --json
```

Read the newest `task-pilot` receipt comment and fetch its `assessment_artifact`
with `orbit.task.artifact` action `get` (`id` and `path`); older receipts hold the
assessment JSON inline. Compare it with the readiness hold: after re-pilot, confirm the
condition is gone from both. A standalone pilot does not promote a task.

`no-auto-approve` and `no-drain` each block every automatic promotion authority:
drain-window approval and CI-sweep admission. `no-drain` also keeps the task out
of drains.
Neither a tag change nor a pilot request is evidence a condition is satisfied.

A tag listed in `workflow.approval_hold_tags` (default `security`,
`security-review` and `breaking-change`) blocks both too, until a person approves the task; the tag
stays. It is reported as `approval_hold_tag` unless another hold is reported
instead, such as `no-drain` or `no-auto-approve`.

### Owner/operator-only acceptance evidence

Judge evidence reachability from the implementing leaf's granted tools and its
owner-workspace bridge. If a criterion needs owner- or operator-only evidence the
leaf cannot get either way, record a holding `utility_warnings` finding so
admission stays held: name the criterion, quote the evidence it requires, identify
the inaccessible record or authority boundary, and ask for a criterion rewrite or
separate owner/operator validation. For example:

```json
{
  "utility_warnings": [
    {
      "text": "Criterion 2 requires an authoritative audit-store rescan; the leaf cannot read that record or use the reserved audit tool. Rewrite the criterion or assign a separate operator validation.",
      "holds_promotion": true
    }
  ]
}
```

Running on the owner host does not make an authoritative audit-store rescan
reachable: host placement grants no access or operator authority. Do not ask a
leaf to invoke a reserved tool, widen its permissions, or substitute operational
logs or follower data.

Prefer criteria the implementation lane can verify with repeatable candidate
checks, when those meet the intended outcome. Task-record reads through the bridge
are not automatically infeasible. A separate owner/operator check names the
authoritative evidence to inspect and how its result is recorded; once available,
update or rescope the criterion and re-pilot as needed via the authorized operator
path.

Verify the resulting
assessment artifact (or legacy inline comment) and `orbit run readiness --json` as above. An owner-side
assessment uses only its granted authority; its host confers no operator authority.

Claimed workers reach the owner's `orbit.task.show`, `orbit.search`,
`orbit.task.list`, `orbit.task.add`, `orbit.friction` action `add`,
`orbit.task.artifact` action `get` / `orbit.task.artifact` action `put`, and `orbit.notice.post` /
`orbit.notice.show` / `orbit.notice.close` through their run's coordinator.
Notices live only on the owner; the claim binding supplies the posting task and
run.

Search and task listing read only the claimed workspace's owner records;
federated search scope (`workspaces`, `all_workspaces` and aliases) is refused.
Task show and artifact get may read any task in the claimed workspace; artifact put
stays on the claimed task (another task's `review-*` artifacts and another run's
delivery of the claimed task are refused); finding creation keeps its
`spawned_from` requirement.

Use search/list for owner-side deduplication and return dedupe evidence in the
output or new finding. `orbit.task.update` stays denied: a task needing it stays an
`owner_hold` naming that tool, for owner execution. Other mutating tools stay
outside the closed bridge.

Inspect any of them with `orbit job show <id>` before invoking — the step list is
the contract.
