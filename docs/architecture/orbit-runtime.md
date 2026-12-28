---
type: context
summary: "Architecture map for orbit-runtime: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-13
tags: [architecture, orbit-runtime]
created_date: 2026-11-08
---

# orbit-runtime

## What it owns

The runtime supplies stores, engine handles, event log, audit, claims, reservations, plugins, workspace binding, probes and process execution. It has no dependency on `orbit-core`. A mechanism that needs a use case's answer receives the value as an argument. See [Runtime layers](#runtime-layers).

## Main modules and types

`base` (`Base`, `Role`, config, paths, actor, binding, event log, authorization policy data, process role, managed-run env parsing), `stored` (`Stored`, stores, persistence, execution identity, authorization audit, `task_access`, `job_runs`, `workspace`, `audit`, `recovery_authority`, `locks`, `friction`), `host` (`Host`, `forge`, `signal`, `service_environment`, `resource`, `admission`, `probes`, `exec`, `plugin`, execution assets, context assembly, tool authorization), `run` (`Run`, `worker_coordination`, `transport` with `ClaimOwner`, `engine`, `recovery_decision`, `run_input`, `upgrade_handover`, `cost`, `task_coupling` and the drain owner transport). See ``crates/orbit-runtime/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-common`, `orbit-config`, `orbit-engine`, `orbit-exec`, `orbit-policy`, `orbit-search`, `orbit-store`, `orbit-tools`, `orbit-types`.
- Depends on (shared crate): `cw-sandbox`, whose `broker` module holds the plugin broker's run socket, peer authentication, bounded listener, framing and client transport. `host/plugin/broker/` keeps Orbit's protocol, dispatch, time budgets, error text and logs.
- Depended on by: `orbit-core`, `orbit-cmd`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-runtime/src/lib.rs`.

Design intent: [docs/design/orbit-core/](../../docs/design/orbit-core/) and [docs/design/architecture-restructure/](../../docs/design/architecture-restructure/) — this page describes the code as it is; the design folders hold intent.

## Runtime layers

Each layer owns a handle to the layer below. Accessors (`rt.base()`, `rt.stored()`, `rt.host()`) make each dependency explicit.

| Layer | Directory | Holds | An operation that needs it |
|---|---|---|---|
| `Base` | `crates/orbit-runtime/src/base/` | resolved configuration (`base/config/`), the startup snapshot and environment-derived settings (`base/environment.rs`), paths and root discovery (`base/path/`), actor identity (`base/actor.rs`, `base/identity.rs`), workspace binding (`base/binding.rs`), event log (`base/event.rs`), authorization policy data (`base/policy.rs`), process role (`base/role.rs`), managed-run env parsing (`base/managed_env.rs`), the unlocked context paths (`base/config/`), declared context selectors (`base/path/declared_context.rs`), mutation event wrappers (`base/mutation.rs`), and base accessors (`base/accessors.rs`) | every operation |
| `Stored` | `crates/orbit-runtime/src/stored/` | `Base` plus execution identity (`stored/identity.rs`), working-directory confinement (`stored/cwd.rs`), the opened stores (`stored/stores.rs`), persistence readiness (`stored/persistence.rs`), store-backed authorization (`stored/authorization.rs`), the task access chosen for the process's role (`stored/task_access/mod.rs`), `stored/job_runs/`, `stored/workspace/`, `stored/audit/`, `stored/recovery_authority/`, reservations and context locks (`stored/locks/`, `stored/reservation_history.rs`), the friction repository (`stored/friction/`), and stored accessors (`stored/accessors.rs`) | one that reads or writes a record |
| `Host` | `crates/orbit-runtime/src/host/` | `Stored` plus this machine as a place work runs: PR forge (`host/forge/`), lifecycle signals (`host/signal.rs`), managed-service environment checks (`host/service_environment.rs`), resource probes/profiles/forecasts (`host/resource/`), cached admission policy (`host/admission.rs`), host probes (`host/probes.rs`), command/tool/script/Git-sandbox execution, embedded assets and the activity catalog (`host/exec/`), host plugins (`host/plugin/`), execution asset assembly (`host/open.rs`), tool authorization (`host/authorization.rs`), and host accessors (`host/accessors.rs`) | one that starts, validates or lands work |
| `Run` | `crates/orbit-runtime/src/run/` | `Host` plus the run this process carries: the worker binding (`run/worker_coordination.rs`), a claimed worker's routed tool calls and a follower drain's owner transport (`run/transport.rs`), engine execution and crew helpers (`run/engine/`), step-recovery decisions (`run/recovery_decision.rs`), run-input task IDs (`run/run_input.rs`), the upgrade handover's worker binding (`run/upgrade_handover.rs`), cost accounting (`run/cost.rs`), and the tasks coupled to a run (`run/task_coupling/`) | code inside a drain or a worker |

