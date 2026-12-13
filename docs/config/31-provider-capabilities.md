---
type: context
summary: "How to register Orbit's MCP server with a client, limit an executor to some host operating systems, let a pilot inspect source, send images to a model, and how audit names the agent."
created_date: 2026-12-11
reader: "an operator or contributor configuring what a provider's executor can do beyond running its CLI"
question: "how do I configure MCP registration, executor OS targets, pilot source access, images, and audit labels?"
---

# Provider capabilities and executor settings

You configure MCP registration with `orbit workspace init --mcp` or `orbit mcp init`, and the executor settings `host_os`, `inspection_args` and `image_input` in an executor asset. Audit labels come from `ORBIT_AGENT_NAME` and `ORBIT_AGENT_MODEL`.

Which providers exist, how Orbit runs their CLIs, and how it re-admits one after a login failure are on [Providers and executors](08-providers.md). An **executor** is Orbit's definition of how to launch one provider's CLI. A **crew** is a named provider and model; see [Define a crew](06-crews.md#define-a-crew).

**On this page**

- [Register Orbit's MCP server with a client](#register-orbits-mcp-server-with-a-client)
- [Which operating systems can an executor run on?](#which-operating-systems-can-an-executor-run-on)
- [Let a pilot inspect source](#let-a-pilot-inspect-source)
- [Send images to a model](#send-images-to-a-model)
- [How audit names the agent](#how-audit-names-the-agent)

<a id="mcp-client-registration"></a>

## Register Orbit's MCP server with a client

`orbit workspace init --mcp` registers Grok through the project `.mcp.json` shared with Claude Code. `orbit mcp init --scope home --grok` uses `~/.claude.json`. Both are listed in Grok's [MCP compatibility documentation](https://docs.x.ai/build/features/mcp-servers).

- Re-running init migrates an older Orbit-generated Grok entry out of `.grok/config.toml`, keeping other Grok settings and servers.
- Init keeps the native `.grok/config.toml` target when `[claude_compat] imported = true` in `~/.grok/config.toml`. Grok then ignores project `.mcp.json`.
- Init keeps the native home target when `[compat.claude] mcps` is disabled or `GROK_CLAUDE_MCPS_ENABLED=0`.
- `grok inspect` shows the loaded source.
- Removing the shared `orbit` registration through Claude or Grok removes it for both.
- Gemini CLI still uses `.gemini/settings.json` (`~/.gemini/settings.json` for home scope). Its [configuration reference](https://github.com/google-gemini/gemini-cli/blob/main/docs/reference/configuration.md) does not document the shared locations.

<a id="executor-host_os"></a>

## Which operating systems can an executor run on?

An executor asset may declare the host operating systems it can run on, beside `sandbox` and `model_flag`.

```yaml
spec:
  host_os:
    - macos
```

- The value is a non-empty subset of `linux`, `macos` and `windows`.
- An empty list or any other name is refused when the asset loads. The error names that asset.
- Omit `host_os`, or set it null, and the executor runs on every host. Assets that omit it load as they did before the field existed.

### How a task's OS requirement is worked out

A task's effective OS requirement is its `os:` tags intersected with its assigned crew's executor `host_os`. Four paths read that one intersection, so they cannot disagree:

- local admission;
- `orbit run ship` discovery;
- the drain-start warning;
- owner pull admission.

An empty intersection is refused when the task is created or updated. An example is an `os:linux` task assigned a crew whose executor declares `host_os: [macos]`. The reason names the crew, the executor constraint and the task's tags. Nothing is written, so the task never becomes one that no host can run.

### Read a task's OS requirement

Task show (`Runs on:` and JSON `os_requirement`), task list and dashboard task details derive the same tags and stored-crew intersection. They write no task fields and add no OS tags.

- JSON includes `any_of`, `describe`, `source` and `state`. `source` lists the OS `tags`, the assigned `crew`, and the constrained `executor` when present.
- Unknown or disabled crews are `unresolved`. Disjoint constraints are `conflict` and admit no host.
- With neither tags nor a constrained stored crew, the JSON key is omitted.
- For an unset crew this is a tags-only readout. Automatic pool and default routing remains undecided and can impose further OS constraints.
- The stored crew is used even when a past run records a different crew.

`orbit task list --runs-on linux|macos|windows` (MCP `runs_on`) filters before pagination. It includes unrestricted tasks, and excludes unresolved and conflicting requirements.

### A crew this host cannot run

An explicit crew this host cannot run stays assigned and waits, for example `waits for a macos host (crew <macos-only-crew>)`. It is not redrawn onto another crew.

Admission draws and `workflow.default_crew` resolution skip a crew whose executor excludes this host. The other members keep their weights. An excluded default is left unset rather than pinned.

If no supported purpose or complexity pool remains, local admission and the automatic draw withhold that task. The wait names the default and the OS it needs. Leaving the crew unset never permits the unsupported default to launch.

Discovery for a named task uses that run's admitted crew selection, including an explicit choice retained by replay. It does not retry the unsupported automatic default. This does not override the task's stored crew constraints or its `os:` tags.

Activity default fallbacks apply the same host check, including native-inspection activities. Provider preflight stays a backstop for a missing binary or a failed login on a host the executor does allow.

### Draws that count other hosts

Creation-time complexity draws are task creation, `task update --crew ""` and complexity re-rates. They count a crew as runnable when any host serving this workspace can run it. A host counts when it is:

- the owner itself; or
- a registered host (`~/.orbit/hosts.toml`, what `orbit host list` reports, including each host's `host_os`) whose recorded operating system the executor allows, and which the owner's own claim records for this workspace show pulling here within the last seven days.

Being registered is not enough. A host that serves only other workspaces, or none, never counts. A follower that stops pulling ages out after the window and stops counting. Tasks already drawn keep their crew and wait.

**Example.** A Linux owner's Mac pull follower recently claimed work in this workspace. The owner can then draw a macOS-only crew from a complexity pool. The task is stored with that crew and pool provenance. It waits on the Linux owner under the same effective-OS intersection, and only a macOS follower claims it, through owner pull admission.

- A crew no serving host can run is still skipped at creation.
- A workspace with no serving followers draws exactly as a single host always has.
- Activity and purpose pools (recovery, review, pilot) run on the executing host and filter by that host alone. So does every admission-time draw.
- A host's OS is read from it when `orbit host add` registers it (discovery reports `host_os`). An entry registered before that field existed records no OS, and counts for no limited crew until you remove it and add it again.

### Seeding and doctor

- Seeding copies a shipped `host_os` onto an installed default only when that install still omits the field.
- A value an operator set is kept. Clearing the field restores the shipped declaration on the next seed.
- Custom executors outside the shipped set are not rewritten.
- `orbit doctor providers` reports `unsupported on this OS` when `host_os` excludes this host, including when the binary is absent. An operator is not told to install it here.
- `not installed` is only for an executor this host may run whose command is missing.
- The full `orbit doctor` and the dashboard's Doctor panel agree. A routed crew whose executor excludes this host is `skipped`, with the same `unsupported on this OS` message and no remediation.

### Check whether tool calls are recorded

`orbit doctor providers` also reports tool telemetry per executor: the `TOOLS` column, and `tool_telemetry` in `--json` with `status`, `output_format`, `cause` and `remediation`. It is classified from the effective `args`, and is independent of whether the binary or sandbox is available.

| Executor and flag | Status |
|---|---|
| `grok` with `--output-format streaming-json` | `supported` |
| `grok` with `--output-format json` | `unavailable` |
| Any other, absent or non-grok configuration | `unknown`. It is never claimed to supply traces. |
| An executor with no `command` | `not_applicable` |

With `--output-format json`, grok prints one result document with no tool-call frames. Runs still succeed, and their answer and usage are read. But no tool calls or first-edit (turns-to-edit) samples are recorded. The report gives the cause and the one-flag change to the installed `resources/executors/grok.yaml`.

The diagnostic is read-only and never rewrites an executor. Only runs started after the operator edits it record tool calls.

<a id="executor-inspection-tools-inspection_args"></a>

## Let a pilot inspect source

An executor may declare `spec.inspection_args`. These are arguments appended to its argv for a pinned-source inspection run, such as a task pilot or escalation triage. They let the CLI's own file-read and shell tools work unattended in the inspection checkout.

```yaml
spec:
  inspection_args: [--config, features.shell_tool=true, --config, features.unified_exec=true]
```

| Value | Meaning |
|---|---|
| An empty list | The executor's static `args` already enable those tools |
| Omitted | The executor has no known inspection surface |

- The shipped **claude** executor declares `[]`, because `--tools default` enables Read and Bash.
- The shipped **codex** executor declares the shell and unified-exec features shown above.
- No other shipped executor declares the field.

### An executor with no inspection surface

- Inspection draws skip its crews. See [Pilots and triage need a crew that can inspect source](21-crew-details.md#pilots-and-triage-need-a-crew-that-can-inspect-source).
- An explicit or run crew that names it fails before launch with the non-retryable `InspectionToolsUnavailable` error. The error names the executor and this field.
- Declare the arguments once the CLI's native tools are known to work non-interactively under the `reviewer` profile.

### Installed definitions and read-only

- An installed definition that omits the field takes the shipped default executor's declaration of the same name. Existing `codex` and `claude` installs inspect without reseeding. A value set on the installed definition wins.
- Read-only is enforced by the `reviewer` filesystem profile, not by these arguments.

<a id="executor-image-input-image_input"></a>

## Send images to a model

An executor may declare `spec.image_input`: how image files reach its model. Images never travel in prompt text. They are staged as files in the run's scratch directory.

```yaml
spec:
  image_input:
    mode: attach_args          # or native_read
    formats: [png, jpeg, webp] # png is required: it is the canary's format
    max_images: 40             # canary included; at least 2
    attach_args: ["--image", "{path}"]   # attach_args only: argv per image
```

| Mode | How the model gets the image |
|---|---|
| `native_read` | The CLI's own file-read tool presents image files to the model. The prompt lists the staged paths and tells the agent to read each one. |
| `attach_args` | The images are attached at launch. `attach_args` is appended once per image, with `{path}` replaced by the staged file. Only scratch paths reach argv, never content. |

### Which executors take images

| Executor | Mode | Formats |
|---|---|---|
| **claude** | `native_read` | PNG, JPEG, WebP, GIF |
| **codex** | `attach_args` with `--image {path}` | PNG, JPEG, WebP |
| **muse** | `attach_args` with `--image {path}` | PNG |

Each is declared only because its lane passed the canary probe below. The gemini, antigravity, grok and copilot executors declare none.

### Declare it on an executor

- An installed definition that omits the field takes the shipped default executor's declaration of the same name, as `inspection_args` does. A value set on the installed definition wins.
- Omitting the field means the executor cannot take images.
- A definition with an invalid declaration fails to load with `invalid spec.image_input: …`.

These make a declaration invalid:

- an unknown key;
- no `png` in `formats`;
- a repeated format;
- `max_images` below 2;
- `attach_args` with `native_read`;
- `attach_args` mode without `attach_args`;
- a template without `{path}`.

### Ask for images in an activity

The activity input `image_input` is an object. Its optional `images` lists the image paths as strings: `{"images": ["diagram.png"]}`.

- A null or absent `image_input` asks for no images.
- An object without `images`, or with an empty list, asks for the canary alone.
- Any other shape fails before staging or launch with `image_input_unavailable`, naming the invalid `image_input`. That covers a non-object request, an unknown field, `images` that is not a list, and a non-string or empty entry. No requested image is dropped.

An activity whose input asks for images on a crew that cannot take them fails before launch with the non-retryable `image_input_unavailable` error. The error names the executor and `spec.image_input`. A crew cannot take them when its executor omits the field, or when it sets [`vision = false`](06-crews.md#define-a-crew).

### Which files are staged

Only regular files are staged. A requested image is refused before launch with a `stage image …` error that names the path when it is any of these:

- a FIFO, socket, directory, device or another non-regular file;
- a symlink that resolves to one of those.

When the source opens, the refusal reports `not a regular file (found <kind>)`. When opening the source itself fails, the staging error keeps that open error instead. A Unix-domain socket on Linux does this, with an OS error such as `No such device or address (os error 6)`.

The source is opened without blocking. A named pipe with no writer cannot stall preparation before provider supervision starts.

### The canary

Every image-input invocation is first given a canary: a generated PNG of a random six-character code. It is created per invocation in scratch and never written to a task. The agent must return the code as `result.canary`. The canary proves delivery, not judgement.

- A delivery result without the code, or with another code, is refused as `[image_not_seen]`. This is a retryable step failure that also records the step failure code `image_not_seen`.
- Only Orbit's own canary check records that code. An agent that declares `image_not_seen` itself does not.
- The image-input probe records the same miss for that crew, and the probe run still completes. One crew does not fail the probe batch.
- Each check emits an `activity.image_canary_checked` audit event with the crew, mode and `seen`.

### Visual hold

A crew whose newest two or more canary checks all missed is reported as held. The hold lasts until 30 minutes after its last miss. It doubles with each further consecutive miss, up to 24 hours, like a [provider failure hold](07-crew-recovery.md#provider-failure-holds). Its next passing check clears it.

The hold is read from the audit events, so it covers probes and deliveries alike.

### Probe every crew

`orbit agents vision-probe` runs the canary for every enabled crew outside any delivery, one `image_input_probe_pipeline` run each. It prints one row per crew: executor, model, mode, result and any visual hold.

| Result | Meaning |
|---|---|
| `seen` | The agent returned the code |
| `image_not_seen` | The crew finished without the code. Its probe run still completes |
| `no_image_input` | The executor declares no `image_input` |
| `vision_off` | The crew sets `vision = false` |
| `no_cli_runtime` | The crew has no CLI runtime |
| `failed` | The run failed, or its canary check cannot be found |
| `timeout` | The run did not settle in time |

Each row uses only that run's canary check. If a settled run's check cannot be found, its row is `failed` with an explanatory detail, even if the run succeeded. Another run's check cannot supply the result.

- `--crew <name>` (repeatable) probes only those crews. It fails before launching anything when a named crew cannot take images.
- `--timeout-seconds` bounds the wait (default 900).
- Declare `image_input` on an executor only after its probe passes.
- Set `vision = false` on a crew whose model keeps returning `image_not_seen` on a lane that passes for others.

## How audit names the agent

Process audit maps `ORBIT_AGENT_NAME` and `ORBIT_AGENT_MODEL` to an agent family. This affects recorded identity only, not command authorization.

- An invalid pair, such as `copilot` with a `claude-*` model, records `unknown` with a warning.
- An agent envelope with no identity records `unknown` with a warning.
- An **agent envelope** is any one of a non-empty `ORBIT_AGENT_NAME`, a non-empty `ORBIT_AGENT_MODEL`, a truthy `ORBIT_MANAGED_RUN_CONTEXT` or `ORBIT_TASK_ACTOR_KIND=agent`.
- An agent envelope takes precedence over `ORBIT_ACTOR`, the operator override and the OS username.
