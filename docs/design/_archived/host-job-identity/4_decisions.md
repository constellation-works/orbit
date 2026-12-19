---
title: Host Job Identity — Decisions
owner: daniel
created_date: 2026-12-13
updated_date: 2026-12-19
status: Deprecated
feature: host-job-identity
doc_role: decisions
type: design
summary: "Proposed standing rule for verifying and granting authority to jobs that run outside Orbit."
tags: [host-job-identity]
---

# Host Job Identity — Decisions

The proposed rule governs future host-job integrations. The design owner records approval on the design task.

## Grant host jobs only the operations they need

**Recorded:** 2026-12-13 · Proposed in ORB-33904

**Principles:** CP-1 over CP-4 because reusing a crew or operator role grants unrelated authority and makes the audit record inaccurate.

### Context

An unattended service can have a legitimate reason to call an Orbit operation. Giving it the agent or runner role would reuse existing gates, and an operator override would save new provisioning. Each approach would make the job's rights depend on a role meant for a different caller.

### Decision

When a host job needs another Orbit operation, require a verified host identity and an explicit grant for that operation, with its target scope and limits. Use the same authenticated job in audit, ownership checks, and rate limits. The existing roles keep their own admission paths.

### Consequences

- Every new operation needs an admission rule and a policy entry scoped to the job's resources.
- Cost: Jobs that share a login or the Orbit owner's account need a separate service account and access to their own files and external credentials before they can use the broker.

## Task References

- ORB-33904 requested the host-job identity design and reserved approval for the design owner.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
