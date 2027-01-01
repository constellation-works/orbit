---
summary: "Policy & Sandboxing — Design"
type: design
title: "Policy & Sandboxing — Design"
owner: claude
created_date: 2026-04-26
updated_date: 2026-12-31
last_validated: 2026-11-25
status: Draft
feature: policy-sandbox
doc_role: design
tags: ["policy-sandbox"]
---

# Policy & Sandboxing — Design

This document describes Orbit's shipped policy and sandboxing implementation: v2 `PolicyDef`, profile resolution, last-match-wins path evaluation, activity/job `fsProfile` binding, macOS and Linux CLI sandbox wrapping, and `orbit-exec` supervision. See [1_overview.md](./1_overview.md) for purpose and [3_vision.md](./3_vision.md) for forward-looking gaps.

---

## 1. Policy Schema

`PolicyDef` in `crates/orbit-types/src/policy/policy_def.rs` is v2-only. `crates/orbit-common/src/protocol/yaml.rs` rejects schema v1 with a migration message that names `spec.denyRead`, `spec.denyModify`, and `spec.fsProfiles`.

A valid policy declares `name`, optional `description`, global `denyRead` / `denyModify`, and `fsProfiles` mapping names to `FsProfile { read, modify }`. The policy name must also pass the centralized resource-name validator in `crates/orbit-types/src/resource/data.rs`: it is a non-empty single file stem, not a hidden dot name, and contains no separators, traversal markers, drive-prefix characters, extension dots, or control characters ([T20260509-28]). File-backed stores validate before constructing `<name>.yaml` paths.

`PolicyDef::validate` enforces:

1. The policy name is a safe resource file stem.
2. Every profile name is non-empty.
3. Every positive `modify` rule is covered by a positive `read` rule in the same profile.
4. Profile rules do not exactly duplicate global deny entries.
5. `denyRead` never contains exceptions. A `denyModify` exception uses `!<path>`, names an exact path or `<path>/**` subtree, and is strictly contained by an earlier deny in the same policy.

`PolicyDef::merged(global, workspace)` lets workspace `fsProfiles` overwrite globals by name while global denies accumulate. A workspace may repeat or narrow a host `denyModify` exception, but cannot introduce an exception outside the host exception surface. Workspace denies are appended after host exceptions and therefore can narrow them, including when the workspace repeats a deny that preceded the host exception. Modify rules are deduplicated only within the trailing run of denies or exceptions of the same kind; an intervening exception or deny makes a repeated rule meaningful again. A kept workspace exception replays the host rules that followed its covering host exception, so it cannot reopen a later host deny. The merged policy is revalidated.

The shipped default expresses the versioned Orbit boundary as an ordered `.orbit/**` deny followed by exceptions for `.orbit/auto_tasks/**`, `.orbit/routines/**`, `.orbit/config.toml`, `.orbit/resources/**`, and `.orbit/tmp/**` (the sanctioned worker scratch directory for `orbit.task.artifact` action `put`). Checkout-local `.orbit/config.yaml` is ignored runtime identity rather than repository configuration; it stays under the deny and therefore cannot become a managed-worktree sandbox anchor ([ORB-11376]). The broad deny continues to cover `.orbit/state/**`, task/learning/ADR/friction stores, databases, locks, and any future or misspelled `.orbit` path. Task `context_files` remain planning and conflict selectors; policy resolution does not convert them into filesystem grants ([ORB-10560]), and anchor materialization does not consult them at all ([ORB-10602]).

---

## 2. Profile Resolution

`PolicyDef::effective_profile(profile_name)` returns a `ResolvedFsProfile { name, read, modify, skip_rustdoc_env_pages }` after applying three transformations:

1. **Lookup.** Use the named profile. If the missing name is `unrestricted`, synthesize `read: ["./**"]` and `modify: ["./**"]`; other missing profiles return `PolicyError::Invalid` (mapped to `OrbitError::InvalidInput` at application boundaries).
2. **Normalization.** Trim, convert backslashes, strip leading `./`, reject absolute, `~`, and parent-traversal rules, then compile the narrow glob syntax to regex.
3. **Deny injection.** Append `denyRead` to `read` as negated rules. Walk `denyModify` in order: ordinary entries append as negated rules, while `!<path>` entries are host exceptions. An exception is intersected with the selected profile, so an empty/read-only profile gains nothing and profile negative rules still narrow the result.