Layer direction is enforced by `scripts/architecture/check-dependency-direction.sh`: `base/` names none of `stored`, `host` or `run`; `stored/` names only `base`; `host/` names only `base` and `stored`; `run/` may name any lower layer. The same script refuses a top-level module of `crates/orbit-runtime/src` other than the four layers, `lib.rs` and test code.

Job runs, local pull admissions and drain intent are reached through `stores().jobs()`, a `JobRuns` handle (`crates/orbit-runtime/src/stored/job_runs/mod.rs`). Read-only pull occupancy queries use `Store::read` snapshots. `allocate_pull_request` computes occupancy inside its `Store::write` transaction before reserving capacity.

Composition passes resolved configuration to `Base::open`. `Core` opens the workspace database and constructs `Stored` on the first record operation. `Host::open` loads execution assets. `Run::new` takes that host and composition attaches the drain route. Clones share successful opens. A failed open returns its typed error and can be retried.

`OrbitStores::lexical_index` opens the search index on first use. `Stored::recovery_authority` rechecks the protected paths at each use. `Host::plugin_broker` creates a socket for one provider launch and the launch owns its teardown. The forge, signal probe and resource monitor each initialize on their own first access. A task read can use the tool registry without starting the monitor.

A function names the lowest layer its calls reach. `scripts/architecture/report-runtime-layers.py --narrowable` reports borrowed parameters and fields whose calls only require a lower layer.

### Optional values

| Layer | Field | Why it can be absent |
|---|---|---|
| Base | `host_os` | The platform may have no supported OS tag. |
| Base | `workspace_binding` | An explicit data root can be unbound. |
| Base | `opened_registered_workspace` | No registry lookup and a recorded lookup miss are distinct. |
| Base | `unregistered_write_owner` | Only a declared owner restricts unregistered writes. |
| Base | `native_record_session` | Attribution requires a native session ID and metadata. |
| Base | `workspace_forward_warning` | Only an old workspace name produces a warning. |
| Base | `store_host` | Only a process beside a run broker, or below a confined plugin backend, has another process that owns the stores. |
| Base | `composition_snapshot` | Registry data can be supplied at open or resolved later. |
| Base | `ci_failure_time` | The clock normally uses current UTC. Fixtures may pin it. |
| Base | `caller_working_directory` | Only a runtime serving one call for another process, such as a run's broker, records that caller's directory; otherwise the process's own applies. |
| Base | `_temp_dir` | Only temporary roots require an owned lifetime guard. |
| Stored | `automation_execution_location` | A machine identity may be unknown. |
| Stored | `workspace_catalog` | A checkout can be configured without a registry. Wider scopes then fail explicitly. |
| Stored | `audit_row_reporter` | Composition supplies how a process beside a run's broker reports its audit rows, because the stores layer names no broker. Without it, such a process refuses the row rather than writing it locally. |
| Stored | `transition_read_hook`, `transition_run_hook` | Test-only slots are empty until a fixture arms a race. |
| Host | `admission_policy`, `executor_host_os` | Cache entries are empty until read and can be invalidated. |
| Host | `admission_policy_snapshot`, `executor_host_os_snapshot` | Only a pinned admission pass freezes policy and executor declarations. |
| Host | `browser_kit_home` | The normal home needs no path override. |
| Run | `orphan_reconcile_hook` | A test-only callback is absent until armed and consumed once. |

### Where each former kernel field lives

The original context is split by capability. Configuration and policy belong to `Base`, repositories to `Stored`, and execution assets to `Host`.

