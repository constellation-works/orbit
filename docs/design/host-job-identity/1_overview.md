---
title: Host Job Identity — Overview
owner: daniel
created_date: 2026-12-13
updated_date: 2026-12-13
status: Draft
stage: designing
next: "The design owner reviews the draft and records approval on ORB-33904 before implementation."
feature: host-job-identity
doc_role: overview
type: design
summary: "Give named host jobs verified identities and narrow, host-configured grants for Orbit operations."
tags: [host-job-identity]
related_features: [fleet-notices, granted-tools]
---

# Host Job Identity — Overview

A host job is a service, timer or relay that runs outside a managed Orbit run. The proposal gives each admitted job a name and a host-configured grant for specific Orbit operations. The first consumer is the scribe relay on the owner host. It posts an incident notice when a pull fails and closes the notice when the pull recovers.

## 1. Motivation

The scribe relay currently records `capability_denied` in `status.json` and an outage can later surface as `scribe_unavailable` in work intake. The fleet notice that should announce the outage never opens. A grant should let the relay post and close its own incident without borrowing a crew's name, quota or authority. A host job never poses as a crew and never holds Orbit operator power.

## 2. Core Concepts

- **Host job identity** identifies a named job on one Orbit host. The host binds the name to a dedicated service account and an approved deployment.
- **Host grant** permits exact operations and resource scopes in host-owned configuration. The job's request supplies the operation and payload, and the broker supplies the authenticated identity.
- **Job ownership** lets Orbit attribute each notice change to the job and count it against that job's limits across invocations.

The design owner records approval on ORB-33904 after review. Implementation and implementation task filing wait for that recorded approval.

## 3. At a Glance

| Concern | File | Task |
|---|---|---|
| Host grants, admission, records and limits | [Host job identity design](./2_design.md) | ORB-33904 |
| Attribution and authority across caller classes | [Host job identity decisions](./4_decisions.md) | ORB-33904 |

## Task References

- ORB-33904 commissioned the host-job identity design and set its approval gate.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
