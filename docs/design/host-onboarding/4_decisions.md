---
title: Host onboarding — Decisions
owner: claude
created_date: 2026-11-29
updated_date: 2026-11-29
last_validated: 2026-11-29
status: Accepted
feature: host-onboarding
doc_role: decisions
type: design
summary: "Approved decisions for host onboarding from the dashboard: the full flow, registration by the target host through the host forward, and the narrow host-entry exception."
tags: [host-onboarding, dashboard, host-registry]
related_features: [host-registry, remote-access, distributed-drain]
related_artifacts: [ORB-30319]
---

# Host onboarding — Decisions

Daniel approved every entry with the [design](2_design.md) on 2026-11-29. The first and the third were put to him as questions, and he answered both together: asked "Approve host onboarding as recommended: the full flow, view first, and the owner host entry added?", he said "Approve both". The membership view, the readiness report and the register action and the pull start are built.

## The full flow, view first

**Recorded:** 2026-11 · [ORB-30319] · approved by Daniel on 2026-11-29 ("Approve both"); membership view built

**Context.** The request offered three scopes: a dashboard flow that registers a replica and checks it, a view of every host and workspace pair with the command to run, or the command line only. On 2026-11-29 a macOS host was missing from a workspace with two macOS-only tasks waiting, and joining it took four commands and three values copied by hand.

**Decision.** Build the full flow in four steps: the membership view, the readiness report, the register action, then the control that starts pulling. Each step lands alone. The view is the second option, and it is step 1.

The view alone would show the gap and leave every fix in a terminal on another machine. The command line alone leaves the gap invisible, which is what cost the time.

**Consequences.**

- The gap is visible after step 1, with nothing new that writes.
- Cost: four steps of work, and one more write path through the forward to keep correct.

## Offline host membership clarification

**Recorded:** 2026-11-29 · [ORB-30349] · chief clarification

The probe still runs (`crates/orbit-cmd/src/hosts/remote.rs:32-36`), but drops an operator-marked offline host's `UnreachableDestination` detail at lines 53–55. The view therefore shows `marked offline` in its header and the membership its existing data holds, or `unknown`, without a connection error. Hosts not marked offline retain their connection error. Existing fields and the probe remain unchanged; no storage is added.

## The target host registers itself, through the host forward

**Recorded:** 2026-11 · [ORB-30319] · approved with the design; built [ORB-30351]

**Context.** The request described registering the replica over SSH. Orbit has three ways to reach another host: the federated MCP route, the routed `orbit.command.exec` executor, and the dashboard's host forward. None of them registers a checkout.

**Decision.** The serving dashboard sends an HTTP request to the target host's own dashboard through the host forward, and the target's Orbit runs the registration on its own checkout. The forward already checks the remote's identity, refuses before any SSH process starts, bounds every request and carries the operator session.

Sending `orbit workspace init` as an SSH command was the first alternative. It would add a second transport that carries command strings, beside a forward that carries typed requests, and its authority would be whatever the SSH login allows. Routing `orbit.command.exec` was the second. It runs any argv in a claimed workspace, which is far more than one registration needs, and the checkout is not a workspace yet when it is called.

**Consequences.**

- No new transport, no new credential, and the target stays the authority for what is written on it.
- Cost: the target's dashboard must be able to start, so a host whose Orbit is too old to serve the route cannot be onboarded this way. The forward reports that case.

## The register action may add the owner's host entry

**Recorded:** 2026-11 · [ORB-30319] · approved by Daniel on 2026-11-29 ("Approve both"); built [ORB-30351]

**Context.** A replica needs its own host entry for the owner before it can pull. The host forward refuses every `hosts…` path, so host-file management stays on the serving host. A forwarded write that edits another host's host file changes where that host can reach.

**Decision.** Allow one exception, inside the register operation and nowhere else: the target may add a host entry for the workspace's owner, when it has none and the request names the SSH target. The entry is kept only when the probed `machine_id` equals the owner's. The operation never renames or removes an entry, and the forward's own refusal is unchanged.

The alternative is to stop the flow at a failing `owner-host` row and its command. That keeps the rule whole and leaves every onboarding one terminal session short of done.

**Consequences.**

- An onboarding can finish in the dashboard.
- Cost: an operator session on one host can add one host entry on another, limited to an owner that host is being made a replica of.

## One registration operation for the command and the dashboard

**Recorded:** 2026-11 · [ORB-30319] · approved with the design; built [ORB-30351]

**Context.** The registration logic lives in the command-line crate and opens no runtime, so the dashboard cannot call it. The host commands had the same shape and were moved into shared operations that both surfaces call.

**Decision.** Move the replica registration into `orbit-core` as one operation. The command keeps its flags and output. The dashboard's route accepts a subset: a replica only, an existing checkout with a matching remote, no `force`, and none of the extras that write into the checkout.

**Consequences.**

- One implementation of validation and writes.
- Cost: a move of working code, with parity to prove before the route exists.

## The flow reports what is the operator's and never repairs it

**Recorded:** 2026-11 · [ORB-30319] · approved with the design; the readiness report built

**Context.** A host can fail to pull for reasons outside Orbit's registry: no SSH access, no provider login, no scheduler unit, an old binary. Each could in principle be fixed by a remote action.

**Decision.** The readiness report shows each of these as a failing row with the exact command. The flow runs none of them. It creates no key, logs in to no provider, installs no unit and upgrades no binary.

**Consequences.**

- Credentials and system changes stay acts the operator performs on the machine.
- Cost: a fresh machine is not onboarded by the dashboard alone.

## Starting to pull is a separate click

**Recorded:** 2026-11 · [ORB-30319] · approved with the design, built in [ORB-30352]

**Context.** A registered replica does no work until a pull drain runs on it. The registration could start one.

**Decision.** Registration never starts a drain. The form's last step shows the command and a Start control, which sends the pull start the dashboard already has. Putting a host to work stays an explicit act with its own record.

**Consequences.**

- Registering a host is safe to do ahead of time.
- Cost: one more click before the host works.

## Suggest a registration only where the fleet already agrees

**Recorded:** 2026-11 · [ORB-30787] · approved by Daniel ("sounds good. let's go for it")

**Context.** In a fleet of many hosts, most unregistered cells are hosts that should never hold the workspace. Offering a command in every one of them buries the few that matter. Registering many at once from the dashboard would also turn one checked act into a batch with partial failures.

**Decision.** A cell is suggested only when the host is reachable, its row has exactly one owner, and either the fleet has at most 3 hosts or at least 75% of the answering hosts in the same name family (the host name without a trailing `-<number>`) carry the workspace. Suggestions are collected in one bar. Its batch actions copy commands only. Registering from the dashboard stays one workspace at a time, through the cell drawer.

**Consequences.**

- A small fleet suggests every gap. A large fleet suggests only gaps in families that are nearly complete.
- Hosts named without a shared family pattern only get suggestions in fleets of up to 3 hosts. Their other cells still offer the command and the form when opened.
- Cost: a batch of suggestions is run from a terminal, host by host.

## Task References

- [ORB-30319] — Designed host onboarding from the dashboard.
- [ORB-30349] — Recorded the offline-host clarification while building the membership view.
- [ORB-30351] — Built the register action and the owner host-entry exception.
- [ORB-30352] — Built the Start control that begins pulling.
- [ORB-30787] — Recorded the suggestion rule with the Fleet redesign.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