| Former field | Now in | Why that layer |
|---|---|---|
| `context` (paths) | `Base` | every operation resolves paths |
| `context` (policy engine, child-environment and Codex execution policy) | `Base` | resolved configuration |
| `context` (settings, which carry the actor) | `Base` | resolved configuration and the actor |
| `context` (stores) | `Stored` | the stores |
| `context` (tool registry, skill catalog, plugin load) | `Host` | execution assets |
| `plugins`, `plugin_enablement` | `Base` | Admitted settings for later plugin loading |
| `config_loader` | `Base` | reloads the resolved configuration |
| `event_log` | `Base` | the event log |
| `ci_failure_time` | `Base` | a clock override |
| `host_os` | `Base` | the host OS |
| `registered_host_oses` | `Base` | the registry's host OS list, read beside `host_os` |
| `workspace_binding` | `Base` | the workspace binding |
| `workspace_explicitly_selected` | `Base` | how the bound workspace was chosen |
| `opened_registered_workspace` | `Base` | the bound workspace's registry identity |
| `native_record_session` | `Base` | native CLI record attribution resolved by composition |
| `composition_snapshot` | `Base` | data composition loaded at open; needs no store |
| `_temp_dir` | `Base` | keeps an in-memory runtime's paths alive |
| `write_free` | `Stored` | how the stores were opened |
| `store_host` | `Base` | which other process owns the stores, decided from the environment and the callback credential before any store opens |
| `workspace_catalog` | `Stored` | record reads that span workspaces |
| `layout_report` | `Stored` | the layout pre-flight that ran when the stores opened |
| `task_route` | `Stored` | task read routing, projection visibility and coordination write authority, chosen once from `Role` |
| `task_pr_forge` | `Host` | the PR forge |
| `host_signals` | `Host` | host signals |
| `host_load` | `Host` | the load probe |
| `host_resources` | `Host` | the resource probe |
| `resource_profiles` | `Host` | resource profiles |
| `admission_policy` | `Host` | the cached admission policy |
| `admission_policy_snapshot` | `Host` | the admission policy pinned for one pass |
| `browser_kit_home` | `Host` | read by admission to place `ui` work on this machine |
| `claim_known_red_budget` | `Host` | the time budget of a base validation run |
| `validated_trees` | `Host` | validated trees |
| `clean_pr_repair_checks` | `Host` | recent clean PR repair observations |
| `worker_invocation` | `Base` (`Role`) | resolved once into `Role::Worker` when `Base` is built |
| `owner_coordinator` | `Stored` (`task_route`) | a worker's task reads go through the owner, and a task read needs only the stores layer |
| `drain_route` | `Run` | Local drain or federated transport supplied by the registry |
| Replica checkout’s coordination owner | `Base` (`Role`) | `Role::Replica` carries the remote owner’s machine ID |
| `automation_execution_location` | `Stored` | friction resolution and job runs need the execution location |
| `application` | removed | Applications live in `orbit-core` |
| `orphan_reconcile_hook` | `Run` | test hook; the pull-refill reconciliation that runs it takes `&Run` |
| `transition_read_hook` | `Stored` | test hook; the transition flows that read it take `&Stored` |
| `transition_run_hook` | `Stored` | test hook; the archive flow that reads it takes `&Stored` |
| `friction_reads` | `Stored` | Fresh metadata for one read or a shared change-stamped snapshot for repeated reads |
| `delivery_repository` | `Base` | the delivery repository identity, read once per opened workspace; the value is passed in, so `Base` needs no store |

Callers read these values through their owning layer.

| Former field read | Accessor |
|---|---|
| `context.settings()` | `settings()` |
| `context.persistence()` | `persistence()` |
| `context.paths()` | `paths()` |
| `context.data_root()` | `data_root_path()` |
| `context.apply_child_env_defaults(..)` | `apply_child_env_defaults(..)` |
| `event_log` | `event_log()` |
| `ci_failure_time` | `ci_failure_time()` |
| `claim_known_red_budget` | `claim_known_red_budget()` |
| `validated_trees` | `validated_trees()` |
| Clean PR repair checks | `pr_repair_checked_recently()`, `remember_clean_pr_repair_check()` |

## Ownership by module

