---
summary: "Agent Families — Design"
type: design
title: "Agent Families — Design"
owner: human
created_date: 2026-05-15
updated_date: 2026-12-30
last_validated: 2026-12-30
status: Draft
feature: agent-families
doc_role: design
tags: ["agent-families"]
---

# Agent Families — Design

This document describes the current implementation of Orbit agent families and crew-based model assignment. It covers the family registry, workspace config surfaces, task and CLI override surfaces, and where resolved run metadata is persisted.

## 1. Family Registry

`AgentFamily` in `crates/orbit-types/src/identity/agent_family.rs` enumerates five canonical families: `codex`, `claude`, `gemini`, `grok`, and `muse`. `all_agent_families()` in `crates/orbit-types/src/identity/agent_pair.rs` returns their identifiers ([ORB-00042] onboarded Grok; [ORB-17620] added Muse). `agent_from_model()` in `identity/actor.rs` infers a family from a model string, while `provider_for_agent_family()` maps a family identifier to its provider there. [ORB-24739] corrected this description after the unused `provider_from_model()` helper was removed.

[ORB-24589] made both inference helpers use `agent_family_from_model_prefix()` in `identity/agent_family.rs`. Their public behavior still differs: `agent_from_model()` also recognizes `ollama:` and bare `muse`, while `infer_agent_family_from_model()` accepts every exact canonical family name for legacy artifact recovery. `ollama` is not a member of the five-family registry.

Adding a family is still a cross-cutting change: executor assets, sandbox behavior, provider inference, review automation, and scoreboard code all need review. The fixed registry forces that audit instead of silently accepting unknown families.


## 2. Crew Registry

Workspace config defines one concrete agent assignment under each agent `[crews.<name>]`: flat `model` and `provider` fields, with optional `effort`. A table with `kind = "human"` instead names an operator and accepts only `description` and `tags` alongside `kind`; agent dispatch refuses a human crew. A rendered activity input may select a named agent `crew` or a configured pool through `crew_config_key` (a `workflow.purpose_crews.<purpose>`, `workflow.<tier>_complexity_crews`, or final-recovery pool); a named `crew` beats the pool key, and without either, dispatch uses the run's resolved crew. Activity and job schemas reject the retired `role` key.

`crates/orbit-config/src/raw.rs` owns the TOML shape, and `crates/orbit-config/src/resolved/crew.rs` materializes it into `Crew` values from `orbit-types`. Runtime loading rejects incomplete crews, retired `planner`/`implementer`/`reviewer` role sub-tables ([ORB-10620]) with guidance to write flat `model` and `provider` fields, and `[workflow].default_crew` values that do not name a defined crew. An undefined crew reference resolves to the typed `UnknownCrew` error carrying candidate crew names, preserved through config validation [ORB-42615]. A retired `backend` key is accepted only as inert `cli` or rejected with migration guidance.

The built-in crew registry includes model-named crews for Claude (`opus`, `sonnet`, `haiku`, and `fable`) and Codex (`astra`, `sol`, `terra`, and `luna`), plus Antigravity (`neon`, `helium`, `hydrogen`, and `carbon`; [ORB-25944] added `carbon` and seeds it into the xhard pool when `agy` is detected), Grok (`grok`), Copilot (`copilot`), and Muse (`muse-ember`, `muse-spark`, `muse-wonder`, and `muse-wonder-full`). Built-in `argon` and `gemini-flash` crews were retired: explicit user `[crews.argon]` / `[crews.gemini-flash]` tables with `provider` and `model` keep working as custom crews, while bare references fail with typed migration guidance naming `neon`/`hydrogen`/`carbon`. The legacy Gemini CLI remains a recognized executor family but has no built-in crew; an operator must define a crew for it manually. Fresh `orbit init` config writes every built-in crew (seeding began as detected-provider-only in [ORB-10315]), sets `enabled = true` on crews whose provider CLI it detected and `enabled = false` on the rest, and chooses the first enabled crew as `[workflow].default_crew` (`opus`, `astra`, `neon`, `grok`, `copilot`, or `muse-ember`); interactive init lets the operator pick any enabled seeded crew by name instead, and never writes a `custom` crew.

