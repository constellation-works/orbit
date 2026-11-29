# Choose a crew and route a pull drain

## Crew filtering and pull owners

`--allow-crew` restricts a ship or drain to the named crews, for a provider that is
unavailable, rate-limited or out of budget. An explicit ship checks it at submission
and again before provider dispatch; for an auto drain it is opt-in and scoped to
that run's window:

- Names must be crews this workspace configures. An unknown or empty one fails the
  command, dispatching nothing and writing no configuration.
- It covers the run and everything it admits: leaf pipelines it starts inherit the
  restriction, and each activity rechecks the crew *actually* resolved, including
  one drawn from a complexity pool, so an alias cannot reach an excluded provider.
  Matching is by effective configured identity: a differently named crew resolving
  to the same provider/model is permitted, and naming a wrapper is not itself
  provider usage.

  - Precedence is unchanged: explicit > task.crew >
    `[workflow].default_crew`; the allowlist gates the winner, it does not choose.
- A backlog task whose crew is excluded is **skipped, not remapped**. It stays in
  `backlog` on its own crew, and `orbit run readiness --allow-crew ...` reports it as
  `crew_not_allowed` with the crew it would have run as; without `--allow-crew`,
  readiness applies the live drain's set (`capacity.allowed_crews`). Moving it to a
  permitted crew is an operator decision: reassign the task and it drains normally.
  Permitted work keeps filling slots at the usual rate.
- It governs only what this drain *starts*. Tasks another invocation has in flight
  run to completion; nothing is cancelled. It carries no completion or promotion
  authority and no automatic fallback to another provider.
- On a replica pull drain (`orbit run auto --pull <selector> --allow-crew ...`) it
  limits the crews the drain declares to the owner, on every pass and on resume, so
  the owner hands it only tasks on those crews. The owner's before-PR reviewer is not
  restricted but must still run on that host. A pull drain without `--for` makes one
  admission pass, then only settles.

For a pull drain, register the owner with `orbit host add <ssh-target>` and check
`orbit host list`. `--host <name-or-machine_id> --pull <workspace-name-or-ws_id>`
resolves the owner workspace from that host's live list. Without `--host`, `--pull`
takes only the full host-qualified selector copied from discovery; never compose
one by hand. Run the drain from that owner's replica checkout.

The flag selects a pull owner, not the execution host for `run ship`,
`run show/history/logs` or other host-local commands. For task reads and updates on
the CLI or federated MCP, omit the workspace to route by task ID prefix; task
creation/listing and dispatch keep workspace selection.

See [tool-surface-routing.md](../../orbit/references/tool-surface-routing.md#task-ids-and-host-selection)
for the routed tools and error remedies, and
[distributed-drain-setup.md](../../orbit/references/setup/distributed-drain-setup.md)
for pull setup, captured review policy and owner landing authority.

Runs are asynchronous: [dispatch commands](orchestration-dispatch.md) return once the
run is durable, printing a run ID, and claim nothing about the outcome.
