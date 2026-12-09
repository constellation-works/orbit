---
summary: "Agent Families — Decisions"
type: design
title: "Agent Families — Decisions"
owner: grok
created_date: 2026-05-15
updated_date: 2026-11-16
last_validated: 2026-10-15
status: Draft
feature: agent-families
doc_role: decisions
tags: ["agent-families"]
---

# Agent Families — Decisions

This document preserves the feature's non-obvious decisions and their reasoning.

---

## Add Grok (xAI) as a fourth peer agent family

**Recorded:** 2026-05-16 19:07:25.023260Z · [ORB-00042], [ORB-00043], [ORB-00044], [ORB-00045], [ORB-00046], [ORB-00049], [ORB-00050], [ORB-00052]

### Context

Orbit's agent modeling (introduced across activity-job, auditability, and policy-sandbox work) treated Claude, Codex, and Gemini as the complete set of first-class CLI agent families. `all_agent_families()` was deliberately a fixed-size array of 3, `agent_from_model` / `infer_agent_family_from_model` only recognized those three prefixes, executor YAMLs and macOS sandbox profiles existed only for those three, and `orbit mcp init` only knew how to configure those three clients.

Grok Build (and the xAI API surface) is now a real, actively used client in the Orbit development workflow. Treating it as an unknown/foreign agent produces invisible attribution, broken duels/scoreboards, unsafe sandbox execution, and inconsistent onboarding.

Real alternatives considered: (1) treat Grok as a variant of Codex/OpenAI-compat, (2) keep it as an unmodeled third-party agent forever, (3) add it as a true peer family with the same rights and obligations as the original three.

### Decision

We add "grok" as a fourth peer agent family alongside claude/codex/gemini.

This means:
- Extending `agent_from_model`, `infer_agent_family_from_model`, `all_agent_families()`, `resolve_agent_model_pair`, and `provider_from_model` to recognize Grok model strings and map them to a stable family identifier ("grok") and provider ("xai").
- Adding a `grok.yaml` executor definition and the corresponding CLI runner + sandbox support.
- Adding a Grok provider to the `orbit mcp init` machinery so it can generate `.grok/config.toml` entries.
- Updating all documentation, tests, duels, scoreboards, releasing processes, and repo-root configuration directories to treat Grok as a first-class peer.

### Consequences

- Grok-authored tasks, reviews, and commits are attributed as a supported family. Planning-duel participation was part of this decision while that feature existed; the surface is now retired.
- `backend: cli` execution against Grok (via xAI-compatible wrapper or future official CLI) will be sandbox-safe on macOS.
- `orbit mcp init` will support Grok Build users with the same one-command experience as the other three agents.
- The fixed-size array contract in `all_agent_families()` will now be 4; every call site that assumed "exactly three" must be audited.
- Cost: We accept a permanent increase in the number of agent families we must maintain (executors, sandbox rules, MCP providers, model-pair defaults, docs). Future families will be cheaper to add, but each still carries non-trivial integration cost in sandboxing and client configuration.

## Replace `[agent.<role>]` tables with named `[crews.*]` registry