[ORB-23821] pinned the built-in `fable` model to `claude-fable-5-2` and seeded it
in the xhard pool. Existing workspace crews and pools are not rewritten.

There is no system crew lane [ORB-15663]. System work draws from `[workflow].purpose_crews.<purpose>` pools; `orbit init` writes the purpose pools as fixed lists filtered to the enabled crews, omitting a pool left empty — except `final_recovery`, which it writes as `[]` ([ORB-22802]), turning final recovery off so it never falls back to a crew this host does not run (see [what `orbit init` seeds](../../config/03-workflow.md#what-orbit-init-seeds)) — so editing complexity pools later does not move them. When an earlier or unseeded route applies without an explicit purpose pool, Orbit's own work draws from the four `[workflow].*_complexity_crews` pools: auto-task templates by their complexity, the task pilot from `low`, and step-failure and PR conflict recovery from `medium`, falling back to `default_crew` when the pool is empty. The registry defines no built-in `system` crew and aliases nothing onto that name; `workflow.system_crew` loads for one release as an ignored, deprecated key, and a template or job still naming `crew: system` resolves through the pools with a warning. A user-authored `[crews.system]` table is an ordinary crew. Init seeds those pools from the detected families (see [what `orbit init` seeds](../../config/03-workflow.md#what-orbit-init-seeds)); families with no pool rule leave them empty. It does not seed `qa`; the legacy `qa` name remains loadable for existing user-authored configuration. With no supported provider CLI, initialization writes every crew disabled and no default crew, so dispatch refuses until an operator enables one.

A crew's `enabled` flag (default `true`, so configs without it resolve unchanged) keeps the crew listed but removes it from execution: complexity and purpose pools skip it, and a pool with no enabled member falls through to `default_crew` like an empty pool. A task whose stored crew was assigned from one of those pools, including a pool member later recorded as the task's `crew`, is drawn again from the pool's remaining enabled members. An explicit crew outside those pools, an explicit run or activity crew, or `default_crew` that resolves to a disabled crew refuses dispatch with an error naming the crew and `orbit config set crews.<name>.enabled true`; there is no substitution onto a crew the pool did not name. A drain skips only that task and continues. Config load still succeeds with a lane pointing at a disabled crew, and `orbit doctor` warns about it. Read-only surfaces (task show, the dashboard, preparation fingerprints) resolve disabled crews without refusing.

`provider` and crew name are separate routing fields. The built-in Antigravity crews are model-named (`neon`, `helium`, `hydrogen`, `carbon`), as are Muse's (`muse-ember`, `muse-spark`, `muse-wonder`, `muse-wonder-full`); `copilot` is a provider-named crew. The `provider` field selects the executor lane, while `model` selects the model, so treat crew names as workspace-local aliases rather than inferring the lane from them. Antigravity (`agy`) is the current Google terminal CLI; `gemini` remains the model family and the legacy Gemini CLI lane. See [Antigravity CLI](../../config/08-providers.md#antigravity-cli). [ORB-10946] [ORB-10945] [ORB-11299]

## 3. Task and Tool Surface

`Task` has an optional `crew` field, introduced by [ORB-00058]. `orbit.task.add` and `orbit.task.update` validate authored crew names against the current workspace registry, and an `orbit.task.update` transition to `in_progress` accepts a one-run `crew` override. The runtime re-validates at start time because the config registry can change between task creation and execution.

The precedence chain is:

1. CLI/tool start override `crew`
2. `Task.crew`
3. `[workflow].default_crew`

This chain resolves the run crew. At activity dispatch there are two additional, explicit authoring choices, in order: a rendered `crew` input selects a different named crew for that activity, and a `crew_config_key` input selects a crew from the purpose, complexity, or final-recovery pool it names. With neither input, the run crew is the fallback. No role-keyed lookup participates in either selection ([ORB-10622] removed activity roles; [ORB-13897] added pool-based activity selection).

`orbit.task.show` surfaces the stored task crew and a crew projection when one is available. For a local task run, its persisted `resolved_crew` and `crew_model` pair takes precedence; otherwise the current registry resolves `task.crew` or the workspace default. If there is no persisted local run pair and the current registry cannot resolve that crew selection, the readout preserves any stored `crew`, omits `resolved_crew` and `crew_model`, and includes `crew_unresolved` as a non-fatal warning [ORB-10968]. Listing, the global id lookup and the dashboard's task detail follow the same contract, because `orbit task show --json`, `orbit.task.show` and `GET /api/tasks/:id` serve one shared show record (`task_show_json`: `task_record_json` plus `next_step` and `final_recovery` when they apply, over the base `task_base_json`); dashboard list rows are the one named exception, resolving crew from the registry alone (a crew the registry no longer configures shows the default there, and `crew_unresolved` is never reported); `orbit.task.update` transitions to `in_progress` and dispatch still resolve strictly and fail with the crew-validation error.

## 4. Run Records

Run-start code resolves the crew before dispatch, emits structured tracing fields for `resolved_crew` and `crew_model`, and persists those strings on the job run record. Persisting resolved values protects audit trails from later config edits.

Only a job that can dispatch an agent persists them. A job whose steps and recovery or failure hooks are all deterministic activities (for example `worktree_gc_pipeline`, or a drain coordinator whose children carry their own crews) validates the selected crew's name at start but permits a disabled crew. Unknown names or a missing selection still fail. It records no `resolved_crew` or `crew_model`: no model does that run's work [ORB-13016]. This keeps retention and reap jobs available on hosts without an enabled provider.

Legacy records without crew fields still deserialize because the run-record fields are optional. Display code may use `infer_agent_family_from_model()` only as a recovery path for older artifacts.

## 5. Concerns & Honest Limitations

Crew names are workspace-local strings. Renaming or deleting a crew leaves a task naming the old one unable to *run* here, though it stays readable and existing run records keep the resolved model strings.

An activity-specific crew selection is authored in rendered input — a named `crew` or a `crew_config_key` pool — and that input is the routing decision made before dispatch. It is not, by itself, evidence of which crew ran. Authors must ensure that input is visible in the job asset when a step intentionally differs from its run.

Run records keep the two facts separate. `orbit run show` projects each completed invocation's execution identity under `activity_provenance` (and `agent_executions`), including its crew [ORB-20307]; the CLI and MCP surfaces share that recorded crew. When no invocation evidence has been observed for an activity, `activity_provenance` lists it with empty `invocations` and `actual_status` `not_started` or `unavailable`, and its crew is not filled in from the authored input or the run's resolved crew — a requested route is never presented as recorded execution. A recorded invocation with no crew identity reports `crew: null`.

## Task References

- [ORB-00042] — Onboard Grok (xAI) as a first-class supported agent family.
- [ORB-10946] — Add the standalone GitHub Copilot CLI as a first-class workflow executor.
- [ORB-10945] — Add Cursor Agent CLI as a first-class Orbit workflow executor.
- [ORB-00058] — Introduce per-task crew override for agent model selection.
- [ORB-10315] — Seed model-specific crews only for providers available during initialization.
- [ORB-10620] — Reject retired crew role sub-tables during config load.
- [ORB-10622] — Remove activity roles and make the run crew the activity fallback.
- [ORB-10968] — Keep task.show readable when a stored crew is unavailable.
- [ORB-11299] — Replace the default Gemini CLI executor with Antigravity CLI and migrate legacy configurations.
- [ORB-13016] — Stop deterministic job runs from recording a resolved crew or model.
- [ORB-13897] — Routed activity crew selection through configured pools (`crew_config_key`).
- [ORB-15663] — Retire workflow.system_crew and route system work through the complexity pools.
- [ORB-17620] — added Muse to the canonical family registry and provenance validators.
- [ORB-20307] — Recorded the per-invocation crew in run projections (`activity_provenance`).
- [ORB-22802] — Seeded an empty `final_recovery` purpose pool as `[]` to disable final recovery.
- [ORB-23821] — pinned the built-in Fable crew and seeded it in the xhard pool.
- [ORB-24589] — shared the model-prefix inference table without changing public behavior.
- [ORB-24739] — corrected the current family API description after dead-helper removal.
- [ORB-25944] — added the built-in `carbon` Antigravity crew and seeded it into the xhard pool.
- [ORB-42615] — carried the typed unknown-crew error with candidate names through config validation.

Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
