# Search for existing work and author a task

## Search, then author

Search open and closed tasks before filing findings from sweeps, CI, review or
curation; for direct user requests, follow the task-authoring guidance without an
extra discovery step. Use `orbit_search` with `kind: "task"`, `all: true`, the
explicit workspace, and concrete, distinctive problem terms from the title and
description; inspect likely matches and their merge evidence.

A useful task states the observed problem or feature opportunity, its value,
bounded scope, and acceptance criteria of observable behavior. Split independent
changes so file reservations do not needlessly serialize them. Do not turn one
incident into a speculative framework. For research, state a falsifiable
hypothesis, the validation method and what would refute it; simulating assumed
equations does not validate nature.

See [task-authoring-contract.md](../../orbit/references/task-authoring-contract.md).

Create as `proposed` with required `complexity` (`low`, `medium`, `hard`, or
`xhard`).
Use the session's preparation authorization; creating a task grants no
implementation or completion. Leave `context_files` empty unless modification
targets are verified. Selectors name modification/deletion targets and known
creation intent (via supported missing-context input), not background reading or
invented paths.