The machine-global default ships the original `**/*.env.*` glob last in both deny lists and carries the `orbit.stock-dotenv-sidecars` annotation. Orbit keeps the plain `!**/*.env.*` rule in the resolved profile and records on a separate field (`skip_rustdoc_env_pages`) that this stock deny skips [exact rustdoc basename exclusions](../../config/09-sandbox.md#default-environment-file-denials). The field turns off as soon as a workspace layer or a customized policy writes the rule itself. Older Orbit readers ignore the annotation and enforce the broad deny. Bootstrap turns the annotation on (`"1"`, which sets `skip_rustdoc_env_pages`) only when an existing default file matches byte-for-byte what an older Orbit wrote (timestamps included) and its deny lists, filesystem profiles and description already match the shipped default. Files with comments, labels, custom rules, custom profiles, a custom description, reordered rules, or `orbit.stock-dotenv-sidecars: "0"` are not switched on. When init or startup rewrites the file to add a missing shipped rule, labels and annotations (including `"0"`) are kept and YAML comments are dropped. A non-stock file that lacks `orbit.stock-dotenv-sidecars` receives `"0"`, whether it was non-stock by formatting or by content, so a later run never turns the exception on. An exact older stock file that was missing only a shipped rule is not given `"0"`; once the merge makes its body match the shipped default, a later run can still turn the exception on. Workspace files and customized defaults that lack the annotation keep their original glob semantics. The brokered plugin boundary ignores `skip_rustdoc_env_pages` and keeps the broad deny so its Linux Landlock projection can express the same scope as its macOS projection.

Rules are text: a sandbox launch is refused when its workspace root or the global Orbit folder is not valid UTF-8 or contains `*` or `?`, which filesystem rules read as wildcards. Both checks apply to each folder as given and to its real path, resolved through any links including a tail that does not exist yet. Each refusal names the folder and asks the operator to rename or move it. An executor with `sandbox: off` gets no rules and no check. The checkout of an owner's CodeQL evidence run is held to the same check, because it is the one folder that run may write. On Linux so are the state folders of the agent program a run starts (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`, `COPILOT_HOME`, the XDG folders, or their place under `HOME`), and the refusal names the setting. Such a folder of another program gets no rule and does not stop the run. A profile's own rules keep their wildcards.

The implicit `unrestricted` profile appears only when an activity omitted `fsProfile:` and the policy did not define `unrestricted`. A real profile with that name shadows the fallback.

---

## 3. Path Evaluation

`PolicyDef::check_path(profile, op, path)` returns an `FsCheckResult { allowed, matched_rule }`. The algorithm:

1. Resolve the profile (via §2).
2. Pick the rule list by operation (`read` or `modify`).
3. If the list is empty, deny with `matched_rule = "[]"`.
4. Walk rules in order and record the most recent match against the normalized workspace-relative path. Later matches override earlier ones.
5. Use the last match's negation flag. If no rule matched but a positive rule exists, deny with `<no matching rule>`; if only negated rules exist and none matched, deny with `[]`. A matching negative rule still reports its normalized pattern.

Path normalization (`normalize_glob_path` in `crates/orbit-types/src/policy/glob.rs`) strips `./` prefixes and redundant separators and keeps the rest of the name: on Linux and macOS a backslash or a surrounding space is part of it, and on Windows a backslash is a separator. It rejects absolute paths, `~`-anchored paths, and parent-directory traversal anywhere in the component list, in both slash spellings ([T20260509-27]). Callers canonicalize first (via `orbit_common::fs::physical::resolve_symlinks` / `PolicyEngine::check_resolved`) and then express the path workspace-relative.

The glob translator supports `*`, `**`, `?`, and `<prefix>/**`. It is intentionally narrower than POSIX glob syntax.

---

## 4. PolicyEngine Facade

`crates/orbit-policy/src/lib.rs` re-exports `PolicyEngine` and `FsPolicyEvaluation`. `PolicyEngine` wraps a validated `PolicyDef` and exposes:

```
PolicyEngine::check(profile, operation, path) -> FsPolicyEvaluation
```

`FsPolicyEvaluation` carries `{ profile, operation, path, allowed, matched_rule }`. `evaluator.rs` currently passes through to `PolicyDef::check_path`; the indirection leaves room for caching or layered evaluators later.

---

## 5. Tool-Layer Enforcement (retired)

The in-process `fs.*` builtins and their private helper `enforce_fs_policy` were retired in [ORB-10828] and [ORB-10833]. Nothing in `ToolRegistry::register_builtins()` registers an `fs.*` tool, and the CLI agent path never handed the registry to the subprocess anyway.

What remains:

- `proc.spawn` refuses persistent Git configuration writes through `git config`
  and `git remote`, and refuses command-line alias definitions supplied through
  `-c` or `--config-env` (including attached values). Git expands aliases before
  dispatch and shell aliases can hide arbitrary writes to the shared
  `.git/config`. Direct read-only queries such as `git config --get` and
  `git remote -v`, and non-alias configuration options, remain available.
- `FsCallEvent` / `FsAuditLogger` (`crates/orbit-tools/src/fs_audit.rs`) on `ToolContext` (`crates/orbit-tools/src/context.rs`). The v2 dispatcher still wires `v2_fs_audit_logger`, which would convert an emitted `FsCallEvent` into a `V2AuditEvent` filesystem entry. No shipped builtin emits those events.
- Historical audit/import fixtures that name retired `fs.*` tools. Those strings stay parseable; a removed tool name is not a deserialization error.
- `ctx.fs_profile` / `ctx.policy_engine`, which the CLI sandbox compiler still uses to compile OS write confinement.

**Scope.** Agent dispatch spawns Claude Code, Codex CLI, Gemini, or another harness via the `cli_runner/` module (`crates/orbit-engine/src/activity_job/cli_runner/`), emits `tool_allowlist.harness_delegated`, and trusts that harness for tool allowlists — the engine-driven loop that enforced allowlists in-process was retired in [ORB-10801]. For task-backed dispatch, [ORB-11069] composes the effective allowlist as the deduplicated union of the activity baseline and exact `task.required_tools` before launch. Those requirements are normalized and fixed when the task is created; existing-task updates cannot change that authority. This composition changes only allowlist membership: caller role, registered host capability, tool-specific policy, filesystem policy, subprocess allowlists, and external authentication still run and may deny the tool independently. On macOS, executors declaring `sandbox: macos-sandbox-exec` also get the OS-level wrapper in §7, so `fsProfile:` can still narrow CLI filesystem writes.

On Linux, shipped agent executors declare `linux-bwrap`. The wrapper enforces writes from the resolved `modify` policy but deliberately records reads as `read_delegated`; this is not general read-allowlist parity. The one fixed read boundary is the well-known credential locations, which are masked as on macOS (§7.1).

---

## 6. Activity / Job fsProfile Binding

The `fsProfile:` field on an activity flows through `crates/orbit-engine/src/activity_job/`:

- `dispatcher.rs` carries `fs_profile: Option<&str>` on `V2DispatchInput` and threads it into `run_deterministic` and `run_agent_loop_activity`. The deterministic path calls `host.tool_context_for_activity(...)` directly. The agent-loop path hands the profile to the CLI runner (`run_cli_backend_for_step`), whose `cli_runner/orchestrator/prepare.rs` builds the tool context through `activity_tool_context`.
- `job_executor/` reads each step's profile with `step_fs_profile(step)` (`job_executor/step.rs`) and passes it into `V2DispatchInput` at every dispatch site, for example `job_executor/recovery/invocation.rs`.

`crates/orbit-core/src/adapter/engine_host/runtime_host/activity_tools.rs::tool_context_for_activity` is the single materialization point:

```
fs_profile: Some(fs_profile.unwrap_or(UNRESTRICTED_FS_PROFILE).to_string())
```

This is the implicit-`unrestricted` rule from §2 in code form. Every v2 dispatcher path that constructs a `ToolContext` reaches this line, so omitting `fsProfile:` means "unrestricted within policy," not "no policy."

Legacy pipeline contexts are different. `crates/orbit-runtime/src/host/exec/tool_exec.rs` fills a missing profile from `ORBIT_ACTIVITY_FS_PROFILE`; if the variable is unset, `ctx.fs_profile` stays `None`. That used to bypass the retired in-process helper; the live CLI sandbox still needs an explicit profile (see §9).

---

## 7. Sandbox / Exec Primitives

`orbit-exec` is the process-spawn layer. The public surface is in `crates/orbit-exec/src/lib.rs`:

- `ExecRequest { program, args, current_dir, timeout_ms, stdin_mode, environment_mode, debug }`.
- `EnvironmentMode::Inherit` or `ClearAndSet(Vec<(String, String)>)`; debug output redacts sensitive env values.
- `StdinMode::Inherit` / `Null` / `Bytes(Vec<u8>)`.
- `Sandbox::validate(req) -> Result<()>`; the default `NoSandbox` always returns `Ok`.
- `Sandbox::spawn(req) -> Result<Child>`; the default creates an unconfined child. A strategy that confines the process overrides this seam.
- `run_process(req, sandbox) -> ExecutionResult`.

`run_process` validates the request, then creates the child through `SupervisedChild::spawn_guarded(|| sandbox.spawn(req))`. It applies `ExecSupervision` through `supervision::supervise`, which delegates process waiting and pipe handling to `SupervisedChild::supervise`. The shared spawn builder applies the requested environment, pipes stdout/stderr, and on Unix calls `command.process_group(0)` so cleanup can kill orphan subprocesses.

Activity-scoped `proc.spawn` uses `NoSandbox` at this seam. The runtime still supplies the child environment resolved from `[execution.env]`, workspace root, and the activity's program policy through `ToolContext`; the program check runs before launch. The workspace root, which is also the child's cwd, is the caller's checkout when that checkout is a linked worktree sharing the registered repository's Git common directory or a source-inspection slot materialized from it. Any other checkout falls back to the registered root, so a task-pilot's `git`/`rg` children inspect its pinned revision while task tools keep the owning workspace. [ORB-13800] A managed CLI worker already runs inside the Linux Bubblewrap or macOS `sandbox-exec` boundary described in §7.1, and its `proc.spawn` children inherit that operating-system boundary. Direct and indirect file reads have the same access as their parent worker. Calls outside a managed worker retain their existing ambient host access. [ORB-13689]

### Known limits and host protections

- **Linux IPC.** Bubblewrap masks existing per-user runtime directories. Abstract Unix
  sockets, network-reachable services, and pathname sockets elsewhere, including the
  system D-Bus under `/run/dbus`, remain reachable subject to the host service's
  authorization.
- **Credential denylist.** The shared denylist leaves `~/.netrc`, `~/.git-credentials`,
  `~/.gnupg`, `~/.docker/config.json`, `~/.kube/config`, `~/.npmrc`, and cloud CLI
  caches unmasked. Treat the denylist as a selective read restriction.
- **Orbit SSH control sockets.** macOS and Linux mask `~/.orbit/ssh/` from sandboxed
  agents so they cannot use Orbit's authenticated SSH masters. Host-side remote and
  federated sessions retain access.
- **Linux Landlock and new files (plugin boundary).** Landlock rules bind to existing inodes. A wildcard
  read exclusion covers matches present when the ruleset is compiled. A matching file
  created afterward can remain readable under a granted directory. Exact-path and
  subtree exclusions also cover paths created after launch.

### 7.3 Inherited CLI worker read boundary

Linux Bubblewrap gives the CLI worker broad host reads with selected credential and plugin-state paths masked. It confines writes with mounts. macOS `sandbox-exec` also starts from broad reads, then applies credential denials, activity read exclusions, and the provider's own login-keychain carve-out where needed. A `proc.spawn` child inherits these exact platform rules. No second Linux Landlock ruleset or request-time `fsProfile` read check is applied to the child, and macOS no longer requires a Linux-only spawn primitive. [ORB-13689]

This widens `proc.spawn` compared with the older ORB-11514 activity Landlock boundary. A build tool can discover the parent checkout's `.cargo/config.toml`; an allowed program can also read any other file visible to its enclosing worker, including paths outside the linked worktree. The activity `fsProfile` remains relevant to the enclosing worker's sandbox compilation and other policy-aware operations, but `proc.spawn` does not independently enforce its read grants. In particular, Linux's unbounded default `denyRead` globs (`**/.env`, `**/.env.*`, `**/*.env`, `**/*.env.*`) are not a kernel read boundary for a `proc.spawn` child. Neither the program allowlist nor argument inspection can substitute for an operating-system read boundary when a program interprets shell text or discovers files itself.

A managed CLI worker configured for an OS wrapper must still pass that wrapper's admission. The change to `proc.spawn` adds no fallback when Bubblewrap or `sandbox-exec` is unavailable. An explicit operator `sandbox: off` setting or a legacy unwrapped caller leaves the child with that parent's ambient host access. The child keeps the explicit environment allowlist, closed stdin, process supervision, timeout, and program policy described above.

#### The plugin backend boundary

A plugin backend has no Bubblewrap wrapper: the operator granted concrete paths at `orbit plugin enable`, so `linux_landlock` turns those grants into its own boundary (`LandlockBoundary`, `spawn_under_linux_landlock_boundary`). The shared crate `cw-sandbox` compiles the boundary, builds the ruleset and applies it; Orbit supplies the host paths and the child environment. Unlike `proc.spawn`, this backend still applies a separate child ruleset for reads, writes, and TCP:

- **Writes require ABI 3.** This plugin boundary requests write confinement and refuses to spawn when the kernel is below Landlock ABI 3, which is required to enforce `TRUNCATE`; the right is not masked off on older kernels. Read-only Landlock scopes remain supported from ABI 2. Once admitted, the ruleset handles `WRITE_FILE | REMOVE_* | MAKE_* | TRUNCATE`, so a path without a write grant is read-only to the backend and its descendants. There is no second write answer to reconcile — a plugin backend never runs inside the mount namespace of §7.1, which exists for CLI-backed agents: an agent's plugin calls go to its run's broker, which spawns the backend on the host, and a nested `orbit` inside the masked namespace refuses a call it cannot forward rather than spawn one there.
- **`network: none` is held at the kernel.** `ACCESS_NET_BIND_TCP | ACCESS_NET_CONNECT_TCP` are handled with no rule, refusing every TCP endpoint. That needs ABI 4; an older kernel fails closed rather than running the backend with the network open. Landlock has no address filter, so `loopback` and `any` both leave TCP open and the filesystem grants remain the boundary the design claims.

A backend the host spawns on an agent's behalf ([plugins agent call broker §5](../plugins/specs/agent-call-broker.md#5-confinement-of-a-brokered-backend)) also carries the agent's read exclusions (`LandlockBoundary::read_exclusions`). The plugin boundary carves these out beneath every read root and every host runtime or tool-state grant: their directory stays listable, and a read root at or beneath one gets no grant. A wildcard exclusion is expanded whenever its literal prefix meets any of those grants, so one that names only a host tool-state path is still carved. The host trees in `read_denies` keep no granted ancestor at all. Write roots the agent may not write never reach the boundary, because the profile is compiled down before spawn. A write root that remains includes read rights, except over a `read_denies` entry or a caller read exclusion at or beneath it: that subtree stays writable (a read deny is not a modify deny) but the write rule carries no read right, and no readable ancestor is granted over it. A name created inside that subtree after spawn stays unreadable. A write root or `write_files` entry inside a `read_denies` entry or a caller read exclusion carries write rights only, unless it is at or beneath a nested read root strictly inside a `read_denies` entry and no intervening deny or caller read exclusion covers it. In that case the plugin's own state under `state/plugins` stays read-write. A nested read root never re-allows a write root or file under a caller read exclusion. A relative path anywhere in the boundary refuses the spawn, also one that comes from `HOME`, `XDG_CONFIG_HOME`, `TMPDIR` or another single-path tool-state variable. `PATH`, `NODE_PATH` and `SSL_CERT_DIR` are lists: relative entries are skipped. A bare program name in `ORBIT_BIN` grants nothing. A bare program to start is found once, in the absolute `PATH` entries, and that file is granted and started; a relative program path is refused. `PATH` directories and tool state are judged on the resolved path: one that resolves to the filesystem root, `$HOME` or an ancestor of it gets no grant. [ORB-20350] [ORB-38925]

**`orbit plugin test` inside a macOS worker.** A conformance run spawns its backend directly, not through the broker, so inside a macOS worker the backend's `sandbox-exec` would be a second Seatbelt profile, which Darwin refuses (exit 71, `sandbox_apply: Operation not permitted`). Running the backend under the worker's profile instead would be weaker containment than the plugin declared, so the run never starts a confined backend there. It probes `sandbox-exec` once before any case and, on that refusal, either defers or refuses. A run given `ORBIT_VALIDATION_SUMMARY` (with `ORBIT_VALIDATION_GATE` and `ORBIT_VALIDATION_BASE`) defers every case: it prints one `SKIP: sandbox-exec cannot apply a profile: <plugin>/<case>: <reason>` line per case, exits 0, certifies nothing and writes the gate summary. The implementer hands that summary off as a deferred sandbox validation, and the claim host replays the gate outside the worker sandbox, where each case runs under the plugin's own profile. That replay is the validation evidence, and a replay that still defers holds the candidate ([development guide](../../development/deferred-sandbox-validation.md#how-orbit-replays-the-gate)). Any other run, or one with `ORBIT_REQUIRE_SANDBOX_EXEC=1`, fails with the typed `[validation_route_unavailable]` marker. Recovery reads that marker as a validation-environment failure, so the failure handoff keeps the candidate and a claimed leaf releases its claim instead of escalating to a human. An agent that declares `validation_route_unavailable` gets the same marker. A `backend.sandbox: none` backend and Linux, where Landlock nests inside the worker's sandbox, are unaffected. A macOS worker therefore needs no host-only entry for `orbit plugin test`. [ORB-19224]

No grant gives a backend an Orbit store. `orbit_tools` adds read roots only, and the host that spawned the backend runs the calls it makes back into Orbit ([plugins §4.2](../plugins/2_design.md#42-execution-protocol)), so neither `orbit.db`, the task and friction stores, the audit and log directories nor the generation lock files are writable inside this boundary.

Granted write roots are created before the child spawns, because a rule binds to an inode: a grant naming a directory that does not exist yet would otherwise silently grant nothing. `/dev/null` and the other write-side character devices are always granted, so an ordinary `>/dev/null` in a backend script is not a denial. The full manifest-to-profile mapping, including the macOS half, is in [plugins §4.3](../plugins/2_design.md#43-sandboxing). [ORB-12736]

**Evidence.** `crates/orbit-exec/tests/sandbox/linux_landlock.rs` mixes kernel integration tests with compile-only grant tests. The kernel integration tests spawn real children through `spawn_under_linux_landlock_boundary` against the running kernel (`proc.spawn` does not call it; `proc.spawn` inherits its worker's sandbox — §7.3): an outside-root write does not reach disk, a granted one does, a write root above a read deny or caller read exclusion does not make the excluded file readable, on a supported ABI a deny_tcp child cannot connect to a live loopback listener, and `/proc/self` and other processes' `/proc/<pid>` entries are withheld while machine-wide `/proc` files stay readable. A standalone truncate outside the write roots is refused. `a_bounded_child_with_deny_tcp_cannot_connect` distinguishes three branches: it skips (returns) when `probe_landlock()` reports Landlock unavailable; on a usable probe below `NETWORK_LANDLOCK_ABI` it asserts that spawning fails closed instead of spawning; and only at or above that ABI does it check that the child cannot connect, skipping that connection half when `python3` is not on the child's PATH. The kernel-spawned `a_write_root_inside_a_read_deny_reads_only_where_a_read_root_reallows_it` exercises one `read_denies` entry (`state/plugins`) with an empty caller-exclusion vector: its explicitly re-allowed `state/plugins/own` read/write root stays readable, while its denied sibling `state/plugins/other` — a write root with no read re-allow — stays unreadable but writable. That test does not exercise an intervening deny or a caller read exclusion. Those limits are the separate production rule documented on `LandlockBoundary::write` in `crates/orbit-exec/src/linux_landlock/boundary.rs` (a write root stays write-only when another deny stands between the re-allowed read entry and the root, or when a caller exclusion covers it, and a caller exclusion is never re-allowed); the caller-exclusion half is separately exercised by `a_write_root_inside_a_caller_read_exclusion_cannot_read_the_excluded_tree` and `a_write_file_inside_a_caller_read_exclusion_cannot_read_that_file`, and a write root above a read deny or caller read exclusion, and a write file at a read deny, not bypassing it are exercised by `a_write_root_above_a_read_deny_cannot_read_the_denied_file`, `a_write_root_above_a_caller_read_exclusion_cannot_read_the_excluded_file`, and `a_write_file_at_a_read_deny_cannot_read_that_file`. `a_host_only_wildcard_exclusion_is_carved_out_of_the_tool_state_grants` spawns a child to check a wildcard caller exclusion against a host tool-state grant.

Other cases in `linux_landlock.rs` only compile grants and assert on their contents or on `OrbitError::InvalidInput`; they neither spawn a child nor skip for an unavailable Landlock ABI. These include `a_read_deny_is_carved_out_of_the_host_tool_state_grants` and the wildcard edge cases `a_wildcard_read_exclusion_through_a_symlink_prefix_is_carved`, `a_linked_wildcard_exclusion_walks_its_resolved_directory_as_a_path`, `a_wildcard_read_exclusion_beneath_a_regular_file_has_no_matches`, `a_wildcard_read_exclusion_beneath_a_symlink_loop_is_refused`, `a_wildcard_read_exclusion_without_slash_before_wildcard_is_refused`, and `a_wildcard_exclusion_covers_backslash_and_non_utf8_names_and_tells_siblings_apart`.

These tests are distinct from the shared-crate ruleset tests in `crates/orbit-exec/src/linux_landlock/tests/ruleset.rs` (Linux only), which open a `cw-sandbox` `Ruleset` directly from Orbit-compiled grants — a vanished enumerated grant is skipped, a missing named grant is refused, and shared-`TMPDIR` siblings stay readable while a denied store beneath a granted root stays unreadable — and from the host-grant tests in `crates/orbit-exec/src/linux_landlock/tests/host.rs` (any platform), which prove a tool-state variable naming `$HOME` or an ancestor cannot widen `host_read_grants` to the home directory. `crates/orbit-exec/tests/sandbox/crate_parity.rs` holds the crate's reading of a glob and of a path equal to Orbit's.

`ExecutionResult { success, timed_out, stdout, stderr, exit_code, duration_ms, output }` is defined in `orbit-types/src/tool/definition.rs` and re-exported from `orbit_types::tool`. Captured bytes use `String::from_utf8_lossy`, so non-UTF-8 output becomes replacement characters instead of failing the call.

The `Sandbox` trait remains the seam for generic `run_process` callers, but CLI-backed `agent_loop` invocations use a separate executor wrapper when the executor declares `sandbox: macos-sandbox-exec` ([T20260427-51]). The engine host resolves the activity `fsProfile`; the engine converts workspace-relative rules to absolute roots and compiles SBPL before spawning the provider CLI.

The SBPL compiler resolves the literal path prefix of each rule to its physical
location before emitting a `subpath` or glob `regex` filter. For example, a
`/var/folders/.../**/.env` read exclusion binds under `/private/var/folders`
on macOS, while the wildcard remains in the regex so names created after
compilation are still denied. Default credential read denies and the matching
provider keychain re-allow use the same physical path identity. A rule that is
not absolute matches no path the kernel sees, so a relative deny would deny
nothing and a relative modify allow would allow nothing. A relative read
deny and either kind of relative modify rule — an allow or a deny —
therefore fail compilation and refuse the whole profile instead of being
emitted. A positive read rule is not refused: reads are broadly allowed, so
it emits no SBPL clause at all, and a relative one changes nothing. The
wrapper runs `sandbox-exec -p <profile> -- <program> ...`, so a program named
like an option (`-Dkey=value`) still runs as the program.

Executor resources also accept `spec.sandbox: off` as a persistent operator
opt-out. It survives ordinary `orbit init` (without `--force`), non-overwriting
seeding, and normal resource sync, unlike omitted/null values on legacy Linux
defaults, which migrate to `linux-bwrap`. `orbit init --force` may still reset
shipped executor defaults, including sandbox.
The host carries the explicit off descriptor to the runner without resolving
filesystem grants; preparation chooses no wrapper and performs no capability
probe. The runner neutralizes supported provider-inner sandbox flags and audits
`sandbox_backend: off` with unrestricted read/write enforcement. Bare fallback
and unspecified settings retain their existing provider delegation behavior.
Orbit tool authorization and policy checks remain active. See the
[operator instructions](../../runbooks/RB-11-linux-sandbox.md#explicitly-disable-worker-sandboxing)
for the resource path and introspection commands.

Compatibility is directional: new readers accept existing schema-version-2
resources, but old closed-enum readers reject `off`. Updating a binary on disk
does not replace persistent MCP servers or active drain/workflow runners.
Shared executor files must keep their prior values until those readers and
other runtime-opening processes have restarted on the new build; rollback
must restore the old concrete values before restarting old readers. The
runbook specifies the staged rollout and authoritative-MCP verification order.

The macOS wrapper resolves `sandbox-exec` from trusted absolute locations only, currently `/usr/bin/sandbox-exec`; it does not consult `PATH` for either availability checks or process spawn. If the trusted binary is missing, the runner fails closed unless the executor declares `allow_fallback: true`, and then dispatches bare exec for every activity (see the fallback paragraph below). A `sandbox-exec` that exists but whose `sandbox_apply` is refused (exit 71) is not "missing": the availability check is an executable-file existence and mode check, not a profile-application probe, so the wrapper is kept and that failure is reported at completion instead. When the binary is missing, the error names the trusted location that was probed ([T20260509-30]).

Availability is resolved before provider argv construction. An allowed bare
fallback retains provider-native sandbox flags, starts no plugin broker, and
audits the bare argv with `sandbox_backend: bare-fallback` and
`write_delegated` / `read_delegated` enforcement. If the trusted wrapper
disappears after preparation selected it, spawn fails closed instead of
falling back with already-neutralized provider flags.

The wrapper also prepares Codex's TLS trust input before a sandboxed spawn. Its
system-Keychain denies prevent Codex's rustls WebSocket transport from
completing native-root discovery, so the child environment admits explicit
non-empty `CODEX_CA_CERTIFICATE` and `SSL_CERT_FILE` values for this one provider and
backend. `CODEX_CA_CERTIFICATE` has precedence, followed by `SSL_CERT_FILE`; if
neither is present Orbit supplies macOS's public `/etc/ssl/cert.pem` through
`CODEX_CA_CERTIFICATE`. The selected path must be a readable file or dispatch
fails permanently with an actionable path-specific error. This changes no TLS
verification setting and no SBPL credential carve-out: keychain and other
private-directory denies remain intact, as do later activity-authored
`denyRead` clauses. Bare Codex, other providers, and Linux retain their prior
environment and spawn behavior. [ORB-11406]

The compiled macOS profile denies by default, allows broad reads required by agent CLIs and system libraries, allows process/signal/ipc/network/sysctl/iokit operations, and allows writes to:

- scratch/cache roots (`/tmp`, `/private/tmp`, `/private/var/folders`, `/dev`, `$HOME/Library/Caches`)
- Cargo's shared download caches — `$CARGO_HOME/registry`, `$CARGO_HOME/git`, and the `.package-cache` / `.package-cache-mutate` locks (`$CARGO_HOME` when the environment carries it, else `$HOME/.cargo`), for a profile that already grants some write. Without them a build whose lockfile names one crate the host has not cached yet dies in `cargo fetch`, silently until that happens. `$CARGO_HOME/bin` stays read-only, both spellings of the publish token are read-denied, and a reviewer or other read-only profile receives no grant at all; Linux Bubblewrap binds the same paths under the same condition, so the platforms agree. [ORB-12469]
- provider state dirs: Codex (`$CODEX_HOME` or `$HOME/.codex`), Claude (`$CLAUDE_CONFIG_DIR` or `$HOME/.claude`), Gemini (`$HOME/.gemini`), and Grok (`$HOME/.grok`)
- Claude `$HOME/.claude.json` sibling files (`.claude.json`, `.claude.json.lock`, atomic-write `.claude.json.tmp.<pid>.<ms_ts>`) when `CLAUDE_CONFIG_DIR` is unset, since these live at the home root rather than under `$HOME/.claude/` ([T20260508-13])
- positive `modify` roots from the resolved profile. A writer whose cwd is inside the active managed worktree (the one `.orbit/state/worktrees/<run>` child containing it) takes its `modify` rules from that worktree, as on Linux: the profile's grants and the policy's denies, `**/.env` included, apply inside the worktree, and neither the rest of the worktree nor the registered checkout is granted beyond them. Reviewer and recovery profiles anchor at their cwd; other cwds stay anchored at the registered checkout. Under every profile, read denies (`denyRead` and the profile's negated `read` rules) apply in the registered checkout. A run working elsewhere gets them for its own place too: a reviewer or recovery run, and any run started outside the registered checkout, for the directory the run starts in; any other run in a managed worktree for that worktree. [ORB-15117] A run started outside the registered checkout and its managed worktrees also gets them at every folder above its start that holds a `.git` entry, except the home folder and the folders above it, so that a dotfiles repository in the home folder does not deny the providers' sign-in files.
- the global `cache/**` host cache, appended by the engine host after policy denies for a profile that already grants some write: the language-neutral seam for toolchain artifacts shared across worktrees, not a shared Cargo target directory [ORB-11259]. It is the only Orbit runtime root an agent sandbox may write. `cache/bin` is left out of the grant on both platforms, by a deny after every other grant: workers share this folder, so no build outside a sandbox may start a program from it or reuse compiled output from it. The engine host creates `cache/bin` first, so that Bubblewrap has a mount point and a case-insensitive macOS volume holds the name the rule uses. When `bin` is not a plain folder, the whole cache grant is left out
- terminal denies, after those grants, for the registered checkout's `.orbit/auto_tasks/**`, `.orbit/routines/**`, `.orbit/config.toml`, and `.orbit/resources/**`. No grant appended earlier can reopen them. Worktree-anchored `modify` rules keep the policy exceptions on the worktree's own `.orbit` copy on both platforms. `.orbit/tmp/**` is not among these denies

A reviewer or other profile whose `modify` rules are all negated gains no conditional grant: the host cache and the source checkout stay unwritable whether the activity runs from an inspection checkout or a managed worktree. Provider state directories stay writable so the provider CLI keeps working. This is the same boundary linux-bwrap enforces. [ORB-13458]

**No Orbit store is writable from an agent sandbox, on either platform.** The global `orbit.db*`, `tasks`, `state/audit` and `state/logs`, and the workspace `.orbit/tasks`, `.orbit/frictions`, `.orbit/state/audit`, `.orbit/state/logs`, `.orbit/state/job-runs` and `.orbit/state/semantic.db*`, receive no grant, and neither does the fixed `$HOME/.orbit/state/logs` path. A nested `orbit` process opens the stores read-only beside the run's broker and sends every change to the host, which makes it under the run's recorded identity ([agent-call broker](../plugins/specs/agent-call-broker.md)); it installs no log file layer, since the run's host owns the feed. A sandboxed provider whose broker cannot be started is not launched. Codex still receives its `--add-dir` store list for its own `workspace-write` sandbox, which applies when no OS sandbox wraps it; the OS sandbox does not mirror that list. The managed CLI runner supplies that global root through `ORBIT_REGISTRY_ROOT`, which is trusted only together with managed-run provenance and never participates in workspace root resolution. Nested tool calls receive the logical workspace as `ORBIT_WORKSPACE` on the same envelope so they do not infer durable ownership from the linked-worktree cwd ([ORB-11117]). It deliberately does not reuse `ORBIT_ROOT`: that remains the operator's explicit pinned-data-root contract, while a managed linked-worktree child continues to resolve shared/local workspace roots through git and the registered checkout. Consequently global registry bootstrap cannot create workspace-only `state/job-runs`, diagnostics, scoreboard, worktrees, or knowledge directories ([ORB-11066]). Generic agent-callable state writes were removed in [ORB-10738]; graph write roots and every unlisted or future store remain outside this inventory.

The workspace-wide decision-raise lock lives at `.orbit/tasks/.decision-raise.lock`. The host takes it when it serves a managed agent's raise, so the agent needs no write access under the shared `.orbit` root. This is only request creation; `orbit.decision` action `submit` still refuses agent callers.

**Plugin state, secrets and decision-channel keys are masked, on both platforms.** Every OS-sandboxed agent launch (and a sandboxed `local_shell` step) hides `<global_root>/state/plugins/`, `<global_root>/state/plugin-secrets/`, `<global_root>/state/decision-channels/` (the decision-channel store, which keeps every channel's token key, staged writes included), and `<global_root>/state/github-run-logs/` (the broker's cache of completed GitHub run logs) for reads and writes, whether or not the run's plugin broker binds; `ORBIT_PLUGIN_BROKER` is exported only when it does. The engine host prepares the mask before each launch: every tree is created `0700`, so a channel registered after the agent starts lands under the mask, and the read-only sentinel directory `<global_root>/state/plugin-broker/masked/` holds a single `.orbit-brokered` file. Every component is created without following links, and a link, a non-directory or a foreign owner refuses the launch rather than masking the wrong object. macOS appends `(deny file-read* file-write* (subpath …))` for each tree's physical path as the profile's last rules, so no earlier grant — the global runtime roots above, a Codex side root, a policy `modify` — reaches back in. Linux binds the sentinel over each tree (§7.1). `plugins/`, `plugins/.grants/` and `state/plugin-callbacks/` are not masked. A nested `orbit` recognizes the mask (the sentinel file, or a permission error on the tree) and never runs a plugin call in-process: without the broker variable the call is refused `plugin_broker_unavailable`, and the secret store and decision-channel store refuse rather than reading as unset or as no channel registered ([plugins agent call broker §6](../plugins/specs/agent-call-broker.md#6-denying-the-trees-to-the-agent-sandbox)). The same mask hides the clock credentials file `<global_root>/clock.env`, which holds every credential the clock tick hands out by workspace `pass` list. It is a single file beside readable siblings, so macOS appends `(deny file-read* file-write* (literal …))` for its physical path, present or not, and Linux binds `/dev/null` over it when it exists.

macOS PTY allocation is a separate operation grant, not a consequence of the
broad `/dev` file rules. The compiled profile emits `(allow pseudo-tty)`,
explicit read/write/ioctl access to `/dev/ptmx`, a slave-device read/write rule
that checks the `com.apple.sandbox.pty` extension, and ioctl access to
`/dev/ttys[0-9]+` for PTYs that predate sandbox entry. The profile's broad
`file-read*` and `/dev` write grants also allow slave-device access without the
extension, so this check does not enforce PTY ownership or isolation. Normal
OS access checks still apply. The added allocation and ioctl permissions
target PTY devices; Linux Bubblewrap has no equivalent SBPL operation gate.

The ADR tool family is retired: the public tool registry no longer registers `orbit.adr.*` (pinned by `crates/orbit-tools/tests/tools/public_tool_surface.rs`), registered-but-unexposed stores such as ADRs stay denied until their tools join an activity allowlist, and the sandbox adds no writable `.orbit/adrs` mount. Decisions are edited in `docs/design/**/4_decisions.md` like any other document.

Negated `read` / `modify` rules become explicit SBPL denies in resolved order. Explicit host-policy exceptions and host-owned runtime roots appear after the enclosing deny, preserving last-match-wins without opening unrelated siblings. Simple path and `/**` subtree denials compile to `subpath`; non-subpath globs such as `**/*.env` compile to `regex`.

### 7.1 Linux Bubblewrap backend

Bubblewrap and Seatbelt keep the origin of workspace write rules separate from
host runtime grants. A workspace rule can grant only its own physical path
under the canonical workspace root. A rule whose literal prefix redirects is
refused. Bubblewrap also checks each resolved writable glob match before
including it in the mount plan. The mount and profile compilers apply the
ordered deny rules and terminal masks to the resulting grants.

On Linux, `ExecutorSandboxKind::LinuxBwrap` resolves only `/usr/bin/bwrap`, or the root-owned bundled `/usr/local/libexec/orbit/bwrap` when the host binary is missing or lacks `--bind-fd` or `--ro-bind-fd` (trust model in the [Linux sandbox runbook](../../runbooks/RB-11-linux-sandbox.md#bundled-bubblewrap)), and runs a real capability probe using the same private user, PID, IPC, and UTS namespaces plus mount setup required by provider execution. For an ordinary activity, absence or probe failure is permanent and fail-closed unless the executor explicitly sets `allow_fallback: true`. The availability decision happens before provider argv construction: an active outer wrapper neutralizes provider-native sandbox flags, while a bare fallback preserves them.

Orbit keeps Bubblewrap's private root. It checks that the host root belongs to UID 0 and is not group- or world-writable, then binds the host's top-level entries read-only in sorted order, preserving symlinks. It supplies private `/dev`, `/proc` and `/tmp` mounts and seals `/` with a non-recursive `--remount-ro`. The sandbox UID owns that root, so private files under `/tmp` have a trusted chain of ancestors. Ownership of host objects and the namespace UID map stay unchanged. The plan refuses an unsafe root or unreadable directory listing.

The deterministic argv explicitly retains the host network namespace and applies canonical `modify` mounts in policy order. Broad positive roots are mounted before denials. Just before each deny's mount, every writable directory above a denied path is bound onto itself, so it is a mount point that cannot be renamed aside. A bind covers what was mounted below it, so this happens per deny, after every mount that could cover those directories. A positive exact/subtree root is mounted after an earlier deny only when it is strictly nested beneath that denied root; equal or ancestor positives cannot mask the protection. This implements versioned-config and trusted runtime-store re-allows while unknown `.orbit` children remain read-only. When the activity cwd is the registered checkout, resolution withdraws the four live host-clock exceptions (auto-tasks, routines, `config.toml`, and resources) and appends their denies before the recovery and Git denies. A worktree-anchored profile keeps those exceptions on the worktree copy, and the Linux worktree goldens stay on that copy. A re-allowed file or directory must already exist because Bubblewrap cannot bind-mount a nonexistent child beneath a read-only parent; §7.1.1 covers how absent anchors are materialized, and a narrow re-allow that still cannot be mounted is returned on the plan's dropped-grant list rather than discarded. `/dev`, `/proc`, and `/tmp` are replaced with private minimal mounts, so `/tmp` is not a cross-worktree cache. For a profile that already grants some write, Cargo's shared download caches — `$CARGO_HOME/registry`, `$CARGO_HOME/git`, and the two `.package-cache*` locks — are bound writable before every policy mount, so a later deny still wins and a build can populate the host registry instead of failing `cargo fetch` on the read-only host mounts; an absent cache path is skipped because Bubblewrap cannot bind a missing source, and a profile whose `modify` rules are all negated gains no writable bind at all. This is the same grant the macOS profile emits. [ORB-12469] **Credential locations are masked, matching macOS.** After every policy and alias mount, each existing entry of the shared default credential list (`crates/orbit-exec/src/credential_paths.rs`: `~/.ssh`, `~/.aws`, `~/.config/gh`, `$CARGO_HOME/credentials{,.toml}`, the macOS keychain and browser-profile trees, and the default Linux browser-profile trees `~/.config/google-chrome`, `~/.config/chromium`, `~/.config/BraveSoftware/Brave-Browser` and `~/.mozilla/firefox`) is hidden from every confined child: a directory becomes an empty `--tmpfs`, a file is bound over with `/dev/null`. The macOS SBPL compiler and the brokered plugin backend consume the same list, so the platforms cannot drift. A symlinked location is masked at its real target, and an absent one is skipped because Bubblewrap cannot mount over a missing destination. The shared credential list covers standard browser profiles on macOS, known Snap and Flatpak trees, Firefox and Chromium-family channels under the default config directory and an absolute `XDG_CONFIG_HOME`. Custom profile locations outside these roots can remain readable. `~/.local/chromium-deps` is outside these roots and stays readable. The plan is refused rather than started with an incomplete mask when a masked location is also reachable through a second path (an alias bind mount) or when the plan grants a path inside one. This breaks no worker flow: commit, push, PR creation and owner-task transport run in the unsandboxed coordinator, and a claimed leaf hands its result back through step output instead of calling the owner over `ssh`. SSH-authenticated `git` and a `gh` the worker runs itself therefore do not work inside a confined worker on either platform. The read-only `github.*` tools still work: a nested `orbit` forwards them to the run's plugin broker, which runs `gh` on the host with the host's credentials and returns the tool's bounded, redacted output ([plugins/specs/agent-call-broker.md](../plugins/specs/agent-call-broker.md) §3, §4.4). Without a broker they are refused with `capability_denied`, naming the mask and the missing broker. [ORB-14017] Every other host read stays delegated.

The wrapper creates a fresh session, and parent-death cleanup remains enabled. Write-capable (implementer/unrestricted) Linux profiles also receive the host global `cache/` directory as a language-neutral extra write root so toolchain caches such as sccache can be shared without a mutable shared `CARGO_TARGET_DIR`, with `cache/bin` mounted read-only over it; reviewer profiles do not.

For a managed worktree whose activity cwd lies within a writable policy root, Bubblewrap binds that cwd at `/tmp/orbit-workspace`. This condition selects the workspace alias only. The build alias is independent: Bubblewrap binds `<cwd>/target` at `/tmp/orbit-build` only when the resolved policy also grants write access to `<cwd>/target` and the target is a real directory. If that grant is denied, the build alias is omitted and spawn does not create `<cwd>/target`. If the target is missing but writable, spawn creates it before mounting. An existing symlink is not followed, and a symlink or non-directory target entry omits only the build alias. A grant confined to a subdirectory below the cwd creates neither alias, so it cannot make ungranted siblings writable. The aliases let compiler caches that key on absolute paths hit across worktrees; those mounts live on the sandbox's private `/tmp` tmpfs and do not share a Cargo target directory. [ORB-11259]

When `<cwd>/target` is mounted at `/tmp/orbit-build`, the mounted target is a bind-mount root in the worker namespace, so its directory entry cannot be removed from inside the sandbox: emptying it succeeds, but `remove_dir` fails with `EBUSY`. The target directory is git-ignored, run-local, and reclaimed with the worktree, so agent contracts must not ask an agent to delete it or treat it as a leftover that blocks handoff. [ORB-12460]

The plugin mask comes after every one of those mounts, the stable toolchain aliases included, and before `--chdir`: `--ro-bind <sentinel> <tree>` for `state/plugins/`, `state/plugin-secrets/`, `state/decision-channels/` and `state/github-run-logs/`, then `--dev-bind /dev/null <file>` for an existing `clock.env` (a plain bind is mounted `nodev`, so `--ro-bind` would make the file fail to open with `EACCES` instead of reading empty) (an absent one is skipped, since Bubblewrap cannot mount over a missing path, and a non-regular file refuses the plan), so no earlier grant can expose a tree or the file again. Mounts in the sandbox are locked, so an agent's nested user namespace cannot unmount the mask. A mount hides one path, so the plan refuses to start if a tree or the file is also reachable through another: an alias bind of the plan's own (a tree under the managed worktree would reappear under `/tmp/orbit-workspace`), or a second host mount of the tree's filesystem that a top-level host bind carries, found in `/proc/self/mountinfo` and confirmed by device and inode. The same applies to what is mounted beneath a masked tree.

Linked worktrees whose `.git` file points into host `/tmp` restore only their canonical gitdir and common directory as read-only `--ro-bind-fd` mounts. Retained descriptors let Bubblewrap resolve those sources after `/tmp` becomes private, without exposing unrelated scratch. A pointer must be a small regular file, and a restored directory must hold a `HEAD`.

#### 7.1.1 Write-grant anchors are derived from the effective profile at each spawn

`spawn_linux_bwrap` prepares mount anchors immediately before compiling argv, from the same `ResolvedFsProfile` that compiles it. The grant set is every positive exact/subtree `modify` rule that is a narrow re-allow beneath an earlier deny and remains writable at its anchor after the full ordered rule list is evaluated. A later deny covering the anchor therefore prevents materialization, while a narrower deny below a writable subtree leaves the remaining subtree grant intact. Broad writable roots are excluded; they are host-owned and must already exist, so an absent one still fails closed at compile.

Linux runtime-store conveniences have a stronger source contract than ordinary
policy paths. Core resolves them beneath a canonical runtime root, creates
missing directory components with descriptor-relative `mkdirat`/`openat`
operations that refuse symlinks, and opens the final directory or regular
SQLite object. Engine retains those descriptors through dispatch. The actual
Bubblewrap plan uses inherited `--bind-fd` or `--ro-bind-fd` mount sources; the mutable pathname
is only the mount destination. Bubblewrap consumes its inherited child copies
of these setup descriptors rather than preserving them for the provider
process. The engine shares the runtime owner's existing authority handle rather
than creating a parent-side duplicate, and retains that shared handle until the
provider exits: closing a duplicate main-database descriptor in the host
process can release that process's POSIX SQLite locks and permit a second
connection to unlink the leased WAL/SHM objects. A path
replacement that prevents the descriptor grant from matching the final plan is
rejected before spawn. This assumes the already-open runtime-root object and
its ancestors cannot be remounted by an unprivileged concurrent writer; name
renames and symlink replacement below that object do not change descriptor
authority. The spawned-child guard releases its mount-plan ownership only
after supervision and process-tree cleanup; the runtime owner controls final
descriptor closure.

This descriptor handoff is Linux-only. macOS continues to compile Seatbelt
rules from canonical paths and other platforms reject a Linux Bubblewrap
executor. The generic path-only Bubblewrap compiler remains available for
ordinary policy rules and audit rendering; it is intentionally not a sanitizer
for mutable runtime sidecars.

The policy grammar is the explicit anchor-type contract: an exact rule denotes a file, while `<root>/**` denotes a directory subtree. Filename punctuation is never type evidence, so an extensionless exact rule materializes a file and a dotted subtree root materializes a directory without any hardcoded path inventory. An existing target whose filesystem type contradicts its rule fails closed.

Creation is confined to the canonical managed worktree, which is trusted and disposable. Every worktree-owned component is checked for symlinks before both existing- and absent-target handling, the resolved existing anchor (or newly created parent) must remain inside the canonical root, and files use create-new semantics. Anchors outside that root are the host's to create and are reported, not invented. Creating an anchor grants nothing new — the final effective profile already decided the path is writable — so this is materialization, not policy.

Two consequences follow from deriving at spawn rather than during `worktree_setup`. The grant set matches the profile the kernel will enforce, including the host-appended run roots that setup never saw; and it is recomputed for each provider launch, so a run whose needs grow does not depend on a snapshot taken before it started. After a failed Bubblewrap child, the executor inspects EROFS stderr that names an attempted path and evaluates that path against the same effective profile, replacing a generic nonzero-exit message with an Orbit-owned missing-grant or shadowing-deny diagnostic. Children that omit the path retain the generic failure. [ORB-10602] [ORB-10607] [Derive Linux sandbox write-grant anchors from the effective profile at each spawn](./4_decisions.md#derive-linux-sandbox-write-grant-anchors-from-the-effective-profile-at-each-spawn-1)

The policy syntax remains schema v2. Existing policies without `denyModify` exceptions retain their prior behavior. After installing a binary that carries a changed shipped default, `orbit init` refreshes the machine-global policy assets without changing executor sandbox selection or `allow_fallback`; `--force` is unnecessary and would reset shipped defaults, including executor sandbox settings, while preserving operator state and `[machine]`. Workspace policy can then narrow the refreshed host boundary but cannot expand its exception surface.

Existing matches of non-subtree negative globs are mounted read-only before spawn. Because mount namespaces cannot reject a matching filename created later, direct invocations with an overlapping non-subtree deny fail closed. A direct invocation also refuses an absent exact-path or subtree deny overlapping a writable root: Bubblewrap cannot mount that root before spawn, and the child could create it. Existing exact-path and subtree denies remain read-only mounts; absent denies outside writable roots do not block a direct invocation. An Orbit-managed single-writer worktree may run with snapshot expansion, followed by a post-run scan that rejects any newly-created forbidden match or deny root before downstream commit. A match that is a dangling symlink has no target to mount or grant: a managed run records the link's own contents in its snapshot, so creating the target or retargeting the link is a new match the post-run scan rejects outside run scratch, while a direct invocation refuses the deny; any other resolution failure still fails the plan. [F2026-10-712] Audit metadata records the effective backend, trusted wrapper, probe outcome, redacted effective argv, `write_enforced` or `write_delegated`, and the honest `read_delegated` boundary (credential locations aside, §7.1). [ORB-10552] [Use Bubblewrap for shipped Linux CLI write confinement](./4_decisions.md#use-bubblewrap-for-shipped-linux-cli-write-confinement)

Bubblewrap's private PID namespace also establishes a liveness-authority boundary. A nested
`orbit` command receiving both truthy `ORBIT_MANAGED_RUN_CONTEXT` and a non-blank
`ORBIT_RUN_ID` is a managed child, not an authority for its host pipeline worker. On runtime
open it skips only the opportunistic orphan scan: the host worker can be alive while invisible
inside that namespace. Top-level runtime opens and explicit host recovery surfaces retain their
normal reconciliation behavior. Do not weaken the PID namespace, enable bare fallback, or infer
that an invisible host worker is dead from inside a sandboxed child. [ORB-10557]

### 7.2 Linux host readiness on Ubuntu 24.04

Ubuntu 24.04 (Noble) enables AppArmor restriction of unprivileged user namespaces through
`kernel.apparmor_restrict_unprivileged_userns`. When `/usr/bin/bwrap` starts Orbit's probe,
Bubblewrap creates the private user namespace and configures its UID map. If AppArmor has no
narrow profile granting that operation to Bubblewrap, the kernel rejects the setup and bwrap
reports `bwrap: setting up uid map: Permission denied`. A present executable is therefore not
enough; the real namespace-and-mount probe in `probe_bwrap` must succeed.

The supported Noble remediation is the distro `apparmor-profiles` package's
`bwrap-userns-restrict` profile. The package provides it under
`/usr/share/apparmor/extra-profiles/`; copy it into `/etc/apparmor.d/` and load that copy with
`apparmor_parser -r`. The code block below installs and loads that copy, then runs a manual
namespace smoke. Check three layers separately, because each proves something different:

1. **Manual namespace admission.** The profile is visible to AppArmor and the manual smoke
   succeeds. That smoke runs `/usr/bin/bwrap` with its own generic arguments (`--ro-bind / /`),
   not Orbit's argv. It shows that the kernel admits the user namespace and its mounts on this
   host, and nothing about an Orbit launch.
2. **Conditional fresh base probe.** `orbit doctor providers --json` runs `probe_bwrap_fresh` for
   the invoking user: Orbit's `base_namespace_args` followed by `/bin/true`. It runs only when some
   executor definition has `sandbox: linux-bwrap`; otherwise every `sandbox_ready` is `null`.
   Dispatch uses the memoized `probe_bwrap` instead. A passing doctor result shows only that this
   user's base namespace and mount setup succeed. It does not compile any worker's mount plan.
3. **Resolved worker profile.** Each provider launch compiles a Bubblewrap plan immediately before
   spawn from that worker's resolved filesystem profile: its policy grants, materialized write
   anchors, toolchain aliases, masks and credential masks. Passing layers 1 and 2 does not establish
   that this plan mounts. Verify it with a real launch of the executor on the target profile, then
   read that launch's sandbox audit (`sandbox_backend`, `sandbox_probe_outcome`,
   `sandbox_write_enforcement` and the redacted argv). A plan that cannot be compiled fails that
   launch. An EROFS failure that names a path gets a missing-grant or shadowing-deny diagnostic;
   other failures keep the generic message.

```bash
sudo apt-get update
sudo apt-get install --yes bubblewrap apparmor-profiles
test -x /usr/bin/bwrap
test -f /usr/share/apparmor/extra-profiles/bwrap-userns-restrict
sudo install -m 0644 \
  /usr/share/apparmor/extra-profiles/bwrap-userns-restrict \
  /etc/apparmor.d/bwrap-userns-restrict
test -f /etc/apparmor.d/bwrap-userns-restrict
sudo apparmor_parser -r /etc/apparmor.d/bwrap-userns-restrict
grep -Fq 'bwrap-userns-restrict' /sys/kernel/security/apparmor/profiles
/usr/bin/bwrap --die-with-parent --new-session --unshare-all --share-net \
  --ro-bind / / -- /bin/true
```

To roll back only this host remediation, unload the packaged profile with
`sudo apparmor_parser -R /etc/apparmor.d/bwrap-userns-restrict`, then remove only the copied
`/etc/apparmor.d/bwrap-userns-restrict` file; leave the package-managed source under
`/usr/share/apparmor/extra-profiles/` intact. The manual smoke and the fresh base probe should then
fail again on a host where the global restriction is active, and repeating the copy-and-load
sequence restores the remediation.
Do not disable
`kernel.apparmor_restrict_unprivileged_userns` globally or install a broad unconfined profile:
those changes expand the user-namespace attack surface beyond Bubblewrap. Do not set
`allow_fallback: true` to hide a failed probe: it runs the provider without `linux-bwrap`,
which [refuse, not degrade](../../principles/07-refuse-not-degrade.md) rules out.

This subsection records the shipped Linux behavior from [ORB-10552] and the Ubuntu host rescue
documented by [ORB-10556] (which also cites the [ORB-10553] rescue context). No sandbox design decision changed, and this operational remediation
requires no new ADR.

---

### Git integrity and host recovery

On macOS and Linux, the host appends non-overridable Git write denials after
provider and runtime convenience grants. It discovers the registered and active
checkout's `.git` entry, its real gitdir and `commondir`. Those directories include refs,
rebase state and host recovery payloads at
`<git-common-dir>/orbit/worktree-recovery/<run-id>/attempt-<n>/`. Git inspection stays
readable; source files remain writable according to the activity profile.
On macOS these become terminal SBPL `deny file-write*` clauses covering the
`.git` pointer file and the complete gitdir/common-directory subtrees, including
config, attributes, hooks and future metadata entries. They follow the
worktree-anchored source grants as well as provider and runtime grants;
recovery checkouts receive the same protection.
Seatbelt matches pathnames and checks a rename against the moved entry only,
never its descendants, so a checkout renamed aside would carry its `.git`
pointer out of the deny. The SBPL compiler therefore also emits a terminal
`deny file-write*` `literal` clause for each existing writable ancestor entry
of every `modify` or `read` deny: beneath a positive `modify` rule or strictly
beneath a host scratch root. The active worktree, recovery checkout and
registered checkout can be neither renamed nor replaced, while new names beneath
them stay writable. A glob deny such as `**/.env` compiles to a regex that
reaches any depth below the directory above its first wildcard, so the compiler
also walks the writable part of that directory once per profile, finds each
existing match, and pins the match's writable ancestors up to it. A
subdirectory holding a `.env` therefore cannot be moved to host scratch and
back. A `modify` glob skips ancestors its own regex already denies; a `read`
glob pins them, since a read deny does not stop a rename. Matches created after
compile get no pins. The default credential denies and the agent mask pin every
existing directory above the paths they name, whether or not a rule grants it.
They leave out the host scratch roots, what is above those, and the
system-owned directories above the system keychains.

A read-denied match is not pinned itself: a `file-write*` deny would also deny
writing it, and would not stop moving a file out of it or swapping it with a
readable sibling by `renameatx_np` (`RENAME_SWAP`). Beside every
`(deny file-read* F)` (activity `read` denies, the default credential denies and
a plugin's read boundary) the compiler writes `(deny file-write-unlink F)` with
the same filter, after every write allow. Each of those moves needs
`file-write-unlink` on its source, so the denied entry and everything beneath it
stay at their names, while appending to a denied file or creating a name inside
a denied directory keeps the answer of the write rules. The cost: a read-denied
entry cannot be deleted or replaced by a rename onto it, so an editor that saves
a read-denied `.env` by rename fails. The plugin read boundary pins existing
writable ancestors of its denied trees with literal write denies, using the
plugin's modify rules and implicit directory grants. A plugin's own re-allowed
state tree stays out of the unlink deny, so it stays deletable where the plugin
may write it.

On Linux, the private `/tmp` mount hides host scratch, including metadata for a
primary repository located there. For linked checkouts the compiler resolves the
checkout's `.git` file and the gitdir's optional `commondir` pointer, including
relative paths, and restores just the metadata directories beneath `/tmp` with
read-only binds before policy mounts and credential masks. Separate gitdir and
common-directory roots are both retained; the primary checkout's files and
unrelated host scratch stay hidden unless explicitly granted by the profile.
Pointers that would restore host `/tmp` itself are refused.
Metadata paths containing symlinks, symlink entries inside metadata, and
special files or hard-linked metadata files fail closed before launch on both
platforms: a pathname deny or read-only mount cannot protect a writable alias
of the same inode. This deliberately does not support
local clones whose metadata is hard-linked into another repository.

One exception covers Git's own interrupted writes. Git creates an object, pack
or index under a `tmp_obj_*`, `tmp_pack_*` or `tmp_idx_*` name, links it to its
final name and unlinks the temporary one; a crash between the last two steps
leaves both names. Under the root's `objects/` directory a regular file with
several names is accepted when the scan finds every one of them inside that
directory. A name that is also reachable from outside `objects/` is refused, as
is any hard link elsewhere in the metadata. When the refused entry is a git
temporary name, the message says it is a leftover of an interrupted Git write
and to delete it and run `git fsck`. Any other hard link outside `objects/` is refused with its path and the remedy of replacing that name with an independent copy, since its other names are not counted; a hard-linked object with a name outside the store keeps the local-clone remedy. `orbit doctor` (row `git-protection`) runs
the same scan on the registered checkout, and `orbit run auto` and
`orbit run auto --pull` run it once before submitting a drain on a host with an
OS-sandboxed executor, so a refusing host is not admitted rather than failing
each claimed task into `blocked`. The subdirectories directly under `objects/`
(the loose-object fan-out holds nearly every metadata entry) are scanned on up
to eight threads, each against the directory identities pinned so far. For an
object store that stays unchanged during the scan, subtree results, identities
and link counts are folded back in `read_dir` order, preserving the same first
traversal refusal and acceptance of fully contained split names as a sequential
walk using that enumeration order. This guarantee does not define an order
independent of filesystem enumeration across runs. After a complete traversal,
a separate hard-link escape check compares the counted in-store names with each
inode's link count. If several inodes have names outside the store, the first
one reported comes from hash-map iteration, so its selection is not ordered by
traversal and may vary.

The sandbox reports a verified object-store link escape as a typed refusal.
Task-pilot records it as `git_object_link_escape` and holds the run before
provider launch. The run diagnostic carries the refused path and its remedy.
A scheduled pilot keeps its batch pending until a read-only scan of the
registered checkout succeeds; a scan that stops on another refusal or an I/O
error may not have reached the escape, so it is logged and the batch stays
pending. When the scan is clean, the routine releases the unfinished members
for fresh admission without spending retry budget. A drain whose pilot
encountered the hold keeps its proposals held, with the checkout remedy or the
scan failure as detail, until the same scan succeeds. Other metadata refusals keep
their existing failure classification.

Host Git operations can remove a transient entry such as `maintenance.lock`
between directory enumeration and inspection. Preparation restarts the whole
metadata scan on a descendant `NotFound`, with at most three attempts, and
requires a complete successful pass. It keeps directory device/inode identities
across attempts and checks the metadata root and its ancestors before and after
each pass. Missing roots, directory replacements, unsafe entries and other I/O
errors still deny preparation; repeated disappearance exhausts the bounded
retry rather than admitting an unstable traversal. This handles the pre-provider
`worktree_setup` failure in [ORB-13841], run `jrun-20261003-2101-c5`, without
changing the Git write-denial surface. That UI task needs an explicit retry
after the repair lands; this repair does not dispatch it.

The Linux compiler pins writable ancestor entries of existing denied paths as
mount points so they cannot be renamed aside. Beneath the private `/tmp` tmpfs,
Bubblewrap's automatically created mount parents would also be writable even
when no profile rule grants them. The compiler binds these ancestors read-only
before mounting writable children, preserving narrow task/audit grants without
allowing parent replacement or planted redirects. `/tmp` itself remains private
and writable for process scratch. For workspace mounts the compiler checks
the opened object's physical path and supplies its descriptor to Bubblewrap.
This binds the authorization check and the mount to the same object. It
replays the ordered policy overlays
at both stable workspace and build aliases, including clipping a containing
deny to an alias root. The build alias requires an allowed real `target`
directory. The compiler creates and opens it relative to the worktree
descriptor and passes the held directory to Bubblewrap. A symlink or other
non-directory entry leaves the build alias absent. These per-child namespace
mounts leave the host's filesystem permissions intact.

For an admitted stopped rebase, the host retains the original Git pointer,
open metadata-directory handles and hashes of all rebase instruction files in
memory. Before staging it rejects a different gitdir/common directory, replaced
directory inodes or changed recovery instructions, then checks the existing
commit/index/conflict set and live ownership/authorization. Scratch copies are
permitted as readable data but cannot substitute for this host checkpoint.
Only the host stages the resolved conflict paths, together with any companion
edits the provider made outside them (never `.orbit/` state), and continues
the rebase.

This protects the live invocation's in-memory checkpoint and Git destinations.
Durable recovery certificates also live in `job_run_states.pipeline_state_json` in
`<global-root>/orbit.db`. No agent sandbox is granted that database or its
sidecars: nested Orbit tools reach it only through the run's broker, so the
host is its only writer. Git mount tests do not establish database integrity.

The required live integrity fixture is explicit and fails on namespace denial:

```sh
cargo test -p orbit-exec --test sandbox linux_sandbox::kernel_git_metadata_integrity_through_original_and_build_aliases -- --ignored --exact --nocapture
```

Run it on an authorized Linux host where `/usr/bin/bwrap` can create user and
mount namespaces with the shipped probe flags. Deterministic compilation and
host-recovery fixtures do not establish kernel confinement; a nested runner's
namespace denial leaves this gate incomplete until host execution succeeds.

---

## 8. Process Supervision

Exec's runners supervise through `crates/orbit-exec/src/supervision/mod.rs::supervise`, which applies exec's policy to the shared supervisor, `crates/orbit-common/src/process/supervisor/wait.rs::SupervisedChild::supervise`. It drains stdout/stderr in background threads, writes stdin bytes when requested, installs Unix SIGINT/SIGTERM handling, and polls `child.wait_timeout` every `WAIT_POLL_INTERVAL = 100ms`. Clean exits still kill the process group to reap orphans. Parent signals terminate the group and report `exit_code = Some(128 + signal)` with annotated stderr; deadlines terminate with SIGTERM and append `process timed out`.

`OwnedChild::terminate_with_signal` (`crates/orbit-common/src/process/owned_child.rs`) is the termination layer; exec's grace period is `TERMINATION_GRACE_PERIOD` in `crates/orbit-exec/src/supervision/mod.rs`. The escalation policy:

1. Send `SIGTERM` (or the supplied signal) to the entire process group via `killpg`.
2. Poll `probe_process_group_liveness(pgid)` (orbit-common) for up to `TERMINATION_GRACE_PERIOD = 5 seconds`.
3. If the group is gone, return success.
4. Otherwise send `SIGKILL` to the group, then call `child.kill()` and `child.wait()` to reap.

`probe_process_group_liveness` treats pgid 0 and 1 as exited, reports a group whose only members are zombies as exited, and reports a group with a running member as alive. A group it cannot inspect is `Unknown`, which callers treat as alive so cleanup errs toward SIGKILL.

`SignalHandlerGuard` is RAII and refcounted: the first live waiter installs SIGINT/SIGTERM handlers and snapshots the previous `sigaction` structs; the last drop restores them and re-raises a captured signal so a long-running server's original handler (tokio `ctrl_c` / SIGTERM, or SIG_DFL) still runs. `SIG_IGN` is not re-raised. When the previous disposition is SIG_DFL, the process stderr is annotated with `process interrupted by signal SIG…` before `raise`, because the wait result is discarded as the process terminates. A process-wide mutex covers only that install/drop critical section — never `raise` — so concurrent `run_process` waits overlap. Each waiter registers its child's pgid in a lock-free table. The async-signal-safe handler stores the signal in shared `PENDING_FORWARD` state and `killpg`s every registered group. Each waiter loads that pending signal without consuming it and runs the ordinary termination path when one is present. Waiters whose pgid cannot be registered still observe it on the next poll, and a waiter that starts after the signal sees the same pending value, so neither can defer forwarding until normal completion.

Non-Unix builds can only kill and reap the direct child; process-group semantics do not apply on Windows, so orphan reaping is best-effort.

---

## 9. Test surfaces

Risk-weighted regression tests live in each crate's integration test tree,
not beside the implementations they guard ([T20260509-7]):

- `crates/orbit-policy/tests/policy/engine.rs` — `PolicyEngine::check` boundary
  semantics: positive read-rule matches return `allowed=true` with the rule
  recorded in `matched_rule`; modify paths outside any positive rule resolve
  to `allowed=false`; ordinary global `denyRead` / `denyModify` rules override
  profile-level positive rules under last-match-wins; an unknown profile name
  errors structurally (with the documented `unrestricted` exception); and the
  `matched_rule` field is populated for audit attribution. Traversal inputs
  such as `../secret.txt`, `src/../secret.txt`, and their backslash-normalized
  equivalents are rejected as `OrbitError::InvalidInput` for both read and
  modify checks ([T20260509-27]). The same surface proves host modify
  exceptions intersect profile authority, workspace exceptions cannot exceed
  the host surface, and later workspace denies still win ([ORB-10560]).
  The traversal cases live in `crates/orbit-policy/tests/policy/admission.rs`.
- `crates/orbit-exec/tests/sandbox/linux_landlock.rs` — both kernel-spawned
  integration tests and compile-only grant tests for the plugin boundary.
  Kernel-spawned cases exercise writes (and a standalone truncate), `/proc`
  isolation, TCP denial, and read-deny/caller-exclusion behavior through
  `spawn_under_linux_landlock_boundary`; they skip when the required ABI is
  unavailable. `a_bounded_child_with_deny_tcp_cannot_connect` distinguishes
  three branches: it returns (skips) when `probe_landlock()` reports
  Landlock unavailable; on a usable probe below `NETWORK_LANDLOCK_ABI` it
  asserts that spawning fails closed instead of spawning; and only at or
  above that ABI does it check the loopback connection, skipping that half
  when `python3` is not on the child's PATH. The kernel-spawned
  `a_write_root_inside_a_read_deny_reads_only_where_a_read_root_reallows_it`
  exercises one `read_denies` entry (`state/plugins`) with an empty caller
  exclusion vector: the explicitly re-allowed `state/plugins/own`
  read/write root stays readable, while its denied sibling
  `state/plugins/other`, a write root with no read re-allow, stays
  unreadable but writable. It does not exercise an intervening deny or a
  caller read exclusion; those limits are the separate production rule
  documented on `LandlockBoundary::write` in
  `crates/orbit-exec/src/linux_landlock/boundary.rs`, and the
  caller-exclusion half is separately exercised by
  `a_write_root_inside_a_caller_read_exclusion_cannot_read_the_excluded_tree`
  and `a_write_file_inside_a_caller_read_exclusion_cannot_read_that_file`.
  The `a_host_only_wildcard_exclusion_is_carved_out_of_the_tool_state_grants`
  case spawns a child to check a wildcard caller exclusion against a host
  tool-state grant.

  Compile-only cases inspect compiled grants or expect
  `OrbitError::InvalidInput`; they do not spawn a child or skip for ABI
  availability. They include `a_read_deny_is_carved_out_of_the_host_tool_state_grants`
  and the wildcard tests `a_wildcard_read_exclusion_through_a_symlink_prefix_is_carved`,
  `a_linked_wildcard_exclusion_walks_its_resolved_directory_as_a_path`,
  `a_wildcard_read_exclusion_beneath_a_regular_file_has_no_matches`,
  `a_wildcard_read_exclusion_beneath_a_symlink_loop_is_refused`,
  `a_wildcard_read_exclusion_without_slash_before_wildcard_is_refused`, and
  `a_wildcard_exclusion_covers_backslash_and_non_utf8_names_and_tells_siblings_apart`.
  They do not exercise a `proc.spawn` read boundary: `proc.spawn` inherits its
  enclosing worker's Bubblewrap/Seatbelt sandbox (§7.3), and the
  `proc_spawn_lockdown.rs` entry below covers that surface.
- `crates/orbit-exec/src/linux_landlock/tests/ruleset.rs` — the shared-crate
  ruleset tests (Linux only). They open a `cw-sandbox` `Ruleset` directly
  from grants compiled by `linux_landlock_boundary_grants`: a vanished
  enumerated grant is skipped when the ruleset opens, a missing named grant
  is refused, and shared-`TMPDIR` siblings found by walking the directory
  are readable while a denied store beneath a granted root stays unreadable
  to a confined child.
- `crates/orbit-exec/src/linux_landlock/tests/host.rs` — the host-grant
  tests (any platform). Grant compilation decides the host table without
  applying a ruleset: a tool-state variable naming `$HOME` itself or an
  ancestor (`/`) cannot widen `host_read_grants` so that, for example,
  `~/.ssh/id_ed25519` becomes readable.
- `crates/orbit-tools/tests/tools/proc_spawn_lockdown.rs` — the public
  tool registry: program-policy refusals, explicit environment admission,
  Git configuration-write refusals, and inherited parent reads. Without an
  enclosing OS mask, its children can read a benign host file, a `denyRead`
  match and an explicit path outside the workspace; there is no request-time
  filesystem read denial.
- `crates/orbit-exec/tests/sandbox/macos_spawn.rs` — trusted wrapper
  resolution ignores `PATH`: a macOS runtime fixture places a fake
  `sandbox-exec` earlier on `PATH` and verifies it is not executed
  ([T20260509-30]). The same suite checks the supplied child environment and
  runs its ignored PTY child under a real compiled profile.
  `crates/orbit-exec/tests/sandbox/macos_audit.rs` checks keychain deny/re-allow
  ordering, public CA reads versus synthetic private credentials, Cargo cache
  permissions, glob compilation and plugin-state masks against the kernel.
  `crates/orbit-exec/tests/sandbox/macos_provider.rs` covers the Copilot
  keychain carve-out through the exported compiler, and
  `crates/orbit-exec/tests/sandbox_profile_goldens.rs` records compiled SBPL
  clause emission. `crates/orbit-exec/tests/sandbox/macos_sandbox.rs` exercises
  masked reads/listings/writes and the granted write root against the kernel
  sandbox. The Codex CA regression additionally runs a real macOS wrapper,
  loads one certificate from the injected public PEM bundle, and proves
  synthetic Keychain material stays unreadable; platform-neutral fixtures pin
  explicit-variable precedence, missing-path errors, and the exact provider /
  backend environment boundary ([ORB-11406]).
- `crates/orbit-store/tests/store/file_store/policy.rs` — policy resource
  name tests (over `crates/orbit-store/src/driver/file/policy_def_store/`) reject traversal-shaped names such as `../x` before path
  construction and assert no file is written outside the policy store
  ([T20260509-28]).

macOS runtime tests skip where `sandbox-exec` cannot apply. Linux Bubblewrap
tests compile argv and exercise fail-closed/fallback behavior on every host;
kernel tests probe real `/usr/bin/bwrap` and skip with its concrete capability
failure when user or mount namespaces are unavailable. The Linux argv and
kernel cases also cover writable versioned `.orbit` paths versus protected
state, record, database/lock, and unknown paths ([ORB-10560]). The SQLite
allocator race test launches two child processes with distinct worktree roots against one
database/lock and asserts 100 collision-free dense IDs per artifact kind ([ORB-10596]).

---

## 10. Concerns & Honest Limitations

1. **CLI read policy is delegated.** Both shipped OS wrappers confine writes. Linux Bubblewrap keeps broad host reads apart from its explicit masks; macOS `sandbox-exec` applies configured read exclusions. `proc.spawn` inherits its worker's view and does not enforce a second activity read profile (§7.3).
2. **CLI tool allowlists are delegated.** The OS wrappers narrow writes, but Orbit still trusts Claude/Codex/Gemini/Grok harnesses for declared `tools:`.
3. **Provider state directories are trusted write roots.** Codex, Claude, and Gemini state dirs are outside the activity workspace and emitted unconditionally.
4. **Codex's own store list applies only without an OS sandbox.** The `--add-dir` roots name path-shaped runtime stores for Codex's `workspace-write` sandbox. An OS sandbox grants none of them, and a nested Orbit inside one reaches the stores through the run's broker.
5. **macOS provenance syscall allowances are private.** `vnguard` and `Sandbox`/67 mirror current Codex startup needs and may require review after OS changes.
6. **Legacy contexts can leave `fs_profile = None`.** Non-activity callers retain that compatibility shape. CLI-backed activities still export `ORBIT_ACTIVITY_FS_PROFILE` for the enclosing worker's policy context, but `proc.spawn` does not use it for a second child read check.
7. **No in-process `fs.*` enforcement remains.** A revived harness would need to rebuild the retired helper (or move enforcement below the tool layer) rather than rely on leftover builtins.
8. **Generic exec inherits the worker sandbox.** Activity-scoped `proc.spawn` does not inspect path arguments or impose Landlock (§7.3). A program policy is mandatory: asset load rejects an activity whose tools cover `proc.spawn` without either `proc_allowed_programs` or `proc_disallowed_programs`. The former keeps its exact legacy allowlist behavior, including `[]` denying every program; the latter refuses listed basenames and resolved paths while admitting other programs. The v2 activity tool context remains activity-scoped, so a missing program policy denies every program instead of degrading to allow-all ([ORB-10959], [ORB-11031], [ORB-13317]). The disallow list does not replace the enclosing worker's filesystem sandbox or plugin program grants.
9. **Symlink semantics are implicit.** `workspace_relative_path` follows symlinks and rejects out-of-workspace targets, but no spec states that invariant.
10. **Glob syntax is narrow.** Character classes, brace expansion, and POSIX bracket expressions are unsupported.
11. **Empty rule sets are safe but opaque.** A profile with only deny rules reports `matched_rule = "[]"` when none matches; a matching deny reports its pattern (§3).
12. **Signal handling is process-global.** SIGINT/SIGTERM dispositions are shared across concurrent waits (refcounted install, lock-free pgid fan-out). Every waiter reads the shared `PENDING_FORWARD` state without consuming it, so a waiter that cannot claim a pgid slot or starts after the signal still runs the ordinary termination path on its next poll.
13. **Linux `denyRead` has no generic child read boundary.** Linux Bubblewrap masks selected paths but does not enforce arbitrary unbounded `denyRead` globs for `proc.spawn`. A child can read a matching path if its enclosing worker can read it (§7.3). Landlock's name and inode limits apply to the explicit plugin boundary, which chooses Landlock, not to `proc.spawn`, which inherits its worker's sandbox.
14. **Workspace canonicalization errors collapse to denial.** A missing workspace root can surface as `PolicyDenied("path is outside workspace")` rather than a clearer root-missing error.

---

## Task References

- [ORB-10552] — Implement the shipped fail-closed Linux Bubblewrap write-confinement backend for CLI agents.
- [ORB-10553] — Clear normal-release layout lock metadata; supply the incident context cited by host-readiness docs.
- [ORB-10556] — Document the Ubuntu Bubblewrap/AppArmor prerequisite, verification and rollback.
- [ORB-10557] — Prevent a sandboxed child from treating its invisible live host pipeline as orphaned.
- [ORB-10560] — Permit only explicit versioned `.orbit` configuration beneath the default protected boundary.
- [ORB-10596] — Add a narrow managed-worktree mount for executor-authored Proposed ADRs and a collision-free shared ID allocator; the ADR tools and mount are since retired.
- [ORB-10602] — derive write-grant anchors from the effective profile at each spawn; remove the hardcoded target inventory and the context-file materialization gate.
- [ORB-10607] — Enforce final-policy grant preparation, anchor kinds, containment and failed-write attribution.
- [ORB-10738] — Retire unused agent tools and make VCS/PR pipeline operations private.
- [ORB-10801] — Retire the in-process agent backend and make job runs asynchronous.
- [ORB-10828] — Retire the registered filesystem read and delete builtins.
- [ORB-10833] — Retire remaining unregistered filesystem builtins and their private policy helpers.
- [ORB-10959] — Fail closed when an activity exposes proc.spawn without a program policy.
- [ORB-11031] — Apply the explicit child environment and activity policy to proc.spawn; later read enforcement is superseded by the later inherited-sandbox change.
- [ORB-11055] — Grant nested Orbit tools the narrow global audit-store write root.
- [ORB-11066] — Separate managed registry routing from explicit data-root bootstrap.
- [ORB-11069] — Compose task-required tools with activity baselines while retaining other admission checks.
- [ORB-11117] — Preserve authoritative workspace routing across nested managed tool calls.
- [ORB-11259] — Add shared compiler-cache roots and stable build aliases without a shared target directory.
- [ORB-11376] — protect checkout-local runtime identity from managed-agent writes and add exact-registration recovery.
- [ORB-11406] — Preserve Codex public CA trust under macOS keychain restrictions.
- [ORB-11514] — Implement the earlier Linux proc.spawn read boundary, subsequently replaced by inherited worker confinement.
- [ORB-12460] — Keep ignored build mounts out of the worker cleanup obligation.
- [ORB-12469] — Grant shared Cargo download caches to write-capable sandbox profiles.
- [ORB-12736] — Enforce plugin grants and sandbox exec/MCP backends with versioned envelopes.
- [ORB-13317] — Allow ordinary development programs through shipped activity program denylists.
- [ORB-13458] — Preserve read-only profiles when appending macOS runtime convenience grants.
- [ORB-13689] — remove the extra `proc.spawn` read sandbox on Linux and macOS and inherit the enclosing worker boundary.
- [ORB-13800] — Keep process inspection on a pinned source checkout while preserving owning task routing.
- [ORB-13841] — Supply the UI run incident that exposed disappearing Git metadata entries.
- [ORB-14017] — run the read-only `github.*` tools of a confined worker on the host through the run's plugin broker.
- [ORB-14538] — Restrict Codex side-write roots to validated runtime stores.
- [ORB-15117] — Apply worktree-anchored macOS modify rules and retain terminal host-clock denies.
- [ORB-19224] — Defer `orbit plugin test` inside a macOS worker to the claim host's replay instead of failing every case on the nested Seatbelt refusal, and type the refusal `validation_route_unavailable`.
- [ORB-20350] — Keep nested Landlock write grants from reopening caller read exclusions.
- [ORB-24077] — Keep file-scoped workspace `state/semantic.db*` grants with the global task-store grants so read-only profiles index resident task writes, and degrade read-only fallback opens to an open-time warning.
- [T20260427-51] — wrap cli-backend agent invocations in `sandbox-exec` on macOS with inner-flag neutralization for codex/gemini.
- [T20260508-13] — add `$HOME/.claude.json{,.lock,.tmp.<pid>.<ms_ts>}` sibling allows to the macOS sandbox profile so Claude can persist its main settings file.
- [T20260509-27] — Reject parent traversal through the public policy-check boundary.
- [T20260509-28] — Validate policy and executor resource names as safe file stems before file-store path construction.
- [T20260509-30] — resolve `sandbox-exec` from trusted absolute locations rather than inherited `PATH`.
- [T20260509-7] — Add `PolicyEngine::check` boundary tests and macOS sandbox `denyRead` / realistic agent-loop profile tests.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.
