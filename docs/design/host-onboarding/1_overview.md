---
title: Host onboarding — Overview
id: DS-72
owner: claude
created_date: 2026-11-29
updated_date: 2026-12-23
last_validated: 2026-11-29
status: Accepted
stage: shipped
next: "—"
feature: host-onboarding
doc_role: overview
type: design
summary: A built design that shows on the dashboard which host is owner or replica of each workspace, to register a host as a replica from there through the existing host forward, and to start its pull drain.
tags: [host-onboarding, dashboard, host-registry]
paths: ["crates/orbit-web/**", "crates/orbit-core/src/app/**", "crates/orbit-cli/src/command/workspace/**"]
related_features: [host-registry, remote-access, distributed-drain, user-interface]
related_artifacts: [ORB-30319, ORB-30349, ORB-30350, ORB-30351, ORB-30352]
---

# Host onboarding — Overview

The owner approved this design on 2026-11-29. The membership view [ORB-30349], the readiness report [ORB-30350] and the register action [ORB-30351] and the pull start [ORB-30352] are built. It lets the operator see on the dashboard which registered host is the owner or a replica of each workspace, and make a host a replica from there. The registration runs on the host being onboarded, in that host's own Orbit, reached through the dashboard's existing host forward. No command is sent over SSH, and no credential is created, copied or stored.

## 1. Motivation

A host joins a workspace only by hand today.

| Seen on 2026-11-29 | Cause |
|---|---|
| Two macOS-only tasks in one workspace could not run, because the one macOS host was not a replica of that workspace | Nothing shows which workspaces a host has not joined |
| Joining took a terminal on the host: `orbit workspace init --role replica --owner <id> --base-branch <b> --ship-mode <m>`, with the owner's id, base branch and ship mode copied by hand | The dashboard has no route that registers a checkout. `/api/workspaces` is read-only |
| Checking the result took three more commands: `orbit doctor`, `orbit host show` and a routed task read. That is the former workflow | No single read said whether a replica was ready to pull. The shipped replica readiness report now gives one, `orbit workspace readiness` (ORB-30350), which replaces those commands |

The dashboard already holds most of what a flow needs. The Fleet view lists each host with its workspaces and their roles, and `/api/on/<host>/…` forwards a request to another host's dashboard with the operator session. The view across hosts and the readiness read are built; the readiness read is served by `orbit workspace readiness` and `/api/workspaces/<id>/replica-readiness`. The registration is one orbit-core operation that `orbit workspace init` and `POST /api/workspaces` both call.

## 2. Core Concepts

- **Membership view.** The Fleet view's Workspaces tab: one row per workspace, one column per registered host, each cell `owner`, `replica`, `suggested`, `conflict`, `not here` or `unknown`. It scales from a plain list on one host to a grouped, filterable grid on many.
- **Replica readiness report.** One read, answered by the replica itself, that lists what must hold before it can pull work. It combines existing registry and doctor checks with report-specific probes, including verification of a running pull-drain worker's PID and process start identity.
- **Register action.** The dashboard's form of `orbit workspace init --role replica`: the same operation, run by the target host on its own checkout.
- **Target host.** The host being onboarded. It must already be in the serving host's host file and reachable.
- **Serving host.** The host whose dashboard the operator has open.

## 3. At a Glance

| Concern | File | Task |
|---------|------|------|
| Scope, mechanisms, authority, limits | [2_design.md](2_design.md) | [ORB-30319] |
| Why it is built this way | [4_decisions.md](4_decisions.md) | [ORB-30319] |
| Membership view, done | [2_design.md](./2_design.md#8-build-order-and-verification) | [ORB-30349] |
| Readiness report, done | [2_design.md](./2_design.md#8-build-order-and-verification) | [ORB-30350] |
| Register action, done | [2_design.md](./2_design.md#8-build-order-and-verification) | [ORB-30351] |
| Start pulling, done | [2_design.md](./2_design.md#8-build-order-and-verification) | [ORB-30352] |
| The host file and the Fleet view it extends | [host-registry](../host-registry/1_overview.md) | — |
| The forward it rides on | [remote-access host forward](../remote-access/specs/host-forward.md) | — |
| What a replica does once it has joined | [distributed-drain](../distributed-drain/1_overview.md) | — |

## Task References

- [ORB-30319] — Designed host onboarding from the dashboard.
- [ORB-30349] — Builds step 1, the membership view.
- [ORB-30350] — Builds step 2, the replica readiness report.
- [ORB-30351] — Builds step 3, the register action.
- [ORB-30352] — Builds step 4, the control that starts pulling.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
