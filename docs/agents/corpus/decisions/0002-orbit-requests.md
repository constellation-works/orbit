---
first_seen: 2026-11-01
type: decision
summary: "Historical human answers to Orbit task and run decision requests, kept as precedent."
applies_to: [agent_implement, final_recovery, task_pilot]
status: active
links: []
created_date: 2026-10-31
---

# Orbit decision request precedent

## Scope

Historical human answers to Orbit task and run decision requests only. Each entry preserves
the question, options, chosen option, human note, task, run and binding. General
product direction belongs in the orbit-office Library. This seed contains no
invented human answers. These entries are raw history, not rules. Only a
current rule under Rules, after a human merges it, may be cited. A rule
answers a new request only when the operator has set auto on that current
rule. Nothing here grants lifecycle, merge or bypass authority.

## Entries

Entries here, if any, are historical: no current process appends to this document.
Current human answers to decision requests are recorded in the task history of the
task each request belongs to, as `decision_answered` entries, and are read with
`orbit decision show <id>`.

The reviewed batch materializer (`scripts/history/agent-corpus.py --records`) replays only
`agent_corpus_append` events already recorded in supplied task-history JSON. It cannot
turn `decision_answered` events into entries here.
