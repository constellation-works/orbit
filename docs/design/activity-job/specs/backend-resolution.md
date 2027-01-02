---
type: design
summary: "Spec: Retired agent backend selection and its migration"
tags: ["activity-job"]
last_validated: 2026-11-14
created_date: 2026-04-21
---

# Spec: Retired Agent Backend Selection

> **Current release scope.** Orbit executes agent activities through the CLI
> agent path only. The `backend: http | cli | auto` selector, its precedence
> chain, and the engine-driven HTTP agent loop it chose were removed in
> ORB-10801. There is no runtime backend choice left to make.

## What Was Removed

- The `--backend` flag on job runs.
- The precedence chain `--backend` → backend environment override → `[runtime] backend` →
  `cli`, along with the resolver that folded `auto` to a concrete value.
- The engine-driven HTTP agent loop, its dispatch arm, and the
  `session:` binding that only that loop could honor.
- `[crews.<name>] backend`, which pinned the same selector per crew.

## Why

Only the CLI agent path was supported. Keeping a selector whose other values
either failed structurally or silently degraded made backend choice look like a
live tuning knob, and it forced every new execution surface — including
asynchronous job submission — to thread a parameter that could not change the
outcome.

## Migration

Activity-asset `backend:` declarations remain recognized so `cli` parses as
inert and `http`, `auto`, or any other value is refused at asset load with an
actionable message. The retired `config.toml` keys (`[runtime] backend` and
`[crews.<name>] backend`) are now unknown and ignored, and the backend
environment override was removed. Nothing is silently reinterpreted; the reason
is in [refuse, not degrade](../../../principles/07-refuse-not-degrade.md).

| Declaration | `cli` | `http` / `auto` |
|---|---|---|
| `backend:` in an activity asset | parses, ignored | refused at asset load |
| `[runtime] backend` in `config.toml` | unknown, ignored (removed in `ORB-44887`) | unknown, ignored (removed in `ORB-44887`) |
| backend environment override | removed (`ORB-44887`) | removed (`ORB-44887`) |
| `[crews.<name>] backend` | unknown, ignored (removed in `ORB-44887`) | unknown, ignored (removed in `ORB-44887`) |

Cross-iteration session history was an HTTP-loop capability with no `cli`
equivalent. The job-step `session:` field and its refusal shim were later
removed; a `session:` key is now an unknown, ignored key, so every iteration
starts cold.

Every refusal carries the same instruction: remove the setting; agent execution
runs through the CLI agent path.

`orbit doctor` applies that same activity-asset refusal on every production
catalog directory, including workspace-local files. Remove retired `http` and `auto`
values manually when doctor reports them.

## Invariants

- `target: activity:<name>` resolution happens before job execution begins.
- Retired `backend:` values in activity assets are rejected during asset
  loading, before a run is persisted or a detached worker is started; retired
  `[runtime] backend` and `[crews.<name>] backend` config keys are ignored as
  unknown settings, and the backend environment override is removed.
- `openai_compat` has no CLI runtime and therefore cannot be executed by any
  crew; selecting it fails structurally rather than falling back.

## Agent Signature

Last revised by `claude`.