- `base`: `Base`, the lowest runtime layer: resolved configuration and `config.toml` path selection (`base/config/`), path normalization and root discovery (`base/path/`), actor identity (`base/actor.rs`, `base/identity.rs`), workspace binding and the unbound `--root` partition id `UNBOUND_DATA_DIR_PARTITION_ID`, which `lib.rs` re-exports (`base/binding.rs`), session event log (`base/event.rs`), process role resolved once, with the facts a caller may ask of it (`base/role.rs`), authorization policy data and execution policy context (`base/policy.rs`), managed-run environment marker parsing (`base/managed_env.rs`), `workflow.unlocked_context_paths` the settings carry (`base/config/unlocked.rs`), a task's canonical declared context selectors (`base/path/declared_context.rs`), the mutation wrappers that append session `OrbitEvent` entries (`base/mutation.rs`), base accessors (`base/accessors.rs`), and the `Base` methods a base-level flow calls, including construction in `base/open.rs`; imports lower workspace crates (never `stored`, `host`, or `run`).
- `host`: `Host`, the runtime layer over `Stored` for this machine as a place work runs: PR forge (`host/forge/`), host lifecycle signals (`host/signal.rs`), managed-service environment checks (`host/service_environment.rs`), load and resource probes, profiles and forecasts (`host/resource/`), cached admission policy (`host/admission.rs`), host probe methods (`host/probes.rs`), remote command execution, tool authorization/policy context, Git write sandbox, script grants and embedded activity/job assets (`host/exec/`), the activity catalog resolving `target: activity:<name>` (`host/exec/activity_catalog.rs`), host plugins (`host/plugin/`), execution asset assembly (`host/open.rs`), host accessors (`host/accessors.rs`), and tool-registry authorization (`host/authorization.rs`); imports `base`, `stored`, and lower workspace crates (never `run`).
- `run`: `Run`, the top runtime layer over `Host` for the run this process carries: what a run reaches its drain owner through (`run/transport.rs`: `Run::claim_owner()` returns a claimed worker's `ClaimOwner`, which holds the claim's binding and sends its routed tool calls with their host-input and search-scope checks; the same file installs and returns a follower drain's owner transport, a field of `Run` in `run/mod.rs`), binding a runtime to a worker invocation, recording a worker process and the pipeline-poll test wait seam (`run/worker_coordination.rs`), engine execution helpers, crew projections, environment host and invocation metrics (`run/engine/`), step-recovery decisions (`run/recovery_decision.rs`), run-input task IDs (`run/run_input.rs`), the detached worker's run binding and pending-switch read for the upgrade handover (`run/upgrade_handover.rs`), managed-execution cost and token accounting plus the dashboard time window (`run/cost.rs`), and the tasks coupled to a run (`run/task_coupling/`: reservation release and stale-reservation classification, provider holds); imports `base`, `stored`, `host`, and lower workspace crates.
- `stored`: `Stored`, the runtime layer over `Base` that holds the opened stores (`stored/stores.rs`), persistence readiness and audit stores (`stored/persistence.rs`), execution identity (`stored/identity.rs`), working-directory confinement (`stored/cwd.rs`), store-backed authorization (`stored/authorization.rs`), stored accessors (`stored/accessors.rs`), the task access (`stored/task_access/mod.rs`: `Stored::task()` reads the local store or, for a claimed worker, the drain owner. Replica checkouts hide coordination listings. Only operators and drain owners get a local coordination writer, and `held_by_owner()` says whether the owner holds this process's task records; `stored/task_access/owner.rs` holds the owner route, its coordinator, the lock-busy read retry and its test wait seam; `stored/task_access/metadata.rs` holds the body-less metadata reads and the paged owner read), job runs (`stored/job_runs/`), workspace catalog and claims (`stored/workspace/`), runtime audit projections and system audit seams (`stored/audit/`), host-only rebase-recovery authority (`stored/recovery_authority/`), task reservations and context locks (`stored/locks/`), the reservation history read (`stored/reservation_history.rs`), the workspace-partitioned friction repository (`stored/friction/`), and the `Stored` methods a store-level flow calls, including construction in `stored/open.rs` (a few sit in the `host/` and `run/` files that already held them); imports `base` (including the unbound partition id that working-directory confinement falls back to), `orbit-store`, and lower workspace crates (never `host` or `run`).
