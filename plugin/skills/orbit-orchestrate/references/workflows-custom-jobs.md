# Author or inspect an overridden job

## Custom jobs and resource overrides

Before changing a job, inspect its effective installed definition and each
step's activity with `orbit job show <id>`. Workspace resource overrides can
shadow shipped global resources, so the binary version alone does not prove
which pipeline ran. `orbit workspace sync
--check` reports managed-resource drift; customized files are kept for
deliberate reconciliation.

A version 2 activity job uses `schemaVersion: 2`, `kind: Job`, `metadata.name`,
and a `spec` with `default_input` and ordered `steps`. A simple step names an `id`, a
`target: activity:<name>`, and `default_input`. Templates can reference
`input.<name>` and `steps.<step-id>.output.<field>`. Shipped jobs show
conditionals, loops, retries and recovery activities. Copy an installed example
matching the operation; validate the effective catalog before submitting.

A routine can target only a job, not an activity.

An agent step's brief, crew, filesystem profile, allowed tools and completion
envelope are separate contracts. A successful provider exit is not enough when
the step requires structured completion output. Keep required tools exact and
minimal; declare read-only filesystem profiles explicitly for inspection work.
File meaningful failures; an empty/malformed agent response is not successful
completion.
