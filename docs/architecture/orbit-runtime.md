---
type: context
summary: "Architecture map for orbit-runtime: what it owns, main modules, dependencies and entry points."
last_validated: 2026-12-09
tags: [architecture, orbit-runtime]
---

# orbit-runtime

## What it owns

Runtime kernel: `RuntimeKernel`, stores, engine handles, event bus, audit, claims, reservations, plugin host, workspace binding, host probes, process/tool execution. Never depends on `orbit-core` and never calls back into it: a mechanism that needs a use case's answer takes it as an argument, and a flow that needs both lives in `orbit-core`. The kernel's state is four layer structs, `Base`, `Stored`, `Host` and `Run`, each holding the one below; see [Runtime layers](#runtime-layers).

## Main modules and types

`base` (`Base`, `Role`, config, paths, actor, binding, event log, authorization policy data, process role, managed-run env parsing), `stored` (`Stored`, stores, persistence, execution identity, authorization audit, `task_access`, `job_runs`, `workspace`, `audit`, `recovery_authority`, `locks`, `friction`), `host` (`Host`, `forge`, `signal`, `service_environment`, `resource`, `admission`, `probes`, `exec`, `plugin`, execution assets, context assembly, tool authorization), `run` (`Run`, `worker_coordination`, `transport` with `ClaimOwner`, `engine`, `recovery_decision`, `run_input`, `upgrade_handover`, `cost`, `task_coupling` and the drain owner transport), `orbit_runtime` (`RuntimeKernel`), `builder`. See ``crates/orbit-runtime/src/lib.rs``.

## Dependencies

- Depends on (internal, production): `orbit-common`, `orbit-config`, `orbit-engine`, `orbit-exec`, `orbit-policy`, `orbit-search`, `orbit-store`, `orbit-tools`, `orbit-types`.
- Depended on by: `orbit-core`, `orbit-cmd`.

Enforced by `scripts/architecture/check-dependency-direction.sh`; table in `ARCHITECTURE.md`.

## Entry points

Start reading at `crates/orbit-runtime/src/lib.rs`.

Design intent: [docs/design/orbit-core/](../../docs/design/orbit-core/) — this page describes the code as it is; the design folder holds intent.

## Runtime layers

The kernel's state is four structs, each holding the one below it and its own fields. A lower layer is reached by an accessor (`rt.base()`, `rt.stored()`, `rt.host()`, `rt.run()`); none implements `Deref` to another.

| Layer | Directory | Holds | An operation that needs it |
|---|---|---|---|
| `Base` | `crates/orbit-runtime/src/base/` | resolved configuration (`base/config/`), paths and root discovery (`base/path/`), actor identity (`base/actor.rs`, `base/identity.rs`), workspace binding (`base/binding.rs`), event log (`base/event.rs`), authorization policy data (`base/policy.rs`), process role (`base/role.rs`), managed-run env parsing (`base/managed_env.rs`), the lease policy and unlocked context paths (`base/config/`), declared context selectors (`base/path/declared_context.rs`), mutation event wrappers (`base/mutation.rs`), and base accessors (`base/accessors.rs`) | every operation |
| `Stored` | `crates/orbit-runtime/src/stored/` | `Base` plus execution identity (`stored/identity.rs`), working-directory confinement (`stored/cwd.rs`), the opened stores (`stored/stores.rs`), persistence readiness (`stored/persistence.rs`), store-backed authorization (`stored/authorization.rs`), the task access chosen for the process's role (`stored/task_access.rs`), `stored/job_runs/`, `stored/workspace/`, `stored/audit/`, `stored/recovery_authority/`, reservations, context locks and path leases (`stored/locks/`, `stored/reservation_history.rs`), the friction repository (`stored/friction/`), and stored accessors (`stored/accessors.rs`) | one that reads or writes a record |
| `Host` | `crates/orbit-runtime/src/host/` | `Stored` plus this machine as a place work runs: PR forge (`host/forge/`), lifecycle signals (`host/signal.rs`), managed-service environment checks (`host/service_environment.rs`), resource probes/profiles/forecasts (`host/resource/`), cached admission policy (`host/admission.rs`), host probes (`host/probes.rs`), command/tool/script/Git-sandbox execution, embedded assets and the activity catalog (`host/exec/`), host plugins (`host/plugin/`), context assembly (`host/context.rs`), tool authorization (`host/authorization.rs`), and host accessors (`host/accessors.rs`) | one that starts, validates or lands work |
| `Run` | `crates/orbit-runtime/src/run/` | `Host` plus the run this process carries: the worker binding (`run/worker_coordination.rs`), a claimed worker's routed tool calls and a follower drain's owner transport (`run/transport.rs`), engine execution and crew helpers (`run/engine/`), step-recovery decisions (`run/recovery_decision.rs`), run-input task IDs (`run/run_input.rs`), the upgrade handover's worker binding (`run/upgrade_handover.rs`), cost accounting (`run/cost.rs`), and the tasks coupled to a run (`run/task_coupling/`) | code inside a drain or a worker |

Layer direction is enforced by `scripts/architecture/check-dependency-direction.sh`: `base/` names none of `stored`, `host` or `run`; `stored/` names only `base`; `host/` names only `base` and `stored`; `run/` may name any lower layer.

Job runs, local pull admissions and drain intent are reached through `stores().jobs()`, a `JobRuns` handle (`crates/orbit-runtime/src/stored/job_runs/mod.rs`). Read-only pull occupancy queries use `Store::read` snapshots. `allocate_pull_request` computes occupancy inside its `Store::write` transaction before reserving capacity.

`RuntimeKernel` holds `Run` and nothing else: `RuntimeKernel::from(run)` and `into_run()` convert between the two. `orbit-core`'s `OrbitRuntime` wraps it and holds no field of its own. Composition and test fixtures build and configure the kernel; a flow holds a layer. A kernel method that a flow calls is a method of the lowest layer it reaches, and the kernel keeps a one-line forwarder to it while a caller still holds the kernel (`self.base().host_os()`, `self.stored().sqlite_store()`, `self.host().host_capacity()`, `self.run().route_worker_tool(..)`). `WorkspaceCatalog::attention_doctor_checks` still takes `&RuntimeKernel`: the catalog trait lives in `stored/`, which cannot name `Run`.

A function names the lowest layer its calls reach. `scripts/architecture/report-runtime-layers.py` lists every function and struct that takes the runtime with the type it declares and the layer it reaches, following calls by name through methods, port bindings and aliases; `--summary` prints the counts, `--narrowable` the functions and structs declared above what they reach, and `--reaches <layer>` the functions and structs that reach one layer. On the `OrbitRuntime` wrapper or the kernel it reports `Whole` for a clone, a wrapper field or a use the script does not follow, so a count at `Whole` is an upper bound. On a layer value a method the script cannot name (a derived `clone`, a trait method implemented for the layer) reports that layer, because a layer holds nothing above itself. Functions that reach only `Base` take `&Base`, those that stop at the stores take `&Stored`, those that stop at `Host` take `&Host` and the rest take `&Run`; only composition, the wrapper's builders and kernel methods still declare `OrbitRuntime` or `RuntimeKernel`. `--narrowable` lists a function or struct only when every runtime parameter or field is a plain `&` reference (`&T` or `&'a T`). A method on the runtime (`&self`), a function that takes the runtime by value or as `&mut`, and a struct that owns the runtime or holds it behind another pointer keep their type and are never listed. A field goes to the lowest layer in which every operation could use it. A field that is optional today stays optional.

### Where each former kernel field lives

The 34 fields `RuntimeKernel` had before the carve. `context` was one field holding five parts, which are listed separately because they went to three layers.

| Former field | Now in | Why that layer |
|---|---|---|
| `context` (paths) | `Base` | every operation resolves paths |
| `context` (policy engine, child-environment and Codex execution policy) | `Base` | resolved configuration |
| `context` (settings, which carry the actor) | `Base` | resolved configuration and the actor |
| `context` (stores) | `Stored` | the stores |
| `context` (tool registry, skill catalog, plugin load) | `Host` | execution assets |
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
| `pr_repair_checks` | `Host` | PR repair checks |
| `worker_invocation` | `Base` (`Role`) | resolved once into `Role::Worker` when `Base` is built |
| `owner_coordinator` | `Stored` (`task_route`) | a worker's task reads go through the owner, and a task read needs only the stores layer |
| `drain_owner_transport` | `Run` | the drain owner transport |
| Replica checkout’s coordination owner | `Base` (`Role`) | `Role::Replica` carries the remote owner’s machine ID |
| `automation_execution_location` | `Stored` | friction resolution and job runs need the execution location |
| `application` | removed | `orbit-core`'s `OrbitRuntime` wrapper owns the application methods |
| `orphan_reconcile_hook` | `Run` | test hook; the pull-refill reconciliation that runs it takes `&Run` |
| `transition_read_hook` | `Stored` | test hook; the transition flows that read it take `&Stored` |
| `transition_run_hook` | `Stored` | test hook; the archive flow that reads it takes `&Stored` |
| `friction_task_cache` (was `cache_friction_tasks` and `friction_tasks` on the `OrbitRuntime` wrapper) | `Stored` | the task snapshot a long-lived server keeps for friction stats; the stats read takes `&Stored` |
| `delivery_repository` (was on the `OrbitRuntime` wrapper) | `Base` | the delivery repository identity, read once per opened workspace; the value is passed in, so `Base` needs no store |

Six of those fields were public. Callers outside the crate now read them through accessors on `RuntimeKernel` that return the same value with the same borrow:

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
| `pr_repair_checks` | `pr_repair_checks()` |

## Ownership by module

- `base`: `Base`, the lowest runtime layer: resolved configuration and `config.toml` path selection (`base/config/`), path normalization and root discovery (`base/path/`), actor identity (`base/actor.rs`, `base/identity.rs`), workspace binding and the unbound `--root` partition id `UNBOUND_DATA_DIR_PARTITION_ID`, which `lib.rs` re-exports (`base/binding.rs`), session event log (`base/event.rs`), process role resolved once, with the facts a caller may ask of it (`base/role.rs`), authorization policy data and execution policy context (`base/policy.rs`), managed-run environment marker parsing (`base/managed_env.rs`), the path-lease policy and `workflow.unlocked_context_paths` the settings carry (`base/config/lease_policy.rs`, `base/config/unlocked.rs`), a task's canonical declared context selectors (`base/path/declared_context.rs`), the mutation wrappers that append session `OrbitEvent` entries (`base/mutation.rs`), base accessors (`base/accessors.rs`), and the `Base` methods a base-level flow calls, each beside the kernel forwarder to it; imports lower workspace crates (never `builder`, `stored`, `host`, or `run`).
- `builder`: `RuntimeKernel` assembly wiring stores, policy, tools, plugins, and workspace bindings; imports `base`, `stored`, `host`, and lower workspace crates. Composition-only: the dependency-direction guard rejects a lower layer that names `builder`, a crate-root alias of it, or an item `lib.rs` re-exports from it, so a shared item belongs to the layer that owns it and `lib.rs` re-exports it from there.
- `host`: `Host`, the runtime layer over `Stored` for this machine as a place work runs: PR forge (`host/forge/`), host lifecycle signals (`host/signal.rs`), managed-service environment checks (`host/service_environment.rs`), load and resource probes, profiles and forecasts (`host/resource/`), cached admission policy (`host/admission.rs`), host probe methods (`host/probes.rs`), remote command execution, tool authorization/policy context, Git write sandbox, script grants and embedded activity/job assets (`host/exec/`), the activity catalog resolving `target: activity:<name>` (`host/exec/activity_catalog.rs`), host plugins (`host/plugin/`), `OrbitContext` assembly (`host/context.rs`), host accessors (`host/accessors.rs`), and tool-registry authorization (`host/authorization.rs`); imports `base`, `stored`, `orbit_runtime`, and lower workspace crates (never `run`).
- `orbit_runtime`: `RuntimeKernel`, which holds `Run`, its layer accessors, construction (`orbit_runtime/build.rs`), and validation-environment warning cache (`orbit_runtime/validation_warning.rs`); imports sibling runtime modules and lower workspace crates.
- `run`: `Run`, the top runtime layer over `Host` for the run this process carries: what a run reaches its drain owner through (`run/transport.rs`: `Run::claim_owner()` returns a claimed worker's `ClaimOwner`, which holds the claim's binding and sends its routed tool calls with their host-input and search-scope checks; the same file installs and returns a follower drain's owner transport, a field of `Run` in `run/mod.rs`), binding a runtime to a worker invocation, recording a worker process and the pipeline-poll test wait seam (`run/worker_coordination.rs`), engine execution helpers, crew projections, environment host and invocation metrics (`run/engine/`), step-recovery decisions (`run/recovery_decision.rs`), run-input task IDs (`run/run_input.rs`), the detached worker's run binding and pending-switch read for the upgrade handover (`run/upgrade_handover.rs`), managed-execution cost and token accounting plus the dashboard time window (`run/cost.rs`), and the tasks coupled to a run (`run/task_coupling/`: reservation release and stale-reservation classification, provider holds); imports `base`, `stored`, `host`, `orbit_runtime`, and lower workspace crates.
- `stored`: `Stored`, the runtime layer over `Base` that holds the opened stores (`stored/stores.rs`), persistence readiness and audit stores (`stored/persistence.rs`), execution identity (`stored/identity.rs`), working-directory confinement (`stored/cwd.rs`), store-backed authorization (`stored/authorization.rs`), stored accessors (`stored/accessors.rs`), the task access (`stored/task_access.rs`: `Stored::task()` reads the local store or, for a claimed worker, the drain owner. Replica checkouts hide coordination listings. Only operators and drain owners get a local coordination writer, and `held_by_owner()` says whether the owner holds this process's task records; `stored/task_access/owner.rs` holds the owner route, its coordinator, the lock-busy read retry and its test wait seam; `stored/task_access/metadata.rs` holds the body-less metadata reads and the paged owner read), job runs (`stored/job_runs/`), workspace catalog and claims (`stored/workspace/`), runtime audit projections and system audit seams (`stored/audit/`), host-only rebase-recovery authority (`stored/recovery_authority/`), task reservations, context locks and path leases (`stored/locks/`), the reservation history read (`stored/reservation_history.rs`), the workspace-partitioned friction repository (`stored/friction/`), and the `Stored` methods a store-level flow calls, each beside the kernel forwarder to it (a few sit in the `host/` and `run/` files that already held them); imports `base` (including the unbound partition id that working-directory confinement falls back to), `orbit-store`, and lower workspace crates (never `builder`, `host` or `run`).
