---
id: RB-08-executor-onboarding
type: runbook
reader: "a contributor adding an Orbit executor"
question: "how do I add and validate an executor safely?"
summary: Add and validate a CLI-agent or deterministic local-shell executor without changing existing users' routing or state.
last_validated: 2026-11-10
tags: [contributors, executors, providers, testing]
paths: ["crates/orbit-agent/**", "crates/orbit-core/assets/executors/**", "crates/orbit-core/src/unit/executor.rs", "crates/orbit-core/src/adapter/engine_host/actions/cli_executor.rs", "crates/orbit-engine/src/activity_job/**"]
related_features: [activity-job, policy-sandbox]
related_artifacts: [ORB-11294, ORB-11295, ORB-11296, ORB-11299, ORB-16577]
created_date: 2026-09-05
---

# Onboard an Executor

Check Orbit and provider versions to add and validate an Orbit execution lane or deterministic local command executor. For an existing provider, use the [provider configuration reference](../config/08-providers.md).

```bash
orbit --version
orbit doctor providers --json
<provider-cli> --help
<provider-cli> --version
```

Contents:

- [Before changing anything](#before-changing-anything)
- [Choose the execution family](#choose-the-execution-family)
- [Source and symbol map](#source-and-symbol-map)
- [Add a CLI-agent executor](#add-a-cli-agent-executor)
- [Add a deterministic local-shell executor](#add-a-deterministic-local-shell-executor)
- [Output, errors, and lifecycle contract](#output-errors-and-lifecycle-contract)
- [Validation matrix](#validation-matrix)
- [Package and hand off managed assets](#package-and-hand-off-managed-assets)
- [Escalate instead of guessing](#escalate-instead-of-guessing)
- [Related references](#related-references)

## Before changing anything

Start from a disposable checkout and registry. Do not point fixtures at a developer's `~/.orbit`, a live workspace, a logged-in provider directory, a production task store, or a real routing configuration. Fixture tests should construct an in-memory `Run`, use a temporary worktree and audit directory, and substitute a fake CLI through the executor definition (as the Antigravity and Muse integration tests do).

A fake must record argv, stdin, cwd, and any edit so the contract is observable without credentials or network access.

The commands above establish the installed and source contracts separately.



Use the provider's published CLI help and a pinned observed version to establish flags, stdin format, terminal output, authentication behavior, and supported model/effort values. Do not copy flags from another provider and do not claim a universal `--json`, sandbox, login, or MCP flag. `docs/config/08-providers.md` records the currently verified contracts for shipped lanes; the Antigravity and Muse entries are representative, not templates with interchangeable flags.

Verify the prompt transport specifically, and do not assume a CLI that documents a positional prompt cannot accept stdin. A CLI that documents only a positional prompt may still read piped stdin when stdin is not a TTY; read the upstream argument handling before choosing a transport.

Only when the CLI verifiably cannot take its prompt on stdin, use a private prompt file instead of argv. Muse Code 1.4.10 is the precedent: `muse exec` exits 2 (`missing prompt`) on piped stdin and refuses `--prompt-file /dev/stdin` as not a regular file.

Its runtime sets `AgentInvocationSpec::prompt_file_flag` to `--prompt-file`; the v2 runner then writes the prompt bytes to a mode-0600 file in the run's scratch directory, appends `<flag> <path>`, sends nothing on stdin, and deletes the file when the invocation ends. Record the observed refusal in `docs/config/08-providers.md`, and prefer stdin again if a later version reads it. [ORB-16577]

An authenticated smoke test is optional and needs explicit operator consent. Run it only against an isolated test workspace and test account or disposable credentials. State exactly what it did not prove (for example, no authenticated account, no vendor model access, or no OS sandbox available); passing fixture contract tests remains sufficient for a normal source change when they exercise Orbit's real dispatch seam.

## Choose the execution family

This choice determines the whole integration. Do not revive the deleted v1 executor registry or make a YAML definition alone and call it an implementation.

| Need | Use | It carries | It must not carry |
| --- | --- | --- | --- |
| An interactive-capable coding-agent CLI that receives an Orbit task envelope | `direct_agent` / `agent_cli` through the v2 CLI-agent path | provider identity, model and effort where supported, prompt bytes on stdin, tool authority, response envelope, provider state grant | shell command data from task input |
| A deterministic program or script step | `local_shell` deterministic action | static `command` + `args` (or the selected definition's `command`/`args` defaults when the activity names no program) or explicit `shell` + `script`, fixed env, cwd, timeout, exit/output report | model, prompt, agent tool authority, registry/workspace identity variables |

`local_shell` is the supported v2 successor to the old `cli_command` spelling. Set `executor_type: local_shell`; the old `cli_command` value is no longer accepted. After changing that value, the existing `command`, `args`, `env` and `timeout_seconds` fields remain available as step defaults. It shares process supervision and optional sandbox selection with the agent runner; it is not an agent adapter. See [the local-shell reference](../design/executors/specs/local-shell.md) for the activity shape.

## Source and symbol map

Verify the seams against the current checkout before editing. These are the authoritative extension points, not historical design records.

| Concern | Current source / symbol | Required change or check |
| --- | --- | --- |
| Canonical provider identity and capabilities | `crates/orbit-types/src/workflow/activity_job/activity_v2.rs` — `Provider` | Add a canonical identity and capability only for a new agent lane; keep the lane identity separate from the model vendor. |
| Crew configuration, detection, and migration | `crates/orbit-config/src/` and `crates/orbit-cli/src/command/init/` | Add detection and config validation/migration only where current code routes provider identities. Preserve existing explicit crew model pins and custom definitions. |
| Shipped executor catalog and safe seed migration | `crates/orbit-core/assets/executors/<name>.yaml`; `crates/orbit-core/src/unit/executor.rs` — `DEFAULT_EXECUTOR_FILES`, `seed_default_executors_for_platform`, `migrated_default_executor_for_platform` | Register the embedded asset and make seeded-default migration narrow: never overwrite a customized command, credentials, or asset merely because a new default exists. |
| Executor `host_os` and the effective OS requirement | `crates/orbit-types/src/workflow/executor_def.rs` — `ExecutorDef::host_os`; `crates/orbit-types/src/task/os_requirement.rs` — `TaskOsRequirement::for_crew`; `crates/orbit-core/src/app/task/port/executor_host_os_limit.rs`; `crates/orbit-runtime/src/run/engine/crew/host_os.rs` | Declare the host OSes the executor can run on. Omission is unrestricted. Admission, ship discovery and owner pull read one intersection of that set with the task's `os:` tags. |
| Executor lookup and the family boundary | `crates/orbit-core/src/adapter/engine_host/actions/cli_executor.rs` — `resolve_cli_executor`, `resolve_local_shell_executor` | Preserve the hard split: agent resolution accepts only `direct_agent` / `agent_cli`; shell resolution accepts only `local_shell`. |
| Provider argv, prompt bytes, and model/effort adapter | `crates/orbit-agent/src/providers/<provider>/`; Antigravity: `AntigravityCliTransport::args`, `AntigravityCliTransport::stdin`; Muse: `MuseCliTransport::args` plus `AgentInvocationSpec::prompt_file_flag` | Add a provider-specific adapter. Render only documented flags; send prompt/envelope bytes on stdin (or, for a CLI that cannot read stdin, through `prompt_file_flag`), never argv. |
| Provider terminal-output reduction | `crates/orbit-agent/src/providers/<provider>/<provider>_output.rs` | Reduce the provider protocol to trustworthy terminal response bytes before the common completion-envelope parser. Reject stale, partial, malformed, or failed frames. |
| Child lifecycle, cancellation, and cleanup | `crates/orbit-engine/src/activity_job/cli_runner/`; `crates/orbit-common/src/process/supervisor/` | Reuse the v2 runner and supervisor. Do not add provider-owned process spawning or cleanup. |
| Deterministic shell input and output | `crates/orbit-engine/src/executor/automation/shell.rs` — `local_shell`, `parse_shell_config`, `compose_argv` | Keep argv in static declarations: the activity config or, when it names no program, the selected executor definition's `command`/`args` defaults (the definition's `args` prefix an explicit `command`'s `args`). Run an actual shell only when `shell` and `script` are declared explicitly. |
| End-to-end fixtures | `crates/orbit-core/tests/provider/antigravity_fake_agent.rs`, `crates/orbit-core/tests/provider/muse_fake_agent.rs`, `crates/orbit-engine/tests/engine/v2_local_shell.rs` | Exercise the real v2 dispatch seam with fakes; add output/error/timeout/cancellation cases. |

### OS sandbox / provider home grant

**Current source / symbol:** `crates/orbit-core/src/adapter/engine_host/actions/sandbox/provider_state.rs`; `crates/orbit-exec/src/macos_sandbox/provider_dirs.rs`; `crates/orbit-exec/src/macos_sandbox/compile/profile.rs`; `crates/orbit-exec/src/macos_sandbox/compile/credential.rs`

**Required change or check:** Give only the active provider's required state directory a write grant. Keep the activity `fsProfile` authoritative for the worktree. On macOS, a state-directory grant is not a login: Claude, Copilot, Antigravity, and Muse keep their default login in the user keychain and receive a narrow `$HOME/Library/Keychains` read carve-out.

## Add a CLI-agent executor

### 1. Verify the provider contract

Confirm that the provider's local CLI is an agent capable of completing one non-interactive turn. Record its actual version, official help/output contract, login-state directory, prompt transport, terminal response shape, and supported model/effort vocabulary in `docs/config/08-providers.md`.

### 2. Keep provider identity canonical

Add the canonical provider identity at the shared identity boundary if it does not already exist. A model such as `claude-sonnet-5` routed through Copilot remains a `copilot` execution lane: its login, state directory, sandbox grant, audit attribution, and unsupported-capability error stay Copilot's. Never infer the Orbit provider from a model string.

### 3. Implement the provider runtime

Implement the provider runtime under `crates/orbit-agent/src/providers/<provider>/`. Follow the Antigravity or Muse split: a small argv/stdin transport, a runtime factory with only non-secret required environment, and an output normalizer. Pass optional model/effort only when the provider contract supports them; reject unsupported combinations during configuration resolution rather than silently dropping or remapping them.

### 4. Register the executor asset

Add the bundled executor asset in `crates/orbit-core/assets/executors/<provider>.yaml` and register it in `DEFAULT_EXECUTOR_FILES`. Use static headless flags only. Keep the execution envelope and prompt off argv so process listings, audit argv, and spawn errors cannot expose task content or secrets. Pin launcher switches a managed run must never flip (self-update, login prompts) through the runtime's `fixed_env`, as Claude and Muse do, rather than in the asset's `env`.

### 5. Wire discovery and seeding

Wire provider discovery and init seeding through the current configuration/init seams. `orbit init` must add a crew only when the local CLI is detected; it must not replace a user-authored crew, credential, command override, or model pin. Check both a fresh seed and a legacy/customized asset through the migration path.

### 6. Choose the sandbox

Choose the sandbox posture deliberately. Shipped CLI agent assets opt in to the OS sandbox marker that becomes macOS `sandbox-exec` or Linux Bubblewrap when supported. The provider's own approval flag cannot grant filesystem access the enclosing sandbox denies. Do not use a provider's native sandbox flag as a substitute for Orbit's boundary.

If the CLI's default login lives in the macOS login keychain, add it to `provider_reads_macos_login_keychain` and teach `macos_keychain_auth_diagnostic` that CLI's auth-failure wording; a state-directory write grant does not make the keychain readable.

### 7. State tool access

State MCP and shell-tool reach precisely. If the provider has no MCP client, do not add one by implication: the execution envelope must direct the agent to the `orbit` binary supplied on its `PATH`, and tests must retain whatever provider shell capability this route needs. Tool grants and caller-role gates remain enforced by `orbit tool run`.

### 8. Declare host OS support

Declare `host_os` when the executor cannot run on every Orbit host. It sits on the asset beside `sandbox` and is a non-empty subset of `linux`, `macos` and `windows`. Omit it to leave the executor unrestricted; an empty list or an unknown name is refused at load and the error names the asset. Admission intersects the declaration with the task's `os:` tags and does not change what those tags mean.

An explicit crew this host cannot run waits for a host that can; it is not redrawn. Admission draws and `workflow.default_crew` skip a crew this host's OS excludes; creation-time pool draws keep one a host serving the workspace can run (a registered host with a claim in this workspace in the last seven days), as [configuration reference](../config/README.md) describes.

Copy a new shipped declaration onto an installed default only when that install still omits `host_os`. Muse declares no `host_os`: Muse runs on macOS and Linux, so it stays unrestricted and its sandbox marker is translated per host at seed time.

On a nonzero CLI exit, completion diagnostics inspect the retained raw stdout protocol before reducing it to assistant text. Known authentication, quota, usage-limit, capacity and refusal frames keep their typed handling. Other provider-owned error prose (including Codex `error` and `turn.failed`) is bounded and redacted under `provider error:`, ahead of the stderr tail. It is diagnostic context and does not acquire classification from quoted failure markers.

Assistant/tool text and Orbit response envelopes are not provider error evidence. A startup banner alone therefore cannot hide an error frame that the capture retained.

### Worked configuration: Antigravity

This existing lane demonstrates the separation between executor identity and inference model. It is a configuration example, not an instruction to install or log into Antigravity during development.

```toml
[crews.neon]
provider = "antigravity"
model = "gemini-4-neon-high"
effort = "high"
description = "Antigravity through its local CLI"
tags = ["implementation"]
```

The crew chooses the `antigravity` executor. Orbit renders Antigravity's documented `--model gemini-4-neon-high` and `--effort high`, but the run remains `antigravity` for its agent directory, authentication, audit and sandbox policy. The shipped asset provides Antigravity's static non-interactive flags; `AntigravityCliTransport` supplies only per-run argv and stdin. Before changing this or adapting it to another CLI, inspect the effective installed definition rather than assuming a release's asset matches the checkout:

```bash
orbit config show
orbit doctor providers --json   # the `antigravity` entry: command, args, launcher, sandbox
agy --version
```

Do not put an API key in the executor asset or argv. An operator who deliberately uses an API key adds its variable name to `[execution.env].pass`; an interactive provider login is a separate, unsandboxed setup action and is never performed by an Orbit workflow turn.

### macOS login-keychain credentials

On macOS, Orbit's `macos-sandbox-exec` profile denies `$HOME/Library/Keychains` by default, then re-allows it only for the confined provider when that provider's CLI stores its login there. `/Library/Keychains` and `/System/Library/Keychains` stay denied. An activity `denyRead` on the user keychain directory outranks the carve-out.

| Provider | Default macOS login store | How to skip the keychain |
| --- | --- | --- |
| `claude` | login keychain item `Claude Code-credentials` | `ANTHROPIC_API_KEY` via `[execution.env].pass` |
| `copilot` | login keychain item `github-copilot-app` | `COPILOT_GITHUB_TOKEN` via `[execution.env].pass` |
| `antigravity` | Antigravity CLI (`agy`) OAuth token in the login keychain | No file-store override is documented |
| `muse` | `auth.json` under its config root, plus the login keychain, which `muse exec` reads (`muse serve` does not) | `META_API_KEY` via `[execution.env].pass` |

Muse Code shows why a state directory alone does not prove a CLI file-backed: `muse login` writes `auth.json`, yet under a keychain deny `muse exec` reports `missing meta credentials` for a valid login.

A failed keychain-backed step records Orbit's diagnosis — sandbox hid the item versus a real logout — on the run error and the task's `workflow_run_failed` note, not only `exited with code 1`. Do not document a provider as file-backed on macOS from its state directory alone; inspect the CLI's credential store.

Exit 71 with `sandbox-exec: sandbox_apply: Operation not permitted` is a different failure and never a credential one: the wrapper could not apply the profile at all — the Orbit process is already sandboxed, or lacks the entitlement to nest one — so no provider CLI started. Orbit reports that condition for every provider and names the remedies that work: run Orbit outside the enclosing sandbox, or set the executor's `sandbox: off`.

`allow_fallback` does not help here; it permits bare exec only when the trusted `sandbox-exec` binary is missing. Engine tests that need the profile to actually apply skip on a can-apply probe rather than asserting a diagnosis for a sandbox that never applied.

### Copilot model pins

Copilot's model catalog depends on the authenticated account and can change
between CLI releases. Start `copilot` and enter `/model` to list the exact ids
available to that account. Re-run this check after every Copilot CLI upgrade
before retaining or changing a `crews.<name>.model` pin; a rejected pin fails
closed rather than falling back to the CLI's ambient model choice.

## Add a deterministic local-shell executor

Use a `local_shell` activity only for a bounded, reproducible command. Its `config` declares `command`/`args` or `shell`/`script`, or neither: when the activity names no program, the selected executor definition's `command` is the fallback program and its `args` are the argv, and for an explicit `command` the definition's static `args` prefix the activity's `args` (`shell` + `script` runs exactly `<shell> -c <script>`). Rendered job input must never become child argv.

The shared `local-shell` definition may supply a static command prefix, environment, and fallback timeout, but a shell action gets no agent prompt, model, tool allowlist, or workspace/registry identity variables.

For a new deterministic default, add a `kind: Executor` resource with `executor_type: local_shell`, then test the actual activity through `local_shell`. Preserve the existing behavior that a bare definition runs under the shared supervisor and cwd containment checks. Adding an OS sandbox takes a `sandbox:` on the executor definition, which wraps every activity that uses it.

The activity's `fsProfile` is optional and selects the named policy profile; without one, the step runs under `unrestricted`, so existing activities need no edit. macOS Seatbelt allows reads broadly by default and enforces only negated read rules (`denyRead` and profile `!` exclusions) plus default credential and mask denies, not positive `read` allowlists.

Linux Bubblewrap enforces modify rules but not profile read rules, including `denyRead`: host reads stay broadly available, except that `/tmp` is a private tmpfs and `/proc` and `/dev` are fresh namespace views, and fixed credential, runtime-directory and caller masks apply. Do not rely on Linux `denyRead` to protect secrets. Report the effective sandbox in output. Use explicit `/bin/sh` plus `script` only when shell semantics are really required; otherwise use literal argv.

## Output, errors, and lifecycle contract

An agent exit status and its response envelope are independent evidence; both must be valid. The v2 path fails closed when the CLI exits non-zero even if stdout contains success-looking JSON. It also fails closed on missing terminal output, malformed protocol records, an error/aborted terminal event, missing response/completion envelope, and stale prompt echo. Provider normalization must retain only the documented terminal answer before the common envelope reader scans it.

Claude reduces a message stream to its terminal `result`. A truncated capture that retained no `result` may complete from the final assistant message when that message is itself a valid response envelope. A retained `result`, including an exit-zero max-turns result or an empty result, stays the answer: an earlier assistant envelope does not replace it, and the turn fails closed when that terminal carries no envelope.

Error, refusal, and timeout endings stay on their own failure paths. Antigravity accepts only a terminal `result` whose status is `SUCCESS`; Muse keeps only `payload.text` of a `run.terminal.completed` record whose wire-open `terminal` is `completed`, because its `turn.input.user` and `run.lifecycle.started` records echo the prompt verbatim.

Set a wall-clock deadline through the agent activity or `local_shell` config and reuse the supervisor. Verify timeout cancellation and child-process cleanup rather than implementing a provider-specific timer. A normal local-shell non-zero exit is an activity failure unless `allow_nonzero_exit` is explicitly true; when true, its structured output still reports `success`, `exit_code`, `stderr`, `timed_out`, `timeout_ms`, `argv`, `cwd`, and `sandbox`.

## Validation matrix

| Case | Fixture assertion |
| --- | --- |
| Discovery and seeding | Detected CLI creates the intended crew/executor; missing CLI produces the stable unavailable error; an existing custom definition and model pin survive seeding/sync. |
| Identity and configuration | Canonical provider is retained when the model names another vendor; aliases/migrations are explicit; invalid or unsupported model/effort fails instead of falling back. |
| argv, stdin, and cwd | Exact static and per-run argv; prompt/envelope bytes appear only on stdin; cwd is the intended temporary workspace; secrets are absent from argv, result, and diagnostics. |
| Error evidence | Non-zero exit, zero-exit provider error, malformed JSON/JSONL, incomplete/stale terminal data, no terminal frame outside the documented truncated-capture recovery, and absent response/completion envelope each fail closed. |
| Time and process lifecycle | Deadline returns a timeout failure, cancellation terminates the child process group, and no child remains after a test. |
| Sandbox and state isolation | Fixture needs no live provider state; only the active provider state root is writable; activity profile restricts the disposable worktree; a shell executor has no agent-only authority. |
| MCP / CLI envelope | Native-MCP lanes receive only their supported configuration; non-MCP lanes reach granted Orbit tools through the injected `orbit` binary and fail predictably when their required shell tool is unavailable. |
| Local-shell injection resistance | Runtime input cannot modify argv; both literal argv and explicit shell forms behave as declared; non-zero and timeout output is audited. |

### Normal output and usage

**Fixture assertion:** Only the documented terminal frame reaches the completion parser, except the truncated capture with no retained terminal result described above, which may use the final assistant message. A successful envelope projects its result; usage is propagated only when the provider's retained terminal payload supports it. A retained empty or max-turns terminal does not fall back to the final assistant message.

Run focused tests during development, replacing `<provider>` with a real
provider filter/module name (for example, `antigravity`):

```bash
cargo test -p orbit-agent <provider>
cargo test -p orbit-core --test provider <provider>_fake_agent::
cargo test -p orbit-engine --test engine v2_local_shell::
./scripts/docs/generate-doc-indexes.sh --check
./scripts/plugins/sync-plugin-skills.sh --check
```

The fake-agent fixtures are modules in the `provider` integration-test target,
not separate targets. Check selection before running a new filter:

```bash
cargo test -p orbit-core --test provider antigravity_fake_agent:: -- --list
```

Require a nonempty list; an unknown filter can exit zero with no tests. Add a new provider's fixture as a module registered in `tests/provider/main.rs` before calling the lane supported. These Cargo filters are not provider CLI flags. For a managed change, follow the current [validation and CI guidance](../development/validation-and-ci.md#validation-and-ci): run `make ci-guards` as the early static check, then the focused formatting, lint, and behavior checks the change needs.

The pipeline runs configured final-validation commands on the final candidate. `make ci-fast`, `make ci-test-affected`, `make ci-lint`, and `make goldens` are not blanket pre-handoff gates; run `make goldens` when the change touches a golden surface. Do not substitute a live authenticated smoke for fixture coverage.

## Package and hand off managed assets

`crates/orbit-core/assets/` is the canonical source for embedded executors and skills. A new executor asset needs the catalog registration in `DEFAULT_EXECUTOR_FILES`; a changed skill reference needs the matching `include_str!` registration in `crates/orbit-core/src/app/skill/catalog.rs::DEFAULT_SKILL_FILES` only when it adds a new file. Then materialize the committed plugin mirror from canonical assets:

```bash
./scripts/plugins/sync-plugin-skills.sh
./scripts/plugins/sync-plugin-skills.sh --check
./scripts/docs/generate-doc-indexes.sh
./scripts/docs/generate-doc-indexes.sh --check
```

Do not edit `plugin/skills/` as an independent source. The sync script copies each canonical skill tree, and `make ci-fast` rejects drift. Do not create or edit the runtime `.orbit-managed-assets.json` manifest: reconciliation owns its digests and records the new catalog after `orbit workspace sync`. Run the managed-asset migration/sync tests when changing executor seeding; use `orbit workspace sync --check` to inspect an installed workspace before asking an operator to reconcile it.

Customized managed assets must be preserved with a warning or migration path, never overwritten silently.

## Escalate instead of guessing

Stop and seek a scoped design/task decision when the provider requires a new cross-crate dependency, a new execution mode, a network service, a credential transport outside the cleared environment policy, an unsupported platform boundary, or a generic protocol abstraction without a second concrete use. Record a follow-up rather than smuggling a broader runtime into an executor patch.

## Related references

- [Orbit Configuration](../config/README.md) — current crews, provider identity, configuration inheritance, and shipped provider contracts.
- [Local-shell executor reference](../design/executors/specs/local-shell.md) — deterministic activity schema and output shape.
- [Linux sandbox runbook](RB-11-linux-sandbox.md) — host prerequisite for Linux CLI-agent dispatch.
- [Runbook conventions](CONVENTIONS.md) — maintenance and index generation rules.
