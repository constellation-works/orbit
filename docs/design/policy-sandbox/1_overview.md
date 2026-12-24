---
summary: "Policy & Sandboxing — Overview"
type: design
title: "Policy & Sandboxing — Overview"
id: DS-03
owner: claude
created_date: 2026-04-26
updated_date: 2026-12-23
last_validated: 2026-11-25
status: Draft
stage: shipped
next: "Operator reviews the restricted reads and network proposal (specs/restricted-access.md)"
feature: policy-sandbox
doc_role: overview
tags: ["policy-sandbox"]
---

# Policy & Sandboxing — Overview

> **Sandbox backend status.** Shipped CLI-agent executors select `macos-sandbox-exec` on macOS and `linux-bwrap` on Linux; `local-shell` remains bare. Linux Bubblewrap provides fail-closed kernel write confinement after a capability probe and masks the same well-known credential locations macOS denies, while broader read-policy parity stays delegated. Other platforms have no OS wrapper, so dispatch refuses a shipped agent executor there unless the operator sets `spec.sandbox: off`; Windows is supported through WSL2, where the Linux build and Bubblewrap apply unchanged. Process supervision continues to apply on every platform. The former in-process `fs.*` builtins were retired ([ORB-10828], [ORB-10833]). [ORB-10552] [Use Bubblewrap for shipped Linux CLI write confinement](./4_decisions.md#use-bubblewrap-for-shipped-linux-cli-write-confinement)

Policy & Sandboxing is Orbit's safety surface for filesystem access and process execution. It combines v2 `PolicyDef` profiles, global `denyRead` / `denyModify` rules, optional macOS `sandbox-exec` wrapping for CLI agents, Linux Bubblewrap write confinement, and `orbit-exec` process supervision. [2_design.md](./2_design.md) documents what ships today; [3_vision.md](./3_vision.md) names the gaps to a fuller isolation contract.

---

## 1. Motivation

Orbit runs agents against user repositories, so the safety boundary is a product feature rather than an internal hygiene concern.

1. **Default paths stay explicit.** Omitting `fsProfile:` maps to `unrestricted`, then still runs through profile resolution and global denies.
2. **Profiles are activity-scoped.** A job can mix profiles by activity; evaluation happens per call, not by mutating a process-global mode.
3. **Deny rules are global.** `denyRead` and `denyModify` are injected into every resolved profile. A host policy may name a strictly nested `denyModify` exception, but the selected profile must already authorize it and workspace policy cannot expand the host exception surface.
4. **Execution has two layers.** `orbit-exec` always supervises child processes; CLI-agent writes are OS-confined where the configured executor uses macOS `sandbox-exec` or Linux Bubblewrap.
5. **Denials are evidence.** CLI sandbox denials and remaining in-process tool denials (for example `proc.spawn`) still feed audit channels; [auditability](../auditability/) owns durable storage. Historical `FsCallEvent` rows from retired `fs.*` builtins remain parseable.

---

## 2. Core Concepts

### 2.1 Policy is v2-only

`PolicyDef` accepts only schema v2: `denyRead`, `denyModify`, and named `FsProfile` entries with `read` / `modify` glob rules. Workspace profiles override globals by name; global denies accumulate.

### 2.2 Profile resolution materializes an implicit `unrestricted`

When an activity omits `fsProfile:`, the engine host uses `UNRESTRICTED_FS_PROFILE`. If the policy does not define that profile, the resolver synthesizes `read: ["./**"]` and `modify: ["./**"]`, then injects global denies.

### 2.3 Path evaluation is last-match-wins over a normalized rule list

`PolicyDef::check_path` evaluates normalized workspace-relative paths against positive and negated rules. The last matching rule wins. Empty positive sets deny with `[]`; unmatched positive sets deny with `<no matching rule>`.

The shipped host policy keeps `.orbit/**` protected, then explicitly re-allows repository-versioned definitions and configuration plus the worker scratch directory: `.orbit/auto_tasks/**`, `.orbit/routines/**`, `.orbit/config.toml`, `.orbit/resources/**`, and `.orbit/tmp/**`. On Linux, the four definition and config exceptions follow the resolved profile's anchor: a managed-worktree anchor makes them refer to that worktree's own `.orbit`; a profile anchored at the registered checkout (or with no cwd) drops those grants and appends terminal denies for the live host-clock stores. On macOS, a writer profile whose cwd is inside the active managed worktree takes its `modify` rules from that worktree, as on Linux, so the exceptions refer to the worktree's own `.orbit` and every other policy deny, `**/.env` included, applies inside it; the four registered paths are denied after convenience grants from every cwd. `.orbit/tmp/**` remains the worker scratch exception. Checkout-local `.orbit/config.yaml` is runtime identity, is ignored by the initializer, and remains protected from managed agents. Runtime state, Orbit-owned records, databases, locks, and unknown `.orbit` paths stay protected. These exceptions intersect the activity profile; they do not derive authority from task `context_files`. [ORB-11376]

Linux provider launch materializes a missing write-grant anchor before spawning, because Bubblewrap cannot bind-mount a nonexistent child beneath the read-only `.orbit` parent. The set of anchors is read off the effective profile that compiles the same argv — every narrow re-allow nested under an earlier deny — so it cannot drift from what the kernel enforces, and it is re-derived at each spawn rather than snapshotted once. Materialization runs only inside the disposable worktree, never opens an existing target for writing, and rejects symlinks and filesystem-type mismatches. Task `context_files` are not consulted: they are planning selectors, not policy authority. A grant the plan cannot mount is reported against its path and rule, never silently dropped. [ORB-10602]

### 2.4 Enforcement depends on backend

Shipped agent activities run on the CLI path only. They do not call in-process `fs.*` builtins — that family was retired in [ORB-10828] and [ORB-10833]. Filesystem writes are constrained by harness delegation plus the configured executor sandbox: `sandbox-exec` on macOS and Bubblewrap write confinement on Linux. `FsCallEvent` / `FsAuditLogger` types remain on `ToolContext` for historical traces and a possible future harness, but nothing registered emits them.

When the default policy denies workspace `.orbit/**`, the engine host re-allows only the narrow child Orbit runtime stores needed by currently activity-exposed write tools. It does not blanket-allow workspace `.orbit`; newly exposed Orbit write tools must add their store roots intentionally.

### 2.5 Exec supervision is not default OS isolation

`orbit-exec::run_process` spawns a process-group leader, drains stdout/stderr, installs SIGINT/SIGTERM handlers, and on timeout or signal sends SIGTERM to the group with a 5 second grace before SIGKILL. The default `Sandbox` impl remains `NoSandbox`; OS isolation is added by specific executor wrappers, not the default runner.

---

Committed scope is shipped: [ORB-10552] delivered the Linux backend, [ORB-10602] and [ORB-10607] completed policy-derived grants, and [ORB-15117] aligned macOS worktree policy. The read-policy and other extensions in the vision remain future scope; [specs/restricted-access.md](./specs/restricted-access.md) proposes the read and network part.

## 3. At a Glance

| Concern | Where it lives | Primary task ID |
|---------|----------------|-----------------|
| Policy schema and validation | `crates/orbit-types/src/policy/policy_def.rs`, `crates/orbit-types/src/resource/data.rs` | [T20260416-0728] |
| Policy facade | `crates/orbit-policy/src/{lib,engine,evaluator}.rs` | [T20260416-0728] |
| Profile resolution + deny injection | `crates/orbit-types/src/policy/policy_def.rs` (`effective_profile`, `check_path`) | [T20260416-0728] |
| Shipped versioned `.orbit` modify boundary and missing-anchor preparation | `crates/orbit-core/assets/policies/default.yaml`, `crates/orbit-core/src/adapter/engine_host/actions/sandbox/`, `crates/orbit-engine/src/sandbox_spawn.rs`, `crates/orbit-exec/src/{linux_sandbox,macos_sandbox}/` | Done: [ORB-10560], [ORB-10573], [ORB-10602], [ORB-10607] |
| Implicit `unrestricted` materialization | `crates/orbit-core/src/adapter/engine_host/actions/sandbox/resolve.rs` (`resolve_fs_profile_absolute`) | [T20260419-0503] |
| Retired tool-layer fs enforcement | Removed with the `fs.*` builtins ([ORB-10828], [ORB-10833]); `FsAuditLogger` types remain in `crates/orbit-tools/src/fs_audit.rs` | [ORB-10833] |
| Activity `fsProfile:` binding | `crates/orbit-engine/src/activity_job/dispatcher.rs`, `crates/orbit-engine/src/activity_job/job_executor/{step,target}.rs` | [T20260419-0503] |
| Exec spawn primitive | `crates/orbit-exec/src/{lib,runner,process,sandbox}.rs` | [T20260417-0550] |
| Linux CLI write confinement | `crates/orbit-exec/src/linux_sandbox/` | Done: [ORB-10552] |
| Process supervision | `crates/orbit-common/src/process/supervisor/`; exec's policy in `crates/orbit-exec/src/supervision/` | [T20260417-0558-4], [T20260417-0558-5] |
| Filesystem denial audit channel | `crates/orbit-tools/src/fs_audit.rs` (`FsAuditLogger`), `crates/orbit-engine/src/activity_job/dispatcher.rs` → `docs/design/auditability/2_design.md §3` | [T20260426-0605] |

---

## Task References

- [ORB-10552] — Implement the shipped fail-closed Linux Bubblewrap write-confinement backend for CLI agents.
- [ORB-10560] — Permit only explicit versioned `.orbit` configuration beneath the default protected boundary.
- [ORB-10573] — Prepare only missing, exactly scoped versioned-config anchors that remain permitted by the effective host policy/profile.
- [ORB-10602] — derive write-grant anchors from the effective profile at each spawn; remove the hardcoded target inventory and the context-file materialization gate.
- [ORB-10607] — Enforce final-policy grant preparation, anchor kinds, containment and failed-write attribution.
- [ORB-10828] — Retire the registered filesystem read and delete builtins.
- [ORB-10833] — Retire remaining unregistered filesystem builtins and their private policy helpers.
- [ORB-11376] — protect checkout-local runtime identity from managed-agent writes and add exact-registration recovery.
- [ORB-15117] — Apply worktree-anchored macOS modify rules and retain terminal host-clock denies.
- [T20260416-0728] — Establish schema-v2 policy and effective-profile resolution.
- [T20260417-0550] — Decompose orbit-exec supervision modules.
- [T20260417-0558-4] — Harden subprocess signal forwarding and process-group cleanup.
- [T20260417-0558-5] — Harden shared signal-handler and process-group supervision.
- [T20260419-0503] — Bind filesystem profiles throughout runtime and CLI activity dispatch.
- [T20260426-0605] — Document the auditability surface that records policy denials.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
