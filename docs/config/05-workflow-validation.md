---
type: context
summary: "How to configure validation commands, build output, incremental builds, PATH, required validation, and post-sync checks."
reader: "a workspace owner configuring validation"
question: "how do I configure validation commands, build output, incremental builds, PATH, required validation, and post-sync checks?"
created_date: 2026-11-27
---

# Workflow validation

Configure validation by setting `workflow.required_validation_commands`, `workflow.post_sync_check_commands`, `workflow.unlocked_path_validation_commands`, and `[workflow.validation_env]` (`path` and `build_output_env`) in workspace configuration; when `build_output_env` is configured, Orbit disables Cargo incremental compilation (`CARGO_INCREMENTAL=0`) for host validation that binds managed output, and without a binding it leaves the variable unset.

Required validation runs configured commands on the candidate, the proposed tree for delivery. A pipeline is the sequence of steps that delivers it; a drain admits and runs tasks. When validation fails, flakes, or hits a hold, see [Validation holds and failure handling](30-validation-holds.md).

**On this page**

- [Choose validation settings](#choose-validation-settings)
- [Set the validation environment](#set-the-validation-environment)
- [Workspace build output](#workspace-build-output)
- [Incremental compilation](#incremental-compilation)
- [Agent sessions share the configured PATH](#agent-sessions-share-the-configured-path)
- [Required validation](#required-validation)
- [Post-sync build check](#post-sync-build-check)
- [Revalidating an unlocked-path repair](#revalidating-an-unlocked-path-repair)
- [Where the other questions went](#where-the-other-questions-went)

## Choose validation settings

Each setting defaults to an empty list. Set the commands in the workspace configuration.

| Setting | What it controls |
|---|---|
| [`workflow.required_validation_commands`](#required-validation) | Checks the delivery pipeline runs on the candidate. |
| [`workflow.post_sync_check_commands`](#post-sync-build-check) | Build checks after a rebase onto new base commits. |
| [`workflow.unlocked_path_validation_commands`](#revalidating-an-unlocked-path-repair) | Checks used for a qualifying repair confined to unlocked paths. |
| [`workflow.validation_env.path`](#set-the-validation-environment) | Toolchain paths prepended to the resolved PATH. |
| [`workflow.validation_env.build_output_env`](#workspace-build-output) | Variables bound to managed host build output. |

<a id="workflowvalidation_env--the-toolchain-required-validation-runs-with"></a>

## Set the validation environment

```toml
[workflow.validation_env]
path = []
```

| Key | Default | What it does |
|---|---|---|
| `workflow.validation_env.path` | `[]` | PATH entries to put ahead of the resolved PATH. A leading `~/` expands to `HOME`. Agent sessions get them too ([below](#agent-sessions-share-the-configured-path)). |
| `workflow.validation_env.build_output_env` | `[]` | Output environment variable names to bind to managed host output for required validation and host evidence; see [build output](#workspace-build-output). |

Required validation commands and `local_shell` workflow steps run in this environment over the [allowlisted agent environment](10-execution.md#executionenv--the-agent-subprocess-environment), so a drain started from a minimal PATH (a service manager, `env -i`, SSH) still finds the toolchain.

Orbit also sets `PYTHONDONTWRITEBYTECODE=1` for required validation commands and `local_shell` steps, commands launched through the agent process tool `proc.spawn`, and provider agent sessions in every lane (implementer, before-PR reviewer and before-landing reviewer). On each route, Orbit supplies `1` when the value is unset or empty and preserves an explicit nonempty value. Python then avoids writing `.pyc` files and `__pycache__` directories into delivery worktrees.

Required validation commands and provider agent sessions also default `PYTHONPYCACHEPREFIX` to invocation-owned temporary scratch. This keeps automatic caches out of the checkout when a command enables bytecode writes. Orbit preserves a nonempty prefix admitted by the environment policy and cleans up its own scratch after the invocation. Files written into the checkout follow the usual Git candidate and clean-worktree rules.

### How Orbit finds the toolchain

**Probe.** The shell is the account's user-database shell, else `$SHELL`, else `/bin/sh`. Orbit always runs `<shell> -i -l -c …` (login profiles plus interactive rc files: `~/.zshrc`, or `~/.bashrc` when the bash login profile sources it), falling back to `<shell> -l -c …` on startup failure, nonzero exit, timeout or a missing environment marker. Stdin is null; output before the marker and stderr noise on success (bash's job-control warning) are ignored.

Each attempt is limited to 10 seconds; the whole outcome, fallback included, is cached two minutes. Only `PATH` and the toolchain allowlist cross: `CARGO_HOME`, `RUSTUP_HOME`, `GOPATH`, `GOROOT`, `GOBIN`, `JAVA_HOME`, `PYENV_ROOT`, `NVM_DIR`, `VOLTA_HOME`, `PNPM_HOME`, `BUN_INSTALL`, `HOMEBREW_PREFIX`, `HOMEBREW_CELLAR`, `HOMEBREW_REPOSITORY`.

**Recorded.** Each validation log and step output records `validation_env`: the PATH; its `source` (`config` when `path` has entries, else `login_shell` when the probe returned a PATH, else `launcher_fallback`); the shell and any probe error; `probe_mode` (`interactive_login` or `login`, else null); and `fallback_reason` (why interactive startup failed when login-only succeeded, else null). When both probes fail, `login_shell_error` holds both.

**Diagnostics.** `orbit doctor`'s `validation-env` row shows the probe mode, fallback, PATH and the `python3`, `git` and `make` it finds, and warns (advisory) on a fallback or an earlier PATH entry shadowing a different executable (`/usr/bin/python3` before `/opt/homebrew/bin/python3`); duplicates and symlink aliases count once ([health checks](../runbooks/RB-10-health-checks.md#validation-env)). While required commands are configured, `orbit run auto`, `orbit run ship`, and Model Context Protocol (MCP) `orbit.workflow` action `auto` (`status`, `start`) and `orbit.workflow` action `ship` warn when the shell cannot be probed.

Readiness snapshots (CLI, dashboard and MCP drain status) reuse the advisory `validation_env_warning` across processes for two minutes in the local checkout’s `.orbit/state/validation-env-warning.json`. The key includes the launcher environment, shell, validation policy and Orbit version; environment or policy changes invalidate it immediately. Profile edits become visible as the process probe cache and diagnostic cache expire. Missing, invalid or unwritable cache files fall back to normal resolution.

This cache holds only the warning, never the environment used to run validation or submit a drain.

## Workspace build output

`workflow.validation_env.build_output_env` maps each listed variable to one managed, absolute host output directory. Commands must honor it, directly or through their build-tool configuration. There is no toolchain-specific default. An empty list allocates nothing and leaves inherited variables unchanged; command output is then owned and cleaned according to the command's own configuration, not this contract.

For this Rust repository, merge [the repository configuration example](../../config/orbit-workspace.toml) into the owner's ignored `.orbit/config.toml` during the separate operator rollout:

```toml
[workflow.validation_env]
build_output_env = ["CARGO_TARGET_DIR"]
```

A non-Rust workspace can select its own locator and consume it in a required command:

```toml
[workflow]
required_validation_commands = ['sh scripts/validate.sh']
[workflow.validation_env]
build_output_env = ["DIST_DIR"]
```

Create the example validation script in that workspace to invoke `cmake -S . -B "$DIST_DIR"` and `cmake --build "$DIST_DIR"`. Orbit supplies no Cargo variable to that workspace. Multiple listed variables refer to the same directory; commands can use subdirectories below it to separate outputs. Arbitrary placement outside managed host state is not supported by this contract.

### Binding precedence and reserved names

**Precedence.** Settings resolve built-in `[]`, then global, then workspace. An explicit workspace list replaces the global list, including `[]`. Names are trimmed, deduplicated and sorted, and must be shell environment identifiers. Execution identity variables (`PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TMPDIR`, `TMP`, `TEMP`, `PWD`, `OLDPWD`) and `ORBIT_` variables are reserved, case-insensitively for portability. After allowlist and login/PATH resolution, configured bindings replace inherited values, even non-empty ones.

They are applied only to host required-validation/replay/evidence commands, including baseline and recovery/reconciliation, never to agents or ordinary `local_shell` steps. A command that overrides the binding or ignores it gives up output isolation; configure such a command to consume the locator before admitting it as required validation.

### Where build output goes

**Placement and provenance.** On every platform, configured output is `<primary-repository>/.orbit/state/host-validation-targets/<sha256(canonical-source-checkout)>`. The primary repository is derived from the Git common directory; redirects in managed output path components are refused. This host execution context stays outside the worker's writable build areas. Different canonical source checkouts cannot share compiled paths; repeated host checks for the same source may reuse output. Records carry `build_output.env`, `directory`, `source` and `context: "host"`; an unconfigured run has empty `env` and null directory/source.

Baseline cache schema 12 includes the bindings in its key, retaining prior records rather than certifying this contract with old results. Recovery fingerprints also include the bindings.

### Cleanup and rollout

**Cleanup and transition.** The existing host-validation-targets layout, source keys, run attribution, base-cache locks and scratch lease lineage stay unchanged. The [descriptor-bound collector](../runbooks/RB-24-worktree-reclaim.md#host-validation-output) runs on native Linux and macOS and continues to reclaim eligible historical and new output after its checkout disappears; active, leased and ambiguous output stays. Host output on other platforms remains isolated but this collector is not available there. Retain it for operator maintenance; do not infer deletion authority from its hash.

No old output, failed-run logs or audit evidence is migrated or deleted by config resolution. Before deploying this runtime to a Rust workspace, install the explicit binding in its owner configuration, preserving existing settings; restart/upgrade active clients only through the supported operator procedure. Existing clients keep the same valid source-keyed output namespace. An unconfigured new client no longer receives the old implicit Cargo policy. Live rollout and storage verification are separate operator work.

## Incremental compilation

A host validation target is keyed by its checkout and is built once per candidate, so Cargo's incremental cache there is write-only. When a binding is configured, required validation, host replay, detached evidence, baseline reruns and recovery set `CARGO_INCREMENTAL=0` on the child, replacing any inherited value. The variable is applied where Orbit spawns the command, not by the repository Makefile. There is no opt-out: `workflow.validation_env.cargo_incremental` was removed [ORB-22808] and is now an ordinary unknown setting.

With no binding, Orbit does not set the variable. An incremental directory already in a target is left in place; later builds do not add to it. Baseline result identity is unchanged: the setting changes compiler writes, not command results.

## Agent sessions share the configured PATH

A reviewer that resolves a different `python3` or `make` than host validation reports checks red that the host then refutes. So every agent session — the implementer's and reviewer's provider CLI, and the commands it runs through `proc.spawn` — starts with `workflow.validation_env.path` ahead of its [allowlisted](10-execution.md#executionenv--the-agent-subprocess-environment) PATH. The entries are prepended, since the rest of PATH still has to find the provider CLI.

Every other entry of the resolved required-validation PATH, including what the login-shell probe found, is appended when the session's PATH lacks it, so a reviewer finds each tool required validation finds without building a PATH wrapper by trial. Appending keeps the session's own order deciding which copy runs; toolchain locators such as `CARGO_HOME` still come only from the allowlist. Implementer and reviewer sessions share this one environment.

Settlement does not rerun a disputed check in the reviewer's environment: host validation stays the reference.

Codex runs each tool command through the user's shell as a login shell (`zsh -lc`) by default, and the profiles it rereads can reorder PATH: on macOS `/etc/zprofile` runs `path_helper`, which moves inherited entries behind `/etc/paths`, so `/usr/bin/python3` (3.9) would win over Homebrew's. While `path` has an entry, Orbit starts Codex with `--config allow_login_shell=false`.

Its commands then run in a non-login shell (`zsh -c`, which still reads `~/.zshenv`) with the composed PATH, and Codex refuses a model request for a login shell. No `~/.zprofile` change is needed. In exchange, Codex commands no longer see variables only `~/.zprofile` or `~/.zlogin` sets; their PATH entries still arrive through the appended validation PATH.

List a toolchain directory in `path` when its copy must win over the launcher's; after the session's PATH Orbit appends `~/.local/bin`, `~/.orbit/bin`, `~/.cargo/bin`, `~/bin`, `/opt/homebrew/bin` and `/usr/local/bin` when absent. With `path` empty, Codex keeps its login shell. Claude Code runs commands in a non-login shell and keeps the composed PATH.

Another provider whose shell tool starts a login shell rereads profiles; check it with `zsh -l -c 'command -v python3'` against `orbit doctor`'s `validation-env` row, which warns when an agent session would resolve `python3`, `git`, `make` or `cargo` to a different executable than required validation.

## Required validation

`task_pr_pipeline` and `task_local_pipeline` run `workflow.required_validation_commands` on the exact candidate before push or merge and attach each command's log to the task.

Commands run sequentially in list order, and the first failing command fails the step, so put cheap gates before long test suites ([rollout](../development/validation-and-ci.md#change-the-list)).

### Implementer and pipeline checks

A [claimed leaf](../runbooks/RB-38-claim-recovery.md#claim-inspection-and-manual-recovery) is a task executed on a follower host for its owner.

These pipelines and the claimed leaves set `final_validation` on their implementer's input, and its envelope lists the commands this validation will run as `task.final_validation_commands`: this host's list, or the owner's list a claim captured. For a diff the implementer leaves those to the pipeline, but still runs before handoff each pre-handoff check the workspace guide requires (such as `make ci-guards`) even when the list names it, plus focused checks and every workspace check the list omits.

A pre-handoff run does not count as pipeline final validation. The implementer records the two phases in its task execution summary: each pre-handoff command's actual outcome under the pre-handoff phase, and each listed command as `not_run` under the pipeline final-validation phase ([contributor guide](../development/validation-and-ci.md#how-a-managed-implementer-treats-the-list)). The logs this validation attaches to the task remain the record of committed-candidate validation. A clean no-op or already-landed handoff skips this validation, so its implementer still runs every required command.

The field is absent for an empty list, for a claim whose admission captured no owner gates (it validates against this replica's copy, which the owner may refuse), and outside these pipelines, such as a manual or direct run; the implementer then runs every check itself.

### Checks after conflict recovery

The PR pipelines also pass that handoff to conflict recovery at `sync_base`. The executor proves a later resolved deterministic validator with the same task, run and worktree bindings and the synchronized base. Its guard must be unconditional or shared with the rebase, and its checkpoint must not skip execution. A copied flag or activity name without that continuation, an unknown compound continuation, or nested recovery keeps advisory checks.

Claimed recovery also requires this run's trusted worker binding and the failed rebase's rendered task/run identity to agree with it. Recovery keeps focused resolution checks and commands outside the captured list. The host validates after the final rebase continuation and base chase; if the base absorbs the candidate, `git_rebase` runs and attaches those commands before no-diff settlement instead. Standalone and later completion recovery keep their advisory validation.

A new head invalidates old evidence normally; this handoff adds no validation cache. A repair that changed only unlocked paths may run a narrower list instead ([revalidating an unlocked-path repair](#revalidating-an-unlocked-path-repair)).

### Other validation cases

| Situation | Where to look |
|---|---|
| Validation fails | [Failure handling](#validation-failure-handling) |
| A follower hands off a candidate | [Distributed handoffs](#distributed-handoffs) |
| A task has no diff | [No-diff tasks](#no-diff-tasks) |
| A failed run is resumed | [Resumed candidates](#resumed-candidates) |
| The command list is empty | [Empty command list](#empty-command-list) |
| Host commands write build output | [Build output bindings](#build-output-bindings) |

#### Validation failure handling

A failure goes to step recovery, except a [missing tool](30-validation-holds.md#missing-tools-block-the-task) or a failure the base shares ([held](30-validation-holds.md#a-red-base-is-held-not-blocked) until the command passes on a new base tip). [Network-inconclusive](30-validation-holds.md#network-flakes-are-rerun) failures are rerun first.
#### Distributed handoffs

Distributed handoffs must carry exact-candidate validation matching the owner's list. A before-PR claim also freezes the list in the owner's review contract at admission; a later owner change refuses the handoff rather than replacing the snapshot.

#### No-diff tasks

A `no-diff-expected` task with a clean tree runs none of these commands, as the owner's pipelines skip `validate` for the tag. A claimed one hands off a `NoDiff` skip with no validation logs; the owner accepts it only while its own copy of the task keeps the tag. A clean tree that proves itself with `no-diff.json` or `already-landed.json`, and a tagged task that produces a diff, still validate.

#### Resumed candidates

Re-running a task whose failed run preserved a candidate from `commit` or later runs the commands on that candidate over the new base, to decide whether implementation runs at all. A candidate preserved from implementation or earlier always returns to the implementer ([re-running a task](../../crates/orbit-core/assets/skills/orbit-orchestrate/references/workflows-preserved-candidate.md#re-running-a-task-with-a-preserved-candidate)).
#### Empty command list

An empty list runs nothing, including on claimed handoffs; the other handoff guards still apply. The one exception is a candidate `sync_base` rewrote while [`workflow.post_sync_check_commands`](#post-sync-build-check) is set: those checks still run and attach receipts, so an empty required list does not mean an empty receipt list there.
#### Build output bindings

Required validation, host replay, detached evidence, baseline reruns and recovery use the workspace's [build output bindings](#workspace-build-output). The runtime allocates no build output by default. Configured bindings isolate host output from worker builds, and logs record `validation_env.build_output`.

### Sandbox deferrals

An implementer whose affected-test gate passed with only deferral notices of sandboxes its lane refuses hands that gate off instead of failing, by naming the validation summary the gate wrote; Orbit derives the `deferred_sandbox_validation` record from it and runs each notice kind's probe in the implementer's lane itself [ORB-15516].

The notices identify the refused sandbox:

| Notice | Where it appears |
|---|---|
| `DEFERRED: agent lane sandbox cannot nest Bubblewrap:` | Linux [ORB-15287] |
| `SKIP: sandbox-exec cannot apply a profile:` | macOS, including a claimed implementer's nested Seatbelt [ORB-15409] |
| `DEFERRED: ps denied:` | A claimed implementer on macOS whose sandbox refuses to exec `ps` [ORB-15587] |

One record may defer several kinds, such as a Mac claimed leaf's Seatbelt and ps-denied notices together, when every kind's probe refuses [ORB-15692]. The gate must be a required command or a `review.baseline_commands` entry.

A required `orbit plugin test` is such a gate inside a macOS worker: given `ORBIT_VALIDATION_SUMMARY`, `ORBIT_VALIDATION_GATE` and `ORBIT_VALIDATION_BASE`, it defers each case with the Seatbelt notice instead of starting the backend, and without them it fails `[validation_route_unavailable]`, which recovery treats as a validation-environment failure ([policy-sandbox design](../design/policy-sandbox/2_design.md#the-plugin-backend-boundary)) [ORB-19224].

Validation runs it after the required commands, outside the agent sandbox (a claim's `claim_validate` on its claim host, before publication), on this run and on a resumed candidate: a pass that still prints any of these notices holds the candidate as a `validation_environment` failure, and a run that reports no executed tests is refused ([development guide](../development/deferred-sandbox-validation.md#how-orbit-replays-the-gate)). The legacy `DEFERRED: bubblewrap unavailable:` spelling is accepted only in older recorded evidence.

### Criteria checked after deployment

An implementer may hand off a criterion the [task pilot](24-workflow-budgets-and-pilot.md#set-when-a-task-is-piloted-again) typed `post_deploy` (evidence only the deployed build on a named host can produce) as `owed_criteria`, naming the host, measurement command and target, instead of failing. The implement step admits each against the pilot's finding and refuses any other owed criterion; a claimed handoff carries the list, and the owner admits it again on acceptance.

The delivery runs these commands, review and landing as usual, then settles in `review` even under `--complete` or `workflow.distributed_completion = "done"`, until an operator records every outstanding criterion met with a `post-deploy: met <N>` comment (a `post-deploy: failed <N>` measurement keeps it outstanding). The newest owed declaration is authoritative; missing or unreadable contents, or a non-automation writer, refuse completion, landing, post-deploy recording and task show rather than reuse an older declaration.

Claimed landing reads persisted obligations, so a repair or replacement handoff that omits `owed_criteria` preserves any earlier owed or failed criterion. Owed or failed criteria also refuse ordinary task updates to `done`, approval, desktop review completion, automation and final recovery; every owed criterion must be recorded `met` before completion. The human `--force`/dashboard force override remains available and records a `forced` status event without changing the measurement record ([task-execution reference](../../crates/orbit-core/assets/skills/orbit/references/task-execution-post-deploy.md#criteria-owed-after-deploy)).

Any other criterion an implementer hands off unmet or only partly met goes in `unmet_criteria`.

A report whose only partial is owed to `bubblewrap_tests` is eligible for native pre-merge candidate selection, as are reports whose partials are owed only to `required_checks` or `merged`. That eligibility does not mean the PR is ready to merge. Before requesting a merge, Orbit must verify hosted Linux evidence for every named test on the current head; absent or stale evidence, or a pass that omits a named test, prevents the merge (direct landing refuses and auto-landing skips the candidate).

A `--complete` run or `workflow.distributed_completion = "done"` owner landing keeps the task in `review` for a person while any reported criterion stays unmet or unobserved, or the newest report cannot be read; a `partial` whose `owed_to` evidence (`required_checks`, `merged` or `bubblewrap_tests`) the route observed on the landed PR head is recorded met by the pipeline instead — `bubblewrap_tests` counts when hosted Linux evidence proves the named tests on that head with all required checks explicitly passed — while independent holds such as outstanding post-deploy criteria or `completion.hold` rules still keep the task in `review` ([unmet criteria hold](11-review.md#unmet-criteria-hold)). `base_ci` is never observed.

## Post-sync build check

A rebase onto new base commits can merge without a conflict and still leave a tree that does not build: the base may add code that uses a type the candidate changed. A required list such as `make ci-guards` compiles nothing, so the broken head would be pushed. Set `workflow.post_sync_check_commands` to the build checks that catch it:

```toml
[workflow]
post_sync_check_commands = ["scripts/build-budget.py -- cargo check --workspace --all-targets"]
```

The command runs through a plain shell, which does not enter the host-wide build budget on its own. This repository wraps its check in `scripts/build-budget.py --`, so the compile waits for a shared slot and still returns Cargo's exit status. A workspace without such a wrapper names its own admission command here.

When `sync_base` rewrote the branch onto new base commits (`rewritten` in its output, also on a recovery or resumed run and on a completion-time rebase that is re-reviewed), the `validate` step runs these commands before `workflow.required_validation_commands`, under the same runner, environment and build output bindings. A failing check fails the step with its output and the attached log, so it goes to step recovery and nothing is pushed; a failure the base shares is a [`baseline_red` hold](30-validation-holds.md#a-red-base-is-held-not-blocked).

A check the required list also names runs once, at its post-sync position ahead of the required-only commands.

| Situation | What runs |
|---|---|
| Branch already on its base (`rewritten` false) | No post-sync checks run, so the cost is paid only after a real rebase. |
| Completion re-review | Both rounds check a rewritten head before republication, whether or not the reviewer committed a repair. A round whose head is unchanged and not rewritten records `skipped_unchanged_candidate` and builds nothing. |
| Setting unset or `[]` | Nothing is added. Orbit supplies no toolchain default: name the workspace build check and keep it under its build budget. |
| Prose-only [light delivery](04-workflow-tags.md#light-delivery-skip-review-and-skip-validation) | Validation is still skipped. |
| Rewritten candidate qualifies for [unlocked-path narrowing](#revalidating-an-unlocked-path-repair) | Applicable post-sync checks run ahead of `workflow.unlocked_path_validation_commands`. |
| Claimed leaf | `claim_validate` validates it; this check does not run yet. |

### Post-sync check receipts

Each executed check has its own host-written receipt, ahead of the required ones in order, even when `workflow.required_validation_commands` is empty. A retry of a transient pull-request read on the unchanged published head authenticates that whole ordered list, so a rewritten head is checked against the post-sync receipts as well as the required ones; the captured completion policy binds `workflow.post_sync_check_commands`, and a changed list or a missing or mismatched receipt keeps the governed recovery route ([completion retry](../runbooks/RB-26-resume-and-replay-runs.md#an-unchanged-published-completion-observation)).

---

## Revalidating an unlocked-path repair

A conflict recovery, step recovery or final recovery that only reconciled prose need not rerun the whole required list. Set `workflow.unlocked_path_validation_commands` to the commands such a candidate needs instead, for example the docs and formatting gates:

```toml
[workflow]
unlocked_path_validation_commands = ["make ci-fast"]
```

When required validation runs on a candidate, Orbit compares the candidate's tree with the last tree this run passed the full `workflow.required_validation_commands` list on. If every changed path matches `workflow.unlocked_context_paths`, only these commands run (after any applicable `workflow.post_sync_check_commands` when base synchronization rewrote the head). Any other change runs the full list, for example a rebase onto a base that brought a code change, because that combination has never been validated.

The decision rests on the tree diff alone, never on what an agent reports it changed.

| Situation | What happens |
|---|---|
| Full validation passes | It becomes the comparison point. A narrowed pass does not, so successive prose repairs are compared with code that passed the full list. |
| Another process resumes the run, a claimed leaf runs, the required list changes, or this is the first validation | The full list runs. The comparison point lives in the validating Orbit process's memory, where an agent cannot write it. |
| Full list is empty, with no deferred-sandbox replay | No comparison point is recorded, so the unlocked-path commands never run. A rewritten candidate runs only applicable post-sync checks; any other candidate runs nothing. |
| Unlocked-path commands are unset or `[]` | Every candidate runs the full list, as before the setting existed. |

Each validation log and the step's output record `validation_scope`. It holds `kind` (`full` or `narrowed`), `reason`, the `tested_tree`, and, when trees were compared, the `validated_tree` and `validated_head` with the changed paths. A narrowed record also lists the `required_commands` it stood in for, so review and landing can audit the substitution. Completion evidence that requires the full list does not accept a narrowed pass.

## Where the other questions went

These questions have their own page. Each old section of this page links to [Validation holds and failure handling](30-validation-holds.md), and its old anchor still works.

| Old section | Page that answers it |
|---|---|
| <a id="missing-tools-block-the-task"></a>[Missing tools block the task](30-validation-holds.md#missing-tools-block-the-task) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="supervisor-stops-are-inconclusive"></a>[Supervisor stops are inconclusive](30-validation-holds.md#supervisor-stops-are-inconclusive) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="network-flakes-are-rerun"></a>[Network flakes are rerun](30-validation-holds.md#network-flakes-are-rerun) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery-refusals-are-held"></a>[Delivery refusals are held](30-validation-holds.md#delivery-refusals-are-held) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_repair_dispatched"></a>[`delivery_repair_dispatched`](30-validation-holds.md#delivery_repair_dispatched) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_completion_conflict"></a>[`delivery_completion_conflict`](30-validation-holds.md#delivery_completion_conflict) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_merge_in_progress"></a>[`delivery_merge_in_progress`](30-validation-holds.md#delivery_merge_in_progress) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_merge_quota_unsent"></a>[`delivery_merge_quota_unsent`](30-validation-holds.md#delivery_merge_quota_unsent) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_landing_repair_requeue"></a>[`delivery_landing_repair_requeue`](30-validation-holds.md#delivery_landing_repair_requeue) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_completion_budget_expired"></a>[`delivery_completion_budget_expired`](30-validation-holds.md#delivery_completion_budget_expired) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_check_evidence_inconclusive"></a>[`delivery_check_evidence_inconclusive`](30-validation-holds.md#delivery_check_evidence_inconclusive) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_runner_or_network"></a>[`delivery_runner_or_network`](30-validation-holds.md#delivery_runner_or_network) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_forge_observation_unavailable"></a>[`delivery_forge_observation_unavailable`](30-validation-holds.md#delivery_forge_observation_unavailable) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_origin_unavailable"></a>[`delivery_origin_unavailable`](30-validation-holds.md#delivery_origin_unavailable) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_dependency_not_delivered"></a>[`delivery_dependency_not_delivered`](30-validation-holds.md#delivery_dependency_not_delivered) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_check_repair_activity_absent"></a>[`delivery_check_repair_activity_absent`](30-validation-holds.md#delivery_check_repair_activity_absent) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_check_runs_absent"></a>[`delivery_check_runs_absent`](30-validation-holds.md#delivery_check_runs_absent) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_source_repair_decision"></a>[`delivery_source_repair_decision`](30-validation-holds.md#delivery_source_repair_decision) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="no_diff_expected_changed"></a>[`no_diff_expected_changed`](30-validation-holds.md#no_diff_expected_changed) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="delivery_stale_branch"></a>[`delivery_stale_branch`](30-validation-holds.md#delivery_stale_branch) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="retry-a-stopped-owner-landing"></a>[Retry a stopped owner landing](30-validation-holds.md#retry-a-stopped-owner-landing) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="a-red-base-is-held-not-blocked"></a>[A red base is held, not blocked](30-validation-holds.md#a-red-base-is-held-not-blocked) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="when-failed-tests-are-known-red"></a>[When failed tests are known red](30-validation-holds.md#when-failed-tests-are-known-red) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="when-the-base-holds-a-task"></a>[When the base holds a task](30-validation-holds.md#when-the-base-holds-a-task) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="how-orbit-tracks-a-red-base-repair"></a>[How Orbit tracks a red-base repair](30-validation-holds.md#how-orbit-tracks-a-red-base-repair) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="release-a-held-task"></a>[Release a held task](30-validation-holds.md#release-a-held-task) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="compare-self-selecting-commands"></a>[Compare self-selecting commands](30-validation-holds.md#compare-self-selecting-commands) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="red-base-checks-on-followers"></a>[Red-base checks on followers](30-validation-holds.md#red-base-checks-on-followers) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="replay-candidate-only-flakes"></a>[Replay candidate-only flakes](30-validation-holds.md#replay-candidate-only-flakes) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="check-a-reviewers-red-base-claim"></a>[Check a reviewer’s red-base claim](30-validation-holds.md#check-a-reviewers-red-base-claim) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="agent-declared-blockers-stop-the-run"></a>[Agent-declared blockers stop the run](30-validation-holds.md#agent-declared-blockers-stop-the-run) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
| <a id="owner-sign-off-holds-the-run-owner_signoff_required"></a>[Owner sign-off holds the run (`owner_signoff_required`)](30-validation-holds.md#owner-sign-off-holds-the-run-owner_signoff_required) | [What happens when validation fails, flakes, or hits a hold?](30-validation-holds.md) |
