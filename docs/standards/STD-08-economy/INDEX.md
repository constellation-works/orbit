<!-- canon index generator 3: written by canon from STD-08.md, its subgroups and rules.toml; do not edit -->

# STD-08 index

## common

### Design

- R1 · review · A new prompt, brief, record, comment, report or tool output MUST state, in its task or design doc before it ships: who…
- R2 · review · Where thoroughness and economy conflict, a design MUST choose the smaller form and keep the detail reachable by id, lin…

### Context agents read

- R3 · local · Context an agent rereads (a prompt, a wake brief, a digest, a tool result) MUST have a fixed upper size that does not g…
- R4 · review · A context MUST state each fact once.
- R5 · review · A read tool MUST return a compact default and offer a projection (fields, ids, a limit) for more.
- R12 · review · An agent that finds stale, incomplete, unclear or suboptimal wording or delivery in guidance it reads (a skill, an agen…

### Records agents write

- R6 · local · A record written on every cycle or run (a checkpoint, status, progress note) MUST carry only what changed since the pre…
- R7 · review · Machine bookkeeping (schema ids, digests, hashes, ledger keys, authority snapshots, cost rows) MUST NOT be part of a re…
- R8 · review · An ask for a person MUST go through the channel built for it (a decision request, a notice, a request field) once, and…
- R9 · review · Text written for a reader MUST lead with the outcome.

### Errors, logs and audit

- R10 · review · An error or failure shown to a reader MUST say in one plain line what failed, why, and the next step.
- R11 · review · Errors, logs and audit records MUST be complete when stored.