**Superseded by:** [Flatten crews to one provider-model assignment](#flatten-crews-to-one-provider-model-assignment)
**Recorded:** 2026-07-11 · [ORB-00058] · legacy_id: `agent-families/[Replace `[agent.<role>]` tables with named `[crews.*]` registry](#replace-agentrole-tables-with-named-crews-registry)`

**Context.** Workspace config previously selected planner, implementer, and reviewer models with three top-level `[agent.<role>]` tables, while task execution had no durable way to request a different lineup. Layering a new registry beside the old role tables would have forced Orbit to validate and explain two schemas for the same decision.

**Decision.** Replace the role-keyed config shape wholesale with named `[crews.<name>]` entries and `[workflow].default_crew`. A task may store `crew`, and a run may override it with CLI/tool input; precedence is CLI override, then task field, then workspace default.

**Consequences.**
- "Crew" was chosen over "profile" because profiles sound user-scoped, and over "pair" because the lineup contains planner, implementer, and reviewer.
- Run records persist the resolved crew plus the three role model strings so audit trails survive later config edits.
- The v2 `agent_loop` dispatch path reads role models from the crew registry (`crates/orbit-core/src/runtime/engine/environment_host.rs`). Scoreboard and friction projections use family identity after [Collapse agent identity to family and move model strings to configuration](#collapse-agent-identity-to-family-and-move-model-strings-to-configuration); exact model strings remain visible through resolved crew/run configuration.
- Deferred: duel-plan participant configuration, per-role task overrides, and planner-vs-executor workflow split.
- Cost: old workspaces with only `[agent.planner]`, `[agent.implementer]`, and `[agent.reviewer]` must migrate before config load succeeds.

## Scope duel-plan candidate and model overrides to `[duel]`

**Recorded:** 2026-05-17 05:48:49.830825Z · [ORB-00072]
**Superseded by:** [Remove the planning duel and retain compatibility-only residue](../activity-job/4_decisions.md#remove-the-planning-duel-and-retain-compatibility-only-residue).

### Context

Duel-plan previously walked the full `all_agent_families()` registry and used the same model-pair resolution chain as non-duel callers. That made local CLI availability load-bearing for every supported family and made reproducible planning-duel scoreboards depend on executor YAML state.

### Decision

Add a workspace `[duel]` section with `candidates` as a normalized subset of `all_agent_families()` and `[duel.models]` as flat orchestrator-only per-family overrides. Duel role selection reads those values through `DeterministicActionHost`; non-duel callers continue to use executor overrides and builtin model pairs.

### Consequences

- Duel permutations remain dynamic but require at least three distinct configured families.
- `[duel.models]` wins only for duel role-model lookup; helper models and non-duel model identity are unchanged.
- The crew registry remains separate from duel participant selection. Reusing `[crews.*]` for duels was rejected because duels need a family pool, not a fixed planner/implementer/reviewer lineup.
- Cost: duel-plan reproducibility now depends on a third configuration surface (`[duel]`) in addition to crew registry and executor overrides. Operators triaging a duel run must consult all three to explain a given family/model selection.

## Collapse agent identity to family and move model strings to configuration

**Recorded:** 2026-05-17 05:48:49.885727Z · [ORB-00080]
**Superseded in part by:** [Remove the planning duel and retain compatibility-only residue](../activity-job/4_decisions.md#remove-the-planning-duel-and-retain-compatibility-only-residue).

### Context

Planning-duel artifacts and scoreboards compared model strings even though model names drift across aliases, CLI shorthand, and self-reported tool payloads. A Gemini planner configured as `pro` could produce an artifact stamped `gemini-3.1-pro`; both values describe the same family but failed equality checks. Alias tables (`resolve_agent_model_pair*`, `matches_model_alias`, `canonical_model_for_agent`) treated the symptom and grew with every provider change.

### Decision

Family is identity, model is configuration, and slot is role. The supported CLI-family registry uses exactly `codex`, `claude`, `gemini`, or `grok`; model inference recognizes those families and their known model prefixes. Unrecognized model labels do not add an orchestrated CLI family. While planning duels existed, their assignments persisted `family`; `planner_a`, `planner_b`, and `arbiter` were slots used in artifact paths and signatures. The planning-duel surface was later removed. Exact model strings stay in crew config, CLI invocation translation, and resolved-crew run records; the retired `[duel.models]` setting is compatibility-only.

### Consequences

- Historical planning-duel artifacts used `planning-duel/{slot}.md` and signatures of `*authored by: {family} / {slot}*`; they remain inert in task bundles after the surface's removal.
- Runtime tool boundaries treat envelope identity as authoritative. Agent-supplied `model` fields are overwritten with the canonical family before persistence/comparison so self-report drift cannot affect validation.
- The historical agent-family scoreboard and friction projections used family keys (`by_family`) to answer "who actually ran?". The agent-family scoreboard is now retired; dashboard Cost reports managed invocation accounting by task ownership. Resolved-crew projections remain the source for "who was selected?" because they describe configured routing.
- The legacy resolver and alias-canonicalization surfaces are deleted from production code. `infer_agent_family_from_model` remains for legacy attribution labels and model hints in web projections, scoreboards, friction metrics, workflow commit attribution, and crew resolution.
- ORB-00079 and ORB-00071 are superseded by this structural identity change.
- Cost: model granularity is lost from identity comparisons. Two different Gemini model versions (e.g. `pro` vs `flash`) collapse to the same `gemini` identity in family-level scoreboards; distinguishing them requires drilling into resolved-crew run records or invocation records.

## Favor claude (opus) for planner role on planning duels and design-shaped plans

**Recorded:** 2026-05-18 · cites AO-002 · (acceptance pending a related task — see [CONVENTIONS.md §4](../CONVENTIONS.md#4-decisions))
**Superseded by:** [Remove the planning duel and retain compatibility-only residue](../activity-job/4_decisions.md#remove-the-planning-duel-and-retain-compatibility-only-residue) and [Retire crew role slots and role-based model resolution](#retire-crew-role-slots-and-role-based-model-resolution).

**Context.** AO-002 ("Instruction surface shapes plan output, not tool selection") closed on 2026-05-18 after four experiments spanning four Gemini-as-planner implementation/audit duels and one 4-model cross-read on an identical UX-design task. Three observations recurred across the thread:

- Gemini ranked last on plan depth on every task shape tested (implementation, audit, refactor, UX-taste), losing every duel it played as planner. Arbiter rationales consistently cited graph-discovery gaps, hallucinated symbols, generic findings, and thin ADR content.
- Claude won every duel it entered as planner in the window, including the UX-redesign duel (ORB-00154), where claude's metric-major layout call was the differentiating taste signal. Codex placed in the middle — thorough plans without bold design calls, ranked above grok and gemini but below claude on plan depth in the 4-way UX comparison.
- Instruction-surface levers (memory file or per-run prompt) shifted Gemini's output structure (verification commands, severity-tagged findings, section format) but not its tool selection. Three rounds of prompt strengthening did not change the duel outcome.

AO-002 scope: planning-duel plan quality on the Orbit codebase, single window in May 2026, ad-hoc task selection, model versions not held constant (gemini-2.5-pro on two runs, gemini-3.1-pro-preview on three). The thread is explicitly framed as decision-grade-for-us, not an objective ranking.

**Decision.** Until new evidence warrants otherwise, default the planner role on planning duels and design-shaped plans to **claude** (currently the `opus` crew/model alias in the workspace defaults). This applies to both implementation-shaped planning and UX / design-shaped planning. The choice is provisional and bound to AO-002's evidence window; AO-002's open questions (post-rubric run on `gemini-3.1-pro-preview` against an implementation task, plan-depth response to a volume-rubric clause, new model-family releases) are the natural triggers for revisiting.

**Consequences.**

- Crew defaults that select a planner family should favor `claude` when no per-task override is set. `[duel.candidates]` continues to include all four families so duels remain genuine plan-vs-plan comparisons; this ADR governs single-planner selection and tie-breaking guidance, not duel participation.
- Arbiter selection is unchanged. AO-002 finding D observed that Gemini-as-arbiter performed adequately even where Gemini-as-planner did not; reading completed work is a different cognitive task than producing it.
- Implementer selection is unchanged. AO-002's scope is planning-duel plan quality only; implementer rankings live in a separate observation thread when there's data.
- Re-evaluation triggers: (1) a new Gemini-family release with a stable model alias; (2) the missing AO-002 experimental cell (post-rubric Gemini run on `gemini-3.1-pro-preview` against an implementation-shaped task) producing a counter-finding; (3) a non-Orbit codebase producing a different ranking; (4) a same-task within-model-version repeat that flips the outcome. Any of these reopens AO-002 or spawns a follow-up observation that this ADR must be reconciled against.
- Cost: surrendering planning diversity. Defaulting to one family forfeits the safety net of cross-family disagreement, concentrates dependency on a single provider, and risks anchoring on claude's distinctive design patterns (e.g. the metric-major preference observed in ORB-00154) as if they were universally correct. The duel mechanism partially mitigates this when explicitly invoked: a duel still gathers multiple plans before selecting one.

## Default Claude to opus/sonnet CLI aliases; centralize model defaults in orbit-common::model_defaults

**Recorded:** 2026-08-01 19:17:27.707459Z · [ORB-10051], [ORB-10479]
**Superseded in part by:** [Retire crew role slots and role-based model resolution](#retire-crew-role-slots-and-role-based-model-resolution).

**Context.** Default model names were hardcoded as version-pinned string literals scattered across ~7 production sites, and the pins had drifted out of sync: the default Claude model appeared as `claude-opus-4-7` (`agent_detect`, seeded crews, `claude.yaml` strong), `claude-sonnet-4-6` (`claude.yaml` weak), and `claude-sonnet-4-5` (`exec_ctx::DEFAULT_MODEL_FOR_SESSION`, `agent_loop_driver::DEFAULT_ANTHROPIC_MODEL`) depending on the code path. The Claude CLI accepts the unversioned `opus`/`sonnet` aliases, which never drift.

**Decision.** Introduce `orbit-common::model_defaults` as the single source of truth for production default model names; every production default now references a constant there (`agent_detect::default_model_for` delegates to `default_model_for_provider`; seeded crews and the dashboard ADR/friction tool models reference the constants). The default Claude CLI model becomes the unversioned `opus` (strong) / `sonnet` (weak) aliases, applied to `assets/executors/claude.yaml` and the Rust crew seeds. The former planner/reviewer/implementer role mapping was retired with role-based resolution; current crews each name one provider/model assignment. codex/gemini/grok keep their existing values (no unversioned aliases invented for CLIs that may not accept them). The Anthropic HTTP session/loop defaults were retired with the agent backends; CLI defaults remain in this module. Tests keep referencing model strings via frozen `orbit-common::test_fixtures` constants rather than being deleted.

**Consequences.**
- One edit updates the Rust production defaults, so the opus-4-7 / sonnet-4-6 / sonnet-4-5 drift cannot recur across Rust call sites. Executor/config assets still carry literal aliases.
- Fresh workspaces seed the Claude `opus`/`sonnet` crews; existing workspaces are unchanged until `orbit init --refresh-defaults` (config.toml is never overwritten; executor definitions re-seed only on refresh).
- Asset ↔ const seam: YAML/TOML assets cannot reference a Rust const, so `claude.yaml` uses the alias directly while `model_defaults` stays authoritative for Rust paths; an executor-asset guard test pins the `claude.yaml` pair to `{CLAUDE_DEFAULT_STRONG, CLAUDE_DEFAULT_WEAK}`.
- Family-level scoreboards normalize model labels to agent family, so historical model strings still contribute to their family's counts. Invocation records retain the recorded model string for model-level inspection; the former family-equality fallback discussion is superseded by the normalization path.
- Cost: default model names now live in two layers (Rust `model_defaults` const for code paths, literal alias duplicated into the executor/config assets); a future model bump must touch both the const and the YAML asset, and the asset↔const guard test is what keeps them honest.

## Flatten crews to one provider-model assignment

**Recorded:** 2026-07-11 19:53:22.638085Z · [ORB-10130]
**Superseded in part by:** [Retire crew role slots and role-based model resolution](#retire-crew-role-slots-and-role-based-model-resolution).
**Supersedes:** [Replace \[agent.<role>\] tables with named \[crews.*\] registry](#replace-agentrole-tables-with-named-crews-registry)
**Paths:** `crates/orbit-types/src/identity/agent_pair.rs`, `crates/orbit-config/src/**`, `crates/orbit-core/src/runtime/**`, `crates/orbit-store/src/**`, `crates/orbit-web/src/**`, `docs/CONFIG.md`

### Context
Named crews currently carry separate planner, implementer, and reviewer assignments, but production crews are homogeneous and only the implementer is on the primary ship path. Role labels still matter for prompts and telemetry, while model selection through three independent slots adds configuration and persistence complexity without selecting distinct behavior.

### Decision
A crew is one provider-model-backend assignment. Every activity role resolves to that assignment; role labels remain descriptive, duel participant selection stays independent, and legacy three-role config is accepted by choosing implementer while warning when the discarded roles diverge.

### Consequences
- Per-task and default crew selection now directly choose one provider-model binding.
- Run records and projections expose one crew model; legacy SQLite role columns remain nullable for compatibility.
- Existing homogeneous legacy crew configuration continues to load without behavior changes.
- Cost: Deliberately heterogeneous legacy crews collapse to their implementer assignment and require a warning-guided config rewrite; cross-provider review must use duel machinery or a future explicit mechanism.

## Freeze Agent Detection at Init Seeding

**Recorded:** 2026-05-30 20:17:29.805438Z · [ORB-00347]
**Superseded in part by:** [Remove the planning duel and retain compatibility-only residue](../activity-job/4_decisions.md#remove-the-planning-duel-and-retain-compatibility-only-residue) (the duel-candidate-set portion).
**Paths:** `crates/orbit-config/src/**`, `crates/orbit-core/src/command/init.rs`, `crates/orbit-cli/src/command/init.rs`, `crates/orbit-config/assets/default-config.toml`

### Context
`orbit init` needs a config that reflects installed agent surfaces, but live detection reads ambient PATH and API-key environment. Re-running detection during `RuntimeConfig::load_layered` would make crew and duel resolution vary between invocations without a config diff.

### Decision
Agent availability is detected once during init using `DetectedAgents`, rendered into `config.toml`, and then treated as static configuration. Runtime config loading continues to use file contents and built-in fallbacks only; it never probes PATH or environment.

### Consequences
- Fresh configs pick a sensible `default_crew` and duel candidate set for the host that created them.
- Runtime behavior is deterministic for a given config file, including hot config loads.
- Cost: A user who installs or removes agent CLIs after init must edit or regenerate config instead of getting automatic runtime drift.

## Pin the built-in Fable crew to Fable 5.2 and seed it in the xhard pool

**Recorded:** 2026-11-10 · [ORB-23821]

**Context.** The built-in `fable` crew used the Claude CLI's `fable` alias, on the reasoning of [Default Claude to opus/sonnet CLI aliases](#default-claude-to-opussonnet-cli-aliases-centralize-model-defaults-in-orbit-commonmodel_defaults) that an alias never drifts. Fable 5.2 was released on 2026-11-09. Claude CLI 2.1.318 and 2.1.319 still resolve `fable` to `claude-fable-5-1`; they serve `claude-fable-5-2` only when it is named, after an `unrecognized_model` notice on stderr. The `orbit init` seed also gave the xhard pool to `opus` (`["opus", "astra"]`, or `["opus"]` on a Claude-only host), the same crew that carries the hard pool.

**Decision.** `CLAUDE_FABLE_MODEL` is the pinned id `claude-fable-5-2`. `opus`, `sonnet` and `haiku` stay on their aliases. The seeded xhard pool names `fable` where it named `opus`; opus keeps the hard pool, the default-crew role and its purpose pools. The price table gains a `claude-fable-5-2` row from the published rates.

**Consequences.**
- A config with no `[crews]` table, and every newly seeded one, runs the `fable` crew on Fable 5.2 whatever the installed CLI's alias says.
- A pin does not follow later Fable releases: the next one needs an edit to the constant and a price row, as the Codex, Grok and Muse crews already do.
- Existing configs are not rewritten. An operator who wants the change sets `crews.fable.model` and `workflow.xhard_complexity_crews` by hand.
- A seeded xhard pool now costs Fable's rates ($8 / $40 per MTok) where it cost Opus's.

## Retire crew role slots and role-based model resolution

**Recorded:** 2026-08-09 06:33:12.872319Z · [ORB-10620], [ORB-10621], [ORB-10622]
**Paths:** `crates/orbit-types/src/identity/agent_pair.rs`, `crates/orbit-types/src/workflow/activity_job/activity_v2.rs`, `crates/orbit-types/src/workflow/activity_job/job_v2.rs`, `crates/orbit-config/src/**`, `crates/orbit-core/src/runtime/**`, `crates/orbit-engine/src/activity_job/**`, `crates/orbit-core/assets/activities/**`, `docs/CONFIG.md`

### Context

[Flatten crews to one provider-model assignment](#flatten-crews-to-one-provider-model-assignment) flattened a crew to one provider-model-backend assignment but kept two compatibility surfaces: legacy `planner`/`implementer`/`reviewer` sub-tables accepted at config load, and an `AgentRole` label carried on activities and job steps. Both are now inert. A legacy crew must supply all three sub-tables, and load keeps the implementer assignment while discarding the other two behind a warn-level log when they diverge; role-based resolution returns the run's single crew assignment for every role, so an activity declaring `role: reviewer` runs on the run's resolved crew. Three routing mechanisms are documented; only an explicit `crew` input actually selects a different model, and a declared role currently pre-empts it. The alternative was to keep the shims indefinitely, at the cost of a schema that advertises selection it does not perform.

This amends two clauses of [Flatten crews to one provider-model assignment](#flatten-crews-to-one-provider-model-assignment): that legacy three-role config is accepted by choosing implementer with a warning, and that role labels remain as descriptive resolution inputs. [Flatten crews to one provider-model assignment](#flatten-crews-to-one-provider-model-assignment)'s core decision — one assignment per crew — stands and is completed here.

### Decision

Crew configuration accepts flat `provider`/`model` only; the retired `backend` key is accepted only as inert `cli` or rejected at load. Legacy role sub-tables are rejected at load with rewrite guidance rather than collapsed. `AgentRole` and the role-to-assignment resolution path are removed from config, runtime, and asset schemas. Routing becomes: an activity or step with an explicit `crew` input dispatches on that crew, and one without dispatches on the run's resolved crew — replacing today's inline-baseline fallback, so no activity is left without a crew when its role is removed.

### Consequences

- Two routing mechanisms collapse to one, so an activity's crew is either named in its input or is the run's.
- A heterogeneous legacy crew now fails loudly at load instead of losing its planner and reviewer assignments behind a log line.
- System activities that need a model distinct from the run's crew must name a configured crew through an input, making that choice visible in config rather than in engine code.
- Cost: breaking config change. Any workspace carrying the three-role shape fails to load until rewritten, and shipped activity assets carrying `role:` must be reseeded in the same release.
- Cost: the planning-duel override carve-out described by the superseded crew decision was removed with the planning-duel path.

**Current routing clarification:** Activity inputs can select a named crew with `crew` or a configured pool with `crew_config_key`; without either, they inherit the run's resolved crew. See [automatic crew pools by complexity](../../config/06-crews.md#automatic-crew-pools-by-complexity).

## Task References

- [ORB-00042] — Onboard Grok (xAI) as a first-class supported agent family.
- [ORB-00043] — Add Grok to agent_from_model, all_agent_families, and provider_from_model.
- [ORB-00044] — Guard the dashboard diagnostics tab and stale knowledge panels in the aggregate view.
- [ORB-00045] — Add Grok executor YAML and CLI runner support for backend: cli.
- [ORB-00046] — Implement orbit mcp init/remove support for Grok Build (.grok/ config).
- [ORB-00049] — Add Grok commit identity and update releasing and CI processes.
- [ORB-00050] — Audit .grok/ for parity with the other family config directories and document onboarding.
- [ORB-00052] — Scaffold docs/design/agent-families/ per CONVENTIONS.md.
- [ORB-00058] — Introduce per-task crew override for agent model selection.
- [ORB-00071] — Clarify crew lineup vs actual role execution in legacy model migration (archived).
- [ORB-00072] — Make duel-plan agent pool and per-family model configurable via `[duel]`.
- [ORB-00079] — Canonicalize duel model aliases before artifact validation (archived).
- [ORB-00080] — Collapse agent identity to family; isolate model strings to invocation surface.
- [ORB-00154] — Redesign the Scoreboard tab UX, which fragmented agent metrics across six stacked tables.
- [ORB-00347] — Make default_crew and [duel].candidates dynamic from detected agents at orbit init.
- [ORB-10051] — De-hardcode model names: default Claude to opus/sonnet aliases and centralize model defaults.
- [ORB-10130] — Flatten each crew to one provider-model assignment.
- [ORB-10479] — Restore the 18 design-doc ADRs whose allocation survived but whose body was lost.
- [ORB-10620] — Reject legacy crew role sub-tables at config load.
- [ORB-10621] — Route system-activity crews through configuration instead of the task's crew.
- [ORB-10622] — Retire activity roles and role-based crew resolution.
- [ORB-23821] — Ship Fable 5.2 as a default crew and seed it in the xhard pool.

Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
