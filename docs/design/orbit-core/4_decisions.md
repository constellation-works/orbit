---
title: Orbit Core — Decisions
owner: claude
created_date: 2026-07-04
updated_date: 2026-12-23
status: Accepted
feature: orbit-core
doc_role: decisions
type: design
summary: Decision log for orbit-core crate-boundary decisions, starting with the ORB-10016 orbit-cmd extraction.
tags: [orbit-core, orbit-cmd, architecture, north-star]
paths: ["crates/orbit-core/**", "crates/orbit-cmd/**"]
related_features: [orbit-core]
related_artifacts: [ORB-10026, ORB-10545, ORB-12772, ORB-28457]
last_validated: 2026-12-14
---

# Orbit Core — Decisions

This document preserves the feature's non-obvious decisions and their reasoning.

---

<!-- contents: written by scripts/write-contents.py -->

**Contents**

- [Extract the CLI-facing command layer into orbit-cmd](#extract-the-cli-facing-command-layer-into-orbit-cmd)
- [North-star architecture bearing: operations as data behind an operation registry](#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry)
- [Pilot outcome — bearing 1, friction noun [ORB-10358]](#pilot-outcome--bearing-1-friction-noun-orb-10358)
- [Exact-id ADR restore repaired abandoned allocations](#exact-id-adr-restore-repaired-abandoned-allocations)
- [Published superseded ADR bodies as durable decision history](#published-superseded-adr-bodies-as-durable-decision-history)
- [Remove operation mode rather than keep an unused authorization layer](#remove-operation-mode-rather-than-keep-an-unused-authorization-layer)
- [Standing against STD-02@5 (R2, R6, R18, R39–R44)](#standing-against-std-025-r2-r6-r18-r39r44)
- [CLI boundary deviation under STD-02@8 §R7](#cli-boundary-deviation-under-std-028-r7)
- [Policy YAML decoder deviation under STD-02@8 §R47](#policy-yaml-decoder-deviation-under-std-028-r47)
- [Parameter-count deviation under STD-02@10 §R51](#parameter-count-deviation-under-std-0210-r51)
- [Post-restructure standing against STD-02](#post-restructure-standing-against-std-02)
- [Standing against STD-02@21 (R58–R61)](#standing-against-std-0221-r58r61)
- [Task References](#task-references)
- [Canon format-2 profile and documentation decline](#canon-format-2-profile-and-documentation-decline)

<!-- contents end -->

## Extract the CLI-facing command layer into orbit-cmd

**Recorded:** 2026-07-04 10:17:48.375334Z · [ORB-10016]

Split the CLI-facing command layer out of the orbit-core god-crate into a new internal crate orbit-cmd that depends on orbit-core (never the reverse). Moved groups (doctor, migrate, diagnostics, task templates, agent-rules, hook install, learning/review-thread PreToolUse hook, direct v2 activity runner) expose OrbitRuntime methods as *Commands extension traits. Runtime-entangled command groups (task, learning, docs, search, semantic, job, tool, audit, pipeline, init/seeding, workflow, skill, activity, policy, executor, backend-resolver, task-migration, review-thread-hook) remain in orbit-core because the runtime tool hosts / engine hosts / bootstrap invoke them. orbit-core root re-exports trimmed to the consumer-justified set. Long-form narrative in docs/design/orbit-core/4_decisions.md.

## North-star architecture bearing: operations as data behind an operation registry

**Recorded:** 2026-07-14 21:04:22.153730Z · [ORB-10026], [ORB-10200], [ORB-10358]

### Context
At the time, Orbit's four consumer surfaces — the CLI (`orbit-cli`), MCP (`orbit-mcp`), the web dashboard (`orbit-web`), and the in-runtime agent tool hosts — were four hand-wired adapter layers over the same underlying operations, so every new operation was plumbed by hand across surfaces. The same shape constrained refactors: inherent `impl OrbitRuntime` methods plus the orphan rule forced the ORB-10016 / [Extract the CLI-facing command layer into orbit-cmd](#extract-the-cli-facing-command-layer-into-orbit-cmd) orbit-cmd extraction to leave the runtime-entangled command groups behind in orbit-core as documented residuals. The docs-and-search pluginization proposal was also shelved. Repeated point refactors treated symptoms; the missing piece was a recorded long-term bearing that future refactors could steer by. Real alternatives existed: keep the status quo and continue paying per-surface wiring, or mandate a big-bang plugin/microkernel rewrite.

### Decision
Record five bearings as orbit's north star. This is an **incremental bearing, not a rewrite mandate**: no code changes are required by this ADR, and existing code is not wrong for predating it.

1. **Operations as data, not inherent methods.** Every orbit operation is eventually defined as a serializable request/response pair with a handler registered in an operation table. The four consumer surfaces become derived adapters over that registry instead of four hand-wired layers, and the recurring inherent-impl/orphan-rule constraint ([Extract the CLI-facing command layer into orbit-cmd](#extract-the-cli-facing-command-layer-into-orbit-cmd) residuals; the shelved docs+search pluginization) dissolves because handlers are registry entries, not inherent methods on `OrbitRuntime`.
2. **Knowledge/execution split.** Orbit is two products — a knowledge store (tasks, learnings, ADRs, docs) and an execution engine (activities, jobs, agent providers) — glued by one runtime. The native project-learning subsystem and dedicated ADR store in that original inventory were later retired: learning data no longer has a native lifecycle, and decision bodies now live in feature docs (see [the project-learning removal decision](../_archived/project-learnings/4_decisions.md#remove-the-native-project-learning-subsystem) and [Design Doc Conventions §4b](../CONVENTIONS.md#4b-why-ids-and-lifecycle-records-were-retired)). Bearing: two systems sharing only a kernel (IDs, errors, audit), mirroring the constellation's separation of its knowledge workspace from the execution worker.
3. **Events over side-effects.** The task-mutation → semantic-index coupling becomes a transactional SQLite outbox consumed by the indexer, replacing the lossy in-process `EmbedWorker` enqueue (best-effort batches, drops on queue-full, debug-level failure logging).
4. **One retrieval trait, two backends.** orbit-search (workspace-local) and sextant (constellation-wide) become deployment choices behind one retrieval interface, dissolving the two-stack question.
5. **Crates follow build boundaries, not taxonomy.** Crate splits are justified by compile-graph and dependency-direction needs, not by conceptual category. Explicitly kept as-is under this bearing: the YAML+SQLite layered store in orbit-store, and the stability-tier markers (ARCHITECTURE.md §Stability tiers).

**Adoption model.** Incremental and opportunistic: when a new surface is added or an existing command group is touched for other reasons, move that slice to request/response + registry then. Future decisions should cite this bearing when steering by it, or supersede it if the bearing itself changes.

**Amended for bearing 1:** [Migrate the remaining nouns on a plan, not on contact](../operations-as-data/4_decisions.md#migrate-the-remaining-nouns-on-a-plan-not-on-contact) replaces the opportunistic adoption model with a planned noun-by-noun migration for operations as data only. Bearings 2–5 are unaffected.

**Alternatives rejected.** (a) *Status quo as the implicit bearing*: keeps charging up to 4× adapter wiring per operation and guarantees the next boundary refactor hits the same inherent-impl/orphan-rule wall with no recorded direction — the cost that motivated this ADR. (b) *Big-bang registry rewrite*: months of churn across every surface with no incremental payoff and high regression risk in a codebase that ships continuously; rejected in favor of the touch-it-move-it model.

### Consequences
- Future architecture ADRs have a fixed point to cite or supersede; "which direction were we going?" is answerable from the store.
- Slices touched after this ADR should trend toward request/response + registry; reviewers can ask "why not the registry shape?" when a new hand-wired adapter appears.
- The knowledge/execution split (bearing 2) gives crate and module moves a destination: kernel-shared code is IDs/errors/audit only.
- The transition is unbounded by design, so registry-shaped and inherent-method slices will coexist indefinitely; the registry idiom is the tie-breaker, not a deadline.
- No single code anchor; convention enforced via review.
- Cost: two coexisting idioms during the (unbounded) incremental transition — readers must recognize both the registry shape and the legacy inherent-method shape — and request/response indirection adds per-operation boilerplate (a request type, a response type, a registration) compared to calling an inherent method directly.

## Pilot outcome — bearing 1, friction noun [ORB-10358]

**Status of bearing 1:** piloted and proven on one noun. Not yet applied to the
other three hand-copied nouns; that is the ratchet below, not a backlog item.

**What shipped.** The seven friction verbs present at the time of the pilot
(`add`, `list`, `show`, `stats`, `tags`, `update`, `resolve`) were declared
exactly once as an `OperationSpec` in
`orbit_common::governance::friction::operations`. The registry now also
declares the later-added `rehome` verb, so all eight verbs use that spec table.
All four surfaces are derived adapters
over that table: `orbit-tools` builds each `ToolSchema` and MCP exposure policy
from the spec (seven hand-written `Tool` impls deleted), `orbit-cli` builds the
clap subcommand tree and the tool input from the spec (seven `Args` structs and
seven `Execute` impls deleted), `orbit-web` takes its tool names and
parameter names from the registry, and `orbit-core` holds the handler half of
the table keyed on `FrictionVerb`. `OrbitBuiltinAction`'s then-seven `Friction*`
variants collapsed to one `Friction(FrictionVerb)` action, which now covers all
eight verbs.

**Contract stability was proven, not asserted.** `crates/orbit-cli/tests/snapshots/mcp_tools_list.json`
is byte-unchanged, and `orbit friction [<verb>] --help` was captured from the
pre-migration binary and frozen as fixtures under
`crates/orbit-cli/tests/help_goldens/friction/`; the derived CLI reproduces
all eight help pages byte-for-byte.

**The layering correction to the bearing.** Bearing 1 as written implies one
table holding both the operation definition and its handler. That is not
achievable while handlers need `&OrbitRuntime`, which lives well above the leaf
crate every surface can read. The working shape is a **split table joined by a
typed verb enum**: the spec table is `&'static [OperationSpec<V>]` in
`orbit-common`, the handler table is one exhaustive `match` on `V` in
`orbit-core`, and the compiler rejects a verb that has a spec but no handler.
Future noun migrations should adopt that shape rather than trying to co-locate
handlers with specs.

**What did not become data, deliberately.** Response rendering stayed per-noun
(the CLI's friction table/record printers know friction field names), and
dashboard route shapes stayed hand-written — a REST path is an HTTP design
choice, not a property of the verb. The registry declares *which* rendering a
verb wants; the renderer itself is presentation.

**Touch-it-move-it ratchet.** The next feature that touches any hand-copied noun
migrates that noun to the registry as part of that work. "Touches" means adding
or removing a verb, changing a verb's parameters, or changing how any surface
wires that noun — not an unrelated edit inside an existing handler. A reviewer
seeing a new hand-wired adapter for a noun that could have been migrated should
ask for the migration or an explicit reason in the PR. Migration cookbook, with
the friction diff as the worked example: `docs/design/operations-as-data/`.

**Costs the pilot actually surfaced.**
- The registry is a wall of literal strings, and every one of them is shipped
  contract. This trades scattered-but-local duplication for centralized
  contract, which is the point, but it makes the registry file a high-blast-radius
  edit.
- Two descriptions per parameter where MCP and CLI wording legitimately differ
  (`show`'s id is `friction ID` over MCP and `Friction record id, e.g.
  F2026-05-001` on the CLI). The spec models this rather than forcing them to
  converge, because converging them would have been a wire change.
- `clap::Arg::value_name` takes only `&'static str`, so building a clap surface
  from runtime data requires interning. The adapter leaks a bounded number of
  short strings for the process lifetime.
- Derived clap `--help` output is only byte-stable because the adapter
  reproduces `#[derive(Args)]`'s conventions exactly (arg id, SCREAMING_SNAKE
  value name, declaration-order display). Any future noun migration must freeze
  its pre-migration help output as fixtures before starting, as this one did.

These two entries preserve the former native ADR subsystem's design and rationale. Its store, CLI/tool surface, and publication path were later retired; see [Design Doc Conventions §4b](../CONVENTIONS.md#4b-why-ids-and-lifecycle-records-were-retired).

## Exact-id ADR restore repaired abandoned allocations

**Recorded:** 2026-08-01 19:25:22.376783Z · [ORB-10479], [ORB-10538]

### Context

[ORB-10538] shipped `orbit.adr.restore`, the exact-id repair for an ADR whose allocation survived but whose body did not. Applying it to the 18 records in [ORB-10479] exposed two gaps between that contract and the population it was built for.

First, the tool was registered with `register_inactive` and a comment stating it stayed "available to `orbit tool run`". It did not: `orbit tool run` dispatches through `execute_tool_command_dispatch_*`, which gates on `ensure_tool_agent_facing`, and that rejects every inactive tool. With no CLI subcommand either, the tool had no reachable caller at all.

Second, `restore_allocated_adr` resolved the allocation through `adr_allocation`, whose SQL excludes `status = 'abandoned'` rows. But [ORB-10501]'s `abandon_orphaned` marks an allocation abandoned precisely when its pinned worktree is reaped — the dominant cause of the body loss in [F2026-07-163]. Four of the 18 ("Rank matched learnings by task-anchored decay-weighted upvotes" (since removed with the learning subsystem), [Default Claude to opus/sonnet CLI aliases; centralize model defaults in orbit-common::model_defaults](../agent-families/4_decisions.md#default-claude-to-opussonnet-cli-aliases-centralize-model-defaults-in-orbit-commonmodel_defaults), [PR handoff recovery follows job checkpoints and exact remote leases](../activity-job/4_decisions.md#pr-handoff-recovery-follows-job-checkpoints-and-exact-remote-leases), [Provider launchers resolve at the shared CLI spawn boundary](../activity-job/4_decisions.md#provider-launchers-resolve-at-the-shared-cli-spawn-boundary)) were in that state and were unrepairable by the tool built to repair them.

The alternatives for the second gap were to leave abandoned rows unrepairable and re-allocate fresh IDs for them (rejected by [ORB-10458]: the retired lookup had no ID-to-legacy fallback at citation sites, so every inline reference would stay broken), or to hand-edit `.orbit/`, which the repo agent guide forbids.

### Decision

Exact-id ADR restore was an operator surface reached through `orbit adr restore`, and it repaired abandoned allocations as well as live ones.

1. `orbit adr restore` was a CLI subcommand that called `runtime.run_tool`, bypassing `ensure_tool_agent_facing` while preserving every guard the tool enforced. This was the same bypass `orbit adr list` used for the same reason ([ORB-00289]); registering a tool inactive was a statement about the *agent* surface, and any inactive tool operators still needed had to have a CLI subcommand to be reachable.
2. `restore_allocated_adr` resolved its allocation through `adr_allocation_for_restore`, which included `abandoned` rows. This was sound because an abandoned row still owned its ID permanently — `max_sequence` counted abandoned rows, so the ID was never reissued and a restore into one could not collide with a different record. Ordinary reads used `adr_allocation` and hid abandoned rows.
3. A successful restore moved the allocation's `status` to `merged` inside the compare-and-set because the repair had just written a readable body into the current worktree. The then-current `WHERE` clause pinned the full pre-restore snapshot, so a concurrent change to any field — `status` included — lost the race.

### Consequences

- The 18 [ORB-10479] narratives were restorable at their existing IDs, with no ID reallocated and no inline citation broken.
- Reviving the allocation kept the invariant that a locally readable ADR had a live allocation row, so a later `resolve_adr_artifact` from another checkout reported `remote_artifact_unavailable` rather than `not_found`.
- The inactive-plus-CLI-subcommand pairing was the established shape for operator-only tools; adding one without the subcommand shipped an unreachable surface, which is what happened here.
- Cost: `restore_body_path_if_unchanged` now writes `status` as well as location, so it is no longer a pure relocation primitive. Any future caller that wants to move an allocation's body path *without* asserting the record is merged needs a separate function rather than reusing this one — the ADR-only `kind` guard is what keeps that blast radius small today.
- Cost: restore was reachable only from a local CLI. Agent sessions and the MCP surface could not repair a lost body, so the repair depended on an operator noticing the loss; [F2026-07-163] is now resolved.

## Published superseded ADR bodies as durable decision history

**Recorded:** 2026-08-01 20:52:31.864062Z · [ORB-10545]

### Context
At the time, superseded ADRs retained the rejected alternatives and constraints that explained current architecture. Ignoring their bundles made clean clones incomplete and created a recovery deadlock: exact-id restore refused a readable federated copy while guarded worktree GC correctly refused to delete its only copy.

### Decision
Under that model, superseded ADR bundles were published decision history and travelled with the repository at their original IDs and supersession metadata. Proposed drafts remained unpublished and ignored. The operator reconciliation command copied a complete byte-identical bundle from an explicitly named registered worktree into the current registered checkout without changing allocation ownership or lifecycle state; it validated source and destination identity, metadata and body completeness, destination absence or byte equivalence, and the allocation snapshot before the atomic publication rename.

### Consequences
- Under that model, clean clones retained accepted, superseded, and deleted decision history, including rejected alternatives.
- Rejected alternative: keep superseded bodies local-only and rely on design-doc summaries. This loses the authoritative body and recreates the guarded-GC deadlock.
- Rejected alternative: permit manual file copies or make exact-id restore overwrite a readable federated record. This bypasses validation or fabricates fresh metadata instead of preserving the published bundle.
- Cost: repository history and checkout size grew with every superseded ADR, and reconciliation added locking and validation complexity to the operator CLI.

## Remove operation mode rather than keep an unused authorization layer

**Recorded:** 2026-09-21 · [ORB-12769], [ORB-12770], [ORB-12771], [ORB-12772]

### Context
Operation mode [ORB-11332] shipped presets (`supervised`/`autonomous`),
durable scoped grants with prepare/promote/complete rights, grant-bound
drains with atomic child rechecks, evidence-driven promotion, and aggregate
recovery budgets. None of it was used: the box store held no grant, no drain
ran grant-bound, and managed completion never ran outside the tests written
for it. What it did do was sit in the admission path of every child job run,
the handoff acceptance path, and the task-commit journal, and carry a second
vocabulary of authority beside the one Orbit actually uses (an operator
approving a handoff).

### Decision
Remove it in four layers at the owner's request on 2026-09-21: the dashboard
panel and `/api/operation/*` [ORB-12769], the `orbit operation` CLI group and
MCP tools [ORB-12770], the Core application module and Common governance
module [ORB-12771], and finally the persisted surface — the preset-managed
`operation.*` config keys, the `operation_grants` and `operation_recovery`
tables, and the feature's design folder [ORB-12772]. The `[operation]` table
name stays for the review keys that were always independent of the preset;
the removed keys are warned about by name and ignored at config load so an
existing `config.toml` keeps working. A `done` ship contract, which only a
grant could authorize, now fails closed at handoff rather than being silently
downgraded to review.

### Consequences
- The child-admission transaction has one guard again (the admissions stop
  flag) instead of two, and handoff acceptance has one authority source.
- Rejected alternative: keep the feature dormant behind the default
  `supervised` preset. It costs nothing at runtime but keeps a second
  authorization model in the two most security-relevant transactions in the
  store, where a future reader must understand both to change either.
- Rejected alternative: keep the config keys as no-ops. The keys describe
  scheduling and completion behaviour that no longer exists; leaving them
  settable would state authority Orbit cannot honour.
- Cost: reinstating unattended operation means designing authority again from
  scratch — the grant shape, the atomic rechecks, and the recovery ledger are
  gone from the tree, recoverable only from history. The removal migration is
  breaking: an older binary reads `operation_grants` at handoff commit.

## Standing against STD-02@5 (R2, R6, R18, R39–R44)

**Recorded:** 2026-11-24 · [ORB-27886]
**Superseded by:** [Post-restructure standing against STD-02](#post-restructure-standing-against-std-02) ([ORB-28457]) — `STD-02@5 §R42` resolved; `§R2`, `§R6`, `§R18`, `§R39`, `§R40`, `§R41`, `§R43` and `§R44` restated after the restructure.

### Context

STD-02@5 adds R39–R44 and extends R1, R2, R6, R7 and R18. Its Adopting v5
clause lets an existing adopter re-pin by recording where it stands against
the v5 rules as deviations in its design docs until it restructures, with no
restructure required to re-pin. STD-02@5's own Deviations section notes Orbit
had been measured only at crate level from `ARCHITECTURE.md`, not inside its
crates against R39 or at all against R41–R44. This entry records the measured
standing below, verified at base `77a211d1d429` (spawned from the STD-02@5
sync [ORB-27881]).

### Standing — met at crate level

- STD-02@5 §R1, §R7: met at crate level. The layer order is declared in
  `ARCHITECTURE.md`, and `orbit-store` depends only on the foundation crates
  (`crates/orbit-store/Cargo.toml` `[dependencies]`: `orbit-common`,
  `orbit-types`, plus third-party crates).
- STD-02@5 §R2: met at crate level (domain, application, composition and
  surfaces are separate crates). The in-crate residuals below are the
  deviation, not the crate shape.

### Deviations — deferred until restructure

- STD-02@5 §R2 (inside `orbit-cmd`): the composition unit holds command logic
  beyond construction. `crates/orbit-cmd/src/doctor/` (e.g. `commands.rs`,
  397 lines), `crates/orbit-cmd/src/hosts/` (e.g. `route.rs` with
  `route_task_id`, `resolve_host_workspace`, `host_ssh_target`),
  `crates/orbit-cmd/src/update/` (14 files: admission, channel, converge,
  flow, staging, reporting), `crates/orbit-cmd/src/browser_kit/` (e.g.
  `install.rs`, `libraries.rs` at 591 lines) and
  `crates/orbit-cmd/src/workspace_removal.rs` (382 lines) sequence domain and
  persistence calls instead of only constructing operations. Rationale: these
  are the ORB-10016 extraction residuals plus later command groups grown the
  same way. Their registry migration belongs to the planned, one-noun-at-a-time
  sequence in [Migrate the remaining nouns on a plan, not on
  contact](../operations-as-data/4_decisions.md#migrate-the-remaining-nouns-on-a-plan-not-on-contact);
  touching one of these areas for unrelated work does not itself trigger a
  migration.
- STD-02@5 §R6 and §R39: the machine check covers the 11-module chain only.
  `docs/architecture/orbit-core.md:17` declares the order `contracts < task <
  job < automation < review < distributed < pull_drain < admission <
  workspace_auto < backlog_forecast < sweep_filing`, enforced by
  `scripts/architecture/check-dependency-direction.sh` (`app_modules` at line 312). But
  `crates/orbit-core/src/application/mod.rs` declares 44 production sibling
  modules (46 `mod` lines minus the `#[cfg(test)]` `test_support` and `tests`
  modules), and `pub mod automation;` sits after the test modules at line 87,
  outside declaration order. Cargo enforces acyclic crate edges, but there is
  no general in-crate cycle check and no declared order across the ~33
  modules outside the 11-module chain.
- STD-02@5 §R18: size signals for several responsibilities under one name.
  91 `*.rs` files under `crates/` (outside `*/tests/*`) exceed 800 lines —
  36 in `orbit-core`, 33 of them under `src/application/` (e.g.
  `application/notice/post.rs` at 1006 lines,
  `application/job/crew_pools/candidates.rs` at 976 lines). `impl
  OrbitRuntime` blocks appear in 324 files under `crates/orbit-core/src`
  (311 under `src/application/`), and `application/mod.rs` holds the 44
  ungrouped sibling modules above (its doc comment groups them in prose only).
  Rationale: checked, not split — splitting along responsibilities belongs to
  the planned noun-by-noun registry migration, which dissolves the
  inherent-impl spread rather than scattering it across more files first.
- STD-02@5 §R40: the persistence crate holds domain rules.
  `crates/orbit-store/src/contracts/` (29 entries) owns classification and
  validation shapes — `incident/classify.rs` (127 lines), `friction.rs`,
  `compat.rs`, `task/query.rs` (379 lines), `task/registry.rs` — and
  `crates/orbit-store/src/contracts/traits/task.rs` exposes operation-named
  trait methods (`record_task_decision_snapshots`,
  `resolve_execution_claims`, `admit_owner_wave`, `mutate_execution_claim`,
  `verify_worker_claim`). The crate edge itself holds: `orbit-store` imports
  record and contract types only, never an application unit.
- STD-02@5 §R41 and §R42: operations are not yet load/decide/effect/commit
  shaped, and ports are not yet per-feature. `OrbitRuntime` inherent methods
  mix loading, deciding, effects and commits (e.g.
  `crates/orbit-core/src/application/job/pilot_submit.rs:194` `impl
  OrbitRuntime`); decision logic is not isolated as pure functions, so it is
  not testable without filesystem, database or network. Multi-feature shapes
  collect in `crates/orbit-store/src/contracts/` (29 entries across incident,
  task, params, traits) and
  `crates/orbit-core/src/application/contracts/` (18 files: `claimed_leaf.rs`,
  `crew_draw.rs`, `pilot.rs`, `jobs.rs`, …). Rationale: the split-table shape
  proven by the friction pilot (spec table in `orbit-common`, handler match in
  `orbit-core`) is the destination; the remaining nouns migrate on the plan
  from [Migrate the remaining nouns on a plan, not on
  contact](../operations-as-data/4_decisions.md#migrate-the-remaining-nouns-on-a-plan-not-on-contact).
- STD-02@5 §R43: units do not each state what they own. The per-crate "What
  it owns" sections in `docs/architecture/orbit-*.md` have no per-module
  ownership/import sentence matching the module doc comments, and five modules
  outside the foundation layer use catch-all names:
  `crates/orbit-core/src/application/task/helpers.rs`,
  `crates/orbit-web/src/api/helpers.rs`,
  `crates/orbit-agent/src/providers/common.rs`,
  `crates/orbit-cli/src/command/mcp/setup/providers/common.rs`,
  `crates/orbit-tools/src/builtin/github/common.rs` (R43 permits a shared
  home only in the foundation's contract-types unit). Rationale: renaming and
  per-module sentences are written when each unit is touched for the registry
  migration, so the sentences describe the unit's destination ownership, not
  its pre-migration contents.
- STD-02@5 §R44: legacy and upgrade code is not quarantined in one unit.
  Superseded-format readers and migrations span
  `crates/orbit-config/src/operation/legacy.rs`,
  `crates/orbit-common/src/fs/generation/admission/legacy.rs`,
  `crates/orbit-cmd/src/migrate.rs`,
  `crates/orbit-core/src/migrate/tool_name/`,
  `crates/orbit-core/src/migrate/task_bundle.rs` and
  `crates/orbit-core/src/app/plugin/lifecycle/migrate.rs`.
  Rationale: each quarantines against the live path it upgrades (the live
  path reads and writes the current shape only); consolidating them into one
  unit is deferred to a restructure that can move each reader with its format
  owner.

### Consequences

- This change restructures nothing, per the Adopting v5 clause; the recorded
  remediation for R2, R41 and R42 follows the accepted noun-by-noun migration
  plan linked above.
- The listed areas remain as-is until their noun is reached in the accepted
  planned migration; unrelated changes do not trigger a migration. When a
  planned migration reaches one, the registry shape is the target.
- Cost: registry-shaped and inherent-method slices coexist indefinitely, and
  readers must recognize both idioms until the migration reaches each noun.

## CLI boundary deviation under STD-02@8 §R7

**Recorded:** 2026-11-24 · [ORB-28199]
**Superseded by:** [Post-restructure standing against STD-02](#post-restructure-standing-against-std-02) ([ORB-28457]) — CLI authorization/audit, direct `std::env` reads and `OrbitRuntime` coupling resolved; the eight-dependency crate boundary restated against `STD-02@8 §R7`.

### Context

[STD-02@8 §R7](../../standards/STD-02-architecture-and-errors/rust/rules.md)
defines the v6 CLI boundary: the CLI crate holds argument declarations, the
mapping from arguments to one operation, rendering and `main`, and depends on
exactly one internal crate. Composition, adapters for external systems,
process spawning and every environment read MUST NOT live in the CLI crate.
Under [Adopting v6](../../standards/STD-02-architecture-and-errors/STD-02.md#applies-to),
the v6 form of R7 binds a new project and any restructuring of an existing
one.

### Deviation

The current [crates/orbit-cli/Cargo.toml](../../../crates/orbit-cli/Cargo.toml)
`[dependencies]` section (lines 24–31) has eight internal dependencies:
`orbit-cmd`, `orbit-common`,
`orbit-config`, `orbit-types`, `orbit-core`, `orbit-mcp`, `orbit-registry` and
`orbit-web`. MCP setup and workspace discovery also remain under
`crates/orbit-cli/src/command/mcp/setup/`.

Centralizing environment-variable names in `orbit_common::env_vars` did not
move their reads out of the CLI. `crates/orbit-cli/src/audit_middleware.rs`
still reads `HOSTNAME`, `ORBIT_TASK_ID`, `ORBIT_RUN_ID`, `ORBIT_ACTIVITY_ID`
and `ORBIT_STEP_INDEX`; `crates/orbit-cli/src/command/host_route/` still
reads `ORBIT_ROOT`, `ORBIT_AGENT_MODEL` and `ORBIT_AGENT_NAME`. Those callers
remain on the CLI side of the R7 boundary after ORB-28198 centralized their
names.

The earlier [Standing against STD-02@5](#standing-against-std-025-r2-r6-r18-r39r44)
entry is a versioned measurement of the v5 rules, based on the crate graph
and `ARCHITECTURE.md`. Its statement that R7 was met at crate level does not
measure the v6 form's explicit CLI boundary, composition, adapter, process or
environment-read requirements. It remains historical evidence for the v5
rules; it is not Orbit's current standing against STD-02@8 §R7.

### Decision

Record this departure under STD-02@8's [Deviations](../../standards/STD-02-architecture-and-errors/STD-02.md#deviations)
provision while the accepted gradual replacement proceeds. The accepted
[Architecture Restructure decisions](../architecture-restructure/4_decisions.md)
([PR #11153](https://github.com/constellation-works/orbit/pull/11153), commit
`f4bcad572d15b0e9c44d2aec267e7eadf5edcad9`) own that replacement. Its
[opaque Core surface](../architecture-restructure/4_decisions.md#surfaces-hold-an-opaque-core-and-call-one-exec)
and [single environment capture](../architecture-restructure/4_decisions.md#one-environment-declaration-and-one-capture)
carry the CLI boundary and remaining environment reads; its accepted sequence
owns the implementation work.

## Policy YAML decoder deviation under STD-02@8 §R47

**Recorded:** 2026-11-25 · [ORB-28227]
**Superseded by:** [Post-restructure standing against STD-02](#post-restructure-standing-against-std-02) ([ORB-28457]) — restated against `STD-02@8 §R47` after the restructure.

### Context

[STD-02@8 §R47](../../standards/STD-02-architecture-and-errors/STD-02.md)
states a subject stays whole: code for one subject must not be split across
units only to keep one of them free of I/O. A library unit may own the file
access its subject needs, confined to one module of that unit, and may import
the persistence unit — finding, reading and parsing one kind of input live
together.

The policy subject is currently split across two units. The file location and
reading live in the persistence crate
(`crates/orbit-store/src/driver/file/policy_def_store/mod.rs:82`
`get_policy_def`, delegating to the projection at line 116), while the schema
and document decoding live in the foundation crate as the single shared entry
point `orbit_common::protocol::yaml::parse_policy_resource`
(`crates/orbit-common/src/protocol/yaml.rs:47`). The store already depends on
Common (`crates/orbit-store/Cargo.toml` `[dependencies]`), so the decoder's
physical home in Common is reachable from the store without a new edge.

There are two production callers of the decoder: the store projection above
and bootstrap seeding at `crates/orbit-core/src/bootstrap/policy.rs:79`,
which repeats the resource-to-`PolicyDef` projection at line 93. The
pure-types extraction `9f5ac5d36` moved this subject-specific codec from
Common's former types tree to its protocol module; both callers can use the
existing Store edge instead, and the policy contract types can stay I/O-free.

### Deviation

The single decoder stays physically in Common for now, with its existing
signature and behavior preserved, rather than moving into the Store unit with
the file access it serves. A Common re-export from Store is not available as
the remedy: the dependency direction runs Store → Common, never the reverse,
so Common cannot re-export a Store-owned decoder.

This departure is recorded under STD-02@8's
[Deviations](../../standards/STD-02-architecture-and-errors/STD-02.md#deviations)
provision pending the approved gradual architecture work. The accepted
[Architecture Restructure decisions](../architecture-restructure/4_decisions.md)
own that replacement.

### Decision

Preserve `orbit_common::protocol::yaml::parse_policy_resource` with its
existing signature and behavior as the stable public Common entry point and
the single shared decoder. Keep both existing consumers (the store projection
and bootstrap seeding) on it. This task changes no public signatures, code,
or vendored standards.

### Reconsideration

Revisit the decoder's physical home during the approved restructure, once a
compatibly agreed crate layout or migration exists that can relocate it into
the Store unit (with the Store edge serving both callers) without breaking
the stable entry point. Until then the deviation stands and unrelated changes
do not trigger a relocation.

## Parameter-count deviation under STD-02@10 §R51

**Recorded:** 2026-11-26 · [ORB-28956]
**Superseded by:** [Post-restructure standing against STD-02](#post-restructure-standing-against-std-02) ([ORB-28457]) — resolved across all ten crates (`ef75ab2594`, [ORB-28981]); baseline is 0 and `canon.toml` entry removed.

### Context

[STD-02@10 §R51](../../standards/STD-02-architecture-and-errors/rust/rules.md)
requires that functions take at most seven parameters (receiver counted), forbids
`#[allow]` or `#[expect]` of `clippy::too_many_arguments`, and requires new and
changed functions to meet the rule while existing offenders run as a count that
may only fall and is recorded as a deviation.

At base `b072d5ec82f065bd747c90b28105df6660adff08` (matching `cf6bca4cee`),
`cargo clippy --workspace --all-targets --locked` with
`too-many-arguments-threshold = 7` and `--force-warn clippy::too_many_arguments`
reports 95 offending functions (86 production-path, 9 test-path). The workspace
holds 103 single-item attributes naming `clippy::too_many_arguments` (8 sit on
functions that already take seven or fewer parameters); `desktop/` has none.

### Deviation

The 103 pre-existing outer attributes naming `clippy::too_many_arguments` remain
in place while per-crate cleanup tasks remove them in dependency order, recorded
under STD-02@10's
[Deviations](../../standards/STD-02-architecture-and-errors/STD-02.md#deviations)
provision. Baseline counts recorded in
[`scripts/architecture/too-many-arguments-baseline.json`](../../../scripts/architecture/too-many-arguments-baseline.json)
(attributes / offending functions):

| Crate | Attributes | Offending functions | Cleanup task |
| --- | ---: | ---: | --- |
| `orbit-engine` | 36 | 35 | [ORB-28978] |
| `orbit-core` | 26 | 25 | [ORB-28980] |
| `orbit-store` | 12 | 11 | [ORB-28977] |
| `orbit-runtime` | 10 | 8 | [ORB-28979] |
| `orbit-cli` | 10 | 8 | [ORB-28981] |
| `orbit-web` | 4 | 4 | [ORB-28982] |
| `orbit-exec` | 2 | 2 | [ORB-28975] |
| `orbit-search` | 1 | 0 | [ORB-28976] |
| `orbit-config` | 1 | 1 | [ORB-28974] |
| `orbit-common` | 1 | 1 | [ORB-28973] |
| Total | 103 | 95 | — |

### Decision

1. Pin `too-many-arguments-threshold = 7` in [`clippy.toml`](../../../clippy.toml)
   so the required `-D warnings` Clippy gate rejects any unannotated function
   with eight or more parameters.
2. Enforce the non-rising ratchet via
   [`scripts/architecture/check-too-many-arguments.py`](../../../scripts/architecture/check-too-many-arguments.py)
   against `scripts/architecture/too-many-arguments-baseline.json` (run in
   [`scripts/ci/ci-guardrails.sh`](../../../scripts/ci/ci-guardrails.sh) alongside its
   self-test [`scripts/architecture/test-check-too-many-arguments.py`](../../../scripts/architecture/test-check-too-many-arguments.py)).
   The guard rejects any count rise, any below-baseline count until the
   baseline is lowered with `--write-baseline`, any inner `#![allow]`/`#![expect]`
   attribute, and any manifest lint setting that allows the lint.
3. Because a changed function that retains an existing attribute does not move
   the crate count, enforcing STD-02@10 §R51 on changed functions remains a
   review rule until the crate's cleanup task drops its count to zero.
4. Per-crate cleanup proceeds in dependency order: [ORB-28973] (`orbit-common`,
   blocked by ORB-28956); [ORB-28974] (`orbit-config`), [ORB-28975]
   (`orbit-exec`), [ORB-28976] (`orbit-search`) and [ORB-28977] (`orbit-store`),
   each blocked by ORB-28973; [ORB-28978] (`orbit-engine`, blocked by ORB-28977
   and ORB-28975); [ORB-28979] (`orbit-runtime`, blocked by ORB-28978, ORB-28974
   and ORB-28976); [ORB-28980] (`orbit-core`, blocked by ORB-28979); [ORB-28981]
   (`orbit-cli`, blocked by ORB-28980); and [ORB-28982] (`orbit-web` tests,
   blocked by ORB-28956). Each task lowers
   `scripts/architecture/too-many-arguments-baseline.json` via `--write-baseline` in the same
   change.

## Post-restructure standing against STD-02

**Recorded:** 2026-12-13 · [ORB-28457]
**Code anchors:** `ARCHITECTURE.md`, `canon.toml`, `scripts/architecture/check-dependency-direction.sh`, `scripts/architecture/check-architecture-map.py`, `scripts/architecture/check-architecture-ratchet.py`, `scripts/architecture/too-many-arguments-baseline.json`

### Context

The [Architecture Restructure](../architecture-restructure/1_overview.md) (phases 0–7, [ORB-28362] through [ORB-28456]) shipped the restructure that [Standing against STD-02@5](#standing-against-std-025-r2-r6-r18-r39r44) ([ORB-27886]), [CLI boundary deviation under STD-02@8 §R7](#cli-boundary-deviation-under-std-028-r7) ([ORB-28199]) and [Policy YAML decoder deviation under STD-02@8 §R47](#policy-yaml-decoder-deviation-under-std-028-r47) ([ORB-28227]) deferred to, and the [Parameter-count deviation under STD-02@10 §R51](#parameter-count-deviation-under-std-0210-r51) ([ORB-28956]) cleanup tasks completed alongside it. Every deviation below was re-verified against the tree at `bad6e4e869` (2026-12-13).

### Resolved deviations

- **`STD-02@5 §R42` (ports belong to the caller; concrete storage; no catch-all contract files) — Resolved.**
  - `92cb215fd3` ([ORB-28386]) deleted all 32 `*Backend` traits in `orbit-store`, closed `Store` behind concrete repositories (`Store::read`/`Store::write`) and removed application classification/validation rules from `orbit-store::contract/` (which now holds only persisted record shapes and query parameters, permitted by STD-02 §R45).
  - `a9c0f5fbc6` ([ORB-28395]) emptied and deleted `orbit-runtime`'s `ApplicationPort` and `from_kernel_ref`.
  - `c818170553` ([ORB-28408]), `4c3cf89eac` ([ORB-28409]), `79237c3dcc` ([ORB-28410]) and `4cb6c2d341` ([ORB-28414]) split `orbit-engine`'s `RuntimeHost` into five caller-owned capability traits, moved settings getters into `RunSettings`, implemented them on `adapter::engine_host::EngineHost` and deleted `NullRuntimeHost`.
  - `55c38a3525` ([ORB-28450]) dissolved `crates/orbit-core/src/application/contracts/` into owning apps and units and bound caller-owned inter-app ports in `crates/orbit-core/src/app/port.rs`.
  - Removed `STD-02@5 §R42` from `canon.toml`.
- **`STD-02@10 §R51` (parameter count ≤ 7, no `clippy::too_many_arguments` allow/expect) — Resolved.**
  - All ten per-crate cleanup tasks landed: `18120df12f` ([ORB-28973] `orbit-common`), `be2bcfec0c` ([ORB-28974] `orbit-config`), `a4779cf551` ([ORB-28975] `orbit-exec`), `4d54e72135` ([ORB-28976] `orbit-search`), `42a6ac7abf` ([ORB-29097] `orbit-store`), `927df785ba` ([ORB-28978] `orbit-engine`), `023d5b6e3b` ([ORB-28979] `orbit-runtime`), `37efe330a3` ([ORB-28980] `orbit-core`), `32a9c2b76b` ([ORB-28982] `orbit-web`), and finally `ef75ab2594` ([ORB-28981] `orbit-cli`).
  - `scripts/architecture/too-many-arguments-baseline.json` holds `0` across all ten crates (`python3 scripts/architecture/check-too-many-arguments.py` reports 0 attributes across 0 crates), and `clippy.toml` pins `too-many-arguments-threshold = 7`.
  - Removed `STD-02@10 §R51` from `canon.toml`.

### Restated standing deviations

Each rule below remains in `canon.toml` because part or all of the original departure still stands at `bad6e4e869`. Where the restructure closed part of the gap, the resolving commits are recorded beside the remaining scope.

- **`STD-02@5 §R2` (inside `orbit-cmd`) — Restated (narrowed).**
  - *Resolved portion:* `b5141df2cb` ([ORB-28404]) moved `doctor` into `orbit-core::app::doctor`, `ab71b319b8` ([ORB-28405]) moved `host` CRUD and `browser_kit` into `orbit-core::app::host`, and `c804bfca69` ([ORB-28416]) reduced `orbit-cmd`'s workspace opening to returning an opaque `Core`.
  - *Standing deviation:* Beyond workspace construction and the host/doctor/catalog ports (`registry/`, `doctor_host.rs`, `hosts/`, `worker_coordination.rs`, `workspace_catalog.rs`), `crates/orbit-cmd/src/` still holds non-construction command and host-management logic: `agent_rules.rs` (200 lines), `linux_host.rs` (728 lines), `log_format.rs` (265 lines), `mcp_client/` (15 files), `migrate.rs` (57 lines), `task/` (3 files), `update/` (7 files), `workspace_rebind.rs` (519 lines) and `workspace_removal.rs` (394 lines).
  - *Rationale:* These modules compose host-local registry, filesystem and OS-installer operations that sit above a single opened workspace; relocating them is outside the completed restructure and remains incremental cleanup.
- **`STD-02@5 §R6` and `STD-02@5 §R39` (machine-checked direction, acyclic in-crate order) — Restated (narrowed).**
  - *Resolved portion:* The `orbit-core` `application/` 11-module chain gap recorded in [ORB-27886] is resolved: `55c38a3525` ([ORB-28450]) deleted `application/`, `b6810f4ea6` ([ORB-31022]) declared one total order over every app, frame module, binder and unit in `docs/architecture/orbit-core.md#app-order`, `7aeb4a1c08` ([ORB-31738]) drove wrong-direction app/frame edges to zero, and `bad6e4e869` ([ORB-28456]) retired that ratchet to the hard `app_order.py check-order` / `check-names` gate in `scripts/architecture/check-dependency-direction.sh`. The same guard enforces `orbit-runtime`'s four-layer chain and no extra top-level modules (`3c2294edf1` [ORB-28388], `57be171f41` [ORB-28389], `bad6e4e869` [ORB-28456]), `orbit-store`'s internal unit order (`0680a16a00` [ORB-32784]), `orbit-core` surface crate edges (`9e01a28836` [ORB-28417]), and production `rusqlite` confinement (`92cb215fd3` [ORB-28386]); `clippy.toml` enforces `std::env` (`84d8b6d13f` [ORB-28371]) and `Store::open` (`46fafd45f3` [ORB-28383]); `check-architecture-ratchet.py` bans global environment accessors unconditionally (`e15de70a9d` [ORB-36432]).
  - *Standing deviation:* (1) Under `STD-02@5 §R39` and `§R6`, there is still no general in-crate cycle check or declared total module order across the other workspace crates that have more than ten top-level modules (`orbit-config` 30, `orbit-web` 23, `orbit-tools` 21, `orbit-common` 17, `orbit-cmd` 15, `orbit-exec` 13, `orbit-types` 12, `orbit-clock` 11, `orbit-mcp` 11), beyond targeted rules for `orbit-web` and `orbit-engine`. (2) Under `STD-02@5 §R6`, the restructure gate follow-up that closes visibility so `app/exec/` is the sole caller of authorization and audit functions was open at this entry's date and is complete ([ORB-36487]; see [the boundary decision](../architecture-restructure/4_decisions.md#authorization-and-audit-stay-behind-the-execution-boundary)). The `.process_env()` count ([ORB-36485]) and `worker_or_owner_reads` ([ORB-36486]) retired at zero, and the ratchet baseline file was deleted.
- **`STD-02@5 §R18` (size heuristic: >800 lines, spread `impl` blocks, ungrouped sibling modules) — Restated (narrowed).**
  - *Resolved portion:* The 324-file `impl OrbitRuntime` spread and the 44 ungrouped sibling modules of `application/mod.rs` are gone (`55c38a3525` [ORB-28450] deleted `application/`; `b8fa69bd54` [ORB-28455] deleted `OrbitRuntime` and `RuntimeKernel`).
  - *Standing deviation:* 126 production `*.rs` files under `crates/` (outside `*/tests/*` and `*tests.rs`) exceed 800 lines at `bad6e4e869` (63 in `orbit-core`, 13 in `orbit-engine`, 10 in `orbit-store`, 8 in `orbit-types`, 6 each in `orbit-common` and `orbit-runtime`, 5 in `orbit-cli`, 4 in `orbit-mcp`, 3 in `orbit-automation`, 2 each in `orbit-cmd`, `orbit-tools` and `orbit-web`, 1 each in `orbit-config` and `orbit-exec`; largest: `crates/orbit-core/src/app/task/mod.rs` at 1,648 lines). In addition, `crates/orbit-core/src/app/` (29 subject apps) and `crates/orbit-core/src/unit/` (18 subsystem units) stay flat directories by design so surface paths remain stable across tier changes ([ORB-31016]).
- **`STD-02@5 §R40` (persistence stores; it does not decide) — Restated (narrowed).**
  - *Resolved portion:* Phase 2 (`d397cb1e6b` [ORB-28372] through `92cb215fd3` [ORB-28386]) removed all 32 `*Backend` traits, moved review/automation/incident/job-run rules out of `orbit-store` into calling crates, and made `Store::write` the single transactional write facade; slices 1–6 of the boundary split (`acfd627ca4` [ORB-32779] through `0680a16a00` [ORB-32784]) isolated the commit protocol in `crates/orbit-store/src/boundary/` so `boundary/` interprets no coordination payload.
  - *Standing deviation:* Nine execution-claim domain rule families (`admission`, `branch_observation`, `handoff`, `landing`, `lifecycle`, `owner_wave`, `perf_lane`, `repair`, `selection`) still live inside `crates/orbit-store/src/claim/` (`TaskCoordination`, forwarded by `TaskV2Store` in `crates/orbit-store/src/task/operations.rs`). Moving those families to `orbit-core` remains an open operator choice in [store-boundary.md](../architecture-restructure/specs/store-boundary.md#choices-for-the-operator). The crate edge holds: `orbit-store` imports no application unit.
- **`STD-02@5 §R41` (operations load, decide, effect, commit with pure decision functions) — Restated.**
  - *Progress:* Phase 5 ([ORB-28418]–[ORB-28454], final Pass A `55c38a3525`, final Pass B `6b6c94aafb`) and `b8fa69bd54` ([ORB-28455]) converted operations into functions in `app/<subject>/` taking the lowest runtime layer (`&Base`, `&Stored`, `&Host`, `&Run`).
  - *Standing deviation:* Because Pass A and Pass B were move-only conversions, mixed I/O-and-decision flows were not decomposed into pure decision functions testable without filesystem, database or network. Separating pure decision functions remains per-subject follow-up work ([architecture-restructure `2_design.md` §12](../architecture-restructure/2_design.md#12-concerns--honest-limitations)).
- **`STD-02@5 §R43` (unit map gate and no catch-all module names outside foundation) — Restated (narrowed).**
  - *Resolved portion:* The per-crate and per-module unit map, path existence, first-line `//!` doc comments, app tier/names declarations and app entry points are enforced by `scripts/architecture/check-architecture-map.py` (`8bcfb3f8bb` [ORB-28200], `b6810f4ea6` [ORB-31022], `55c38a3525` [ORB-28450]).
  - *Standing deviation:* Five production modules outside the foundation crates (`orbit-common`, `orbit-types`) still carry catch-all names (`helpers` or `common`), apart from `crates/orbit-cli/src/output/common/` which STD-02 §R48 mandates: `crates/orbit-core/src/app/task/helpers.rs`, `crates/orbit-web/src/api/helpers.rs`, `crates/orbit-agent/src/providers/common.rs`, `crates/orbit-cmd/src/mcp_client/providers/common.rs`, and `crates/orbit-tools/src/builtin/github/common.rs`.
- **`STD-02@5 §R44` (legacy and upgrade code quarantined in one unit) — Restated (narrowed).**
  - *Resolved portion:* `orbit-store` consolidated bulk task/layout/friction migrations under `crates/orbit-store/src/migrate/` (`92cb215fd3` [ORB-28386], `acfd627ca4` [ORB-32779]), and `orbit-core` holds its one-shot migrations under `crates/orbit-core/src/migrate/`.
  - *Standing deviation:* Superseded-format readers and format migrations remain quarantined beside their format owners across crates rather than in a single workspace-wide unit: `crates/orbit-config/src/operation/legacy.rs`, `crates/orbit-common/src/fs/generation/admission/legacy.rs`, `crates/orbit-cmd/src/migrate.rs`, `crates/orbit-core/src/migrate/`, `crates/orbit-core/src/app/plugin/lifecycle/migrate.rs`, `crates/orbit-core/src/app/task/legacy_decision.rs`, `crates/orbit-core/src/bootstrap/task_migration.rs`, `crates/orbit-store/src/migrate/`, `crates/orbit-store/src/driver/file/task_bundle/migrations.rs`, `crates/orbit-store/src/repository/friction/legacy.rs`, `crates/orbit-search/src/lexical/migration.rs`, and `crates/orbit-tools/src/plugin/migrate.rs`. Lower crates cannot import a single higher-layer migration unit without inverting crate dependencies.
- **`STD-02@8 §R7` (CLI boundary: one internal crate, no composition/adapters/env reads) — Restated (narrowed).**
  - *Resolved portion:* `7235d027b3` ([ORB-28407]) deleted `crates/orbit-cli/src/audit_middleware.rs` and moved authorization/audit into `orbit-core::app::exec`; `c4d0591624` ([ORB-28365]), `3cf4f641a5` ([ORB-28370]) and `84d8b6d13f` ([ORB-28371]) replaced all direct `std::env` reads in `orbit-cli` (including `host_route.rs`) with the single `Env::capture()` in `main`; `9e01a28836` ([ORB-28417]) closed `orbit-core`'s exports so `orbit-cli` holds only `Core` and has no edge to `orbit-runtime`, `orbit-store` or `orbit-engine`; MCP client reconciliation moved to `orbit-cmd::mcp_client`.
  - *Standing deviation:* `crates/orbit-cli/Cargo.toml` `[dependencies]` still declares eight internal crates (`orbit-cmd`, `orbit-common`, `orbit-config`, `orbit-core`, `orbit-mcp`, `orbit-registry`, `orbit-types`, `orbit-web`) rather than a single internal library crate, because the restructure preserved the 20-crate workspace graph ([architecture-restructure `1_overview.md`](../architecture-restructure/1_overview.md#what-does-not-change)).
- **`STD-02@8 §R47` (a subject stays whole: policy YAML decoder) — Restated.**
  - *Standing deviation:* `orbit_common::protocol::yaml::parse_policy_resource` (`crates/orbit-common/src/protocol/yaml.rs`) remains in `orbit-common`, shared by `crates/orbit-store/src/driver/file/policy_def_store/mod.rs` and `crates/orbit-core/src/bootstrap/policy.rs`. The restructure did not relocate it into `orbit-store`, so the departure recorded in [ORB-28227] stands unchanged.

### Decision

Retire the two resolved deviations (`STD-02@5 §R42` and `STD-02@10 §R51`) from `canon.toml`, and keep the ten remaining restated deviations (`STD-02@5 §R2`, `§R6`, `§R18`, `§R39`, `§R40`, `§R41`, `§R43`, `§R44`, `STD-02@8 §R7`, `STD-02@8 §R47`) recorded in `canon.toml` and anchored to this entry until follow-up work retires each one.

### Consequences

- `canon.toml` matches the verified post-restructure codebase rather than pre-restructure deferrals.
- Every remaining departure has current file paths, counts and an explicit boundary explaining why it was not closed by phases 0–7.
- Cost: ten STD-02 deviations remain active in `canon.toml` and require review discipline (and per-subject R41/R18/R43/R2 cleanups and the R40 claim-rule operator decision) to retire further.

## Standing against STD-02@21 (R58–R61)

**Recorded:** 2026-12-23 · [ORB-40622]
**Code anchors:** `canon.toml`, `ARCHITECTURE.md`, `docs/architecture/orbit-engine.md`, `scripts/architecture/check-dependency-direction.sh`

### Context

STD-02 version 19 added R58–R61 for Rust, and version 20 restated R58 and R60. They bind a new project and any unit being restructured. An adopter of an earlier version records where it stands against them and is not required to restructure in order to re-pin.

The facts below were measured at `9c87ecb565`, in production files of the nine Domain-tier crates of `ARCHITECTURE.md`, and in `crates/orbit-core/src/unit/`, whose modules own their own logic too. Counts are text matches, not a parse of the module tree.

### Deviations — deferred until restructure

- **`STD-02@21 §R58` (a parent forwards none of its children's contents).** Parents re-export 121 items from two or more modules below them in the nine crates (`orbit-store` 61, `orbit-engine` 59, `orbit-tools` 1) and 6 in `orbit-core` units. They also forward functions or constants of a direct child: 1,517 and 328 names. Examples: `crates/orbit-engine/src/executor/automation/vcs/mod.rs:25`, `crates/orbit-store/src/lib.rs:258`, `crates/orbit-clock/src/lib.rs` (`set_clock_cadence`), `crates/orbit-registry/src/lib.rs` (`ensure_machine_identity`).
- **`STD-02@21 §R59` (a public operation belongs to a type).** 2,747 free functions in the nine crates and 620 in `orbit-core` units are visible beyond their module. The counts include the forms R59 allows, so they are upper bounds. Operations that write or have other effects are among them: `ensure_machine_identity` (`crates/orbit-registry/src/machine_identity.rs:227`), `set_clock_cadence` (`crates/orbit-clock/src/cadence.rs:19`), `set_clock_enabled` (`crates/orbit-clock/src/enable.rs:58`) and `collect_dependabot_alerts` (`crates/orbit-engine/src/executor/automation/dependabot/mod.rs:21`).
- **`STD-02@21 §R60` (narrow capabilities, no kept host).** `RuntimeHost` (`crates/orbit-engine/src/context/hosts/runtime_host/mod.rs`) joins all five capability groups; `ExecCtx` (`activity_job/job_executor/exec_ctx.rs`) and `CliDispatchContext` (`activity_job/cli_runner/orchestrator/dispatch/mod.rs`) keep it. 17 struct fields in `orbit-engine` hold a host or a `ToolContext`, some typed by a narrower bound. Every tool call receives the one `ToolContext` (`crates/orbit-tools/src/context.rs`). 8 struct fields in `orbit-core` units keep a runtime layer (`&Run`, `&Stored` or `&Host`). R60 does not apply to application units.
- **`STD-02@21 §R61` (each subdomain declares its direct imports).** The crate pages already declare them for most modules: the `## Ownership by module` section of each names the direct imports of its top-level modules in 11 of 11 `orbit-store` entries, 22 of 22 `orbit-tools`, 10 of 10 `orbit-automation`, 5 of 5 `orbit-agent`, 3 of 3 `orbit-registry`, 1 of 1 `orbit-search`, 29 of 30 `orbit-config`, 9 of 11 `orbit-clock`, 6 of 7 `orbit-engine` and 6 of 8 `orbit-core`. For most modules, what is missing is the check that refuses an import outside the declaration. A whole declared list is enforced for the `orbit-engine` version control subjects ([engine architecture](../../architecture/orbit-engine.md), one row per subject in `check-dependency-direction.sh`), for `orbit-core`'s app order ([core architecture](../../architecture/orbit-core.md), section "App order": `app_order.py check-order` refuses an app, frame module or unit that names an app or unit above its row, and `check-names` refuses an app or frame module that names an app its row does not list or lists one it no longer names), for `orbit-engine` module orders (`check_module_order` enforces whole level orders for `vcs/validation`, `vcs/checks`, `vcs/checks/rerun` and `vcs/checks/recovery`; the `checks` orders are declared in [engine architecture](../../architecture/orbit-engine.md), section "Hosted check dependency order"), and for `orbit-core` final recovery's level order. Elsewhere `check-dependency-direction.sh` holds targeted prohibitions, such as the upward-edge bans in `orbit-store`, the leaf rules in `orbit-config` and the module bans in `orbit-tools`, `orbit-engine` and `orbit-core`. `orbit-agent`, `orbit-clock`, `orbit-search` and `orbit-registry` have no module-level check, only their crate-level edges. `check-architecture-map.py` checks module names and descriptions, not import lists. The waiver stays for each unit that lacks the check.

**Principles:** CP-2 over CP-3: a unit takes the new shape when it is restructured, at the price of two shapes side by side until then.

### Decision

Record R58–R61 as deviations in `canon.toml`, each scoped to existing units until they are restructured. A new unit, and a unit being restructured, meets all four.

### Consequences

- The `STD-02@21` pin stands without a restructure made only to meet these rules.
- Review holds new and restructured units to R58–R61, and reports a new departure in them.
- Cost: four more waivers to retire, each unit by unit.

## Task References

- [ORB-00289] — trimmed six admin and maintenance tools from the agent MCP surface.
- [ORB-10016] — extracted `orbit-cmd` from orbit-core, converted moved command groups to extension traits, and trimmed root re-exports.
- [ORB-10026] — authored the [North-star architecture bearing: operations as data behind an operation registry](#north-star-architecture-bearing-operations-as-data-behind-an-operation-registry) north-star operation-registry architecture bearing.
- [ORB-10200] — unified CLI command meaning behind one command-operation module.
- [ORB-10358] — piloted the operations-as-data registry for the friction noun, with the CLI, MCP and dashboard as derived adapters.
- [ORB-10458] — backfilled design-doc ADRs that had no record in the ADR store.
- [ORB-10479] — restored the 18 design-doc ADRs whose allocation survived their body, and made the [ORB-10538] repair surface reachable and abandoned-allocation aware ([Exact-id ADR restore repaired abandoned allocations](#exact-id-adr-restore-repaired-abandoned-allocations)).
- [ORB-10501] — detected and repaired id-allocation rows pinned to worktrees that no longer exist.
- [ORB-10545] — made superseded ADR bodies repository-published history and
  added allocation-pinned federated reconciliation ([Published superseded ADR bodies as durable decision history](#published-superseded-adr-bodies-as-durable-decision-history)).
- [ORB-11332] — implemented operation-mode policy, scoped automation and bounded recovery; the mode was later removed by ORB-12769 to ORB-12772.
- [ORB-12769] — removed the dashboard panel and `/api/operation/*` routes, and decomposed the removal.
- [ORB-12770] — removed the `orbit operation` CLI group, `run auto --grant`, and the MCP tools.
- [ORB-12771] — removed the Core `application/operation` module and the Common governance module.
- [ORB-12772] — removed the config keys, the `operation_grants` table, and the design folder ([Remove operation mode rather than keep an unused authorization layer](#remove-operation-mode-rather-than-keep-an-unused-authorization-layer)).
- [ORB-27881] — synced the vendored constellation standards STD-02@4 → @5.
- [ORB-27886] — recorded Orbit's standing and deviations against STD-02@5 §R2, §R6, §R18 and §R39–R44 ([Standing against STD-02@5 (R2, R6, R18, R39–R44)](#standing-against-std-025-r2-r6-r18-r39r44)).
- [ORB-28199] — recorded Orbit's current CLI boundary deviation against STD-02@8 §R7.
- [ORB-28200] — added the unit-map structure gate (`scripts/architecture/check-architecture-map.py`) for STD-02 §R43.
- [ORB-28227] — recorded the policy YAML decoder deviation against STD-02@8 §R47 ([Policy YAML decoder deviation under STD-02@8 §R47](#policy-yaml-decoder-deviation-under-std-028-r47)).
- [ORB-28362] — added the architecture ratchet check and baseline (start of architecture restructure).
- [ORB-28365] — captured the process environment once in `main`.
- [ORB-28370] — migrated `orbit-cli`, `orbit-cmd`, `orbit-web` and `orbit-mcp` onto `Env`.
- [ORB-28371] — banned `std::env` reads outside `Env::capture` with Clippy.
- [ORB-28372] — added `Store::read` and `Store::write`.
- [ORB-28383] — disallowed `Store::open` outside composition with Clippy.
- [ORB-28386] — deleted `orbit-store`'s `*Backend` traits, closed writer visibility and confined production `rusqlite`.
- [ORB-28388] — laid out `orbit-runtime`'s `base` and `stored` layers.
- [ORB-28389] — laid out `orbit-runtime`'s `host` and `run` layers.
- [ORB-28395] — emptied and deleted `orbit-runtime`'s `ApplicationPort` and `from_kernel_ref`.
- [ORB-28404] — moved `doctor` out of `orbit-cmd` into `orbit-core::app::doctor`.
- [ORB-28405] — moved `host` CRUD and `browser_kit` out of `orbit-cmd` into `orbit-core::app::host`.
- [ORB-28407] — deleted `orbit-cli/src/audit_middleware.rs` and moved authorization/audit into `app::exec`.
- [ORB-28408] — split `RuntimeHost` into five capability traits.
- [ORB-28409] — moved settings getters into `RunSettings`.
- [ORB-28410] — implemented `RuntimeHost` traits on `adapter::engine_host::EngineHost`.
- [ORB-28414] — deleted `NullRuntimeHost` and the supertrait ratchet.
- [ORB-28416] — reduced `orbit-cmd` workspace opening to returning `Core`.
- [ORB-28417] — closed `orbit-core`'s exports to `app`, `Core` and `Error`.
- [ORB-28418] — moved agent operations into `app::agent` (first Pass A move).
- [ORB-28450] — dissolved `application/contracts/` and deleted `application/`.
- [ORB-28454] — narrowed remaining flows to `&Run`, ending Pass B.
- [ORB-28455] — deleted `OrbitRuntime` and `RuntimeKernel` and built runtime layers on demand.
- [ORB-28456] — retired zeroed ratchet counts to hard gates.
- [ORB-28457] — marked the architecture restructure shipped and recorded [Post-restructure standing against STD-02](#post-restructure-standing-against-std-02).
- [ORB-28956] — set `too-many-arguments-threshold = 7` in `clippy.toml`, added the per-crate attribute ratchet guard and baseline, and recorded the STD-02@10 §R51 deviation ([Parameter-count deviation under STD-02@10 §R51](#parameter-count-deviation-under-std-0210-r51)).
- [ORB-28973] — trim parameter lists in `orbit-common` (STD-02 §R51 cleanup).
- [ORB-28974] — trim parameter lists in `orbit-config` (STD-02 §R51 cleanup).
- [ORB-28975] — trim parameter lists in `orbit-exec` (STD-02 §R51 cleanup).
- [ORB-28976] — drop the stale parameter allow in `orbit-search` (STD-02 §R51 cleanup).
- [ORB-28977] — trim parameter lists in `orbit-store` (STD-02 §R51 cleanup; landed via [ORB-29097]).
- [ORB-28978] — trim parameter lists in `orbit-engine` (STD-02 §R51 cleanup).
- [ORB-28979] — trim parameter lists in `orbit-runtime` (STD-02 §R51 cleanup).
- [ORB-28980] — trim parameter lists in `orbit-core` (STD-02 §R51 cleanup).
- [ORB-28981] — trim parameter lists in `orbit-cli` (final STD-02 §R51 cleanup, bringing baseline to 0).
- [ORB-28982] — trim parameter lists in `orbit-web` tests (STD-02 §R51 cleanup).
- [ORB-29097] — trim parameter lists in `orbit-store` (STD-02 §R51 cleanup).
- [ORB-31016] — designed `orbit-core`'s flat three-tier app layout.
- [ORB-31022] — declared `orbit-core`'s app order, tiers and tier-line gate.
- [ORB-31738] — eliminated the last wrong-direction app edges.
- [ORB-32779] — moved bulk task maintenance to `orbit-store/src/migrate/task/`.
- [ORB-32784] — completed `orbit-store`'s boundary split (`TaskCoordination` in `claim/`).
- [ORB-36432] — passed entry `Env` through composition and banned static snapshot accessors.
- [ORB-36485] — resolved in `afd8bb0972`: replaced the remaining `.process_env()` method calls with resolved values and retired their count at zero.
- [ORB-36486] — follow-up: make worker invocation and coordination owner private to `orbit-runtime`.
- [ORB-36487] — made `app/exec/` the sole caller of authorization and audit functions through Rust visibility.
- [ORB-40622] — synced the vendored standards to `STD-02@21` and recorded the standing against §R58–§R61 ([Standing against STD-02@21 (R58–R61)](#standing-against-std-0221-r58r61)).

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.


## Canon format-2 profile and documentation decline

**Recorded:** 2026-12-13 · delegated owner decision dr-6644258690fd0222

The initial format-2 profile covered `cli`, `rust`, `service`, `stateful` and `ui`.
It retained eleven standards and deferred STD-09@8 until the documentation migration.
Orbit now adopts STD-09@8 with the [approved documentation deviations](../doc-layout/4_decisions.md).
No applicable subgroup is declined.
The approved Canon revision is `99e9bcaf1ad46cc3b8ae7a1620766b1ebfc5c7cc`.

The standing STD-02@5 R6 and R43 deviations refer to the historical rules
and the narrowed residual boundaries and five catch-all module names in
[Post-restructure standing](#post-restructure-standing-against-std-02).
They do not waive the current R6 shared-kit requirement or the completed
R43 unit-map gate.
